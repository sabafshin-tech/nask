// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Tests for versioned snapshots and atomic range batches.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use nask_core::edit_batch::{
    EditBatch, EditBatchError, EditKind, EditOperation, EditTarget, OpVerdict, Snapshot,
    SnapshotError, apply_batch, apply_batch_to_target, classify_batch, version_for,
};
use nask_core::issue;
use nask_core::target::{ProtectedRangeKind, Target, TargetKind};
use nask_core::vault::Vault;
use proptest::prelude::*;

fn plain_target(name: &str) -> Target {
    Target::PlainMarkdown {
        path: PathBuf::from(format!("{name}.md")),
    }
}

fn plain_snapshot(text: &str) -> Snapshot {
    Snapshot::from_text(plain_target("plain"), text).expect("plain snapshot")
}

fn batch(snapshot: &Snapshot, operations: Vec<EditOperation>) -> EditBatch {
    EditBatch::new(snapshot.version().to_string(), operations)
}

fn imported_target(path: PathBuf) -> Target {
    Target::ImportedDoc {
        path,
        id: Some("NASK-aaaaaa".to_string()),
    }
}

fn temp_vault(name: &str) -> Vault {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-edit-batch-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").expect("vault init")
}

/// Append the `conformance.writes` opt-in to the vault config (the key
/// is absent in the init default, so an append stays well-formed).
fn set_conformance_writes(vault: &Vault, value: &str) {
    let path = vault.root.join(".nask").join("nask.yaml");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{text}conformance:\n  writes: {value}\n")).unwrap();
}

/// Replace the vault's nask.yaml with a minimal config plus the given
/// `archive:` block (mirrors the archive/hydration tests' config helper).
fn set_archive_config(vault: &Vault, archive_block: &str) {
    let path = vault.root.join(".nask").join("nask.yaml");
    let base = "version: \"1\"\nprefix: NASK\nstatus_fsm: true\nstatus_custom: review,needs_changes,fix,re_review,integrate\nstatus_sequence: open,in_progress,review,fix,re_review,integrate,closed\nstatus_exit_rules: 'review:fix,needs_changes,integrate,blocked,deferred;needs_changes:fix,in_progress,blocked;fix:review,re_review,blocked;re_review:integrate,needs_changes,blocked;integrate:closed,open,blocked;blocked:open,in_progress,review,deferred'\n";
    fs::write(&path, format!("{base}\n{archive_block}\n")).unwrap();
}

/// Create an issue, close it, and write it (the canonical close flow).
fn create_and_close(vault: &Vault, title: &str, reason: &str) -> nask_core::issue::Issue {
    let mut issue = issue::create_issue(vault, title, Some("body text")).unwrap();
    issue
        .close(reason, "2026-08-04T10:00:00Z", false)
        .expect("close should succeed");
    issue::write_issue(vault, &issue).unwrap();
    issue
}

/// The archived Target for an id inside the vault's closed archive.
fn archived_target(vault: &Vault, id: &str) -> Target {
    Target::ArchivedIssue {
        id: id.to_string(),
        archive_path: vault.issues_dir().join(".archive").join("closed.jsonl"),
    }
}

/// The effective archived record for `id`.
fn archived_record(vault: &Vault, id: &str) -> nask_core::issue::Issue {
    nask_core::archive::read_archived(vault, id)
        .unwrap()
        .unwrap()
}

fn markdown_issue_files(vault: &Vault) -> Vec<PathBuf> {
    nask_core::index::markdown_files(vault, &vault.issues_dir()).unwrap()
}

#[test]
fn snapshot_returns_identity_version_numbered_lines_sections_and_protected_ranges() {
    let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Example\n\n## Editable\n\nbody\n\n## History\n\n- old\n";
    let target = imported_target(PathBuf::from("docs/example.md"));
    let snapshot = Snapshot::from_text(target, text).expect("snapshot");

    assert_eq!(snapshot.kind(), TargetKind::ImportedDoc);
    assert_eq!(snapshot.identifier(), Some("NASK-aaaaaa"));
    assert_eq!(snapshot.path(), PathBuf::from("docs/example.md").as_path());
    assert_eq!(snapshot.version(), nask_core::edit_batch::version_for(text));
    assert_eq!(snapshot.lines().first().unwrap().number, 1);
    assert_eq!(snapshot.lines().last().unwrap().number, 18);
    assert_eq!(snapshot.lines()[17].text, "- old");

    let editable = snapshot
        .sections()
        .iter()
        .find(|section| section.path == vec!["Example".to_string(), "Editable".to_string()])
        .expect("editable section");
    assert_eq!(editable.start_line, 12);
    assert_eq!(editable.end_line, 15);
    assert!(
        snapshot
            .sections()
            .iter()
            .any(|section| section.path == vec!["Example".to_string(), "History".to_string()])
    );

    assert!(
        snapshot
            .protected_ranges()
            .iter()
            .any(|range| { range.kind == ProtectedRangeKind::FrontmatterField("id".to_string()) })
    );
    assert!(snapshot.protected_ranges().iter().any(|range| {
        range.kind == ProtectedRangeKind::Section(nask_core::target::ManagedSection::History)
    }));
    assert!(snapshot.lines()[1].protected);
    assert!(!snapshot.lines()[10].protected);
}

#[test]
fn read_snapshot_carries_the_targets_register_membership() {
    let vault = temp_vault("register-membership");
    let path = vault.root.join("README.md");
    fs::write(
        &path,
        "# Readme\n\n## Body\n\ncontent\n\n## History\n\n- authored entry\n",
    )
    .unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    // The target still classifies as plain Markdown: the register does not
    // reach resolution. The context carries the membership regardless.
    let target = Target::PlainMarkdown { path };
    let snapshot = Snapshot::read(&vault, &target).expect("read snapshot");
    assert_eq!(snapshot.kind(), TargetKind::PlainMarkdown);
    assert!(snapshot.protection_context().is_registered());
    assert!(
        snapshot.protected_ranges().is_empty(),
        "a registered target has no protected range"
    );
    let compact = snapshot.read_compact();
    assert!(
        compact.contains("## History\n\n- authored entry"),
        "an authored heading is not compacted away: {compact}"
    );
}

#[test]
fn read_snapshot_uses_effective_target_protection() {
    let vault = temp_vault("read-protection");
    let path = vault.docs_dir().join("effective.md");
    let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Effective\ncreated: now\nupdated: now\ncustom_field: value\n---\n\n## Body\n\ncontent\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, text).unwrap();
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n      custom_field:\n        kind: mandatory\n",
    )
    .unwrap();
    let target = imported_target(path);

    let snapshot = Snapshot::read(&vault, &target).expect("read snapshot");
    let field = snapshot
        .protected_ranges()
        .iter()
        .find(|range| {
            range.kind == ProtectedRangeKind::FrontmatterField("custom_field".to_string())
        })
        .expect("custom field is protected by effective schema");
    assert_eq!(field.start, text.find("custom_field:").unwrap());
}

#[test]
fn single_line_and_byte_operations_have_explicit_semantics() {
    let snapshot = plain_snapshot("# Plain\n\none\ntwo\nthree\n");

    let inserted = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines { start: 3, end: 3 },
                "new",
            )],
        ),
    )
    .expect("insert");
    assert_eq!(inserted.text, "# Plain\n\nnew\none\ntwo\nthree\n");

    let updated = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 4, end: 4 },
                "TWO",
            )],
        ),
    )
    .expect("update");
    assert_eq!(updated.text, "# Plain\n\none\nTWO\nthree\n");

    let replaced = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::replace(
                EditTarget::Lines { start: 4, end: 4 },
                "TWO",
            )],
        ),
    )
    .expect("replace");
    assert_eq!(replaced.text, "# Plain\n\none\nTWOthree\n");

    let start = snapshot.text().find("two").unwrap();
    let replaced_bytes = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::replace(
                EditTarget::Bytes {
                    start,
                    end: start + 3,
                },
                "TWO",
            )],
        ),
    )
    .expect("replace");
    assert_eq!(replaced_bytes.text, "# Plain\n\none\nTWO\nthree\n");

    let deleted = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::delete(EditTarget::Lines {
                start: 4,
                end: 4,
            })],
        ),
    )
    .expect("delete");
    assert_eq!(deleted.text, "# Plain\n\none\nthree\n");
}

#[test]
fn multi_range_batch_uses_initial_coordinates_and_applies_atomically() {
    let snapshot = plain_snapshot("# Plain\n\none\ntwo\nthree\nfour\n");
    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::update(EditTarget::Lines { start: 3, end: 3 }, "ONE"),
                EditOperation::insert(EditTarget::Lines { start: 5, end: 5 }, "between"),
                EditOperation::delete(EditTarget::Lines { start: 6, end: 6 }),
            ],
        ),
    )
    .expect("batch");

    assert_eq!(result.text, "# Plain\n\nONE\ntwo\nbetween\nthree\n");
    assert_eq!(result.operation_count, 3);
    assert!(result.changed);
    assert_eq!(snapshot.text(), "# Plain\n\none\ntwo\nthree\nfour\n");
}

#[test]
fn structural_section_selector_feeds_the_same_range_pipeline() {
    let snapshot = Snapshot::from_text(
        plain_target("structured"),
        "# Root\n\n## Editable\n\nold\n\n## Tail\n\nkeep\n",
    )
    .unwrap();
    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::replace(
                EditTarget::Section {
                    path: vec!["Root".to_string(), "Editable".to_string()],
                },
                "## Editable\n\nnew\n\n",
            )],
        ),
    )
    .expect("section selector");

    assert_eq!(
        result.text,
        "# Root\n\n## Editable\n\nnew\n\n## Tail\n\nkeep\n"
    );
}

#[test]
fn section_splice_payload_without_the_trailing_separator_is_refused() {
    // A section selector's range ends at the next same-or-higher heading
    // and carries the trailing blank separator. A payload that drops the
    // separator glues the following heading onto its last line — the
    // heading stops being a heading and no lint finding reports it — so
    // the splice is refused with the separator contract named.
    let snapshot = Snapshot::from_text(
        plain_target("splice-merge"),
        "# Root\n\n## Editable\n\nold\n\n## Tail\n\nkeep\n",
    )
    .unwrap();
    let demoting = EditOperation::update(
        EditTarget::Section {
            path: vec!["Root".to_string(), "Editable".to_string()],
        },
        "## Editable\n\nnew",
    );
    let error = apply_batch(&snapshot, &batch(&snapshot, vec![demoting]))
        .expect_err("the heading-demoting payload must be refused");
    let message = error.to_string();
    assert!(
        message.contains("merges the following heading") && message.contains("Tail"),
        "the refusal names the merge and the heading: {message}"
    );
    assert!(
        message.contains("separator") && message.contains("section addressing"),
        "the refusal names the separator contract and the fix: {message}"
    );

    // The same selector with the separator re-supplied stays valid.
    let valid = EditOperation::update(
        EditTarget::Section {
            path: vec!["Root".to_string(), "Editable".to_string()],
        },
        "## Editable\n\nnew\n\n",
    );
    let applied = apply_batch(&snapshot, &batch(&snapshot, vec![valid]))
        .expect("the separator-carrying payload stays valid");
    assert_eq!(
        applied.text,
        "# Root\n\n## Editable\n\nnew\n\n## Tail\n\nkeep\n"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "rejection-ordering scenario exercises stale, overlap, out-of-bounds, and protected paths in one fixture"
)]
fn stale_overlap_out_of_bounds_and_protected_edits_are_rejected_before_mutation() {
    let snapshot = plain_snapshot("# Plain\n\none\ntwo\nthree\n");
    let overlap = apply_batch(
        &snapshot,
        &EditBatch::new(
            snapshot.version().to_string(),
            vec![
                EditOperation::replace(EditTarget::Lines { start: 3, end: 4 }, "x"),
                EditOperation::delete(EditTarget::Lines { start: 4, end: 5 }),
            ],
        ),
    )
    .expect_err("overlap");
    // Both members of the overlapping pair fail their own verdict,
    // naming the conflicting peer operation.
    let overlap_verdicts = rejection_verdicts(&overlap);
    assert!(!overlap_verdicts[0].ok && !overlap_verdicts[1].ok);
    assert!(
        overlap_verdicts[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("overlaps operation")),
        "{overlap_verdicts:?}"
    );

    let stale = apply_batch(
        &snapshot,
        &EditBatch::new(
            "sha256:stale".to_string(),
            vec![EditOperation::replace(
                EditTarget::Lines { start: 3, end: 3 },
                "x",
            )],
        ),
    )
    .expect_err("stale");
    let stale_verdicts = rejection_verdicts(&stale);
    assert_eq!(stale_verdicts.len(), 1);
    assert!(!stale_verdicts[0].ok);
    assert!(
        stale_verdicts[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("stale version: you sent")),
        "{stale_verdicts:?}"
    );
    assert!(
        stale_verdicts[0]
            .suggestion
            .as_deref()
            .is_some_and(|hint| hint.contains("re-read")),
        "{stale_verdicts:?}"
    );

    let out_of_bounds = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::delete(EditTarget::Lines {
                start: 6,
                end: 6,
            })],
        ),
    )
    .expect_err("out of bounds");
    let bounds_verdicts = rejection_verdicts(&out_of_bounds);
    assert!(!bounds_verdicts[0].ok);
    assert!(
        bounds_verdicts[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("outside 1..=5")),
        "{bounds_verdicts:?}"
    );
    assert!(
        bounds_verdicts[0]
            .suggestion
            .as_deref()
            .is_some_and(|hint| hint.contains("read the target first")),
        // The suggestion stays transport-neutral: it names no CLI command.
        "{bounds_verdicts:?}"
    );

    let imported = Snapshot::from_text(
        imported_target(PathBuf::from("docs/protected.md")),
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Protected\ncreated: now\nupdated: now\n---\n\n## Body\n\neditable\n\n## History\n\n- old\n",
    )
    .unwrap();
    let protected = apply_batch(
        &imported,
        &batch(
            &imported,
            vec![EditOperation::replace(
                EditTarget::Lines { start: 2, end: 2 },
                "id: NASK-bbbbbb",
            )],
        ),
    )
    .expect_err("protected");
    let protected_verdicts = rejection_verdicts(&protected);
    assert!(!protected_verdicts[0].ok);
    assert!(
        protected_verdicts[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("protected range")),
        "{protected_verdicts:?}"
    );
    assert!(imported.text().contains("NASK-aaaaaa"));
}

#[test]
fn edit_reports_output_that_would_break_markdown_lint_as_a_warning() {
    // The markdown gate is delta-based and its default disposition is a
    // warning — the text lands and the newly introduced finding rides the
    // payload; `conformance.writes: block` restores the refusal (see the
    // block-mode test below).
    let snapshot = plain_snapshot("intro\n\n- item\n\ntail\n");
    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::delete(EditTarget::Lines {
                start: 2,
                end: 2,
            })],
        ),
    )
    .expect("the demoted markdown finding must not refuse the write");
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.rule.starts_with("MD")),
        "the introduced finding rides the payload: {:?}",
        result.warnings
    );
    assert_eq!(snapshot.text(), "intro\n\n- item\n\ntail\n");
}

#[test]
fn block_mode_restores_the_markdown_refusal_for_new_findings() {
    // The strict opt-in: `conformance.writes: block` turns a newly
    // introduced markdown finding (every severity) into a refusal.
    let vault = temp_vault("block-lint");
    set_conformance_writes(&vault, "block");
    let path = vault.root.join("linted.md");
    let original = "# Linted\n\nclean\n";
    fs::write(&path, original).unwrap();
    fs::write(
        vault.root.join(".rumdl.toml"),
        "[global]\nenable = [\"MD033\"]\n",
    )
    .unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 3, end: 3 },
                "raw <div> html",
            )],
        ),
    )
    .expect_err("block mode refuses the new markdown finding");
    assert!(matches!(error, EditBatchError::InvalidOutput(_)));
    assert!(
        error.to_string().contains("lint-clean"),
        "the refusal keeps its message: {error}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original,
        "a refused payload must not be written"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_rejects_output_that_introduces_an_unclosed_details_block() {
    // An opener whose closer never arrives is fold damage too — the
    // fold-integrity gate must reject it, not only new stray closers.
    let snapshot = plain_snapshot("intro\n\nbody\n\ntail\n");
    let error = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines { start: 3, end: 3 },
                "<details>",
            )],
        ),
    )
    .expect_err("an introduced unclosed details block is rejected");
    assert!(matches!(error, EditBatchError::InvalidOutput(_)));
    assert!(
        error.to_string().contains("unclosed"),
        "names the unclosed block: {error}"
    );
    assert_eq!(snapshot.text(), "intro\n\nbody\n\ntail\n");
}

#[test]
fn eof_insertions_inside_managed_tails_are_protected() {
    for tail in [
        "## History\n",
        "## History\nnot a bullet\n",
        "## History\n- entry\n",
    ] {
        let snapshot = Snapshot::from_text(
            imported_target(PathBuf::from("docs/tail.md")),
            &format!(
                "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Tail\ncreated: now\nupdated: now\n---\n\n# Tail\n\n## Body\n\ncontent\n\n{tail}"
            ),
        )
        .expect("tail snapshot");
        let line = snapshot.lines().len() + 1;
        let error = apply_batch(
            &snapshot,
            &batch(
                &snapshot,
                vec![EditOperation::insert(
                    EditTarget::Lines {
                        start: line,
                        end: line,
                    },
                    "user text",
                )],
            ),
        )
        .expect_err("EOF cursor inside managed tail");
        {
            let verdicts = rejection_verdicts(&error);
            assert_eq!(verdicts.len(), 1);
            assert!(!verdicts[0].ok);
            assert!(
                verdicts[0]
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("protected range")),
                "{verdicts:?}"
            );
        }
    }
}

#[test]
fn payload_limits_are_checked_loudly() {
    let snapshot = plain_snapshot("# Plain\n\none\n");
    let too_many = (0..=200)
        .map(|_| EditOperation::insert(EditTarget::Lines { start: 1, end: 1 }, "x"))
        .collect();
    let error = apply_batch(
        &snapshot,
        &EditBatch::new(snapshot.version().to_string(), too_many),
    )
    .expect_err("operation cap");
    assert!(matches!(error, EditBatchError::TooManyOperations { .. }));

    let operation_payload = "x".repeat(1_048_577);
    let error = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines { start: 1, end: 1 },
                &operation_payload,
            )],
        ),
    )
    .expect_err("operation payload cap");
    {
        let verdicts = rejection_verdicts(&error);
        assert!(!verdicts[0].ok);
        assert!(
            verdicts[0]
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("payload is 1048577 bytes")),
            "{verdicts:?}"
        );
    }

    let line_payload = "x".repeat(524_289);
    let error = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines { start: 1, end: 1 },
                &line_payload,
            )],
        ),
    )
    .expect_err("line payload cap");
    {
        let verdicts = rejection_verdicts(&error);
        assert!(!verdicts[0].ok);
        assert!(
            verdicts[0]
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("logical line payload is 524289 bytes")),
            "{verdicts:?}"
        );
    }
}

#[test]
fn plain_markdown_is_schema_free_and_persisted_without_history() {
    let vault = temp_vault("plain-write");
    let path = vault.root.join("notes.md");
    fs::write(&path, "# Plain\n\nold\n").unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 3, end: 3 },
                "new",
            )],
        ),
    )
    .expect("plain edit");

    assert_eq!(fs::read_to_string(&path).unwrap(), "# Plain\n\nnew\n");
    assert_eq!(result.history_entry, None);
    assert_eq!(result.kind(), TargetKind::PlainMarkdown);
}

#[test]
fn plain_markdown_fencing_a_managed_heading_is_ordinary_content() {
    // Plain Markdown has no managed tail and is never parsed as an issue,
    // so a fenced `## History` quotation is user content: the edit keeps
    // it and no managed tail is injected.
    let vault = temp_vault("plain-fenced-managed");
    let path = vault.root.join("notes.md");
    let text = "# Notes\n\n```text\n## History\n\n- example\n```\n\nSentinel text that must not be lost.\n";
    fs::write(&path, text).unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let sentinel_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text == "Sentinel text that must not be lost.")
        .map(|line| line.number)
        .expect("sentinel line");

    apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: sentinel_line,
                    end: sentinel_line,
                },
                "Sentinel text that must survive.",
            )],
        ),
    )
    .expect("plain edit");

    let after = fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("## History"),
        "the fenced quotation stays: {after}"
    );
    assert!(
        after.contains("Sentinel text that must survive."),
        "the edited line lands: {after}"
    );
    assert!(
        !after.contains("<details>"),
        "no managed tail is injected into plain Markdown: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn persisted_text_uses_the_vault_path_for_relative_from_text_targets() {
    let vault = temp_vault("relative-target");
    let path = vault.root.join("relative.md");
    fs::write(&path, "# Plain\n\nold\n").unwrap();
    let snapshot = Snapshot::from_text(plain_target("relative"), "# Plain\n\nold\n").unwrap();

    apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 3, end: 3 },
                "new",
            )],
        ),
    )
    .expect("relative target edit");

    assert_eq!(fs::read_to_string(path).unwrap(), "# Plain\n\nnew\n");
}

#[test]
fn persisted_batch_rejects_stale_disk_content_without_writing() {
    let vault = temp_vault("stale-disk");
    let path = vault.root.join("stale.md");
    fs::write(&path, "# Plain\n\nold\n").unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    fs::write(&path, "# Plain\n\nchanged\n").unwrap();

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 3, end: 3 },
                "new",
            )],
        ),
    )
    .expect_err("stale disk content");
    assert!(matches!(
        error,
        EditBatchError::Precondition(nask_core::mutation::PreconditionError::Failed { .. })
    ));
    assert_eq!(fs::read_to_string(path).unwrap(), "# Plain\n\nchanged\n");
}

#[test]
fn persisted_batch_is_all_or_nothing_when_one_operation_is_invalid() {
    let vault = temp_vault("atomic-persist");
    let path = vault.root.join("atomic.md");
    let original = "# Plain\n\nold\n\nkeep\n";
    fs::write(&path, original).unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::replace(EditTarget::Lines { start: 3, end: 3 }, "new"),
                EditOperation::delete(EditTarget::Lines { start: 99, end: 99 }),
            ],
        ),
    )
    .expect_err("invalid operation rejects the complete batch");
    {
        let verdicts = rejection_verdicts(&error);
        assert_eq!(verdicts.len(), 2);
        assert!(verdicts[0].ok && !verdicts[1].ok);
    }
    assert_eq!(fs::read_to_string(path).unwrap(), original);
}

#[test]
fn snapshot_rejects_nask_storage_paths_even_for_plain_targets() {
    let vault = temp_vault("storage-path");
    let path = vault.root.join(".nask").join("not-editable.md");
    fs::write(&path, "# No\n").unwrap();
    let target = Target::PlainMarkdown { path };

    let error = Snapshot::read(&vault, &target).expect_err("managed storage is not editable");
    assert!(matches!(error, SnapshotError::InvalidPath(_)));
}

#[test]
fn plain_markdown_snapshot_is_schema_free_even_with_frontmatter_like_text() {
    let text = "---\nnot_nask: true\n---\n\n# Plain\n\nbody\n";
    let snapshot = Snapshot::from_text(plain_target("malformed-frontmatter"), text)
        .expect("plain Markdown does not require Nask frontmatter");

    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 7, end: 7 },
                "changed",
            )],
        ),
    )
    .expect("plain edit");
    assert!(result.text.contains("changed"));
}

#[test]
fn plain_markdown_keeps_existing_lint_findings_but_rejects_new_ones() {
    let snapshot = plain_snapshot("one\ntwo\n");
    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 2, end: 2 },
                "TWO",
            )],
        ),
    )
    .expect("existing plain Markdown lint findings are not a schema error");
    assert_eq!(result.text, "one\nTWO\n");
}

#[test]
fn plain_markdown_details_damage_refuses_like_the_control() {
    // A user `## Comments` heading on a plain target is ordinary content:
    // an edit introducing a stray `</details>` (or an unclosed
    // `<details>`) under it must refuse with the fold-integrity error,
    // exactly like the byte-identical edit on the control without the
    // heading. The bare-span tolerance is managed-kind only.
    for (label, text, line) in [
        ("probe", "# Details Probe\n\n## Comments\n\nuser text\n", 5),
        ("control", "# Details Control\n\nuser text\n", 3),
    ] {
        for (shape, payload) in [
            ("stray closer", "user text\n</details>"),
            ("unclosed opener", "user text\n<details>"),
        ] {
            let snapshot = plain_snapshot(text);
            let error = apply_batch(
                &snapshot,
                &batch(
                    &snapshot,
                    vec![EditOperation::update(
                        EditTarget::Lines {
                            start: line,
                            end: line,
                        },
                        payload,
                    )],
                ),
            )
            .expect_err(&format!("{label} {shape}: damage must be refused"));
            let message = error.to_string();
            assert!(
                message.contains("damage"),
                "{label} {shape}: the fold-integrity error must name the damage: {message}"
            );
        }
    }
}

#[test]
fn typed_batch_applies_section_delete_and_warns_on_the_conformance_delta() {
    // Deleting a required section introduces a conformance Error — a
    // demoted artifact finding, not a structural failure — so the write
    // lands with the finding on the payload.
    let vault = temp_vault("schema-doc");
    let path = vault.docs_dir().join("schema.md");
    let original = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Schema\ncreated: now\nupdated: now\n---\n\n# Schema\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\nrelated\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, original).unwrap();
    let target = imported_target(path.clone());
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let summary = snapshot
        .sections()
        .iter()
        .find(|section| section.path == vec!["Schema".to_string(), "Summary".to_string()])
        .unwrap();

    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::delete(EditTarget::Section {
                path: summary.path.clone(),
            })],
        ),
    )
    .expect("the demoted conformance finding must not refuse the write");
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.rule == "SECTIONS"
                && warning.message.contains("required section")),
        "the introduced conformance finding rides the payload: {:?}",
        result.warnings
    );
    let after = fs::read_to_string(&path).unwrap();
    assert!(
        !after.contains("## Summary"),
        "the demoted write lands: {after}"
    );
}

#[test]
fn block_mode_restores_the_conformance_refusal_for_new_findings() {
    // The strict opt-in: with `conformance.writes: block`, a newly
    // introduced Error-severity conformance finding refuses the write and
    // nothing is persisted.
    let vault = temp_vault("schema-doc-block");
    set_conformance_writes(&vault, "block");
    let path = vault.docs_dir().join("schema.md");
    let original = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Schema\ncreated: now\nupdated: now\n---\n\n# Schema\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\nrelated\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, original).unwrap();
    let target = imported_target(path.clone());
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let summary = snapshot
        .sections()
        .iter()
        .find(|section| section.path == vec!["Schema".to_string(), "Summary".to_string()])
        .unwrap();

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::delete(EditTarget::Section {
                path: summary.path.clone(),
            })],
        ),
    )
    .expect_err("block mode refuses the new conformance finding");
    assert!(matches!(error, EditBatchError::InvalidOutput(_)));
    assert!(
        error.to_string().contains("required section"),
        "the refusal names the finding: {error}"
    );
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        original,
        "a refused payload must not be written"
    );
}

#[test]
fn pre_existing_conformance_error_is_tolerated_without_re_reporting() {
    // The conformance gate is DELTA-based: a document that already
    // carries a conformance Error stays editable; the pre-existing debt
    // is not re-reported on edit (it stays `validate`'s job) and does not
    // lock the document out.
    let vault = temp_vault("predirty-conformance");
    let path = vault.docs_dir().join("predirty.md");
    // `doc` requires Summary, Context, Details and Related: Summary is
    // missing before the edit and stays missing after it.
    let original = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Predirty\ncreated: now\nupdated: now\n---\n\n# Predirty\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\nrelated\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, original).unwrap();
    let target = imported_target(path.clone());
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let details_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text == "details")
        .map(|line| line.number)
        .unwrap();

    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: details_line,
                    end: details_line,
                },
                "edited details",
            )],
        ),
    )
    .expect("a pre-existing conformance error must not lock the document out of edits");
    assert!(result.text.contains("edited details"));
    // Delta-only reporting: the pre-existing finding is tolerated and
    // stays `validate`'s job — it does not ride this payload.
    assert!(
        result.warnings.is_empty(),
        "the pre-existing finding is not re-reported on edit: {:?}",
        result.warnings
    );
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("edited details"),
        "the tolerated edit is persisted"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn summary_only_folded_managed_tail_is_protected_in_persisted_batches() {
    // A folded managed tail recognized via the canonical `<summary>`
    // clause (no inner `## History` heading) is rejected by the persisted
    // batch path too — the disk snapshot's protected ranges and the pure
    // `apply_batch` agree, and nothing is written.
    let vault = temp_vault("summary-only-tail");
    let path = vault.docs_dir().join("tail.md");
    let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Tail\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Tail\n\n## Editable\n\nbody\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n- 2026-08-01T10:00:00Z created\n</details>\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, text).unwrap();
    let target = imported_target(path.clone());
    let snapshot = Snapshot::read(&vault, &target).unwrap();

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 19, end: 19 },
                "- 2099-01-01T00:00:00Z clobbered\n",
            )],
        ),
    )
    .expect_err("summary-only folded tail is protected");
    {
        let verdicts = rejection_verdicts(&error);
        assert_eq!(verdicts.len(), 1);
        assert!(!verdicts[0].ok);
        assert!(
            verdicts[0]
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("protected range")),
            "{verdicts:?}"
        );
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), text, "nothing written");
}

#[test]
fn pre_existing_schema_error_is_tolerated_on_edit() {
    // The schema half of the effective gate is delta-based too: an issue
    // whose bytes predate a mandatory `issue_fields.sprint` declaration
    // carries a PRE-EXISTING schema error; a body edit that leaves it
    // alone lands and reports the tolerated finding as a warning (a
    // missing mandatory field with no path role warns-and-writes).
    let vault = temp_vault("schema-issue");
    let issue = issue::create_issue(&vault, "Schema issue", Some("batch body")).unwrap();
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nissue_fields:\n  sprint:\n    kind: mandatory\n",
    )
    .unwrap();
    let path = issue::find_issue_path(&vault, &issue.id).unwrap();
    let target = Target::LiveIssue {
        path: path.clone(),
        id: issue.id,
    };
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let body_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text == "## Description")
        .map(|line| line.number + 2)
        .unwrap();

    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines {
                    start: body_line,
                    end: body_line,
                },
                "edited body\n\n",
            )],
        ),
    )
    .expect("a pre-existing schema error must not lock the issue out of edits");
    assert!(result.text.contains("edited body"));
    // Delta-only reporting: the pre-existing schema finding is tolerated
    // and stays `validate`'s job — it does not ride this payload.
    assert!(
        result.warnings.is_empty(),
        "the pre-existing schema finding is not re-reported on edit: {:?}",
        result.warnings
    );
    assert!(
        fs::read_to_string(&path).unwrap().contains("edited body"),
        "the tolerated edit is persisted"
    );
}

#[test]
fn one_persisted_batch_adds_one_history_entry_to_docs_and_issues() {
    let vault = temp_vault("history");
    let doc_path = vault.docs_dir().join("history.md");
    let doc_text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: History\ncreated: now\nupdated: now\n---\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\nrelated\n\n## History\n\n- old entry\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&doc_path, doc_text).unwrap();
    let doc_target = imported_target(doc_path.clone());
    let doc_snapshot = Snapshot::read(&vault, &doc_target).unwrap();
    let doc_result = apply_batch_to_target(
        &vault,
        &doc_snapshot,
        &batch(
            &doc_snapshot,
            vec![
                EditOperation::update(EditTarget::Lines { start: 19, end: 19 }, "new"),
                EditOperation::insert(EditTarget::Lines { start: 19, end: 19 }, "more"),
            ],
        ),
    )
    .expect("doc edit");
    let doc_after = fs::read_to_string(&doc_path).unwrap();
    assert_eq!(doc_after.matches("- old entry").count(), 1);
    assert_eq!(doc_after.matches(" updated").count(), 1);
    assert!(doc_result.history_entry.is_some());

    let issue = issue::create_issue(&vault, "History issue", Some("batch body")).unwrap();
    let issue_path = issue::find_issue_path(&vault, &issue.id).unwrap();
    let issue_target = Target::LiveIssue {
        path: issue_path.clone(),
        id: issue.id,
    };
    let issue_snapshot = Snapshot::read(&vault, &issue_target).unwrap();
    let body_line = issue_snapshot
        .lines()
        .iter()
        .find(|line| line.text == "## Description")
        .map(|line| line.number + 2)
        .expect("issue Description heading");
    let issue_result = apply_batch_to_target(
        &vault,
        &issue_snapshot,
        &batch(
            &issue_snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines {
                    start: body_line,
                    end: body_line,
                },
                "edited body\n\n",
            )],
        ),
    )
    .expect("issue edit");
    let issue_after = fs::read_to_string(&issue_path).unwrap();
    assert_eq!(issue_after.matches("batch edit:").count(), 1);
    assert!(issue_result.history_entry.is_some());
}

#[test]
fn history_disabled_doc_has_no_synthetic_history_entry() {
    let vault = temp_vault("history-disabled");
    let path = vault.docs_dir().join("brief.md");
    let original = "---\nid: NASK-aaaaaa\ntype: research-brief\ntitle: Brief\ncreated: now\nupdated: now\n---\n\n## Brief\n\n### Trigger\n\nold\n\n### Questions\n\nquestions\n\n### Scope\n\nscope\n\n### Search Plan\n\nplan\n\n### Confidence Targets\n\ntargets\n\n### Known Sources\n\nsources\n\n### Dependencies\n\ndependencies\n\n### Output\n\noutput\n\n### Revision history\n\nrevision\n\n## Related\n\nrelated\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, original).unwrap();
    let target = imported_target(path.clone());
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let trigger_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text == "old")
        .map(|line| line.number)
        .unwrap();

    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: trigger_line,
                    end: trigger_line,
                },
                "new",
            )],
        ),
    )
    .expect("history-disabled doc edit");
    let after = fs::read_to_string(path).unwrap();
    assert_eq!(result.history_entry, None);
    assert!(!after.contains("## History"));
    assert!(after.contains("new"));
}

#[test]
fn archived_issue_snapshot_builds_from_record_markdown() {
    // An archived target's snapshot is built from the effective record
    // rendered as markdown (the JSONL log is never read as a Markdown
    // document).
    let vault = temp_vault("archived-snapshot");
    let closed = create_and_close(&vault, "Snapshot me", "closed");
    let target = archived_target(&vault, &closed.id);
    let snapshot = Snapshot::from_text(
        target,
        &nask_core::issue::render_issue(&archived_record(&vault, &closed.id)),
    )
    .expect("archive snapshot from record markdown");
    assert_eq!(snapshot.kind(), TargetKind::ArchivedIssue);
    assert_eq!(snapshot.identifier(), Some(closed.id.as_str()));
    assert!(snapshot.text().contains("## Description"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_kind_is_reported_for_history_and_errors() {
    let snapshot = plain_snapshot("# Plain\n\none\n");
    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 3, end: 3 },
                "two",
            )],
        ),
    )
    .unwrap();
    assert_eq!(result.kinds, vec![EditKind::Update]);
}

#[test]
fn persisted_batch_write_failure_leaves_no_partial_state() {
    let vault = temp_vault("write-seam");
    let dir = vault.root.join("locked");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("seam.md");
    let original = "# Plain\n\nold\n";
    fs::write(&path, original).unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();

    // Make the seam fail: the write path creates its temp file in the
    // target's parent directory, so removing write permission there
    // forces `write_atomic` to fail before any rename can happen.
    let mut permissions = fs::metadata(&dir).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&dir, permissions.clone()).unwrap();

    // The restore must run on the success AND the failure path — a
    // panic before it would leave a read-only directory in /tmp that
    // breaks the next run's cleanup.
    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 3, end: 3 },
                "new",
            )],
        ),
    );
    let restored = fs::Permissions::from_mode(permissions.mode() | 0o200);
    fs::set_permissions(&dir, restored).unwrap();
    let error = result.expect_err("write seam failure");
    assert!(matches!(error, EditBatchError::Persist(_)));

    // No partial state: the original bytes survive and no temp files
    // remain where the atomic writer would have created them.
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    let leftovers = fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains("nask-edit"))
        .count();
    assert_eq!(
        leftovers, 0,
        "no partial temp files may survive a failed write"
    );
}

#[test]
fn live_issue_insert_at_eof_inside_history_tail_is_protected() {
    let vault = temp_vault("issue-eof");
    let issue = issue::create_issue(&vault, "EOF guard", None).unwrap();
    let path = issue::find_issue_path(&vault, &issue.id).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    let target = Target::LiveIssue {
        path: path.clone(),
        id: issue.id,
    };
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    // The canonical render ends with `## History\n\n- ...` — the managed
    // tail is the final section, so its protected range runs to EOF.
    assert_eq!(
        snapshot.protected_ranges().last().unwrap().end,
        snapshot.text().len(),
        "the managed History tail must reach EOF"
    );
    let line = snapshot.lines().len() + 1;

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines {
                    start: line,
                    end: line,
                },
                "user text",
            )],
        ),
    )
    .expect_err("EOF cursor inside the managed History tail");
    {
        let verdicts = rejection_verdicts(&error);
        assert_eq!(verdicts.len(), 1);
        assert!(!verdicts[0].ok);
        assert!(
            verdicts[0]
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("protected range")),
            "{verdicts:?}"
        );
    }
    // The payload must not vanish silently while the history entry is
    // still appended: nothing is written.
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert!(!original.contains("user text"));
}

#[test]
fn byte_range_insert_at_eof_inside_managed_tail_is_protected() {
    let snapshot = Snapshot::from_text(
        imported_target(PathBuf::from("docs/byte-tail.md")),
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Tail\ncreated: now\nupdated: now\n---\n\n# Tail\n\n## Body\n\ncontent\n\n## History\n- entry\n",
    )
    .expect("tail snapshot");
    let len = snapshot.text().len();
    let error = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Bytes {
                    start: len,
                    end: len,
                },
                "byte payload",
            )],
        ),
    )
    .expect_err("byte EOF cursor inside the managed tail");
    {
        let verdicts = rejection_verdicts(&error);
        assert_eq!(verdicts.len(), 1);
        assert!(!verdicts[0].ok);
        assert!(
            verdicts[0]
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("protected range")),
            "{verdicts:?}"
        );
    }
    assert!(snapshot.text().contains("## History"));
}

#[test]
fn update_preserves_line_termination_while_replace_is_exact() {
    let snapshot = plain_snapshot("# Plain\n\none\ntwo\nthree\n");
    let line = 4;
    let line_start = snapshot.text().find("two").unwrap();

    let updated = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: line,
                    end: line,
                },
                "TWO",
            )],
        ),
    )
    .expect("update");
    // Update keeps the line's terminating newline: line 4 stays a line.
    assert_eq!(updated.text, "# Plain\n\none\nTWO\nthree\n");

    let replaced = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::replace(
                EditTarget::Lines {
                    start: line,
                    end: line,
                },
                "TWO",
            )],
        ),
    )
    .expect("replace");
    // Replace is exact: the payload replaces the range verbatim, so the
    // line's terminator is consumed and the next line merges.
    assert_eq!(replaced.text, "# Plain\n\none\nTWOthree\n");

    let byte_replaced = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::replace(
                EditTarget::Bytes {
                    start: line_start,
                    end: line_start + 3,
                },
                "TWO",
            )],
        ),
    )
    .expect("byte replace");
    // A byte-range replace is exact over the bytes the caller selected —
    // here the bare word (3 bytes, no terminator), so the line's
    // newline survives untouched.
    assert_eq!(byte_replaced.text, "# Plain\n\none\nTWO\nthree\n");
    assert_ne!(
        updated.text, replaced.text,
        "Update and Replace must stay distinct"
    );
}

#[test]
fn update_preserves_crlf_termination_while_replace_consumes_it() {
    // CRLF line termination: Update keeps the line's `\r\n` terminator,
    // Replace is exact and consumes it.
    let snapshot = plain_snapshot("# Plain\r\n\r\none\r\ntwo\r\nthree\r\n");
    let line = 4;

    let updated = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: line,
                    end: line,
                },
                "TWO",
            )],
        ),
    )
    .expect("update");
    assert_eq!(updated.text, "# Plain\r\n\r\none\r\nTWO\r\nthree\r\n");

    let replaced = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::replace(
                EditTarget::Lines {
                    start: line,
                    end: line,
                },
                "TWO",
            )],
        ),
    )
    .expect("replace");
    assert_eq!(replaced.text, "# Plain\r\n\r\none\r\nTWOthree\r\n");
    assert_ne!(updated.text, replaced.text);
}

// ---------------------------------------------------------------------------
// Edited docs cannot persist schema-invalid content — a vault-declared
// mandatory doc field removed by an edit is rejected before any write.
// ---------------------------------------------------------------------------

#[test]
fn typed_doc_batch_rejects_deleted_mandatory_schema_field_without_writing() {
    let vault = temp_vault("schema-doc-field");
    let path = vault.docs_dir().join("field.md");
    // The vault declares `owner` mandatory for the `doc` type; the doc
    // carries it. The batch deletes that field line — a valid-looking
    // edit that leaves the frontmatter parseable but schema-invalid.
    let original = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Field\nowner: alice\ncreated: now\nupdated: now\n---\n\n# Field\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\nrelated\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, original).unwrap();
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  doc:\n    fields:\n      owner:\n        kind: mandatory\n",
    )
    .unwrap();
    let target = imported_target(path.clone());
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let owner_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text.starts_with("owner:"))
        .expect("owner field line")
        .number;

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::delete(EditTarget::Lines {
                start: owner_line,
                end: owner_line,
            })],
        ),
    )
    .expect_err("deleting a vault-declared mandatory field is rejected");
    // The mandatory field is a protected DocSchemaTemplate range — the
    // protection layer rejects the edit before any write, which is an
    // even earlier guarantee than the schema validation that guards
    // required *sections* (covered by
    // `typed_batch_rejects_schema_invalid_doc_without_writing`).
    {
        let verdicts = rejection_verdicts(&error);
        assert_eq!(verdicts.len(), 1);
        assert!(!verdicts[0].ok);
        assert!(
            verdicts[0]
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("protected range")),
            "{verdicts:?}"
        );
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

// ---------------------------------------------------------------------------
// Live-issue persistence is a compare-and-write under the lock with no
// partial state on failure.
// ---------------------------------------------------------------------------

#[test]
fn live_issue_batch_rejects_stale_disk_content_without_writing() {
    let vault = temp_vault("issue-stale");
    let issue = issue::create_issue(&vault, "Stale issue", Some("batch body")).unwrap();
    let path = issue::find_issue_path(&vault, &issue.id).unwrap();
    let target = Target::LiveIssue {
        path: path.clone(),
        id: issue.id,
    };
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    // A concurrent writer mutates the issue after the snapshot was read.
    let changed = fs::read_to_string(&path)
        .unwrap()
        .replacen("Stale issue", "Changed", 1);
    fs::write(&path, &changed).unwrap();
    let body_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text == "## Description")
        .map(|line| line.number + 2)
        .unwrap();

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines {
                    start: body_line,
                    end: body_line,
                },
                "edited body\n\n",
            )],
        ),
    )
    .expect_err("stale issue disk content");
    assert!(matches!(
        error,
        EditBatchError::Precondition(nask_core::mutation::PreconditionError::Failed { .. })
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), changed);
}

#[test]
fn live_issue_batch_write_failure_leaves_no_partial_state() {
    let vault = temp_vault("issue-write-fail");
    let issue = issue::create_issue(&vault, "Fail issue", Some("batch body")).unwrap();
    let path = issue::find_issue_path(&vault, &issue.id).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    let target = Target::LiveIssue {
        path: path.clone(),
        id: issue.id,
    };
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let body_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text == "## Description")
        .map(|line| line.number + 2)
        .unwrap();

    // Force the atomic writer to fail at the temp-file creation step by
    // making the issue's status directory read-only.
    let dir = path.parent().unwrap();
    let mut permissions = fs::metadata(dir).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(dir, permissions.clone()).unwrap();

    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines {
                    start: body_line,
                    end: body_line,
                },
                "edited body\n\n",
            )],
        ),
    );
    let restored = {
        use std::os::unix::fs::PermissionsExt;
        fs::Permissions::from_mode(permissions.mode() | 0o200)
    };
    fs::set_permissions(dir, restored).unwrap();

    let error = result.expect_err("issue write seam failure");
    assert!(matches!(error, EditBatchError::Persist(_)));

    // No partial state: the original bytes survive and no temp files
    // remain in the status directory.
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    let leftovers = fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains("nask-edit"))
        .count();
    assert_eq!(
        leftovers, 0,
        "no partial temp files may survive a failed issue write"
    );
}

// ---------------------------------------------------------------------------
// EOF cursor protection holds even when the managed tail has no trailing
// newline (line_count + 1 still lands on the protected section's exclusive
// end == text length).
// ---------------------------------------------------------------------------

#[test]
fn eof_insertion_at_tail_without_trailing_newline_is_protected() {
    let snapshot = Snapshot::from_text(
        imported_target(PathBuf::from("docs/no-newline-tail.md")),
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Tail\ncreated: now\nupdated: now\n---\n\n## Body\n\ncontent\n\n## History\n- entry",
    )
    .expect("tail snapshot without final newline");
    assert_eq!(
        snapshot.protected_ranges().last().unwrap().end,
        snapshot.text().len(),
        "the managed History tail reaches EOF even without a trailing newline"
    );
    let line = snapshot.lines().len() + 1;
    let error = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines {
                    start: line,
                    end: line,
                },
                "user text",
            )],
        ),
    )
    .expect_err("EOF cursor inside a managed tail without a final newline");
    {
        let verdicts = rejection_verdicts(&error);
        assert_eq!(verdicts.len(), 1);
        assert!(!verdicts[0].ok);
        assert!(
            verdicts[0]
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("protected range")),
            "{verdicts:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// The history-disabled exception is config-driven —
// `doc_sections.<type>.history: false` in nask.yaml — not just built-in for
// protocol/research-brief.
// ---------------------------------------------------------------------------

#[test]
fn configured_history_disabled_doc_returns_none_without_synthetic_section() {
    let vault = temp_vault("history-disabled-config");
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_sections:\n  doc:\n    history: false\n",
    )
    .unwrap();
    let path = vault.docs_dir().join("configured.md");
    let original = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Configured\ncreated: now\nupdated: now\n---\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\nrelated\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, original).unwrap();
    let target = imported_target(path.clone());
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let summary_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text == "summary")
        .expect("summary line")
        .number;

    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: summary_line,
                    end: summary_line,
                },
                "updated summary",
            )],
        ),
    )
    .expect("configured history-disabled doc edit");

    let after = fs::read_to_string(&path).unwrap();
    assert_eq!(result.history_entry, None);
    assert!(!after.contains("## History"));
    assert!(after.contains("updated summary"));
}

// ---------------------------------------------------------------------------
// Plain Markdown is schema-free and stays that way.
// ---------------------------------------------------------------------------

#[test]
fn plain_markdown_batch_never_injects_frontmatter_or_history() {
    // Plain Markdown has no frontmatter and no synthetic History; a
    // schema-free edit keeps it schema-free and lint-clean.
    let vault = temp_vault("plain-schema-free");
    let path = vault.root.join("notes/plain.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = "# Notes\n\nA note.\n";
    fs::write(&path, original).unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();

    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 3, end: 3 },
                "A longer note.",
            )],
        ),
    )
    .expect("plain markdown edit");
    assert_eq!(result.history_entry, None, "no synthetic history section");

    let after = fs::read_to_string(&path).unwrap();
    assert!(!after.contains("---"), "no frontmatter may appear");
    assert!(!after.contains("## History"), "no history section");
    assert!(after.contains("A longer note."));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn plain_markdown_batch_payload_warns_on_vault_lint_findings() {
    // A vault `.rumdl.toml` is honored by the plain write path: a
    // payload that violates an enabled rule reports the finding as a
    // bounded warning instead of refusing.
    let vault = temp_vault("plain-lint");
    let path = vault.root.join("linted.md");
    let original = "# Linted\n\nclean\n";
    fs::write(&path, original).unwrap();
    // Provision a vault `.rumdl.toml` that enables MD033 (inline HTML —
    // off in nask's curated defaults, which disable it). The vault
    // config is authoritative, so a payload with raw HTML reports the
    // finding before any write lands.
    fs::write(
        vault.root.join(".rumdl.toml"),
        "[global]\nenable = [\"MD033\"]\n",
    )
    .unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();

    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 3, end: 3 },
                "raw <div> html",
            )],
        ),
    )
    .expect("the demoted vault-lint finding must not refuse the write");
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.rule == "MD033"),
        "the enabled rule's finding rides the payload: {:?}",
        result.warnings
    );
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("raw <div> html"),
        "the demoted write lands"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn plain_markdown_eof_trailing_whitespace_reports_no_warning_for_the_stripped_finding() {
    // The plain arm normalizes the EOF tail before persisting
    // (`ensure_single_trailing_newline`), so an introduced trailing space
    // never reaches the file. The payload's `warnings` must describe the
    // persisted bytes — the writer must not report MD009 for a finding its
    // own normalization strips.
    let vault = temp_vault("plain-eof-whitespace");
    let path = vault.root.join("tail2.md");
    fs::write(&path, "# Tail2\n\nbody line\n").unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();

    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 3, end: 3 },
                "body line ",
            )],
        ),
    )
    .expect("plain markdown edit");

    let persisted = fs::read_to_string(&path).unwrap();
    assert_eq!(persisted, "# Tail2\n\nbody line\n");
    assert_eq!(
        result.text, persisted,
        "the payload text matches the persisted bytes"
    );
    assert!(
        result.warnings.is_empty(),
        "the normalized tail carries no MD009, so the payload must not report one: {:?}",
        result.warnings
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Archived issue batch edits: records mutate in place
// (comments/subtasks/metadata); body edits materialize per
// archive.hydrate_statuses.
// ---------------------------------------------------------------------------

#[test]
fn archived_batch_body_edit_materializes_to_markdown_and_shadows_archive() {
    // A body edit on an archived (closed, hydratable) issue materializes
    // the markdown file (hybrid hydration): the edited issue is by
    // definition active again (it has a file), the archive record is
    // shadowed (markdown wins on read), and the write is atomic.
    let vault = temp_vault("archived-materialize");
    let closed = create_and_close(&vault, "Materialize me", "closed");
    assert_eq!(markdown_issue_files(&vault), [] as [std::path::PathBuf; 0]);

    let target = archived_target(&vault, &closed.id);
    // The snapshot is built from the effective record rendered as the
    // issue's markdown form (the archive record's canonical body).
    let record = archived_record(&vault, &closed.id);
    let markdown = nask_core::issue::render_issue(&record);
    let snapshot = Snapshot::from_text(target, &markdown).expect("archive snapshot");
    let body_line = markdown
        .lines()
        .position(|line| line == "body text")
        .map(|index| index + 1)
        .expect("body line");

    apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: body_line,
                    end: body_line,
                },
                "edited body",
            )],
        ),
    )
    .expect("archived body edit");

    // Hybrid hydration: the markdown file exists (the issue is active
    // again) and markdown wins on read; the archive record is shadowed.
    let files = markdown_issue_files(&vault);
    assert_eq!(files.len(), 1, "materialized markdown exists: {files:?}");
    let md = issue::read_issue(&vault, &closed.id).unwrap();
    assert_eq!(md.body, "edited body");
    assert!(md.history.iter().any(|h| h.contains("batch edit")));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_batch_body_edit_on_non_hydratable_status_errors_without_writing() {
    // hydrate_statuses gates materialization: a status not in the list
    // rejects the body edit loudly and writes nothing.
    let vault = temp_vault("archived-non-hydrate");
    set_archive_config(&vault, "archive:\n  hydrate_statuses: [open]\n");
    let closed = create_and_close(&vault, "Stay archived", "closed");
    // closed ∉ [open] → materialization denied.
    let record = archived_record(&vault, &closed.id);
    let markdown = nask_core::issue::render_issue(&record);
    let target = archived_target(&vault, &closed.id);
    let snapshot = Snapshot::from_text(target, &markdown).expect("archive snapshot");
    let body_line = markdown
        .lines()
        .position(|line| line == "body text")
        .map(|index| index + 1)
        .expect("body line");

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: body_line,
                    end: body_line,
                },
                "must not land",
            )],
        ),
    )
    .expect_err("non-hydratable body edit");
    assert!(
        error.to_string().contains("hydrate") || error.to_string().contains("Hydration"),
        "{error:?}"
    );
    assert!(
        markdown_issue_files(&vault).is_empty(),
        "denied hydration must not write a file"
    );
    assert_eq!(archived_record(&vault, &closed.id).body, "body text");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_batch_metadata_edit_stays_in_place_with_atomic_jsonl_write() {
    // A record-level metadata edit (a frontmatter label — which is
    // NOT one of the managed protected ranges on the archive record's
    // JSON) must mutate the record in place: corrected record appended,
    // no markdown file, no lost records.
    let vault = temp_vault("archived-inplace");
    let closed = create_and_close(&vault, "In place", "closed");
    let before = fs::read_to_string(vault.issues_dir().join(".archive/closed.jsonl")).unwrap();

    let record = archived_record(&vault, &closed.id);
    let markdown = nask_core::issue::render_issue(&record);
    let target = archived_target(&vault, &closed.id);
    let snapshot = Snapshot::from_text(target, &markdown).expect("archive snapshot");
    // The metadata label field is in the frontmatter, which is a
    // protected range — a batch edit on it is rejected as protected, so
    // the in-place path here changes the *body* of a NON-hydratable
    // status (closed with hydrate open-only) — no: the batch surface for
    // archived records handles structured edits via the record mutation
    // API. We assert the store-level contract instead: a re-append keeps
    // every other record.
    drop(snapshot);

    // Store-level in-place contract: append a corrected record for the
    // id while a second issue's record exists — nothing drops.
    let b = create_and_close(&vault, "Second", "closed");
    let mut record = archived_record(&vault, &closed.id);
    record
        .add_comment("in-place", "alice", "2026-08-07T04:00:00Z", None)
        .unwrap();
    nask_core::archive::write_archived(&vault, &record).unwrap();

    let text = fs::read_to_string(vault.issues_dir().join(".archive/closed.jsonl")).unwrap();
    assert_eq!(text.lines().count(), before.lines().count() + 2);
    for line in before.lines().chain([b.id.as_str()]) {
        assert!(text.contains(line), "no record may be lost: {line}");
    }
    let read_back = archived_record(&vault, &closed.id);
    assert_eq!(read_back.comments[0].body, "in-place");
    assert_eq!(archived_record(&vault, &b.id).title, "Second");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_batch_metadata_reappends_in_place_without_materializing_or_deadlock() {
    // The batch-level in-place re-append path: a batch surface edit that
    // mutates the record in place (a custom issue field, which is NOT a
    // managed protected range on the archived snapshot) re-appends the
    // corrected JSONL record with no markdown file. This exercises the
    // batch-editor's held per-archive-path flock: the nested lock would
    // self-deadlock, so the locked variant is mandatory — the test hangs
    // forever on a regression.
    let vault = temp_vault("archived-reappend");
    let closed = create_and_close(&vault, "Reappend me", "closed");
    assert_eq!(markdown_issue_files(&vault), [] as [std::path::PathBuf; 0]);
    // A custom-extra field (declared via the issue-fields config) is
    // serialized into the JSONL record's extra passthrough.
    let mut record = archived_record(&vault, &closed.id);
    record.extra.insert("sprint".into(), 11.into());
    nask_core::archive::write_archived(&vault, &record).unwrap();
    let before = fs::read_to_string(vault.issues_dir().join(".archive/closed.jsonl")).unwrap();

    let record = archived_record(&vault, &closed.id);
    let markdown = nask_core::issue::render_issue(&record);
    let target = archived_target(&vault, &closed.id);
    let snapshot = Snapshot::from_text(target, &markdown).expect("archive snapshot");
    let sprint_line = markdown
        .lines()
        .position(|line| line.starts_with("sprint:"))
        .map(|index| index + 1)
        .expect("sprint field line");
    let operation = EditOperation::update(
        EditTarget::Lines {
            start: sprint_line,
            end: sprint_line,
        },
        "sprint: 12",
    );
    apply_batch_to_target(&vault, &snapshot, &batch(&snapshot, vec![operation]))
        .expect("batch record mutation");

    // No markdown file appeared (record-level edit stays archived).
    assert!(
        markdown_issue_files(&vault).is_empty(),
        "record-level edit must not materialize a file"
    );
    // The corrected record was re-appended; the pre-existing lines all
    // survive (no record loss).
    let text = fs::read_to_string(vault.issues_dir().join(".archive/closed.jsonl")).unwrap();
    assert_eq!(text.lines().count(), before.lines().count() + 1);
    for line in before.lines() {
        assert!(text.contains(line), "pre-existing record lost: {line}");
    }
    let reappend = archived_record(&vault, &closed.id);
    assert_eq!(
        reappend
            .extra
            .get("sprint")
            .and_then(serde_yaml::Value::as_i64),
        Some(12),
        "corrected record carries the edited custom field"
    );
    assert!(
        reappend
            .history
            .iter()
            .any(|entry| entry.contains("batch edit")),
        "corrected record carries the batch audit entry"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_batch_history_only_record_edit_appends_a_history_delta() {
    // A record-level batch edit whose only net effect is the batch audit
    // entry (the trailing space is trimmed by the parser, so the body is
    // unchanged) appends a history delta instead of a snapshot, and the
    // folded record equals the snapshot-path record.
    let vault = temp_vault("archived-batch-delta");
    let closed = create_and_close(&vault, "Batch delta probe", "closed");
    let record = archived_record(&vault, &closed.id);
    let markdown = nask_core::issue::render_issue(&record);
    let target = archived_target(&vault, &closed.id);
    let snapshot = Snapshot::from_text(target, &markdown).expect("archive snapshot");
    let body_line = markdown
        .lines()
        .position(|line| line == "body text")
        .map(|index| index + 1)
        .expect("body line");

    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: body_line,
                    end: body_line,
                },
                "body text ",
            )],
        ),
    )
    .expect("archived record edit");
    assert!(
        markdown_issue_files(&vault).is_empty(),
        "a record-level edit must not materialize a file"
    );
    let text = fs::read_to_string(vault.issues_dir().join(".archive/closed.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 2, "one delta line appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"history_append""#),
        "a history-only record edit emits a history_append delta: {line}"
    );
    let after = archived_record(&vault, &closed.id);
    assert_eq!(after.body, "body text");
    assert!(
        after
            .history
            .iter()
            .any(|entry| entry.contains("batch edit")),
        "the folded record carries the batch audit entry: {:?}",
        after.history
    );
    assert_eq!(
        result.version,
        nask_core::edit_batch::version_for(&nask_core::issue::render_issue(&after)),
        "the payload version binds to the persisted record"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_batch_body_edit_preserves_the_stored_slug() {
    // The hydrate-on-edit path re-parses the RENDERED
    // markdown under the archive JSONL path as identity, so the
    // filename-derived slug resolves to "" unless it is carried from the
    // effective record. The materialised file must keep its slug suffix,
    // and a re-archive must not blank the stored slug.
    let vault = temp_vault("archived-slug");
    let closed = create_and_close(&vault, "Scratch close hydrate probe", "closed");
    assert!(
        !closed.slug.is_empty(),
        "fixture must carry a slug: {closed:?}"
    );
    let record = archived_record(&vault, &closed.id);
    let markdown = nask_core::issue::render_issue(&record);
    let target = archived_target(&vault, &closed.id);
    let snapshot = Snapshot::from_text(target, &markdown).expect("archive snapshot");
    let body_line = markdown
        .lines()
        .position(|line| line == "body text")
        .map(|index| index + 1)
        .expect("body line");

    apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: body_line,
                    end: body_line,
                },
                "edited body",
            )],
        ),
    )
    .expect("archived body edit");

    // The materialised filename keeps the record's slug suffix.
    let expected = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", closed.id, closed.slug));
    assert!(
        expected.is_file(),
        "materialised filename keeps the slug: {:?}",
        markdown_issue_files(&vault)
    );

    // The re-archive derives the slug from that filename: the record's
    // slug survives the round-trip.
    let report =
        nask_core::archive::archive_closed_issues(&vault, std::slice::from_ref(&closed.id), false)
            .expect("re-archive");
    assert!(report.archived.contains(&closed.id), "{report:?}");
    assert_eq!(
        archived_record(&vault, &closed.id).slug,
        closed.slug,
        "re-archive keeps the stored slug"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_batch_record_edit_preserves_the_stored_slug() {
    // The in-place re-append path re-parses the rendered
    // markdown too — the corrected record must carry the stored slug.
    let vault = temp_vault("archived-slug-reappend");
    let closed = create_and_close(&vault, "Slug reappend probe", "closed");
    let mut record = archived_record(&vault, &closed.id);
    record.extra.insert("sprint".into(), 11.into());
    nask_core::archive::write_archived(&vault, &record).unwrap();

    let record = archived_record(&vault, &closed.id);
    let markdown = nask_core::issue::render_issue(&record);
    let target = archived_target(&vault, &closed.id);
    let snapshot = Snapshot::from_text(target, &markdown).expect("archive snapshot");
    let sprint_line = markdown
        .lines()
        .position(|line| line.starts_with("sprint:"))
        .map(|index| index + 1)
        .expect("sprint field line");

    apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: sprint_line,
                    end: sprint_line,
                },
                "sprint: 12",
            )],
        ),
    )
    .expect("batch record mutation");

    let reappend = archived_record(&vault, &closed.id);
    assert_eq!(
        reappend.slug, closed.slug,
        "re-append keeps the stored slug"
    );
    assert_eq!(
        reappend
            .extra
            .get("sprint")
            .and_then(serde_yaml::Value::as_i64),
        Some(12),
        "the edited passthrough field survives"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_batch_payload_describes_the_persisted_record_not_the_batch_output() {
    // The payload (warnings/text/version) must describe the
    // artifact the store holds, not the pre-persist batch output. A body
    // line edited to `body text ` (an introduced EOF trailing space) is
    // parsed back into a record whose body the writer trims, so the
    // effective record has no trailing space: the batch output's MD009
    // finding must not ride the payload, `text` must be the effective
    // record's render, and the returned version must be the store's —
    // otherwise the documented read -> mutate -> re-read loop sees a
    // spurious stale rejection immediately after a successful edit.
    let vault = temp_vault("archived-payload");
    let closed = create_and_close(&vault, "Payload probe", "closed");
    assert_eq!(markdown_issue_files(&vault), [] as [std::path::PathBuf; 0]);
    let record = archived_record(&vault, &closed.id);
    let markdown = nask_core::issue::render_issue(&record);
    let target = archived_target(&vault, &closed.id);
    let snapshot = Snapshot::from_text(target, &markdown).expect("archive snapshot");
    let body_line = markdown
        .lines()
        .position(|line| line == "body text")
        .map(|index| index + 1)
        .expect("body line");

    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: body_line,
                    end: body_line,
                },
                "body text ",
            )],
        ),
    )
    .expect("archived batch edit");

    // The parser trims the trailing space back off, so this stays a
    // record-level (in-place) edit — no markdown file appears.
    assert!(
        markdown_issue_files(&vault).is_empty(),
        "a trimmed body is not a body edit: {:?}",
        markdown_issue_files(&vault)
    );
    let effective = nask_core::issue::render_issue(&archived_record(&vault, &closed.id));
    assert_eq!(
        result.text, effective,
        "the payload text is the persisted record's render"
    );
    assert_eq!(
        result.version,
        nask_core::edit_batch::version_for(&effective),
        "the payload version binds to the persisted record's render"
    );
    let stale: Vec<&nask_core::warning::Warning> = result
        .warnings
        .iter()
        .filter(|warning| warning.rule == "MD009")
        .collect();
    assert!(
        stale.is_empty(),
        "the writer normalized the trailing space away, so its finding must not ride the payload: {stale:?}"
    );

    // The read -> mutate loop: the re-read token is the returned token,
    // and a follow-up edit bound to it is accepted rather than stale.
    let follow = Snapshot::read(&vault, &archived_target(&vault, &closed.id)).expect("re-read");
    assert_eq!(
        follow.version(),
        result.version,
        "the returned token is the store's current version"
    );
    let follow_line = result
        .text
        .lines()
        .position(|line| line == "body text")
        .map(|index| index + 1)
        .expect("body line in the payload text");
    let follow_result = apply_batch_to_target(
        &vault,
        &follow,
        &EditBatch::new(
            result.version.clone(),
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: follow_line,
                    end: follow_line,
                },
                "edited body",
            )],
        ),
    )
    .expect("a follow-up edit bound to the returned token is not stale");
    assert_eq!(
        issue::read_issue(&vault, &closed.id).unwrap().body,
        "edited body",
        "the follow-up edit landed"
    );
    assert_eq!(
        follow_result.version,
        nask_core::edit_batch::version_for(&issue::render_issue(
            &issue::read_issue(&vault, &closed.id).unwrap()
        )),
        "the follow-up payload binds to the materialized file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_batch_body_edit_preserves_comments_history_and_passthrough() {
    // The hydrate-on-edit fold keeps the full record fidelity — slug,
    // comments, history, and custom passthrough fields.
    let vault = temp_vault("archived-fidelity");
    let closed = create_and_close(&vault, "Fidelity probe", "closed");
    let mut record = archived_record(&vault, &closed.id);
    record.extra.insert("sprint".into(), 7.into());
    record
        .add_comment("a review note", "alice", "2026-08-04T11:00:00Z", None)
        .unwrap();
    record
        .add_comment("a reply", "bob", "2026-08-04T11:05:00Z", Some("c1"))
        .unwrap();
    let history_before = record.history.clone();
    nask_core::archive::write_archived(&vault, &record).unwrap();

    let record = archived_record(&vault, &closed.id);
    let markdown = nask_core::issue::render_issue(&record);
    let target = archived_target(&vault, &closed.id);
    let snapshot = Snapshot::from_text(target, &markdown).expect("archive snapshot");
    let body_line = markdown
        .lines()
        .position(|line| line == "body text")
        .map(|index| index + 1)
        .expect("body line");

    apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: body_line,
                    end: body_line,
                },
                "edited body",
            )],
        ),
    )
    .expect("archived body edit");

    let md_path = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", closed.id, closed.slug));
    let text = fs::read_to_string(&md_path).expect("materialized markdown");
    // The comments ride the folded managed tail (`<summary>Comments ...`
    // + `<details>`).
    assert!(text.contains("<summary>Comments"), "{text}");
    let reparsed = issue::parse_issue(&md_path.display().to_string(), &text).unwrap();
    assert_eq!(reparsed.slug, closed.slug, "slug survives the fold");
    assert_eq!(reparsed.comments.len(), 1, "comments survive the fold");
    assert_eq!(reparsed.comments[0].body, "a review note");
    assert_eq!(reparsed.comments[0].id, "c1");
    assert_eq!(reparsed.comments[0].replies.len(), 1, "the reply survives");
    assert_eq!(reparsed.comments[0].replies[0].body, "a reply");
    assert_eq!(reparsed.comments[0].replies[0].id, "c1-r1");
    assert!(
        reparsed.history.iter().any(|h| h.contains("comment added")),
        "comment audit history survives: {:?}",
        reparsed.history
    );
    assert!(
        history_before
            .iter()
            .all(|entry| reparsed.history.contains(entry)),
        "pre-edit history entries survive"
    );
    assert!(reparsed.history.iter().any(|h| h.contains("batch edit")));
    assert_eq!(
        reparsed
            .extra
            .get("sprint")
            .and_then(serde_yaml::Value::as_i64),
        Some(7),
        "custom passthrough fields survive the fold"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_record_body_fencing_history_survives_a_record_level_edit() {
    // The record-level re-append re-parses the rendered record's
    // markdown, so the managed-tail boundary scan runs on this path too.
    // The archived path is not
    // reachable by the truncation because the record's render is
    // always folded when it has any managed content (a closed record
    // carries its close entry), and the folded `<details>` boundary
    // short-circuits the bare-heading scan — this test is the tripwire:
    // if that protection changes, the record re-append would silently
    // drop every later section.
    let vault = temp_vault("archived-fenced-history");
    let body = "### Evidence\n\n```text\n$ nask issue show TST-other\n## History\n\n- 2026-09-23T00:00:00Z created\n```\n\n### This section must survive\n\nSentinel text that must not be lost.";
    let mut issue = issue::create_issue(&vault, "Archived fenced history", Some(body)).unwrap();
    // Bind the issue to the true body: this test isolates the record
    // re-append path (the create-return path is covered on the issue
    // path), so the archived record must start out correct.
    issue.body = body.to_string();
    issue
        .close("closed", "2026-08-04T10:00:00Z", false)
        .expect("close should succeed");
    issue::write_issue(&vault, &issue).unwrap();
    assert!(markdown_issue_files(&vault).is_empty(), "compacted away");

    // A record-level (non-body) mutation drives the re-append: a custom
    // passthrough field line, which is not a protected range.
    let mut record = archived_record(&vault, &issue.id);
    record.extra.insert("sprint".into(), 11.into());
    nask_core::archive::write_archived(&vault, &record).unwrap();
    let record = archived_record(&vault, &issue.id);
    assert!(
        record.body.contains("Sentinel text that must not be lost."),
        "the stored record carries the full body: {}",
        record.body
    );

    let markdown = nask_core::issue::render_issue(&record);
    let target = archived_target(&vault, &issue.id);
    let snapshot = Snapshot::from_text(target, &markdown).expect("archive snapshot");
    let sprint_line = markdown
        .lines()
        .position(|line| line.starts_with("sprint:"))
        .map(|index| index + 1)
        .expect("sprint field line");

    apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: sprint_line,
                    end: sprint_line,
                },
                "sprint: 12",
            )],
        ),
    )
    .expect("record-level archived edit");

    // The record was re-appended in place with the body intact.
    assert!(
        markdown_issue_files(&vault).is_empty(),
        "record-level edit must not materialize a file"
    );
    let after = archived_record(&vault, &issue.id);
    assert!(
        after.body.contains("Sentinel text that must not be lost."),
        "the re-appended record keeps every later section: {}",
        after.body
    );
    assert!(
        after.body.contains("### This section must survive"),
        "the later section survives: {}",
        after.body
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_record_body_fencing_description_survives_a_record_level_edit() {
    // The record-level re-append re-parses the rendered record's
    // markdown, so the description-start scan runs on this path too. It
    // is not reachable by the truncation:
    // the archived snapshot text is `render_issue(record)`, which
    // emits the real `## Description` heading above the body whenever the
    // body is non-empty, so a quotation inside the body can never be the
    // first match — this test is the tripwire: if that render invariant
    // changes, the record re-append would silently start the body inside
    // the fence and drop the prose before it.
    let vault = temp_vault("archived-fenced-description");
    let body = "Intro prose that must survive.\n\n```text\n## Description\n```\n\n### This section must survive\n\nSentinel text that must not be lost.";
    let mut issue = issue::create_issue(&vault, "Archived fenced description", Some(body)).unwrap();
    // Bind the issue to the true body: this test isolates the record
    // re-append path (the create-return path is covered on the issue
    // path), so the archived record must start out correct.
    issue.body = body.to_string();
    issue
        .close("closed", "2026-08-04T10:00:00Z", false)
        .expect("close should succeed");
    issue::write_issue(&vault, &issue).unwrap();
    assert!(markdown_issue_files(&vault).is_empty(), "compacted away");

    // A record-level (non-body) mutation drives the re-append: a custom
    // passthrough field line, which is not a protected range.
    let mut record = archived_record(&vault, &issue.id);
    record.extra.insert("sprint".into(), 11.into());
    nask_core::archive::write_archived(&vault, &record).unwrap();
    let record = archived_record(&vault, &issue.id);
    assert!(
        record.body.contains("Intro prose that must survive."),
        "the stored record carries the full body: {}",
        record.body
    );

    let markdown = nask_core::issue::render_issue(&record);
    let target = archived_target(&vault, &issue.id);
    let snapshot = Snapshot::from_text(target, &markdown).expect("archive snapshot");
    let sprint_line = markdown
        .lines()
        .position(|line| line.starts_with("sprint:"))
        .map(|index| index + 1)
        .expect("sprint field line");

    apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: sprint_line,
                    end: sprint_line,
                },
                "sprint: 12",
            )],
        ),
    )
    .expect("record-level archived edit");

    // The record was re-appended in place with the body intact.
    assert!(
        markdown_issue_files(&vault).is_empty(),
        "record-level edit must not materialize a file"
    );
    let after = archived_record(&vault, &issue.id);
    assert!(
        after.body.contains("Intro prose that must survive."),
        "the re-appended record keeps the prose above the quotation: {}",
        after.body
    );
    assert!(
        after.body.contains("### This section must survive"),
        "the later section survives: {}",
        after.body
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ─── per-operation verdicts on both batch outcomes ──────────────────

/// Assert the error is a structured rejection and return its verdicts.
fn rejection_verdicts(error: &EditBatchError) -> &[OpVerdict] {
    match error {
        EditBatchError::Rejected { verdicts } => verdicts,
        other => panic!("expected a structured Rejected, got {other:?}"),
    }
}

#[test]
fn mixed_validity_batch_reports_one_verdict_per_operation_without_writing() {
    // 5-op batch where op 2 misses every line: ops 0/1/3/4 are
    // individually valid, op 2 is not — the batch must be rejected with
    // one deterministic verdict per input operation, and nothing may be
    // written.
    let snapshot = plain_snapshot("# Plain\n\none\ntwo\nthree\nfour\n");
    let source = snapshot.text().to_string();
    let operations = vec![
        EditOperation::update(EditTarget::Lines { start: 3, end: 3 }, "ONE"),
        EditOperation::insert(EditTarget::Lines { start: 5, end: 5 }, "between"),
        EditOperation::delete(EditTarget::Lines { start: 99, end: 99 }),
        EditOperation::update(EditTarget::Lines { start: 4, end: 4 }, "FOUR"),
        EditOperation::delete(EditTarget::Lines { start: 6, end: 6 }),
    ];
    let kinds: Vec<EditKind> = operations.iter().map(|op| op.kind).collect();
    let error = apply_batch(&snapshot, &batch(&snapshot, operations)).expect_err("mixed batch");
    let verdicts = rejection_verdicts(&error);
    assert_eq!(verdicts.len(), 5, "one verdict per input operation");
    assert_eq!(
        verdicts
            .iter()
            .map(|verdict| verdict.op)
            .collect::<Vec<_>>(),
        (0..5).collect::<Vec<_>>(),
        "deterministic ordering matching input order"
    );
    assert_eq!(
        verdicts[0].kind, kinds[0],
        "verdict carries the op identity kind"
    );
    assert_eq!(verdicts[2].kind, kinds[2]);
    assert!(verdicts[0].ok, "valid op passes");
    assert!(
        !verdicts[2].ok,
        "the anchor miss fails its own verdict only"
    );
    assert!(verdicts[1].ok && verdicts[3].ok && verdicts[4].ok);
    let reason = verdicts[2]
        .reason
        .as_deref()
        .expect("failure reason present");
    assert!(
        reason.contains("99"),
        "reason names the bad range: {reason}"
    );
    let suggestion = verdicts[2]
        .suggestion
        .as_deref()
        .expect("recovery suggestion present");
    assert!(
        !suggestion.is_empty(),
        "suggestion is actionable: {suggestion}"
    );
    assert!(
        verdicts[0].reason.is_none() && verdicts[0].suggestion.is_none(),
        "pass verdicts omit reason/suggestion fields"
    );
    // Diagnostic only: the frozen bytes are untouched.
    assert_eq!(snapshot.text(), source);
}

#[test]
fn overlap_failures_mark_both_operations_and_keep_valid_ones_passing() {
    let snapshot = plain_snapshot("# Plain\n\none\ntwo\nthree\nfour\n");
    let error = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::replace(EditTarget::Lines { start: 3, end: 4 }, "x"),
                EditOperation::insert(EditTarget::Lines { start: 6, end: 6 }, "y"),
                EditOperation::delete(EditTarget::Lines { start: 4, end: 5 }),
            ],
        ),
    )
    .expect_err("overlap");
    let verdicts = rejection_verdicts(&error);
    assert_eq!(verdicts.len(), 3);
    assert!(
        !verdicts[0].ok && !verdicts[2].ok,
        "both overlapping ops fail"
    );
    assert!(verdicts[1].ok, "the non-overlapping op stays passing");
    let reason_first = verdicts[0].reason.as_deref().expect("overlap reason");
    let reason_second = verdicts[2].reason.as_deref().expect("overlap reason");
    assert!(
        reason_first.contains("operation 2"),
        "op 0 names its conflicting peer: {reason_first}"
    );
    assert!(
        reason_second.contains("operation 0"),
        "op 2 names its conflicting peer: {reason_second}"
    );
    assert!(
        verdicts[0]
            .suggestion
            .as_deref()
            .is_some_and(|s| !s.is_empty()),
        "overlap carries a recovery suggestion"
    );
    assert!(verdicts[1].reason.is_none(), "pass verdict omits reason");
}

#[test]
fn mixed_failure_batch_still_names_sibling_overlaps() {
    // Op 0 fails its own range check, but ops 1/2 overlap each
    // other. The overlap must be named in the SAME rejection — a caller
    // that fixes op 0 and retries must not rediscover the hidden
    // conflict on a second round-trip.
    let snapshot = plain_snapshot("a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n");
    let operations = vec![
        EditOperation::delete(EditTarget::Lines { start: 99, end: 99 }),
        EditOperation::update(EditTarget::Lines { start: 6, end: 8 }, "x"),
        EditOperation::delete(EditTarget::Lines { start: 7, end: 9 }),
    ];
    let error =
        apply_batch(&snapshot, &batch(&snapshot, operations.clone())).expect_err("mixed batch");
    let verdicts = rejection_verdicts(&error);
    assert_eq!(verdicts.len(), 3);
    assert!(!verdicts[0].ok, "the out-of-range op fails its own check");
    assert!(
        !verdicts[1].ok && !verdicts[2].ok,
        "overlapping siblings fail alongside the unrelated failure: {verdicts:?}"
    );
    let reason_update = verdicts[1].reason.as_deref().expect("overlap reason");
    assert!(
        reason_update.contains("operation 2"),
        "op 1 names its overlapping peer despite op 0's unrelated failure: {reason_update}"
    );
    let reason_delete = verdicts[2].reason.as_deref().expect("overlap reason");
    assert!(
        reason_delete.contains("operation 1"),
        "op 2 names its overlapping peer despite op 0's unrelated failure: {reason_delete}"
    );
    assert!(
        verdicts[1]
            .suggestion
            .as_deref()
            .is_some_and(|suggestion| !suggestion.is_empty()),
        "the late-diagnosed overlap still carries a recovery suggestion"
    );
    // The classification-only seam reports the same picture.
    let classified = classify_batch(&snapshot, &operations);
    assert!(!classified[0].ok);
    assert!(
        !classified[1].ok && !classified[2].ok,
        "classify_batch diagnoses sibling overlaps too: {classified:?}"
    );
}

#[test]
fn spanning_range_marks_transitive_overlap_peers() {
    // The wide op 0 spans both inner ranges. An adjacent-windows(2)
    // scan only compares (0,1) and (1,2) and would leave op 2 at ok:true
    // although ranges_overlap(op0, op2) holds — every member of every
    // conflicting pair must fail with a named peer.
    let snapshot = plain_snapshot("a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n");
    let error = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::update(EditTarget::Lines { start: 1, end: 10 }, "wide"),
                EditOperation::update(EditTarget::Lines { start: 2, end: 3 }, "a"),
                EditOperation::update(EditTarget::Lines { start: 4, end: 5 }, "b"),
            ],
        ),
    )
    .expect_err("spanning batch");
    let verdicts = rejection_verdicts(&error);
    assert_eq!(verdicts.len(), 3);
    assert!(
        verdicts.iter().all(|verdict| !verdict.ok),
        "every member of every conflicting pair fails: {verdicts:?}"
    );
    let reason_wide = verdicts[0].reason.as_deref().expect("overlap reason");
    assert!(
        reason_wide.contains("operation 1") && reason_wide.contains("operation 2"),
        "op 0 names both inner peers: {reason_wide}"
    );
    let reason_first = verdicts[1].reason.as_deref().expect("overlap reason");
    assert!(reason_first.contains("operation 0"), "{reason_first}");
    let reason_second = verdicts[2].reason.as_deref().expect("overlap reason");
    assert!(
        reason_second.contains("operation 0"),
        "op 2 names the spanning peer the adjacent scan never compared: {reason_second}"
    );
}

#[test]
fn disjoint_inner_ranges_name_only_the_spanning_peer() {
    // Two inner ranges that do NOT touch each other must each name
    // exactly the wide peer — detection must not over-mark non-conflicting
    // pairs.
    let snapshot = plain_snapshot("a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n");
    let error = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::update(EditTarget::Lines { start: 2, end: 9 }, "wide"),
                EditOperation::update(EditTarget::Lines { start: 3, end: 4 }, "a"),
                EditOperation::update(EditTarget::Lines { start: 6, end: 7 }, "b"),
            ],
        ),
    )
    .expect_err("spanning plus disjoint inners");
    let verdicts = rejection_verdicts(&error);
    assert_eq!(verdicts.len(), 3);
    assert!(
        verdicts.iter().all(|verdict| !verdict.ok),
        "all three fail: the wide range overlaps both inners"
    );
    assert_eq!(
        verdicts[1].reason.as_deref(),
        Some("overlaps operation 0"),
        "inner range one names exactly the spanning peer"
    );
    assert_eq!(
        verdicts[2].reason.as_deref(),
        Some("overlaps operation 0"),
        "inner range two names exactly the spanning peer"
    );
    let reason_wide = verdicts[0].reason.as_deref().expect("overlap reason");
    assert!(
        reason_wide.contains("operation 1") && reason_wide.contains("operation 2"),
        "op 0 names both disjoint inners: {reason_wide}"
    );
}

#[test]
fn protected_range_hits_are_isolated_to_the_offending_operation() {
    let imported = Snapshot::from_text(
        imported_target(PathBuf::from("docs/protected.md")),
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Protected\ncreated: now\nupdated: now\n---\n\n## Body\n\neditable\n\n## History\n\n- old\n",
    )
    .unwrap();
    let before = imported.text().to_string();
    let error = apply_batch(
        &imported,
        &batch(
            &imported,
            vec![
                EditOperation::update(EditTarget::Lines { start: 9, end: 9 }, "EDITABLE"),
                EditOperation::replace(EditTarget::Lines { start: 2, end: 2 }, "id: NASK-bbbbbb"),
                EditOperation::delete(EditTarget::Lines { start: 11, end: 11 }),
            ],
        ),
    )
    .expect_err("protected hit");
    let verdicts = rejection_verdicts(&error);
    assert_eq!(verdicts.len(), 3);
    assert!(
        verdicts[0].ok && verdicts[2].ok,
        "valid ops pass beside the hit"
    );
    assert!(!verdicts[1].ok);
    let reason = verdicts[1].reason.as_deref().expect("protected reason");
    assert!(reason.contains("protected range"), "{reason}");
    assert!(
        verdicts[1]
            .suggestion
            .as_deref()
            .is_some_and(|suggestion| suggestion.contains("protected")),
        "suggestion points at the protected surface: {verdicts:?}"
    );
    assert_eq!(imported.text(), before, "no bytes changed");
}

#[test]
fn stale_version_diagnoses_every_operation_with_a_reread_suggestion() {
    let snapshot = plain_snapshot("# Plain\n\none\ntwo\nthree\n");
    let error = apply_batch(
        &snapshot,
        &EditBatch::new(
            "sha256:stale".to_string(),
            vec![
                EditOperation::update(EditTarget::Lines { start: 3, end: 3 }, "x"),
                EditOperation::delete(EditTarget::Lines { start: 4, end: 4 }),
            ],
        ),
    )
    .expect_err("stale token");
    let verdicts = rejection_verdicts(&error);
    assert_eq!(
        verdicts.len(),
        2,
        "one verdict per operation even when stale"
    );
    for verdict in verdicts {
        assert!(!verdict.ok);
        let reason = verdict.reason.as_deref().expect("stale reason");
        assert!(
            reason.contains("stale version: you sent") && reason.contains("sha256:stale"),
            "reason carries expected vs actual: {reason}"
        );
        assert!(
            verdict
                .suggestion
                .as_deref()
                .is_some_and(|suggestion| suggestion.contains("re-read")),
            "recovery is re-read: {verdict:?}"
        );
    }
    assert_eq!(snapshot.text(), "# Plain\n\none\ntwo\nthree\n");
}

#[test]
fn successful_batch_reports_per_operation_pass_verdicts_in_input_order() {
    let snapshot = plain_snapshot("# Plain\n\none\ntwo\nthree\nfour\n");
    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::update(EditTarget::Lines { start: 3, end: 3 }, "ONE"),
                EditOperation::insert(EditTarget::Lines { start: 5, end: 5 }, "between"),
                EditOperation::delete(EditTarget::Lines { start: 6, end: 6 }),
            ],
        ),
    )
    .expect("batch");
    assert_eq!(result.ops.len(), result.operation_count);
    assert_eq!(
        result
            .ops
            .iter()
            .map(|verdict| verdict.op)
            .collect::<Vec<_>>(),
        vec![0, 1, 2],
        "input order"
    );
    assert_eq!(result.ops[0].kind, EditKind::Update);
    assert_eq!(result.ops[1].kind, EditKind::Insert);
    assert_eq!(result.ops[2].kind, EditKind::Delete);
    assert!(
        result.ops.iter().all(|verdict| {
            verdict.ok && verdict.reason.is_none() && verdict.suggestion.is_none()
        })
    );
}

#[test]
fn rejected_persisted_batch_leaves_the_target_byte_identical_with_full_verdicts() {
    let vault = temp_vault("rejected-persist");
    let path = vault.root.join("rejected.md");
    let original = "# Plain\n\nold\n\nkeep\n";
    fs::write(&path, original).unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::update(EditTarget::Lines { start: 3, end: 3 }, "new"),
                EditOperation::delete(EditTarget::Lines {
                    start: 999,
                    end: 999,
                }),
            ],
        ),
    )
    .expect_err("mixed persisted batch");
    let verdicts = rejection_verdicts(&error);
    assert_eq!(verdicts.len(), 2);
    assert!(verdicts[0].ok && !verdicts[1].ok);
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        original,
        "a failed batch writes zero bytes"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn classify_batch_reports_verdicts_without_applying_anything() {
    // The classification-only seam the unified layer uses to diagnose
    // shape-valid operations alongside malformed siblings.
    let snapshot = plain_snapshot("# Plain\n\none\ntwo\nthree\n");
    let verdicts = classify_batch(
        &snapshot,
        &[
            EditOperation::update(EditTarget::Lines { start: 3, end: 3 }, "ONE"),
            EditOperation::delete(EditTarget::Lines { start: 99, end: 99 }),
        ],
    );
    assert_eq!(verdicts.len(), 2);
    assert!(verdicts[0].ok);
    assert!(!verdicts[1].ok);
    assert_eq!(snapshot.text(), "# Plain\n\none\ntwo\nthree\n", "read-only");
}

// ---------------------------------------------------------------------------
// Update deltas are minimized to their changed inner region. The common
// prefix/suffix between the selected text and its replacement is lifted
// out, so overlap and protection validation run on the effective (inner)
// range, identical input collapses to a no-op delta, and Replace stays
// byte-exact throughout.
// ---------------------------------------------------------------------------

#[test]
fn update_minimizes_overlapping_ranges_to_disjoint_inner_deltas() {
    // Two Updates whose SELECTED ranges overlap on line 2 must still
    // apply when each changes only bytes outside the shared line: after
    // prefix/suffix minimization op 0 touches just "beta" and op 1 just
    // "delta" — disjoint effective ranges, so no conflict remains. The
    // composed text is exactly what full-range splices would produce.
    let snapshot = plain_snapshot("alpha\nbeta\ngamma\ndelta\nepsilon\n");
    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::update(
                    EditTarget::Lines { start: 1, end: 3 },
                    "alpha\nBETA\ngamma\n",
                ),
                EditOperation::update(
                    EditTarget::Lines { start: 2, end: 4 },
                    "beta\ngamma\nDELTA\n",
                ),
            ],
        ),
    )
    .expect("minimized inner deltas are disjoint — the batch applies");
    assert_eq!(
        result.text, "alpha\nBETA\ngamma\nDELTA\nepsilon\n",
        "the composed text matches the intended edits"
    );
    assert!(result.changed);
    assert!(
        result.ops.iter().all(|verdict| verdict.ok),
        "both updates pass once minimized: {:?}",
        result.ops
    );
}

#[test]
fn unchanged_update_collapses_to_a_no_op_delta() {
    // An Update whose replacement equals the selected text writes zero
    // bytes: it passes validation, reports changed=false, and keeps the
    // snapshot version stable. Two such no-ops on the SAME range cannot
    // conflict with each other — there is nothing to overlap.
    let snapshot = plain_snapshot("# Plain\n\none\ntwo\nthree\nfour\n");
    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::update(EditTarget::Lines { start: 4, end: 4 }, "two"),
                EditOperation::update(EditTarget::Lines { start: 4, end: 4 }, "two"),
            ],
        ),
    )
    .expect("no-op deltas write nothing and never conflict");
    assert_eq!(result.text, snapshot.text(), "identical input stays put");
    assert!(!result.changed, "an unchanged input is a no-op delta");
    assert_eq!(
        result.version,
        snapshot.version(),
        "a no-op batch keeps the version token"
    );
    assert!(result.ops.iter().all(|verdict| verdict.ok));

    // Guard: two updates that really change the same range still
    // collide — minimization must not dissolve genuine conflicts.
    let error = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::update(EditTarget::Lines { start: 4, end: 4 }, "TWO"),
                EditOperation::update(EditTarget::Lines { start: 4, end: 4 }, "TWO"),
            ],
        ),
    )
    .expect_err("genuine same-range conflicts stay rejected");
    let verdicts = rejection_verdicts(&error);
    assert!(
        !verdicts[0].ok && !verdicts[1].ok,
        "both members of a real conflict fail: {verdicts:?}"
    );
}

#[test]
fn protection_checks_the_minimized_range_not_the_selected_one() {
    // The minimized range is the one validated: an Update whose SELECTED
    // range reaches into the managed History section but whose delta
    // lands entirely outside it is allowed, while the same selection
    // with a payload that also rewrites a History line stays rejected.
    let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Protected\ncreated: now\nupdated: now\n---\n\n## Body\n\neditable\n\n## History\n\n- old\n";
    let imported = Snapshot::from_text(
        imported_target(PathBuf::from("docs/protected-min.md")),
        text,
    )
    .unwrap();
    let editable_line = imported
        .lines()
        .iter()
        .find(|line| line.text == "editable")
        .map(|line| line.number)
        .expect("editable body line");
    let old_line = imported
        .lines()
        .iter()
        .find(|line| line.text == "- old")
        .map(|line| line.number)
        .expect("history entry line");

    let allowed = apply_batch(
        &imported,
        &batch(
            &imported,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: editable_line,
                    end: old_line,
                },
                "EDITABLE\n\n## History\n\n- old",
            )],
        ),
    )
    .expect("the delta touches only unprotected bytes");
    assert_eq!(
        allowed.text,
        text.replace("editable", "EDITABLE"),
        "only the body word changed; History stayed intact"
    );

    let error = apply_batch(
        &imported,
        &batch(
            &imported,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: editable_line,
                    end: old_line,
                },
                "EDITABLE\n\n## History\n\n- new",
            )],
        ),
    )
    .expect_err("a delta that reaches into History is still protected");
    let verdicts = rejection_verdicts(&error);
    assert!(
        verdicts[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("protected range")),
        "the rewritten History line keeps the protection hit: {verdicts:?}"
    );
}

#[test]
fn update_minimization_respects_newline_boundaries() {
    // Pure append at an unterminated EOF collapses to a zero-width
    // insertion of the suffix.
    let eof = plain_snapshot("head\ntail");
    let appended = apply_batch(
        &eof,
        &batch(
            &eof,
            vec![EditOperation::update(
                EditTarget::Lines { start: 2, end: 2 },
                "tail!",
            )],
        ),
    )
    .expect("eof append");
    assert_eq!(appended.text, "head\ntail!");
    assert!(appended.changed);

    // A payload that adds a line to the selected range extends it by
    // exactly the new content — the shared leading line is lifted out.
    let lines = plain_snapshot("a\nb\nc\n");
    let extended = apply_batch(
        &lines,
        &batch(
            &lines,
            vec![EditOperation::update(
                EditTarget::Lines { start: 2, end: 2 },
                "b\nx",
            )],
        ),
    )
    .expect("line-extending update");
    assert_eq!(extended.text, "a\nb\nx\nc\n");

    // An extra trailing newline in the payload survives as a blank-line
    // insertion, not a mangled terminator.
    let blanked = apply_batch(
        &lines,
        &batch(
            &lines,
            vec![EditOperation::update(
                EditTarget::Lines { start: 2, end: 2 },
                "b\n\n",
            )],
        ),
    )
    .expect("blank-line insertion");
    assert_eq!(blanked.text, "a\nb\n\nc\n");

    // CRLF ranges trim their common \r\n-affixed tail symmetrically.
    let crlf = plain_snapshot("# Plain\r\n\r\none\r\ntwo\r\nthree\r\n");
    let crlf_updated = apply_batch(
        &crlf,
        &batch(
            &crlf,
            vec![EditOperation::update(
                EditTarget::Lines { start: 3, end: 5 },
                "one\r\nTWO\r\nthree",
            )],
        ),
    )
    .expect("crlf multi-line update");
    assert_eq!(
        crlf_updated.text, "# Plain\r\n\r\none\r\nTWO\r\nthree\r\n",
        "the \\r\\n terminators survive minimization"
    );

    // Non-ASCII neighbors that share a UTF-8 lead byte (é vs ê) must not
    // split a character when trimming the prefix.
    let accents = plain_snapshot("xé\nnotes\n");
    let accented = apply_batch(
        &accents,
        &batch(
            &accents,
            vec![EditOperation::update(
                EditTarget::Lines { start: 1, end: 1 },
                "xê",
            )],
        ),
    )
    .expect("utf-8 boundary-safe minimization");
    assert_eq!(accented.text, "xê\nnotes\n");
}

/// An interior unchanged run between two edited tokens is NOT written by
/// either Update, so two Updates whose SELECTED ranges overlap ONLY
/// inside that run do not conflict: the multi-span `Op*` economy
/// (Copy-as-Decode, arXiv:2604.18170v1 §2.1) lifts the unchanged run and
/// lets both apply, composing to the byte-exact intended text.
#[test]
fn update_multispan_lifts_interior_runs_into_disjoint_spans() {
    let snapshot = plain_snapshot("line a Q b\n");
    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::update(EditTarget::Lines { start: 1, end: 1 }, "line A Q B\n"),
                EditOperation::update(EditTarget::Lines { start: 1, end: 1 }, "line a QQ b\n"),
            ],
        ),
    )
    .expect("the two Updates touch disjoint interior runs — the batch applies");
    assert_eq!(
        result.text, "line A QQ B\n",
        "the composed text matches the joined edits (a->A, Q->QQ, b->B)"
    );
    assert!(result.changed);
    assert!(
        result.ops.iter().all(|verdict| verdict.ok),
        "both multi-span updates pass: {:?}",
        result.ops
    );
}

/// Multi-span UTF-8 safety: the decomposition splits at character
/// boundaries, so substituting the accented interior of a multibyte run
/// never corrupts the unchanged characters around it.
#[test]
fn update_multispan_respects_character_boundaries() {
    let snapshot = plain_snapshot("café naïf Öland\n");
    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 1, end: 1 },
                "cafA naïf ÖXand\n",
            )],
        ),
    )
    .expect("multi-span update over accented text");
    assert_eq!(
        result.text, "cafA naïf ÖXand\n",
        "é->A and Ö->X while ï survives as an unchanged interior run"
    );
}

/// Composition identity: a multi-span Update composed through the
/// original-byte bottom-up splice yields exactly the intended text for a
/// case with several interior unchanged runs and a shared prefix AND
/// suffix.
#[test]
fn update_multispan_composes_exactly_like_the_literal_replacement() {
    let snapshot = plain_snapshot("A B C B D\n");
    let result = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines { start: 1, end: 1 },
                "A X C X D\n",
            )],
        ),
    )
    .expect("the two interior runs C are lifted as unchanged spans");
    assert_eq!(
        result.text, "A X C X D\n",
        "composed text matches the literal replacement (interior C run untouched)"
    );
}

#[test]
fn replace_stays_byte_exact_when_identical_affixes_exist() {
    // Replace is the "exactly as supplied" contract: no minimization, so
    // two overlapping Replaces whose payloads share affixes with the
    // selection STILL conflict, even though the same shapes would pass
    // as Updates.
    let snapshot = plain_snapshot("aa\nbb\ncc\ndd\n");
    let error = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![
                EditOperation::replace(EditTarget::Lines { start: 1, end: 2 }, "aa\nBB\n"),
                EditOperation::replace(EditTarget::Lines { start: 2, end: 3 }, "BB\ncc\n"),
            ],
        ),
    )
    .expect_err("replace ranges are never minimized away");
    let verdicts = rejection_verdicts(&error);
    assert!(
        !verdicts[0].ok && !verdicts[1].ok,
        "overlapping replaces reject regardless of payload affixes: {verdicts:?}"
    );

    // Byte-exactness itself: a Replace consumes the selected terminator
    // verbatim even when the payload shares the line's content.
    let merged = apply_batch(
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::replace(
                EditTarget::Lines { start: 1, end: 1 },
                "aa\nbb",
            )],
        ),
    )
    .expect("exact splice");
    assert_eq!(
        merged.text, "aa\nbbbb\ncc\ndd\n",
        "replace splices the payload verbatim over the range"
    );
}

#[test]
fn persisted_minimized_batch_keeps_history_version_and_canonical_round_trip() {
    // Persisted surface: a multi-line minimized Update lands through the
    // canonical writer with exactly one history entry and a stable
    // round-trip version, and a following all-no-op batch writes nothing
    // while reporting the unchanged version (no history entry).
    let vault = temp_vault("minimized-persist");
    let path = vault.docs_dir().join("delta.md");
    let original = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Delta\ncreated: now\nupdated: now\n---\n\n## Summary\n\nfirst line\nmiddle line\nlast line\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\nrelated\n\n## History\n\n- seed\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, original).unwrap();
    let target = imported_target(path);
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let first_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text == "first line")
        .map(|line| line.number)
        .expect("first body line");
    let middle_line = first_line + 1;

    let applied = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: first_line,
                    end: middle_line,
                },
                "first line\nMIDDLE line",
            )],
        ),
    )
    .expect("persisted minimized update");
    assert!(applied.changed);
    assert_eq!(
        applied.history_entry.as_deref(),
        Some("updated"),
        "exactly one canonical history action"
    );
    let on_disk = fs::read_to_string(vault.docs_dir().join("delta.md")).unwrap();
    assert!(on_disk.contains("MIDDLE line"), "{on_disk}");
    assert!(on_disk.contains("- seed"), "history preserved: {on_disk}");
    assert_eq!(
        on_disk
            .lines()
            .filter(|line| line.trim_start().starts_with("- "))
            .count(),
        applied
            .text
            .lines()
            .filter(|line| line.trim_start().starts_with("- "))
            .count(),
        "one entry added by this edit, none lost"
    );
    // Canonical round trip: the written bytes hash to the reported
    // version and re-reading reproduces the same token.
    assert_eq!(
        nask_core::edit_batch::version_for(&on_disk),
        applied.version
    );
    let reread = Snapshot::read(&vault, &target).unwrap();
    assert_eq!(reread.version(), applied.version);

    // The all-no-op follow-up writes nothing and returns the current
    // version (existing no-op-write behavior, exercised post-minimization).
    let before = fs::read_to_string(vault.docs_dir().join("delta.md")).unwrap();
    let noop = apply_batch_to_target(
        &vault,
        &reread,
        &batch(
            &reread,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: first_line,
                    end: first_line,
                },
                "first line",
            )],
        ),
    )
    .expect("no-op persist");
    assert!(!noop.changed, "unchanged input is a no-op delta");
    assert_eq!(noop.version, reread.version());
    assert_eq!(noop.history_entry, None, "no synthetic entry for a no-op");
    assert_eq!(
        fs::read_to_string(vault.docs_dir().join("delta.md")).unwrap(),
        before,
        "a no-op write leaves the file byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Property tests: multi-span composition
// ---------------------------------------------------------------------------

proptest! {
    /// For ANY single-line interior, applying an Update with the literal
    /// replacement must compose to exactly that replacement. The
    /// multi-span decomposition is sound: Equal runs are never written
    /// and changed spans splice the original bytes bottom-up, so the
    /// composed text always equals the literal splice (never a drift).
    #[test]
    fn prop_update_multispan_composes_to_literal_replacement(
        original in "[a-zA-Z0-9]{0,40}",
        replacement in "[a-zA-Z0-9]{0,40}",
        prefix in "[pP]{0,4}",
        suffix in "[sS]{0,4}",
    ) {
        let snapshot = plain_snapshot(&format!("{prefix}aa\n{original}\nzz{suffix}\n"));
        let result = apply_batch(
            &snapshot,
            &batch(
                &snapshot,
                vec![EditOperation::update(
                    EditTarget::Lines { start: 2, end: 2 },
                    format!("{replacement}\n"),
                )],
            ),
        )
        .expect("the update applies");
        prop_assert_eq!(
            result.text,
            format!("{prefix}aa\n{replacement}\nzz{suffix}\n"),
            "multi-span composition equals the literal replacement"
        );
    }
}

// ---------------------------------------------------------------------------
// frontmatter shape preservation
// ---------------------------------------------------------------------------

/// The repository front door's bytes: a real plain Markdown file with no
/// frontmatter, so a body op at line 1 is the shape-changing case.
fn plain_probe_text() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../README.md");
    let text = fs::read_to_string(&path).expect("the repository README is readable");
    assert!(
        !text.starts_with("---"),
        "the probe input must open without a frontmatter block"
    );
    text
}

/// Write the probe bytes into a fresh vault and snapshot the plain target.
fn probe_snapshot(vault: &Vault, name: &str) -> (PathBuf, Snapshot, String) {
    let path = vault.root.join(name);
    let text = plain_probe_text();
    fs::write(&path, &text).unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(vault, &target).unwrap();
    let version = version_for(&text);
    assert_eq!(snapshot.version(), version.as_str());
    (path, snapshot, version)
}

/// The refusal's guidance must name a route the caller can take on a
/// plain target: the frontmatter operations refuse one, so recommending
/// them would answer a refusal with a second refusal.
fn assert_refusal_guidance(message: &str) {
    assert!(
        message.contains("a body edit may not change the target's frontmatter shape"),
        "the refusal states the constraint: {message}"
    );
    assert!(
        message.contains("make the file a nask document"),
        "the refusal names the managed-metadata route: {message}"
    );
    assert!(
        !message.contains("frontmatter operations"),
        "the refusal must not recommend the operations that refuse a plain target: {message}"
    );
}

fn assert_no_bytes_written(error: &EditBatchError, path: &Path, before: &str) {
    let message = error.to_string();
    assert!(
        message.contains("frontmatter block"),
        "the refusal names the shape change: {message}"
    );
    assert!(
        message.contains("title"),
        "the refusal names the block's first key: {message}"
    );
    assert!(
        message.contains("drop the frontmatter-shaped lines from the payload"),
        "the refusal names the payload option: {message}"
    );
    assert_refusal_guidance(&message);
    assert_eq!(
        version_for(&fs::read_to_string(path).unwrap()),
        version_for(before),
        "the refused edit writes no bytes (sha256 unchanged)"
    );
    assert_eq!(
        fs::read(path).unwrap(),
        before.as_bytes(),
        "the refused edit leaves the file byte-identical"
    );
}

#[test]
fn a_body_insert_that_would_create_a_frontmatter_block_is_refused() {
    let vault = temp_vault("frontmatter-insert");
    let (path, snapshot, _) = probe_snapshot(&vault, "README.md");

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines { start: 1, end: 1 },
                "---\ntitle: \"Probe\"\n---\n",
            )],
        ),
    )
    .expect_err("a body insert may not create a frontmatter block");

    assert!(
        error
            .to_string()
            .contains("would create a frontmatter block"),
        "{error}"
    );
    assert_no_bytes_written(&error, &path, &plain_probe_text());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_body_replace_that_would_create_a_frontmatter_block_is_refused() {
    let vault = temp_vault("frontmatter-replace");
    let (path, snapshot, _) = probe_snapshot(&vault, "replace2.md");

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::replace(
                EditTarget::Lines { start: 1, end: 1 },
                "---\ntitle: \"Replaced\"\n---\n",
            )],
        ),
    )
    .expect_err("a body replace may not create a frontmatter block");

    assert!(
        error
            .to_string()
            .contains("would create a frontmatter block"),
        "{error}"
    );
    assert_no_bytes_written(&error, &path, &plain_probe_text());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_body_delete_that_would_remove_a_frontmatter_block_is_refused() {
    let vault = temp_vault("frontmatter-delete");
    let before = "---\ntitle: \"Doc\"\n---\n\n# Body\n\none\n";
    let path = vault.root.join("notes.md");
    fs::write(&path, before).unwrap();
    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();

    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::delete(EditTarget::Lines {
                start: 1,
                end: 3,
            })],
        ),
    )
    .expect_err("a body delete may not remove a frontmatter block");

    let message = error.to_string();
    assert!(
        message.contains("would remove a frontmatter block"),
        "{message}"
    );
    assert!(
        message.contains("title"),
        "the refusal names the block's first key: {message}"
    );
    assert!(
        message.contains("keep the block's lines out of the edit"),
        "the refusal names the body-only option: {message}"
    );
    assert_refusal_guidance(&message);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the refused edit writes no bytes"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The register invariant on a produced text, at the one gate every write
/// seam shares: a write to a registered file whose result opens with a
/// frontmatter block at byte 0 is refused, naming the block's first key,
/// and the file is left byte-identical. The shape here is an insert at
/// line 1 — a body operation, not a frontmatter verb.
#[test]
fn registered_target_refuses_a_produced_frontmatter_block() {
    let vault = temp_vault("registered-produced-frontmatter");
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    let target = Target::PlainMarkdown { path: path.clone() };
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    assert!(
        snapshot.protection_context().is_registered(),
        "the fixture's context reads the register"
    );
    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines { start: 1, end: 1 },
                "---\ntitle: Readme\n---\n",
            )],
        ),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("registered file"),
        "the result gate names the register: {error}"
    );
    assert!(
        error.contains("first key title"),
        "the result gate names the block's first key: {error}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the refused write left the file byte-identical"
    );

    // The unregistered neighbour keeps the pre-existing frontmatter-shape
    // delta guard only — and the register wording is absent from it.
    fs::write(vault.root.join("NOTES.md"), before).unwrap();
    let plain_target = Target::PlainMarkdown {
        path: vault.root.join("NOTES.md"),
    };
    let plain_snapshot = Snapshot::read(&vault, &plain_target).unwrap();
    let error = apply_batch_to_target(
        &vault,
        &plain_snapshot,
        &batch(
            &plain_snapshot,
            vec![EditOperation::insert(
                EditTarget::Lines { start: 1, end: 1 },
                "---\ntitle: Readme\n---\n",
            )],
        ),
    )
    .unwrap_err()
    .to_string();
    assert!(
        !error.contains("registered file"),
        "an unregistered file is not refused by the register invariant: {error}"
    );
}

// ---------------------------------------------------------------------------
// A registered document is repository-authored: it owns no managed tail, no
// frontmatter and no doc-format machinery. Every write-path seam keys on the
// target's protection context, so these pinned behaviours hold before the
// resolver can reach such a target (the hand-built target is the fixture; the
// end-to-end pin on the public resolver entry lands with the widening).
// ---------------------------------------------------------------------------

/// Register `key` in the vault's `managed_paths:` block, keeping the rest of
/// the configuration.
fn register_managed_path(vault: &Vault, key: &str) {
    let config_path = vault.root.join(".nask").join("nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  {key}: raw\n"),
    )
    .unwrap();
}

/// Replace the vault config with a `doc_sections:` block enabling every
/// doc-format toggle on the `doc` type (the type a frontmatter-less file
/// defaults to, so a wrongly routed write would reshape the body).
fn enable_all_doc_format_toggles(vault: &Vault) {
    let text = format!(
        "version: \"1\"\nprefix: {}\nstatus_fsm: false\ndoc_sections:\n  doc:\n    history: true\n    toc: true\n    numbering: true\n",
        vault.prefix
    );
    fs::write(vault.root.join(".nask").join("nask.yaml"), text).unwrap();
}

const REGISTERED_README: &str = "# Readme\n\nIntro.\n\n## Section\n\n### Sub\n\nprose\n\n## History\n\n- authored entry\n\n## Comments\n\nAuthored prose.\n";

#[test]
fn a_registered_doc_persists_through_the_byte_discipline() {
    let vault = temp_vault("registered-persist");
    enable_all_doc_format_toggles(&vault);
    register_managed_path(&vault, "README.md");
    let path = vault.root.join("README.md");
    fs::write(&path, REGISTERED_README).unwrap();

    let target = Target::ImportedDoc {
        path: path.clone(),
        id: None,
    };
    let snapshot = Snapshot::read(&vault, &target).expect("snapshot");
    assert!(
        snapshot.protection_context().is_registered(),
        "the fixture's context reads the register"
    );
    let line = snapshot
        .lines()
        .iter()
        .position(|line| line.text == "Intro.")
        .expect("intro line")
        + 1;
    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: line,
                    end: line,
                },
                "Intro changed.",
            )],
        ),
    )
    .expect("a registered body edit is served");

    assert!(result.changed);
    assert_eq!(
        result.history_entry, None,
        "a registered write appends no managed History entry"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        result.text,
        "the persisted bytes are the produced bytes"
    );
    assert_eq!(
        result.text.matches("## History").count(),
        1,
        "the authored History stays the only one: {}",
        result.text
    );
    assert!(
        !result.text.contains("updated\n"),
        "no auto History entry was appended: {}",
        result.text
    );
    assert!(
        !result.text.contains("<details>"),
        "no managed tail was folded in: {}",
        result.text
    );
    assert!(
        !result.text.contains("## Table of Contents"),
        "no TOC was inserted: {}",
        result.text
    );
    assert!(
        result.text.contains("\n## Section\n\n### Sub\n"),
        "headings were not renumbered: {}",
        result.text
    );
    assert!(result.text.contains("Intro changed."), "{}", result.text);
}

/// The schema/conformance delta runs for a registered target against its
/// derived view: a pre-existing finding is tolerated, a newly introduced
/// missing required section rides the payload as a warning under the
/// default write mode, and `conformance.writes: block` refuses it.
#[test]
fn a_registered_doc_runs_the_derived_schema_and_conformance_delta() {
    let vault = temp_vault("registered-schema-delta");
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\ndoc_types:\n  article:\n    fields:\n      title:\n        kind: mandatory\n      owner:\n        kind: mandatory\n    sections:\n      - name: \"Summary\"\n        kind: required\n      - name: \"Details\"\n        kind: required\nmanaged_paths:\n  README.md: article\n",
    )
    .unwrap();
    let path = vault.root.join("README.md");
    let original = "# Readme\n\nIntro.\n\n## Summary\n\ns.\n\n## Details\n\nd.\n";
    fs::write(&path, original).unwrap();

    let target = Target::ImportedDoc {
        path: path.clone(),
        id: None,
    };
    let snapshot = Snapshot::read(&vault, &target).expect("snapshot");
    let intro_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text == "Intro.")
        .expect("intro line")
        .number;
    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: intro_line,
                    end: intro_line,
                },
                "Intro changed.",
            )],
        ),
    )
    .expect("a registered body edit is served");
    assert!(
        result
            .warnings
            .iter()
            .all(|warning| warning.rule != "SCHEMA"),
        "the pre-existing mandatory-field finding is tolerated: {:?}",
        result.warnings
    );

    let snapshot = Snapshot::read(&vault, &target).expect("re-read snapshot");
    let details_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text == "## Details")
        .expect("details heading")
        .number;
    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::delete(EditTarget::Lines {
                start: details_line,
                end: details_line,
            })],
        ),
    )
    .expect("the demoted conformance finding must not refuse the write");
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.rule == "SECTIONS" && warning.message.contains("Details")),
        "the introduced conformance finding rides the payload: {:?}",
        result.warnings
    );

    fs::write(&path, original).unwrap();
    set_conformance_writes(&vault, "block");
    let snapshot = Snapshot::read(&vault, &target).expect("re-read snapshot");
    let details_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text == "## Details")
        .expect("details heading")
        .number;
    let error = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::delete(EditTarget::Lines {
                start: details_line,
                end: details_line,
            })],
        ),
    )
    .expect_err("block mode refuses the new conformance finding");
    assert!(matches!(error, EditBatchError::InvalidOutput(_)));
    assert!(error.to_string().contains("Details"), "{error}");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original,
        "a refused payload must not be written"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Retitling a registered file moves the templated required heading with
/// it: the edit lands under the default write mode and the newly missing
/// section is reported — the documented cost of a title-sourced heading.
#[test]
fn a_registered_retitle_reports_the_newly_missing_templated_section() {
    let vault = temp_vault("registered-retitle");
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\ndoc_types:\n  article:\n    fields:\n      title:\n        kind: mandatory\n    sections:\n      - name: \"What {{ title }} is\"\n        kind: required\nmanaged_paths:\n  README.md: article\n",
    )
    .unwrap();
    let path = vault.root.join("README.md");
    fs::write(&path, "# Old\n\n## What Old is\n\ns.\n").unwrap();
    let target = Target::ImportedDoc { path, id: None };
    let snapshot = Snapshot::read(&vault, &target).expect("snapshot");
    let result = apply_batch_to_target(
        &vault,
        &snapshot,
        &batch(
            &snapshot,
            vec![EditOperation::replace(
                EditTarget::Lines { start: 1, end: 1 },
                "# New",
            )],
        ),
    )
    .expect("the retitle lands under the default write mode");
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.rule == "SECTIONS" && warning.message.contains("What New is")),
        "the retitle renames the required heading and the finding names it: {:?}",
        result.warnings
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The snapshot's section model is the authored one for a registered target:
/// the protected-heading fold and the comments-span scope must not drop an
/// authored subtree from `Snapshot::sections()` (the `read --mode map`
/// source).
#[test]
fn a_registered_doc_snapshot_keeps_every_authored_heading() {
    let vault = temp_vault("registered-sections");
    register_managed_path(&vault, "README.md");
    let path = vault.root.join("README.md");
    fs::write(
        &path,
        "# Readme\n\n## Comments\n\n### Authored thread note\n\nprose\n\n## Body\n\ncontent\n",
    )
    .unwrap();

    let target = Target::ImportedDoc { path, id: None };
    let snapshot = Snapshot::read(&vault, &target).expect("snapshot");
    let paths: Vec<Vec<String>> = snapshot
        .sections()
        .iter()
        .map(|section| section.path.clone())
        .collect();
    assert!(
        paths.contains(&vec![
            "Readme".to_string(),
            "Comments".to_string(),
            "Authored thread note".to_string()
        ]),
        "the authored subtree under `## Comments` is structure on a registered target: {paths:?}"
    );
    assert!(
        paths.contains(&vec!["Readme".to_string(), "Body".to_string()]),
        "{paths:?}"
    );
    assert_eq!(
        snapshot.protected_ranges().len(),
        0,
        "a registered target has no protected range"
    );
}

/// The pre-write cheap-warning pass runs the derived schema and
/// conformance checks for a registered file and does not mask the
/// authored `## Comments` region, which is ordinary content there. A
/// `raw` entry stays clean of SCHEMA/SECTIONS; the unregistered
/// neighbour keeps its frontmatter contract.
#[test]
fn a_registered_doc_cheap_warnings_use_the_derived_view() {
    let vault = temp_vault("registered-cheap-warnings");
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\ndoc_types:\n  article:\n    fields:\n      title:\n        kind: mandatory\n      owner:\n        kind: mandatory\n    sections:\n      - name: \"Summary\"\n        kind: required\nmanaged_paths:\n  README.md: raw\n  ARTICLE.md: article\n",
    )
    .unwrap();

    let path = vault.root.join("README.md");
    let text = "# Readme\n\n## Comments\n\nan authored line with trailing space   \n";
    fs::write(&path, text).unwrap();
    let warnings = nask_core::warning::cheap_warnings(&vault, &path, text);
    assert!(
        warnings
            .iter()
            .all(|warning| warning.rule != "SCHEMA" && warning.rule != "SECTIONS"),
        "a registered raw file has no schema or section contract to violate: {warnings:?}"
    );
    assert!(
        warnings.iter().any(|warning| warning.rule == "MD009"),
        "the authored Comments line is content, so its finding is visible: {warnings:?}"
    );

    let article = vault.root.join("ARTICLE.md");
    fs::write(&article, text).unwrap();
    let warnings = nask_core::warning::cheap_warnings(&vault, &article, text);
    assert!(
        warnings
            .iter()
            .any(|warning| warning.rule == "SCHEMA" && warning.message.contains("owner")),
        "the declared type's mandatory field is reported from the derived view: {warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .any(|warning| warning.rule == "SECTIONS" && warning.message.contains("Summary")),
        "the declared type's required section is reported from the derived view: {warnings:?}"
    );

    let notes = vault.root.join("NOTES.md");
    fs::write(&notes, text).unwrap();
    let warnings = nask_core::warning::cheap_warnings(&vault, &notes, text);
    assert!(
        warnings
            .iter()
            .any(|warning| warning.rule == "SCHEMA" && warning.message.contains("title")),
        "the unregistered neighbour still reports the missing mandatory title: {warnings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}
