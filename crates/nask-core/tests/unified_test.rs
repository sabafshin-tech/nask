// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The unified read/edit surface over doc, issue, archived, and plain
//! Markdown targets.
//!
//! Contract under test:
//! - [`unified::read`] resolves any target reference (doc id/stem/path,
//!   issue id, archived id, plain path) and returns the numbered read
//!   surface with its version token (the `Snapshot::numbered_read`
//!   contract, decorated with the target kind and identity).
//! - [`unified::edit`] applies a versioned batch through the protected
//!   range machinery and can dry-run without writing.
//! - [`unified::line_edit`] converts context-anchored line edits
//!   (anchor/line syntax) into protected-range-aware operations that
//!   cannot touch managed History entries or managed frontmatter
//!   fields.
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

use nask_core::target::TargetKind;
use nask_core::unified::{
    self, CommentOp, LineEditOp, ReadView, ReadViewOptions, ReadViewResult, UnifiedEditError,
    UnifiedEditOp, UnifiedReadOptions,
};
use nask_core::vault::Vault;

fn temp_vault(name: &str) -> Vault {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-unified-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let vault = Vault::init(&root, "NASK").expect("vault init");
    nask_core::test_support::set_vault_author(&root, "unified-tester")
        .expect("pin the scratch vault author");
    vault
}

fn write_doc(vault: &Vault, stem: &str, text: &str) -> PathBuf {
    let path = vault.docs_dir().join(format!("{stem}.md"));
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, text).unwrap();
    path
}

/// A schema-conformant doc (type `doc` requires Summary/Context/Details/
/// Related sections) with an editable body and a managed History tail
/// (30 lines, full-document coordinates):
///
/// ```text
///  1: ---
///  2: id: NASK-aaaaaa
///  3: type: doc
///  4: title: Example
///  5: created: now
///  6: updated: now
///  7: owner: alice
///  8: ---
///  9: (blank)
/// 10: # Example
/// 11: (blank)
/// 12: ## Details
/// 13: (blank)
/// 14: body
/// 15: (blank)
/// 16: ## Summary
/// 17: (blank)
/// 18: summary
/// 19: (blank)
/// 20: ## Context
/// 21: (blank)
/// 22: context
/// 23: (blank)
/// 24: ## Related
/// 25: (blank)
/// 26: related
/// 27: (blank)
/// 28: ## History
/// 29: (blank)
/// 30: - 2026-08-01T10:00:00Z created
/// ```
fn doc_text() -> String {
    "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Example\n\n## Details\n\nbody\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Related\n\nrelated\n\n## History\n\n- 2026-08-01T10:00:00Z created\n".to_string()
}

#[test]
fn unified_read_resolves_doc_issue_plain_and_archived_targets() {
    let vault = temp_vault("read-targets");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let doc_path = write_doc(&vault, "example", &doc_text());

    // Imported doc by stem.
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("doc read");
    assert_eq!(read.target, TargetKind::ImportedDoc);
    assert_eq!(read.id.as_deref(), Some("NASK-aaaaaa"));
    assert!(read.version.starts_with("sha256:"));
    assert_eq!(
        read.lines.len(),
        18,
        "default read hides the managed tail and managed frontmatter fields"
    );
    assert_eq!(
        read.path,
        std::path::PathBuf::from(nask_core::graph::vault_relative_path(&vault, &doc_path))
    );

    // Plain Markdown by path: no identity, no hidden lines.
    let plain = write_doc(&vault, "plain-note", "# Plain\n\nbody\n");
    let read = unified::read(&vault, "docs/plain-note.md", UnifiedReadOptions::default())
        .expect("plain read");
    assert_eq!(read.target, TargetKind::PlainMarkdown);
    assert_eq!(read.id, None);
    assert_eq!(read.lines.len(), 3, "plain markdown shows everything");
    assert_eq!(
        read.path,
        std::path::PathBuf::from(nask_core::graph::vault_relative_path(&vault, &plain))
    );

    // Issue by id.
    let issue = create_issue(&vault, "issue-one");
    let read = unified::read(
        &vault,
        &issue.id,
        UnifiedReadOptions {
            all: true,
            ..UnifiedReadOptions::default()
        },
    )
    .expect("issue read");
    assert_eq!(read.target, TargetKind::LiveIssue);
    assert_eq!(read.id.as_deref(), Some(issue.id.as_str()));

    // Archived issue: the id resolves through the archive.
    let archived = archive_an_issue(&vault, &issue.id);
    let read = unified::read(
        &vault,
        &archived,
        UnifiedReadOptions {
            all: true,
            ..UnifiedReadOptions::default()
        },
    )
    .expect("archived read");
    assert_eq!(read.target, TargetKind::ArchivedIssue);
    assert_eq!(read.id.as_deref(), Some(archived.as_str()));
}

#[test]
fn unified_edit_applies_versioned_batch_and_dry_run_does_not_write() {
    let vault = temp_vault("edit-batch");
    write_doc(&vault, "example", &doc_text());

    let before = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let version = read.version.clone();

    // Dry-run: the batch is validated but nothing is written.
    let op = UnifiedEditOp::update_lines(14, 14, "changed body".to_string());
    let dry = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: version.clone(),
            operations: vec![op.clone()],
            dry_run: true,
            include_text: true,
        },
    )
    .expect("dry run");
    assert!(dry.changed);
    assert_eq!(
        fs::read_to_string(vault.docs_dir().join("example.md")).unwrap(),
        before
    );

    // Real application persists the change (with the canonical write
    // path refreshing the doc).
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version,
            operations: vec![op],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("applied");
    assert!(applied.changed);
    let after = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(after.contains("changed body"), "{after}");
    assert_ne!(after, before);
}

#[test]
fn unified_edit_dry_run_reports_the_pre_edit_snapshot_token() {
    // A simulated coordinate splice reports the pre-edit snapshot token
    // (never a minted candidate hash) and leaves the file byte-identical.
    let vault = temp_vault("dry-run-version");
    let path = write_doc(&vault, "example", &doc_text());
    let before = fs::read_to_string(&path).unwrap();
    let version = read_doc_version(&vault, "example");
    let result = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: version.clone(),
            operations: vec![UnifiedEditOp::update_lines(14, 14, "planned".to_string())],
            dry_run: true,
            include_text: true,
        },
    )
    .expect("dry-run splice");
    assert!(result.dry_run);
    assert!(result.changed);
    assert_eq!(
        result.version, version,
        "the simulated version is the pre-edit snapshot token"
    );
    assert_eq!(
        result.ops,
        vec![nask_core::edit_batch::OpVerdict::pass(
            0,
            nask_core::edit_batch::EditKind::Update
        )]
    );
    assert!(
        result
            .text
            .as_deref()
            .is_some_and(|text| text.contains("planned"))
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn unified_edit_dry_run_rejection_keeps_per_op_verdicts() {
    // A dry-run validation failure keeps the one per-op rejection
    // envelope (never a flattened whole-batch error): one verdict per
    // input op, the pre-edit snapshot token, and zero bytes written.
    let vault = temp_vault("dry-run-rejection");
    let path = write_doc(&vault, "example", &doc_text());
    let before = fs::read_to_string(&path).unwrap();
    let version = read_doc_version(&vault, "example");
    let error = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: version.clone(),
            operations: vec![
                UnifiedEditOp::update_lines(14, 14, "planned".to_string()),
                UnifiedEditOp::delete_lines(9999, 9999),
            ],
            dry_run: true,
            include_text: false,
        },
    )
    .expect_err("an out-of-range dry run rejects");
    let UnifiedEditError::Rejected(rejection) = error else {
        panic!("dry-run validation rejection must keep the per-op envelope, got {error:?}");
    };
    assert!(!rejection.applied);
    assert_eq!(rejection.ops.len(), 2, "{:?}", rejection.ops);
    assert!(rejection.ops[0].ok, "{:?}", rejection.ops);
    assert!(!rejection.ops[1].ok, "{:?}", rejection.ops);
    assert_eq!(
        rejection.version.as_deref(),
        Some(version.as_str()),
        "the rejection carries the pre-edit snapshot token"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn unified_line_edit_roundtrip_preserves_protection() {
    let vault = temp_vault("line-edit");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let version = read.version.clone();

    // Insert after the anchor line "body".
    let op = LineEditOp::insert_after(Some("body".to_string()), None, "mid");
    let applied = unified::line_edit(&vault, "example", &version, &[op]).expect("line edit");
    assert!(applied.changed);
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(text.contains("body\nmid"), "{text}");

    // The same anchor/line syntax must NOT reach into the managed
    // History tail. Resolve the History entry's current line from an
    // `--all` re-read (the write appended a history entry, so the line
    // number is dynamic) and target it by line number.
    let read2 = unified::read(
        &vault,
        "example",
        UnifiedReadOptions {
            all: true,
            ..UnifiedReadOptions::default()
        },
    )
    .expect("re-read with all");
    let v2 = read2.version.clone();
    let history_line = read2
        .lines
        .iter()
        .find(|line| line.text.starts_with("- 2026-08-01T10:00:00Z"))
        .map(|line| line.number)
        .expect("history entry visible with --all");
    let bad = LineEditOp::replace(None, Some(history_line), "HACKED");
    let err = unified::line_edit(&vault, "example", &v2, &[bad]).unwrap_err();
    assert!(
        err.to_string().contains("protected"),
        "managed History line must be protected: {err}"
    );
    // and the file is untouched.
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(!text.contains("HACKED"), "{text}");
    assert!(text.contains("2026-08-01T10:00:00Z created"));
}

#[test]
fn unified_line_edit_with_op_rejects_stale_caller_snapshot() {
    let vault = temp_vault("line-edit-stale-helper");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");

    fs::write(
        vault.docs_dir().join("example.md"),
        doc_text().replace("body", "changed outside caller snapshot"),
    )
    .unwrap();

    let op = LineEditOp::replace(Some("changed outside".to_string()), None, "replacement");
    let err = unified::line_edit_with_op(&vault, "example", &read.version, op).unwrap_err();
    assert!(err.to_string().contains("stale"), "{err}");
    assert!(
        fs::read_to_string(vault.docs_dir().join("example.md"))
            .unwrap()
            .contains("changed outside caller snapshot")
    );
    assert!(
        !fs::read_to_string(vault.docs_dir().join("example.md"))
            .unwrap()
            .contains("replacement")
    );
}

#[test]
fn unified_line_edit_resolves_whitespace_tier_with_verify_findings() {
    let vault = temp_vault("line-tolerant-ws");
    // A plain markdown target (no import): the tolerate tiers are for
    // prose/code-like fallback content. Two lines carry multiple
    // consecutive spaces (MD064 findings); the tolerant edit replaces
    // only the anchor line, leaving the other finding in place — so the
    // HEJ-Robust `verify` re-lint of the result returns that finding.
    write_doc(
        &vault,
        "notes",
        "# Notes\n\nintro  line   with   spacing\n\nkeep  spaced   line\n",
    );
    let read = unified::read(&vault, "docs/notes.md", UnifiedReadOptions::default()).expect("read");
    assert_eq!(read.target, TargetKind::PlainMarkdown);

    // The anchor drifts from the stored line only in interior
    // whitespace: the tolerant cascade resolves the whitespace tier.
    let op = LineEditOp::replace(
        Some("intro line with spacing".to_string()),
        None,
        "intro fixed",
    );
    let applied =
        unified::line_edit(&vault, "docs/notes.md", &read.version, &[op]).expect("line edit");
    assert!(
        applied.changed,
        "the tolerant edit must apply, not fail on anchor drift"
    );
    assert_eq!(
        applied.match_kind,
        nask_core::line_edit::MatchKind::Whitespace
    );
    assert!(
        applied.similarity.is_none(),
        "whitespace match carries no similarity score"
    );
    assert!(
        applied.verify_hint.is_some(),
        "tolerant match carries the verification hint"
    );
    // HEJ-Robust: a tolerant apply returns deterministic re-parse/lint
    // findings (the `verify` field), not just a confidence score. The
    // surviving `keep  spaced   line` finding is the evidence.
    assert!(
        !applied.verify.is_empty(),
        "verify findings must be present after a tolerant apply"
    );
    assert!(
        applied.verify.iter().any(|finding| finding.rule == "MD064"),
        "the surviving MD064 finding is surfaced: {:?}",
        applied.verify
    );
    let text = fs::read_to_string(vault.docs_dir().join("notes.md")).unwrap();
    assert!(text.contains("intro fixed"), "{text}");
}

#[test]
fn unified_line_edit_resolves_similarity_tier_with_score_and_verify_findings() {
    let vault = temp_vault("line-tolerant-sim");
    // Plain markdown target; the code line is the similarity anchor, and
    // a second line carries a surviving MD064 finding so the HEJ-Robust
    // `verify` re-lint of the result is non-empty.
    write_doc(
        &vault,
        "notes",
        "# Notes\n\npub fn compute_value(source: &str) -> u64 {\n\nkeep  spaced   line\n",
    );
    let read = unified::read(&vault, "docs/notes.md", UnifiedReadOptions::default()).expect("read");

    // One character drifted: similarity close to 1.0, above 0.95.
    let op = LineEditOp::replace(
        Some("pub fn compute_value(source: &str) -> u65 {".to_string()),
        None,
        "pub fn compute_value(source: &str) -> u64 {",
    );
    let applied =
        unified::line_edit(&vault, "docs/notes.md", &read.version, &[op]).expect("line edit");
    assert_eq!(
        applied.match_kind,
        nask_core::line_edit::MatchKind::Similarity
    );
    let score = applied.similarity.expect("similarity score");
    assert!(
        (0.95..=1.0).contains(&score),
        "similarity score at threshold: {score}"
    );
    assert!(
        applied.verify_hint.is_some(),
        "similarity match carries the verification hint"
    );
    assert!(
        !applied.verify.is_empty(),
        "verify findings must be present after a similarity apply"
    );
    let text = fs::read_to_string(vault.docs_dir().join("notes.md")).unwrap();
    assert!(
        text.contains("pub fn compute_value(source: &str) -> u64 {"),
        "{text}"
    );
}

#[test]
fn unified_line_edit_exact_match_carries_no_confidence_fields() {
    let vault = temp_vault("line-exact-flags");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");

    let op = LineEditOp::replace(Some("body".to_string()), None, "replaced");
    let applied = unified::line_edit(&vault, "example", &read.version, &[op]).expect("line edit");
    assert_eq!(applied.match_kind, nask_core::line_edit::MatchKind::Exact);
    assert!(applied.similarity.is_none());
    assert!(applied.verify_hint.is_none());
    assert!(
        applied.verify.is_empty(),
        "exact apply carries no verify findings"
    );
}

#[test]
fn unified_line_edit_rejects_stale_version_before_missing_anchor() {
    let vault = temp_vault("line-edit-stale-anchor");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let current_text = doc_text().replace("body", "changed outside caller snapshot");
    let current_version = nask_core::edit_batch::version_for(&current_text);
    fs::write(vault.docs_dir().join("example.md"), &current_text).unwrap();

    let op = LineEditOp::replace(Some("body".to_string()), None, "replacement");
    let err = unified::line_edit(&vault, "example", &read.version, &[op]).unwrap_err();
    // Staleness is diagnosed per operation with a re-read suggestion;
    // the anchor is not resolved (the version gate fires first), so no
    // anchor noise appears.
    let UnifiedEditError::Rejected(rejection) = err else {
        panic!("expected a structured rejection for the stale line edit");
    };
    assert_eq!(rejection.ops.len(), 1);
    assert!(!rejection.ops[0].ok);
    let reason = rejection.ops[0].reason.as_deref().expect("stale reason");
    assert!(reason.contains("stale"), "{reason}");
    assert!(reason.contains(&current_version), "{reason}");
    assert!(
        rejection.ops[0]
            .suggestion
            .as_deref()
            .is_some_and(|hint| hint.contains("re-read")),
        "{rejection:?}"
    );
    assert!(
        !rejection.ops[0]
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("matches no line")),
        "the anchor must not be resolved on a stale token"
    );
    assert!(
        fs::read_to_string(vault.docs_dir().join("example.md"))
            .unwrap()
            .contains("changed outside caller snapshot")
    );
}

#[test]
fn unified_line_edit_empty_edits_with_stale_token_reports_precondition_failed() {
    // An empty edits vec cannot attribute staleness to any operation;
    // the error must fall back to the typed whole-batch precondition
    // failure instead of a nonsensical "batch rejected: 0 of 0
    // operation(s) failed" rejection.
    let vault = temp_vault("line-edit-empty-stale");
    write_doc(&vault, "example", &doc_text());
    let err = unified::line_edit(&vault, "example", "sha256:stale", &[]).unwrap_err();
    match err {
        UnifiedEditError::Precondition(nask_core::mutation::PreconditionError::Failed {
            sent,
            current,
            ..
        }) => {
            assert_eq!(sent, "sha256:stale");
            assert!(current.starts_with("sha256:"), "{current}");
        }
        other => {
            panic!("expected the failed precondition for the empty stale batch, got {other:?}")
        }
    }
}

#[test]
fn unified_line_edit_resolves_anchor_ambiguity_loudly() {
    let vault = temp_vault("line-ambiguity");
    write_doc(
        &vault,
        "example",
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\n---\n\n# Example\n\n## Notes\n\nnote one\n\nnote two\n",
    );
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let op = LineEditOp::remove(Some("note".to_string()), None);
    let err = unified::line_edit(&vault, "example", &read.version, &[op]).unwrap_err();
    // The ambiguity is diagnosed on the op's verdict with the candidate
    // line numbers and content, plus a disambiguation hint.
    assert!(err.to_string().contains("ambiguous anchor"), "{err}");
    assert!(err.to_string().contains("note one"), "{err}");
    assert!(err.to_string().contains("note two"), "{err}");
    assert!(err.to_string().contains("disambiguate"), "{err}");
}

#[test]
fn ambiguous_verdict_recovery_does_not_duplicate_the_candidate_list() {
    // The reason half lists the candidates once — "(candidates: …)".
    // The recovery half carries ONLY the disambiguation hint; appending
    // the list again renders every candidate twice in one verdict.
    let vault = temp_vault("line-ambiguity-no-dup");
    write_doc(
        &vault,
        "example",
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\n---\n\n# Example\n\n## Notes\n\nnote one\n\nnote two\n",
    );
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let op = LineEditOp::remove(Some("note".to_string()), None);
    let err = unified::line_edit(&vault, "example", &read.version, &[op]).unwrap_err();
    let UnifiedEditError::Rejected(rejection) = err else {
        panic!("expected a structured rejection for the ambiguous anchor");
    };
    let verdict = &rejection.ops[0];
    assert!(!verdict.ok);
    let reason = verdict.reason.as_deref().expect("reason half");
    assert!(
        reason.contains("(candidates: "),
        "candidates listed once: {reason}"
    );
    let suggestion = verdict.suggestion.as_deref().expect("recovery half");
    assert_eq!(
        suggestion,
        nask_core::line_edit::AMBIGUOUS_NEXT_ACTION,
        "the recovery half must be the bare hint — candidates render exactly once"
    );
}

#[test]
fn anchor_miss_verdict_suggestion_carries_closest_lines_and_next_action() {
    // The failing op's verdict suggestion embeds the scored closest
    // lines and the --line N recovery action. The verdict SHAPE stays
    // unchanged — only the text gains candidates.
    let vault = temp_vault("line-miss-suggestions");
    write_doc(
        &vault,
        "example",
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\n---\n\n# Example\n\n## Notes\n\nbravo line\n",
    );
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let op = LineEditOp::remove(Some("brvo line".to_string()), None);
    let err = unified::line_edit(&vault, "example", &read.version, &[op]).unwrap_err();
    let UnifiedEditError::Rejected(rejection) = err else {
        panic!("expected a structured rejection for the anchor miss");
    };
    assert!(!rejection.applied);
    assert_eq!(rejection.ops.len(), 1);
    let verdict = &rejection.ops[0];
    assert!(!verdict.ok);
    let reason = verdict.reason.as_deref().expect("reason");
    assert!(reason.contains("matches no line"), "{reason}");
    let suggestion = verdict.suggestion.as_deref().expect("recovery suggestion");
    assert!(suggestion.contains("closest:"), "{suggestion}");
    assert!(
        suggestion.contains("line 11"),
        "numbered candidate: {suggestion}"
    );
    assert!(
        suggestion.contains("similarity"),
        "score surfaced: {suggestion}"
    );
    assert!(
        suggestion.contains("pass --line N"),
        "next action present: {suggestion}"
    );
    // Nothing was written.
    assert!(
        fs::read_to_string(vault.docs_dir().join("example.md"))
            .unwrap()
            .contains("bravo line")
    );
}

#[test]
fn unified_stale_version_is_loud() {
    let vault = temp_vault("stale");
    write_doc(&vault, "example", &doc_text());
    // Use a wildly wrong version.
    let op = UnifiedEditOp::update_lines(14, 14, "x".to_string());
    let err = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: "sha256:0000".to_string(),
            operations: vec![op],
            dry_run: false,
            include_text: true,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("stale"), "{err}");
    // The stale rejection is typed — the whole-batch `Precondition`
    // outcome through the ONE policy seam (the class-mandatory splice
    // surface), carrying the sent/current tokens and the named recovery
    // call; the rejection envelope the transports render stamps the
    // pre-edit snapshot version on it.
    let UnifiedEditError::Precondition(precondition) = err else {
        panic!("expected the typed precondition, got {err:?}");
    };
    assert_eq!(precondition.class(), "precondition_failed");
    assert_eq!(precondition.sent(), Some("sha256:0000"));
    assert_eq!(precondition.recovery().read, "read");
}

/// A batch with a malformed op (range and section together) is rejected
/// with per-operation verdicts where every surviving op is still fully
/// classified against the snapshot coordinates — here op 2 hits a
/// protected managed section in the same report.
#[test]
fn unified_edit_classifies_shape_errors_per_operation() {
    let vault = temp_vault("verdict-shape");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let before = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();

    let malformed = UnifiedEditOp {
        kind: nask_core::unified::UnifiedEditKind::Update,
        text: "x".to_string(),
        range: Some((14, 14)),
        section: Some(vec!["Example".to_string(), "Details".to_string()]),
    };
    let err = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: read.version.clone(),
            operations: vec![
                UnifiedEditOp::update_lines(14, 14, "changed body".to_string()),
                malformed,
                // Line 28 is the managed `## History` heading.
                UnifiedEditOp::update_lines(28, 28, "HACKED".to_string()),
            ],
            dry_run: false,
            include_text: true,
        },
    )
    .unwrap_err();
    let UnifiedEditError::Rejected(rejection) = err else {
        panic!("expected a structured rejection");
    };
    let ops = &rejection.ops;
    assert_eq!(ops.len(), 3, "one verdict per input operation");
    assert!(ops[0].ok, "the valid op is classified against coordinates");
    assert!(!ops[1].ok, "the malformed op fails its own verdict");
    let reason = ops[1].reason.as_deref().expect("shape failure reason");
    assert!(
        reason.contains("range") && reason.contains("section"),
        "reason names both contradictory selectors: {reason}"
    );
    assert!(
        !ops[2].ok,
        "the protected hit is diagnosed in the same report"
    );
    let protected_reason = ops[2].reason.as_deref().expect("protected reason");
    assert!(protected_reason.contains("protected"), "{protected_reason}");
    // Nothing was written.
    assert_eq!(
        fs::read_to_string(vault.docs_dir().join("example.md")).unwrap(),
        before,
        "a failed batch writes zero bytes"
    );
    // Serializable, documented shape: pass verdicts omit empty fields.
    let json = serde_json::to_value(&rejection).expect("rejection serializes");
    assert_eq!(json["applied"], serde_json::json!(false));
    assert_eq!(json["ops"][0]["op"], 0);
    assert_eq!(json["ops"][0]["ok"], serde_json::json!(true));
    assert!(json["ops"][0].get("reason").is_none(), "{json}");
    assert!(json["ops"][1].get("suggestion").is_some(), "{json}");
}

/// Anchor misses are diagnosed per operation through the legacy line
/// seam too.
#[test]
fn unified_line_edit_classifies_anchor_failures_per_operation() {
    let vault = temp_vault("anchor-verdicts");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");

    let edits = vec![
        LineEditOp::replace(Some("body".to_string()), None, "replaced"),
        LineEditOp::replace(Some("zzz-no-such-anchor".to_string()), None, "never"),
    ];
    let err = unified::line_edit(&vault, "example", &read.version, &edits).unwrap_err();
    let UnifiedEditError::Rejected(rejection) = err else {
        panic!("expected a structured rejection for the mixed anchor batch");
    };
    assert_eq!(rejection.ops.len(), 2);
    assert!(rejection.ops[0].ok, "the resolvable anchor passes");
    assert!(
        !rejection.ops[1].ok,
        "the anchor miss fails its own verdict"
    );
    let reason = rejection.ops[1].reason.as_deref().expect("anchor reason");
    assert!(
        reason.contains("zzz-no-such-anchor"),
        "reason names the missing anchor: {reason}"
    );
    assert!(
        !fs::read_to_string(vault.docs_dir().join("example.md"))
            .unwrap()
            .contains("replaced"),
        "a failed batch writes zero bytes"
    );
}

fn create_issue(vault: &Vault, title: &str) -> nask_core::issue::Issue {
    nask_core::issue::create_issue(vault, title, None).expect("create issue")
}

fn archive_an_issue(vault: &Vault, id: &str) -> String {
    let mut issue = nask_core::issue::read_issue(vault, id).expect("read issue");
    issue
        .close("archived for test", "2026-08-04T10:00:00Z", false)
        .expect("close issue");
    // The canonical close-write path compacts closed issues into
    // `issues/.archive/closed.jsonl` and removes the markdown file —
    // leaving the id resolvable only through the archive.
    nask_core::issue::write_issue(vault, &issue).expect("write closed issue");
    id.to_string()
}

#[test]
fn unified_read_supports_ranges_and_all_flag() {
    let vault = temp_vault("read-range-all");
    write_doc(&vault, "example", &doc_text());

    // A range slices in full-document coordinates and disables the cap.
    let read = unified::read(
        &vault,
        "example",
        UnifiedReadOptions {
            range: Some((12, 14)),
            ..UnifiedReadOptions::default()
        },
    )
    .expect("ranged read");
    assert_eq!(read.range, Some((12, 14)));
    assert_eq!(read.lines.len(), 3, "range slice");
    assert!(
        read.lines
            .iter()
            .all(|line| (12..=14).contains(&line.number)),
        "range contains the requested lines"
    );

    // `all` reveals the hidden managed History tail and managed
    // frontmatter fields, each flagged protected.
    let all = unified::read(
        &vault,
        "example",
        UnifiedReadOptions {
            all: true,
            ..UnifiedReadOptions::default()
        },
    )
    .expect("all read");
    assert_eq!(all.lines.len(), 30, "all reveals every line");
    let history_entry = all
        .lines
        .iter()
        .find(|line| line.text.starts_with("- 2026-08-01T10:00:00Z"))
        .expect("history entry revealed");
    assert!(history_entry.protected, "history entry is protected");
    let id_field = all
        .lines
        .iter()
        .find(|line| line.text.starts_with("id: NASK-aaaaaa"))
        .expect("managed id field revealed");
    assert!(id_field.protected, "managed field is protected");
}

#[test]
fn unified_edit_supports_section_selector_sugar() {
    let vault = temp_vault("section-selector");
    write_doc(&vault, "example", &doc_text());

    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    // A section selector replaces the section range (heading included,
    // up to the next same-or-higher heading), so the payload must carry
    // the heading line and the trailing separator blank.
    let op = UnifiedEditOp::section(
        vec!["Example".to_string(), "Summary".to_string()],
        "## Summary\n\nnew summary\n\n".to_string(),
    );
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: read.version.clone(),
            operations: vec![op],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("section edit");
    assert!(applied.changed);
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(text.contains("new summary"), "{text}");
    assert!(text.contains("## Summary"), "{text}");
}

#[test]
fn unified_edit_rejects_section_selector_into_managed_section() {
    let vault = temp_vault("section-protected");
    write_doc(&vault, "example", &doc_text());

    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let op = UnifiedEditOp::section(
        vec!["Example".to_string(), "History".to_string()],
        "HACKED".to_string(),
    );
    let err = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: read.version.clone(),
            operations: vec![op],
            dry_run: false,
            include_text: true,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("protected"), "{err}");
    assert!(
        !fs::read_to_string(vault.docs_dir().join("example.md"))
            .unwrap()
            .contains("HACKED")
    );
}

#[test]
fn unified_edit_plain_markdown_target_roundtrips() {
    let vault = temp_vault("plain-edit");
    write_doc(&vault, "plain-note", "# Plain\n\nold body\n");

    let read = unified::read(&vault, "docs/plain-note.md", UnifiedReadOptions::default())
        .expect("plain read");
    assert_eq!(read.target, TargetKind::PlainMarkdown);
    let op = UnifiedEditOp::update_lines(3, 3, "new body".to_string());
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "docs/plain-note.md".to_string(),
            version: read.version.clone(),
            operations: vec![op],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("plain edit");
    assert!(applied.changed);
    assert_eq!(
        fs::read_to_string(vault.docs_dir().join("plain-note.md")).unwrap(),
        "# Plain\n\nnew body\n"
    );
}

#[test]
fn unified_read_and_edit_json_shapes_are_stable() {
    let vault = temp_vault("json-shape");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let json = serde_json::to_value(&read).expect("read serializes");
    // The flattened shape: target kind + the numbered-read fields; the
    // constant mode and duplicate metrics are omitted, as is an absent
    // range.
    assert_eq!(json["target"], "doc");
    assert!(json.get("mode").is_none());
    assert!(json.get("metrics").is_none());
    assert!(json.get("range").is_none());
    assert_eq!(json["id"], "NASK-aaaaaa");
    assert!(json["version"].is_string());
    assert!(json["lines"].is_array());

    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: read.version.clone(),
            operations: vec![UnifiedEditOp::update_lines(14, 14, "changed body")],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("edit");
    let result_json = serde_json::to_value(&applied).expect("result serializes");
    assert_eq!(result_json["target"], "doc");
    // `operation_count`/`kinds` duplicate the non-empty ops array and are
    // omitted; default-valued flags are omitted as well.
    assert!(result_json.get("kinds").is_none());
    assert!(result_json.get("operation_count").is_none());
    assert!(result_json.get("dry_run").is_none());
    assert!(result_json["text"].as_str().is_some());
    // The success shape carries per-operation pass verdicts.
    assert_eq!(
        result_json["ops"],
        serde_json::json!([{ "op": 0, "kind": "Update", "ok": true }])
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "one read-edit flow exercises the full payload shape; splitting would duplicate the setup"
)]
#[test]
fn read_and_edit_payloads_prune_default_fields() {
    let vault = temp_vault("pruned-shape");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let read_json = serde_json::to_value(&read).expect("read serializes");
    assert!(
        read_json.get("metrics").is_none(),
        "full read drops metrics"
    );
    assert!(
        read_json.get("mode").is_none(),
        "full read drops the constant mode"
    );
    assert!(
        read_json.get("range").is_none(),
        "absent range is omitted: {read_json}"
    );
    let map = read_json["map"].as_array().expect("map array");
    let history = map
        .iter()
        .find(|entry| entry["path"] == serde_json::json!(["Example", "History"]))
        .expect("History section entry");
    assert_eq!(history["protected"], true);
    assert!(history.get("links").is_none(), "empty links are omitted");
    let details = map
        .iter()
        .find(|entry| entry["path"] == serde_json::json!(["Example", "Details"]))
        .expect("Details section entry");
    assert!(
        details.get("protected").is_none(),
        "false protected is omitted"
    );
    assert!(details.get("links").is_none(), "empty links are omitted");

    let ranged = unified::read(
        &vault,
        "example",
        UnifiedReadOptions {
            range: Some((1, 5)),
            ..UnifiedReadOptions::default()
        },
    )
    .expect("ranged read");
    let ranged_json = serde_json::to_value(&ranged).expect("ranged serializes");
    assert_eq!(ranged_json["range"], serde_json::json!([1, 5]));

    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: read.version.clone(),
            operations: vec![UnifiedEditOp::update_lines(14, 14, "changed body")],
            dry_run: false,
            include_text: false,
        },
    )
    .expect("edit");
    let result_json = serde_json::to_value(&applied).expect("result serializes");
    assert_eq!(result_json["target"], "doc");
    assert_eq!(result_json["changed"], true);
    assert_eq!(result_json["text_omitted"], true);
    assert!(result_json.get("text").is_none());
    assert!(
        result_json.get("dry_run").is_none(),
        "false dry_run omitted"
    );
    assert!(
        result_json.get("reparse_ok").is_none(),
        "true reparse_ok omitted"
    );
    assert!(
        result_json.get("match_kind").is_none(),
        "exact match_kind omitted"
    );
    assert!(result_json.get("new_lint_findings").is_none());
    assert!(result_json.get("links_resolved").is_none());
    assert!(result_json.get("links_broken").is_none());
    assert!(result_json.get("links_verified").is_none());
    assert!(result_json.get("operation_count").is_none());
    assert!(result_json.get("kinds").is_none());
    assert!(result_json.get("elements").is_none());
    assert_eq!(
        result_json["ops"],
        serde_json::json!([{ "op": 0, "kind": "Update", "ok": true }])
    );

    let echoed = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: applied.version,
            operations: vec![UnifiedEditOp::update_lines(14, 14, "changed again")],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("echo edit");
    let echoed_json = serde_json::to_value(&echoed).expect("echo serializes");
    assert!(
        echoed_json["text"]
            .as_str()
            .is_some_and(|text| text.contains("changed again"))
    );
    assert!(
        echoed_json.get("text_omitted").is_none(),
        "false text_omitted omitted"
    );

    let dry = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: echoed.version,
            operations: vec![UnifiedEditOp::update_lines(14, 14, "dry candidate")],
            dry_run: true,
            include_text: false,
        },
    )
    .expect("dry run");
    let dry_json = serde_json::to_value(&dry).expect("dry serializes");
    assert_eq!(dry_json["dry_run"], true);
    assert!(dry_json.get("text").is_none());
    assert_eq!(dry_json["text_omitted"], true);
}

#[expect(
    clippy::too_many_lines,
    reason = "one audit covers every shared result DTO's default omissions"
)]
#[test]
fn result_dto_defaults_are_omitted_and_non_defaults_stay() {
    use nask_api::{
        ArchiveHydrateResult, ArchiveHydratedIssue, ArchiveInfo, ArchiveInspectResult,
        ArchiveListRow, ArchiveLogStatsResult, ArchiveVerifyFindingResult, ArchiveVerifyResult,
        ConfigCheckResult, ConfigEntryDto, ConfigEnvVarDto, ConfigListResult, ConfigSetResult,
        ConfigWhereResult, DocDetail, DocImportFileResult, DocListResult, DocSummary,
        DoctorCheckDto, DoctorResult, FmtConflictResult, FmtFileResult, FmtResult,
        IssueArchiveResult, IssueSummary, MetaSource, PageInfo, ReindexResult, RollupProgress,
        SubtaskRollup, ValidateResult, VaultInfoResult,
    };
    use nask_core::git_links::LinkedCommit;
    use nask_core::issue::Priority;
    use nask_core::workflow::{EffectiveWorkflow, StatusMachine, TypeMachine};

    let doc = DocSummary {
        id: "NASK-a".to_string(),
        path: "docs/a.md".to_string(),
        doc_type: "doc".to_string(),
        title: "A".to_string(),
        status: None,
        warnings: Vec::new(),
        warnings_count: 0,
        warnings_truncated: false,
    };
    let json = serde_json::to_value(&doc).expect("doc summary");
    assert!(json.get("status").is_none(), "null status omitted: {json}");
    assert_eq!(json["path"], "docs/a.md");
    let mut doc_with_status = doc;
    doc_with_status.status = Some("draft".to_string());
    let json = serde_json::to_value(&doc_with_status).expect("doc summary status");
    assert_eq!(json["status"], "draft");

    let detail = DocDetail {
        id: None,
        path: "docs/a.md".to_string(),
        doc_type: "doc".to_string(),
        title: "A".to_string(),
        status: None,
        body: "body".to_string(),
        comments: Vec::new(),
        source: MetaSource::Frontmatter,
        version: "sha256:x".to_string(),
    };
    let json = serde_json::to_value(&detail).expect("doc detail");
    assert!(json.get("status").is_none(), "null status omitted: {json}");
    let mut detail_with_status = detail;
    detail_with_status.status = Some("draft".to_string());
    let json = serde_json::to_value(&detail_with_status).expect("doc detail status");
    assert_eq!(json["status"], "draft");

    let mut issue = IssueSummary {
        id: "NASK-a".to_string(),
        title: "A".to_string(),
        r#type: "task".to_string(),
        parent: None,
        child_count: 0,
        progress: None,
        status: "open".to_string(),
        priority: Priority::PriorityUnassigned,
        labels: Vec::new(),
        created_at: "t".to_string(),
        updated_at: "t".to_string(),
        subtasks: None,
        version: "sha256:x".to_string(),
        warnings: Vec::new(),
        warnings_count: 0,
        warnings_truncated: false,
    };
    let json = serde_json::to_value(&issue).expect("issue summary");
    for key in ["parent", "progress", "subtasks", "labels", "priority"] {
        assert!(json.get(key).is_none(), "default {key} omitted: {json}");
    }
    assert_eq!(json["version"], "sha256:x");
    issue.parent = Some("NASK-p".to_string());
    issue.labels = vec!["x".to_string()];
    issue.priority = Priority::High;
    let json = serde_json::to_value(&issue).expect("issue summary non-default");
    assert_eq!(json["parent"], "NASK-p");
    assert_eq!(json["labels"], serde_json::json!(["x"]));
    assert_eq!(json["priority"], "High");
    issue.progress = Some(RollupProgress { done: 1, total: 2 });
    issue.subtasks = Some(SubtaskRollup { done: 1, total: 2 });
    let json = serde_json::to_value(&issue).expect("issue summary hierarchy");
    assert_eq!(json["progress"], serde_json::json!({"done": 1, "total": 2}));
    assert_eq!(json["subtasks"], serde_json::json!({"done": 1, "total": 2}));

    let mut import = DocImportFileResult::empty();
    import.path = "docs/a.md".to_string();
    import.outcome = "converted".to_string();
    let json = serde_json::to_value(&import).expect("import row");
    assert!(json.get("added").is_none());
    assert!(json.get("sections_added").is_none());
    import.added = vec!["title".to_string()];
    import.sections_added = vec!["Summary".to_string()];
    let json = serde_json::to_value(&import).expect("import row fields");
    assert_eq!(json["added"], serde_json::json!(["title"]));
    assert_eq!(json["sections_added"], serde_json::json!(["Summary"]));

    let list = DocListResult {
        docs: Vec::new(),
        unimported: Vec::new(),
        errors: Vec::new(),
        page: PageInfo::new(0, 0, 0),
    };
    let json = serde_json::to_value(&list).expect("doc list");
    assert!(json.get("unimported").is_none());
    assert!(json.get("errors").is_none());
    assert!(json.get("docs").is_some());
    assert_eq!(json["limit"], 0);
    assert_eq!(json["offset"], 0);
    assert_eq!(json["total"], 0);

    let archive = IssueArchiveResult {
        archived: vec!["NASK-a".to_string()],
        already_archived: Vec::new(),
        dry_run: false,
    };
    let json = serde_json::to_value(&archive).expect("issue archive");
    assert!(json.get("already_archived").is_none());
    assert!(json.get("dry_run").is_none());
    assert_eq!(json["archived"], serde_json::json!(["NASK-a"]));
    let mut archive_present = archive;
    archive_present.already_archived = vec!["NASK-b".to_string()];
    archive_present.dry_run = true;
    let json = serde_json::to_value(&archive_present).expect("issue archive present");
    assert_eq!(json["already_archived"], serde_json::json!(["NASK-b"]));
    assert_eq!(json["dry_run"], true);

    let hydrate = ArchiveHydrateResult {
        hydrated: vec![ArchiveHydratedIssue {
            id: "NASK-a".to_string(),
            path: "issues/closed/NASK-a.md".to_string(),
            status: "closed".to_string(),
            version: String::new(),
        }],
        already_live: Vec::new(),
        dry_run: false,
    };
    let json = serde_json::to_value(&hydrate).expect("hydrate");
    assert!(json.get("already_live").is_none());
    assert!(json.get("dry_run").is_none());
    assert!(json["hydrated"][0].get("version").is_none());
    let mut hydrate_present = hydrate;
    hydrate_present.already_live = vec!["NASK-b".to_string()];
    hydrate_present.dry_run = true;
    hydrate_present.hydrated[0].version = "sha256:y".to_string();
    let json = serde_json::to_value(&hydrate_present).expect("hydrate present");
    assert_eq!(json["already_live"], serde_json::json!(["NASK-b"]));
    assert_eq!(json["dry_run"], true);
    assert_eq!(json["hydrated"][0]["version"], "sha256:y");

    let row = ArchiveListRow {
        id: "NASK-a".to_string(),
        title: "A".to_string(),
        status: "closed".to_string(),
        project: None,
        updated_at: "t".to_string(),
        log: "closed.jsonl".to_string(),
        snapshots: 0,
        deltas: 0,
        shadowed: false,
    };
    let json = serde_json::to_value(&row).expect("archive row");
    for key in ["project", "snapshots", "deltas", "shadowed"] {
        assert!(json.get(key).is_none(), "default {key} omitted: {json}");
    }
    let mut row_present = row;
    row_present.project = Some("proj".to_string());
    row_present.snapshots = 2;
    row_present.deltas = 1;
    row_present.shadowed = true;
    let json = serde_json::to_value(&row_present).expect("archive row present");
    assert_eq!(json["project"], "proj");
    assert_eq!(json["snapshots"], 2);
    assert_eq!(json["deltas"], 1);
    assert_eq!(json["shadowed"], true);

    let stats = ArchiveLogStatsResult {
        path: "closed.jsonl".to_string(),
        lines: 1,
        bytes: 2,
        ids: 1,
        v2_snapshots: 0,
        snapshots: 1,
        deltas: 0,
        invalid: 0,
        shadowed: 0,
        dirty_ratio: 0.0,
    };
    let json = serde_json::to_value(&stats).expect("stats");
    for key in [
        "v2_snapshots",
        "deltas",
        "invalid",
        "shadowed",
        "dirty_ratio",
    ] {
        assert!(json.get(key).is_none(), "default {key} omitted: {json}");
    }
    assert_eq!(json["snapshots"], 1);
    let mut stats_present = stats;
    stats_present.v2_snapshots = 1;
    stats_present.deltas = 2;
    stats_present.invalid = 3;
    stats_present.shadowed = 4;
    stats_present.dirty_ratio = 0.5;
    let json = serde_json::to_value(&stats_present).expect("stats present");
    assert_eq!(json["v2_snapshots"], 1);
    assert_eq!(json["deltas"], 2);
    assert_eq!(json["invalid"], 3);
    assert_eq!(json["shadowed"], 4);
    assert_eq!(json["dirty_ratio"], 0.5);

    let inspect = ArchiveInspectResult {
        id: "NASK-a".to_string(),
        lines: Vec::new(),
        digest: "sha256:x".to_string(),
        shadowed: false,
        live_path: None,
        linked_commits: Vec::new(),
    };
    let json = serde_json::to_value(&inspect).expect("inspect");
    assert!(json.get("shadowed").is_none());
    assert!(json.get("linked_commits").is_none());
    assert!(json.get("live_path").is_none());
    let mut inspect_present = inspect;
    inspect_present.shadowed = true;
    inspect_present.live_path = Some("issues/open/NASK-a.md".to_string());
    inspect_present.linked_commits = vec![LinkedCommit {
        sha: "abc".to_string(),
        subject: "s".to_string(),
        date: "d".to_string(),
    }];
    let json = serde_json::to_value(&inspect_present).expect("inspect present");
    assert_eq!(json["shadowed"], true);
    assert_eq!(json["live_path"], "issues/open/NASK-a.md");
    assert_eq!(json["linked_commits"][0]["sha"], "abc");

    let verify = ArchiveVerifyResult {
        logs: Vec::new(),
        findings: Vec::new(),
        duplicate_ids: Vec::new(),
        cross_log_ids: Vec::new(),
    };
    let json = serde_json::to_value(&verify).expect("verify");
    for key in ["findings", "duplicate_ids", "cross_log_ids"] {
        assert!(json.get(key).is_none(), "default {key} omitted: {json}");
    }
    let mut verify_present = verify;
    verify_present.findings.push(ArchiveVerifyFindingResult {
        log: "closed.jsonl".to_string(),
        line: 1,
        kind: "hash_mismatch".to_string(),
        id: Some("NASK-a".to_string()),
        detail: "bad".to_string(),
    });
    verify_present.duplicate_ids = vec!["NASK-d".to_string()];
    verify_present.cross_log_ids = vec!["NASK-c".to_string()];
    let json = serde_json::to_value(&verify_present).expect("verify present");
    assert_eq!(json["findings"][0]["kind"], "hash_mismatch");
    assert_eq!(json["duplicate_ids"], serde_json::json!(["NASK-d"]));
    assert_eq!(json["cross_log_ids"], serde_json::json!(["NASK-c"]));

    let entry = ConfigEntryDto {
        key: "index.auto".to_string(),
        domain: "index".to_string(),
        kind: "bool".to_string(),
        strictness: "fatal".to_string(),
        set_ability: "set".to_string(),
        default: None,
        effect: "e".to_string(),
        env: None,
        present: false,
        source: "default".to_string(),
        value: None,
        raw: None,
        dynamic: false,
    };
    let json = serde_json::to_value(&entry).expect("config entry");
    for key in ["default", "env", "value", "raw", "present", "dynamic"] {
        assert!(json.get(key).is_none(), "default {key} omitted: {json}");
    }
    let mut entry_present = entry;
    entry_present.default = Some("true".to_string());
    entry_present.env = Some("NASK_INDEX".to_string());
    entry_present.value = Some("false".to_string());
    entry_present.raw = Some("false".to_string());
    entry_present.present = true;
    entry_present.dynamic = true;
    let json = serde_json::to_value(&entry_present).expect("config entry present");
    assert_eq!(json["default"], "true");
    assert_eq!(json["env"], "NASK_INDEX");
    assert_eq!(json["value"], "false");
    assert_eq!(json["raw"], "false");
    assert_eq!(json["present"], true);
    assert_eq!(json["dynamic"], true);

    let list = ConfigListResult {
        root: "/abs".to_string(),
        file: ".nask/nask.yaml".to_string(),
        version: "sha256:x".to_string(),
        entries: Vec::new(),
        unrecognized: Vec::new(),
    };
    let json = serde_json::to_value(&list).expect("config list");
    assert!(json.get("unrecognized").is_none());
    let mut list_present = list;
    list_present.unrecognized = vec!["x".to_string()];
    let json = serde_json::to_value(&list_present).expect("config list present");
    assert_eq!(json["unrecognized"], serde_json::json!(["x"]));

    let where_is = ConfigWhereResult {
        root: "/abs".to_string(),
        file: ".nask/nask.yaml".to_string(),
        exists: true,
        env: Vec::new(),
        version: "sha256:x".to_string(),
    };
    let json = serde_json::to_value(&where_is).expect("config where");
    assert!(json.get("env").is_none());
    let mut where_present = where_is;
    where_present.env = vec![ConfigEnvVarDto {
        name: "NASK_INDEX".to_string(),
        value: "false".to_string(),
    }];
    let json = serde_json::to_value(&where_present).expect("config where present");
    assert_eq!(json["env"][0]["name"], "NASK_INDEX");
    assert_eq!(json["env"][0]["value"], "false");

    let check = ConfigCheckResult {
        file: ".nask/nask.yaml".to_string(),
        ok: true,
        findings: Vec::new(),
    };
    let json = serde_json::to_value(&check).expect("config check");
    assert!(json.get("findings").is_none());
    assert_eq!(json["ok"], true);
    let mut check_present = check;
    check_present.findings = vec!["bad yaml".to_string()];
    let json = serde_json::to_value(&check_present).expect("config check present");
    assert_eq!(json["findings"], serde_json::json!(["bad yaml"]));

    let set = ConfigSetResult {
        key: "index.auto".to_string(),
        op: "set".to_string(),
        changed: false,
        dry_run: false,
        old: None,
        new: None,
        version: "sha256:x".to_string(),
        path: ".nask/nask.yaml".to_string(),
    };
    let json = serde_json::to_value(&set).expect("config set");
    for key in ["changed", "dry_run", "old", "new"] {
        assert!(json.get(key).is_none(), "default {key} omitted: {json}");
    }
    let mut set_present = set;
    set_present.changed = true;
    set_present.dry_run = true;
    set_present.old = Some("true".to_string());
    set_present.new = Some("false".to_string());
    let json = serde_json::to_value(&set_present).expect("config set present");
    assert_eq!(json["changed"], true);
    assert_eq!(json["dry_run"], true);
    assert_eq!(json["old"], "true");
    assert_eq!(json["new"], "false");

    let mut fmt = FmtResult {
        checked: 1,
        changed: 0,
        unchanged: 1,
        written: 0,
        check: false,
        conflicts: Vec::new(),
        files: vec![FmtFileResult {
            path: "docs/a.md".to_string(),
            changed: false,
            fixed_rules: Vec::new(),
            iterations: 0,
            converged: true,
            wrote: false,
            version: None,
        }],
    };
    let json = serde_json::to_value(&fmt).expect("fmt");
    assert!(json.get("check").is_none());
    assert!(json.get("conflicts").is_none());
    assert!(json["files"][0].get("fixed_rules").is_none());
    assert!(json["files"][0].get("version").is_none());
    fmt.check = true;
    fmt.files[0].fixed_rules = vec!["MD032".to_string()];
    let json = serde_json::to_value(&fmt).expect("fmt present");
    assert_eq!(json["check"], true);
    assert_eq!(
        json["files"][0]["fixed_rules"],
        serde_json::json!(["MD032"])
    );
    let mut conflicted = fmt;
    conflicted.conflicts.push(FmtConflictResult {
        path: "docs/b.md".to_string(),
        reason: "unsafe".to_string(),
    });
    let json = serde_json::to_value(&conflicted).expect("fmt conflict");
    assert_eq!(json["conflicts"][0]["path"], "docs/b.md");

    let reindex = ReindexResult {
        documents: 1,
        duration_ms: 5,
        skipped: Vec::new(),
    };
    let json = serde_json::to_value(&reindex).expect("reindex");
    assert!(json.get("skipped").is_none());
    let mut reindex_present = reindex;
    reindex_present.skipped = vec!["docs/bad.md".to_string()];
    let json = serde_json::to_value(&reindex_present).expect("reindex present");
    assert_eq!(json["skipped"], serde_json::json!(["docs/bad.md"]));

    let validate = ValidateResult {
        validated: 1,
        violations: Vec::new(),
        findings: Vec::new(),
        findings_count: 0,
        findings_truncated: false,
    };
    let json = serde_json::to_value(&validate).expect("validate");
    for key in [
        "violations",
        "findings",
        "findings_count",
        "findings_truncated",
    ] {
        assert!(json.get(key).is_none(), "default {key} omitted: {json}");
    }
    assert_eq!(json["validated"], 1);
    let populated = ValidateResult {
        validated: 1,
        violations: vec!["bad".to_string()],
        findings: Vec::new(),
        findings_count: 0,
        findings_truncated: false,
    };
    let json = serde_json::to_value(&populated).expect("validate violations");
    assert_eq!(json["violations"], serde_json::json!(["bad"]));

    let mut info = VaultInfoResult {
        root: "/abs".to_string(),
        doc_count: 0,
        managed_doc_count: 0,
        issue_count: 0,
        archive: ArchiveInfo {
            markdown_issues: 0,
            records: 0,
            records_by_status: Vec::new(),
            bound_bytes: 5_242_880,
            rotation_enabled: true,
            seal_count: 0,
            residue_count: 0,
            residue_statuses: Vec::new(),
            logs: Vec::new(),
        },
        blocks_mode: "heuristic".to_string(),
        index_auto: true,
        index_stale: false,
        index_hint: None,
        workflow: EffectiveWorkflow::derive(&StatusMachine::default(), &TypeMachine::default()),
    };
    let json = serde_json::to_value(&info).expect("vault info");
    assert!(json.get("index_hint").is_none());
    assert_eq!(json["root"], "/abs");
    assert!(json["workflow"]["status_machine"].is_object());
    assert_eq!(json["archive"]["bound_bytes"], 5_242_880);
    assert!(
        json["archive"].get("residue_statuses").is_none(),
        "empty residue statuses are omitted: {}",
        json["archive"]
    );
    info.index_hint = Some("rebuild".to_string());
    let json = serde_json::to_value(&info).expect("vault info present");
    assert_eq!(json["index_hint"], "rebuild");

    let doctor = DoctorResult {
        healthy: true,
        checks: vec![DoctorCheckDto {
            id: "layout".to_string(),
            status: "ok".to_string(),
            detail: "ok".to_string(),
            fixable: false,
        }],
        repairs: Vec::new(),
    };
    let json = serde_json::to_value(&doctor).expect("doctor");
    assert!(json.get("repairs").is_none());
    assert!(json["checks"][0].get("fixable").is_none());
    assert_eq!(json["healthy"], true);
}

#[test]
fn edit_result_keeps_non_defaults_and_truncated_warning_count() {
    use nask_core::line_edit::MatchKind;
    use nask_core::unified::UnifiedEditResult;
    use nask_core::warning::{Warning, WarningSeverity};

    let mut result = UnifiedEditResult::default_fixture();
    result.text_omitted = true;
    result.reparse_ok = false;
    result.match_kind = MatchKind::Whitespace;
    result.verify_hint = Some("verify the edit");
    result.new_lint_findings = 2;
    result.links_resolved = 1;
    result.links_broken = 3;
    result.links_verified = false;
    result.history_entry = Some("updated".to_string());
    result.dry_run = true;
    result.verify = vec![nask_core::unified::VerifyFinding {
        rule: "MD022".to_string(),
        severity: "warning",
        line: 1,
        column: 1,
        message: "m".to_string(),
    }];
    result.warnings = (0..21)
        .map(|_| Warning::new("MD022", WarningSeverity::Warning, "docs/a.md", 1, 1, "m"))
        .collect();
    result.warnings_count = 25;
    result.warnings_truncated = true;
    let json = serde_json::to_value(&result).expect("non-default edit result");
    assert_eq!(json["text_omitted"], true);
    assert_eq!(json["dry_run"], true);
    assert_eq!(json["reparse_ok"], false);
    assert_eq!(json["match_kind"], "whitespace");
    assert_eq!(json["verify_hint"], "verify the edit");
    assert_eq!(json["new_lint_findings"], 2);
    assert_eq!(json["links_resolved"], 1);
    assert_eq!(json["links_broken"], 3);
    assert_eq!(json["links_verified"], false);
    assert_eq!(json["history_entry"], "updated");
    assert_eq!(json["verify"].as_array().map(Vec::len), Some(1));
    assert_eq!(json["warnings_count"], 25);
    assert_eq!(json["warnings_truncated"], true);
    assert_eq!(json["warnings"].as_array().map(Vec::len), Some(21));
    assert_eq!(json["warnings"][0]["path"], "docs/a.md");
}

// ---------------------------------------------------------------------------
// The line trio as ElementOp variants of the unified `edit` surface. The
// retired `doc_line_*` MCP tools' semantics (tolerant cascade,
// protected-range rejection, match-class reporting) route through the SAME
// line seam, reached as delegated element ops.
// ---------------------------------------------------------------------------

use nask_core::element_ops::{ElementOp, LineInsertOp, LineRemoveOp, LineReplaceOp};

fn read_doc_version(vault: &Vault, reference: &str) -> String {
    unified::read(vault, reference, UnifiedReadOptions::default())
        .expect("read for version")
        .version
        .clone()
}

fn line_insert(anchor: &str, content: &str) -> ElementOp {
    ElementOp::LineInsert(LineInsertOp {
        anchor: Some(anchor.to_string()),
        line: None,
        content: content.to_string(),
        before: false,
    })
}

#[test]
fn delegated_dry_run_keeps_operation_count_and_kinds_when_ops_is_empty() {
    let vault = temp_vault("delegated-dry-shape");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");
    let outcome = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[line_insert("body", "dry line")],
        true,
        false,
    )
    .expect("delegated dry run");
    let json = serde_json::to_value(&outcome.result).expect("result serializes");
    assert_eq!(json["dry_run"], true);
    assert!(json.get("ops").is_none(), "empty ops omitted: {json}");
    assert_eq!(json["operation_count"], 1);
    assert_eq!(json["kinds"], serde_json::json!(["Insert"]));
    assert_eq!(json["elements"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        json["warnings"][0]["rule"], "NOT-SIMULATED",
        "the delegated warning rides: {json}"
    );
    assert!(
        json["warnings"][0].get("path").is_none(),
        "target-self warning omits path: {json}"
    );
    assert!(
        json.get("warnings_count").is_none(),
        "untruncated warnings_count omitted: {json}"
    );
}

#[test]
fn line_op_variants_carry_routes_delegation_and_ir_conversion() {
    let insert = ElementOp::LineInsert(LineInsertOp {
        anchor: Some("a".into()),
        line: None,
        content: "text".into(),
        before: true,
    });
    let replace = ElementOp::LineReplace(LineReplaceOp {
        anchor: None,
        line: Some(3),
        content: "text".into(),
    });
    let remove = ElementOp::LineRemove(LineRemoveOp {
        anchor: Some("a".into()),
        line: None,
    });

    // The discriminator convention: stable snake_case tags.
    assert_eq!(insert.tag(), "line_insert");
    assert_eq!(replace.tag(), "line_replace");
    assert_eq!(remove.tag(), "line_remove");

    // Verdict kinds mirror the retired tools' batch kinds.
    assert_eq!(insert.edit_kind(), nask_core::edit_batch::EditKind::Insert);
    assert_eq!(replace.edit_kind(), nask_core::edit_batch::EditKind::Update);
    assert_eq!(remove.edit_kind(), nask_core::edit_batch::EditKind::Delete);

    // Delegated: each executes alone through the unified line seam.
    assert!(insert.delegated() && replace.delegated() && remove.delegated());
    assert!(!insert.file_move());
    assert!(!insert.needs_targets());

    // The retired tools were entity-agnostic (the snapshot machinery
    // handled docs AND issues); the fold preserves both.
    for kind in [
        nask_core::target::TargetKind::ImportedDoc,
        nask_core::target::TargetKind::LiveIssue,
        nask_core::target::TargetKind::ArchivedIssue,
    ] {
        assert!(
            insert.supports(kind) && replace.supports(kind) && remove.supports(kind),
            "line ops support {kind:?}"
        );
    }
    assert!(!insert.supports(nask_core::target::TargetKind::PlainMarkdown));

    // IR conversion: the payload maps onto the EXISTING LineEditOp.
    let ir = insert.line_edit_op().expect("line op converts");
    assert!(matches!(
        ir.kind,
        unified::LineEditKind::Insert { before: true, .. }
    ));
    assert_eq!(ir.text, "text");
    let ir = replace.line_edit_op().expect("line op converts");
    assert!(matches!(
        ir.kind,
        unified::LineEditKind::Replace { line: Some(3), .. }
    ));
    let ir = remove.line_edit_op().expect("line op converts");
    assert!(matches!(ir.kind, unified::LineEditKind::Remove { .. }));
    assert!(ir.text.is_empty(), "remove carries no payload");
    assert!(
        ElementOp::FrontmatterRemove(nask_core::element_ops::FrontmatterRemoveOp {
            field: "f".into()
        })
        .line_edit_op()
        .is_none(),
        "non-line ops carry no line-edit payload"
    );
}

#[test]
fn edit_elements_line_insert_applies_through_the_line_seam() {
    let vault = temp_vault("line-insert-op");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    let outcome = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[line_insert("body", "inserted line")],
        false,
        false,
    )
    .expect("line op applies");

    assert!(outcome.result.changed);
    assert_eq!(outcome.result.operation_count, 1);
    assert!(
        outcome.result.ops.iter().all(|verdict| verdict.ok),
        "one passing verdict"
    );
    // The tolerant cascade ran with an exact anchor: no confidence flag.
    assert_eq!(
        outcome.result.match_kind,
        nask_core::line_edit::MatchKind::Exact
    );
    // The per-op report names the op tag (the route surface).
    let report = &outcome.result.elements[0];
    assert_eq!(report.op, "line_insert");
    assert!(report.changed);

    let reread = fs::read_to_string(vault.docs_dir().join("example.md")).expect("reread");
    assert!(
        reread.contains("body\ninserted line\n"),
        "inserted after the anchor: {reread}"
    );
    assert!(
        reread.contains("## History"),
        "the rest of the doc is intact"
    );
}

#[test]
fn edit_elements_line_replace_and_remove_roundtrip_byte_stably() {
    let vault = temp_vault("line-replace-remove-op");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    unified::edit_elements(
        &vault,
        "example",
        &version,
        &[ElementOp::LineReplace(LineReplaceOp {
            anchor: Some("body".into()),
            line: None,
            content: "replaced body".into(),
        })],
        false,
        false,
    )
    .expect("replace applies");
    let replaced = fs::read_to_string(vault.docs_dir().join("example.md")).expect("reread");
    assert!(replaced.contains("replaced body"));
    assert!(!replaced.contains("\nbody\n"), "the old line is gone");

    // Everything outside the target line stays byte-identical; the doc
    // write path canonicalizes the frontmatter (quote-all).
    assert!(replaced.contains("## Summary\n\nsummary\n"));
    assert!(
        replaced.starts_with("---\nid: \"NASK-aaaaaa\"\ntype: \"doc\"\n"),
        "{replaced}"
    );

    let version = read_doc_version(&vault, "example");
    unified::edit_elements(
        &vault,
        "example",
        &version,
        &[ElementOp::LineRemove(LineRemoveOp {
            anchor: Some("replaced body".into()),
            line: None,
        })],
        false,
        false,
    )
    .expect("remove applies");
    let removed = fs::read_to_string(vault.docs_dir().join("example.md")).expect("reread");
    assert!(!removed.contains("replaced body"), "the line is gone");
    assert!(removed.contains("## Summary"), "the rest is intact");
}

#[test]
fn edit_elements_line_ops_run_alone_in_their_batch() {
    let vault = temp_vault("line-op-alone");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    let ops = vec![
        ElementOp::FrontmatterSet(nask_core::element_ops::FrontmatterSetOp {
            field: "owner".into(),
            value: "bob".into(),
            string: None,
        }),
        line_insert("body", "composed"),
    ];
    let error =
        unified::edit_elements(&vault, "example", &version, &ops, false, false).unwrap_err();
    match error {
        UnifiedEditError::Rejected(rejection) => {
            assert!(!rejection.applied);
            assert_eq!(rejection.ops.len(), 2);
            for verdict in &rejection.ops {
                assert!(!verdict.ok);
                let reason = verdict.reason.as_deref().unwrap_or_default();
                assert!(
                    reason.contains("run alone") && reason.contains("re-reads"),
                    "the runs-alone gate names the delegation reason: {reason}"
                );
            }
        }
        other => panic!("expected a structured rejection, got {other:?}"),
    }
    // Nothing was written.
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).expect("read");
    assert_eq!(text, doc_text(), "a rejected batch writes zero bytes");
}

#[test]
fn edit_elements_line_ops_reject_stale_tokens_per_op() {
    let vault = temp_vault("line-op-stale");
    write_doc(&vault, "example", &doc_text());

    let error = unified::edit_elements(
        &vault,
        "example",
        "sha256:stale",
        &[line_insert("body", "x")],
        false,
        false,
    )
    .unwrap_err();
    match error {
        UnifiedEditError::Rejected(rejection) => {
            let reason = rejection.ops[0].reason.as_deref().unwrap_or_default();
            assert!(
                reason.contains("you sent sha256:stale") && reason.contains("current is"),
                "stale reason carries BOTH tokens: {reason}"
            );
        }
        other => panic!("expected per-op stale rejection, got {other:?}"),
    }
}

#[test]
fn edit_elements_line_ops_reject_protected_lines_loudly() {
    let vault = temp_vault("line-op-protected");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    // The managed History entry line: the retired tools' protection
    // must survive the fold.
    let error = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[ElementOp::LineReplace(LineReplaceOp {
            anchor: Some("2026-08-01T10:00:00Z created".into()),
            line: None,
            content: "HACKED".into(),
        })],
        false,
        false,
    )
    .unwrap_err();
    match error {
        UnifiedEditError::Rejected(rejection) => {
            let reason = rejection.ops[0].reason.as_deref().unwrap_or_default();
            assert!(
                reason.contains("protected"),
                "the protected range is named: {reason}"
            );
        }
        other => panic!("expected a protected-range rejection, got {other:?}"),
    }
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).expect("read");
    assert_eq!(text, doc_text(), "nothing was written");
}

#[test]
fn related_remove_element_op_applies_over_an_annotated_entry() {
    // End-to-end: the element-op seam's lint gate must accept the
    // removal of a trailing-annotated related entry — a span-only
    // removal leaves `-  — annotation` (MD030) and rejects the whole
    // batch, so the entry could never be removed.
    let vault = temp_vault("element-related-remove");
    let text = concat!(
        "---\nid: NASK-dddddd\ntype: doc\ntitle: Annotated\ncreated: now\nupdated: now\n---\n",
        "\n# Annotated\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n",
        "## Related\n\n- [[NASK-aaaaaa]] — annotated entry\n- [[NASK-bbbbbb]]\n\n",
        "## History\n\n- 2026-08-01T10:00:00Z created\n"
    );
    write_doc(&vault, "annotated", text);
    let version = read_doc_version(&vault, "annotated");
    let outcome = unified::edit_elements(
        &vault,
        "annotated",
        &version,
        &[ElementOp::RelatedRemove(
            nask_core::element_ops::RelatedRemoveOp {
                issue: Some("NASK-aaaaaa".to_string()),
                doc: None,
                uri: None,
            },
        )],
        false,
        false,
    )
    .expect("the annotated entry must be removable");
    assert!(outcome.result.changed);
    let reread = fs::read_to_string(vault.docs_dir().join("annotated.md")).expect("reread");
    assert!(
        !reread.contains("annotated entry"),
        "the annotation goes with its item: {reread}"
    );
    assert!(
        reread.contains("- [[NASK-bbbbbb]]"),
        "the neighboring entry is intact: {reread}"
    );
}

#[test]
fn edit_elements_line_op_tolerant_match_surfaces_confidence() {
    let vault = temp_vault("line-op-tolerant");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    // The whitespace tier: the anchor matches after normalization.
    let outcome = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[ElementOp::LineReplace(LineReplaceOp {
            anchor: Some("  body  ".into()),
            line: None,
            content: "replaced body".into(),
        })],
        false,
        false,
    )
    .expect("tolerant replace applies");
    assert_eq!(
        outcome.result.match_kind,
        nask_core::line_edit::MatchKind::Whitespace,
        "the match class rides the unified result"
    );
    assert!(
        outcome.result.verify_hint.is_some(),
        "approximate matches carry the verify hint"
    );
}

// ---------------------------------------------------------------------------
// the element seam runs the schema/conformance DELTA gate
// ---------------------------------------------------------------------------

/// Declare an extra `owner: mandatory` field on the `doc` type — the
/// finding's repro config. The shallow-replace drops the built-in section
/// skeleton, so this contract is frontmatter-only.
fn set_mandatory_doc_field_config(vault: &Vault) {
    fs::write(
        vault.root.join(".nask").join("nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n      owner:\n        kind: mandatory\n",
    )
    .unwrap();
}

fn frontmatter_remove(field: &str) -> ElementOp {
    ElementOp::FrontmatterRemove(nask_core::element_ops::FrontmatterRemoveOp {
        field: field.to_string(),
    })
}

fn frontmatter_set(field: &str, value: &str) -> ElementOp {
    ElementOp::FrontmatterSet(nask_core::element_ops::FrontmatterSetOp {
        field: field.to_string(),
        value: value.to_string(),
        string: None,
    })
}

#[test]
fn frontmatter_remove_refuses_reserved_and_schema_declared_fields() {
    let vault = temp_vault("element-frontmatter-remove-guard");
    let path = write_doc(&vault, "guarded", &doc_text());
    let before = fs::read_to_string(&path).unwrap();
    let version = read_doc_version(&vault, "guarded");

    for key in ["id", "type", "title", "created", "updated", "status"] {
        let error = unified::edit_elements(
            &vault,
            "guarded",
            &version,
            &[frontmatter_remove(key)],
            false,
            false,
        )
        .expect_err("a managed frontmatter field must not be removed");
        match error {
            UnifiedEditError::Rejected(rejection) => {
                assert!(!rejection.applied);
                let verdict = &rejection.ops[0];
                assert!(!verdict.ok, "the op is rejected: {verdict:?}");
                let reason = verdict.reason.as_deref().unwrap_or_default();
                assert!(
                    reason.contains(key) && reason.contains("frontmatter remove"),
                    "the reason names {key}: {reason}"
                );
                let suggestion = verdict.suggestion.as_deref().unwrap_or_default();
                assert!(
                    suggestion.contains("choose an unreserved field name"),
                    "the reserved-field suggestion rides the verdict: {suggestion}"
                );
            }
            other => panic!("expected a structured rejection, got {other:?}"),
        }
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            before,
            "removing {key} writes zero bytes"
        );
    }

    set_mandatory_doc_field_config(&vault);
    let error = unified::edit_elements(
        &vault,
        "guarded",
        &version,
        &[frontmatter_remove("owner")],
        false,
        false,
    )
    .expect_err("an effective-schema field must not be removed");
    assert!(error.to_string().contains("owner"), "{error:?}");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "removing a vault-declared schema field writes zero bytes"
    );

    let custom_vault = temp_vault("element-frontmatter-remove-custom");
    let custom_path = write_doc(&custom_vault, "custom", &doc_text());
    let custom_version = read_doc_version(&custom_vault, "custom");
    let outcome = unified::edit_elements(
        &custom_vault,
        "custom",
        &custom_version,
        &[frontmatter_remove("owner")],
        false,
        false,
    )
    .expect("a custom field stays removable");
    assert!(outcome.result.changed);
    let after = fs::read_to_string(&custom_path).unwrap();
    assert!(!after.contains("owner:"), "owner removed: {after}");
}

#[test]
fn edit_elements_warns_on_a_new_mandatory_field_error_and_writes() {
    // A newly missing mandatory field with NO path role is an artifact
    // finding — the write lands and the SCHEMA warning rides
    // the payload, repairable with `frontmatter_set`. A declared field
    // set to YAML null counts as missing. `conformance.writes: block`
    // restores the refusal (the sibling test below).
    let vault = temp_vault("element-schema-new-error");
    set_mandatory_doc_field_config(&vault);
    let path = write_doc(&vault, "schema-delta", &doc_text());
    let version = read_doc_version(&vault, "schema-delta");

    let outcome = unified::edit_elements(
        &vault,
        "schema-delta",
        &version,
        &[frontmatter_set("owner", "null")],
        false,
        false,
    )
    .expect("the demoted schema finding must not refuse the element batch");
    assert!(
        outcome
            .result
            .warnings
            .iter()
            .any(|warning| warning.rule == "SCHEMA" && warning.message.contains("owner")),
        "the introduced schema finding rides the payload: {:?}",
        outcome.result.warnings
    );
    let after = fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("owner: null"),
        "the demoted write lands: {after}"
    );
}

#[test]
fn block_mode_restores_the_mandatory_field_refusal_on_the_element_seam() {
    // The strict opt-in: with `conformance.writes: block`, the newly
    // introduced schema error refuses the element batch whole-batch
    // with zero bytes written.
    let vault = temp_vault("element-schema-new-error-block");
    set_mandatory_doc_field_config(&vault);
    fs::write(
        vault.root.join(".nask").join("nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n      owner:\n        kind: mandatory\nconformance:\n  writes: block\n",
    )
    .unwrap();
    let path = write_doc(&vault, "schema-delta", &doc_text());
    let before = fs::read_to_string(&path).unwrap();
    let version = read_doc_version(&vault, "schema-delta");

    let error = unified::edit_elements(
        &vault,
        "schema-delta",
        &version,
        &[frontmatter_set("owner", "null")],
        false,
        false,
    )
    .expect_err("block mode refuses the new mandatory-field error");
    assert!(
        matches!(error, UnifiedEditError::Batch(_)),
        "whole-batch InvalidOutput shape: {error:?}"
    );
    assert!(error.to_string().contains("owner"), "{error:?}");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a refused element batch writes zero bytes"
    );
}

#[test]
fn edit_elements_tolerates_a_pre_existing_error_without_re_reporting() {
    // A doc that already carries a CONFORMANCE error stays editable
    // through the element seam; delta-only reporting keeps the
    // pre-existing debt out of the payload (it stays `validate`'s job).
    // (A pre-existing SCHEMA error cannot reach this seam: the resolver
    // classifies schema-invalid docs as plain Markdown, so the finding's
    // schema half is the NEW-error case above.)
    let vault = temp_vault("element-schema-tolerated");
    let text = doc_text().replace("\n## Summary\n\nsummary\n", "");
    let path = write_doc(&vault, "schema-predirty", &text);
    let version = read_doc_version(&vault, "schema-predirty");

    let outcome = unified::edit_elements(
        &vault,
        "schema-predirty",
        &version,
        &[frontmatter_set("status", "draft")],
        false,
        false,
    )
    .expect("a pre-existing conformance error must not lock the element seam");
    // Delta-only reporting: the edit reports the findings it
    // newly introduces; pre-existing debt stays `validate`'s job, so the
    // tolerated finding does not ride this payload.
    assert!(
        outcome.result.warnings.is_empty(),
        "the pre-existing finding is not re-reported on edit: {:?}",
        outcome.result.warnings
    );
    let reread = fs::read_to_string(&path).unwrap();
    assert!(reread.contains("status"), "the edit is persisted: {reread}");
}

#[test]
fn edit_elements_dry_run_reports_schema_verdicts_and_writes_nothing() {
    // NEW error under dry_run: the same delta-only warning, zero bytes.
    let vault = temp_vault("element-schema-dry-run");
    set_mandatory_doc_field_config(&vault);
    let path = write_doc(&vault, "schema-delta", &doc_text());
    let before = fs::read_to_string(&path).unwrap();
    let version = read_doc_version(&vault, "schema-delta");
    let outcome = unified::edit_elements(
        &vault,
        "schema-delta",
        &version,
        &[frontmatter_set("owner", "null")],
        true,
        false,
    )
    .expect("dry run reports the delta-only warning, never a rejection");
    assert!(outcome.result.dry_run);
    assert!(
        outcome
            .result
            .warnings
            .iter()
            .any(|warning| warning.rule == "SCHEMA" && warning.message.contains("owner")),
        "dry run reports the introduced schema finding: {:?}",
        outcome.result.warnings
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a dry run writes nothing"
    );

    // Pre-existing conformance error under dry_run: success + the
    // tolerated warning, still zero bytes. A second vault keeps the
    // default section manifest (the first vault's override drops it).
    let tolerated_vault = temp_vault("element-schema-dry-run-tolerated");
    let tolerated = doc_text().replace("\n## Summary\n\nsummary\n", "");
    let tolerated_path = write_doc(&tolerated_vault, "schema-predirty", &tolerated);
    let tolerated_before = fs::read_to_string(&tolerated_path).unwrap();
    let version = read_doc_version(&tolerated_vault, "schema-predirty");
    let outcome = unified::edit_elements(
        &tolerated_vault,
        "schema-predirty",
        &version,
        &[frontmatter_set("status", "draft")],
        true,
        false,
    )
    .expect("dry run tolerates pre-existing findings");
    assert!(outcome.result.dry_run);
    // Delta-only reporting: the dry run simulates the same gate, so the
    // pre-existing finding stays out of the payload here too.
    assert!(
        outcome.result.warnings.is_empty(),
        "dry run reports the same delta-only set: {:?}",
        outcome.result.warnings
    );
    assert_eq!(
        fs::read_to_string(&tolerated_path).unwrap(),
        tolerated_before,
        "dry run writes nothing"
    );
}

#[test]
fn edit_elements_line_ops_on_issue_targets_preserve_retired_semantics() {
    let vault = temp_vault("line-op-issue");
    // The line seam persists through the issue parser: the target must
    // be a valid issue document (the retired tools' contract).
    let issue = nask_core::issue::create_issue(&vault, "issue-one", Some("first paragraph\n"))
        .expect("create issue");
    let read = unified::read(
        &vault,
        &issue.id,
        UnifiedReadOptions {
            all: true,
            ..UnifiedReadOptions::default()
        },
    )
    .expect("issue read");

    // A Description-body line: the only unprotected prose on an issue
    // (frontmatter fields and the managed sections are protected).
    let outcome = unified::edit_elements(
        &vault,
        &issue.id,
        &read.version,
        &[ElementOp::LineReplace(LineReplaceOp {
            anchor: Some("first paragraph".into()),
            line: None,
            content: "replaced via edit".into(),
        })],
        false,
        false,
    )
    .expect("line op applies to the issue target");
    assert!(outcome.result.changed);
    assert_eq!(outcome.result.target, TargetKind::LiveIssue);

    let reread = unified::read(
        &vault,
        &issue.id,
        UnifiedReadOptions {
            all: true,
            ..UnifiedReadOptions::default()
        },
    )
    .expect("reread");
    assert!(
        reread
            .lines
            .iter()
            .any(|line| line.text == "replaced via edit"),
        "the issue body changed"
    );
}

/// Assert the shared delegated dry-run payload: no write, the pre-edit
/// snapshot token, unchanged text, one `elements` report with no details
/// note, no synthesised `ops` verdict, and exactly one structured
/// `NOT-SIMULATED` warning in the bounded warning set.
fn assert_delegated_dry_run(
    outcome: &unified::ElementEditOutcome,
    tag: &str,
    message: &str,
    version: &str,
    before_text: &str,
    display_path: &str,
) {
    let result = &outcome.result;
    assert!(result.dry_run, "{tag}");
    assert!(!result.changed, "{tag}");
    assert_eq!(result.version, version, "{tag}: pre-edit snapshot token");
    assert_eq!(
        result.text.as_deref(),
        Some(before_text),
        "{tag}: unchanged text"
    );
    assert!(
        result.ops.is_empty(),
        "{tag}: no ops verdict is synthesised for a delegated op: {:?}",
        result.ops
    );
    assert_eq!(
        result.elements.len(),
        1,
        "{tag}: one element report: {:?}",
        result.elements
    );
    let report = &result.elements[0];
    assert_eq!(report.op, tag);
    assert!(!report.changed, "{tag}");
    assert!(
        report.details.is_empty(),
        "{tag}: no free-text details note: {:?}",
        report.details
    );
    assert_eq!(
        result.warnings,
        vec![nask_core::warning::Warning {
            rule: "NOT-SIMULATED".to_string(),
            severity: nask_core::warning::WarningSeverity::Warning,
            path: display_path.to_string(),
            line: 0,
            column: 0,
            message: message.to_string(),
            fix: nask_core::warning::WarningFix::Manual,
        }],
        "{tag}: one structured not-simulated warning"
    );
    assert_eq!(result.warnings_count, 1, "{tag}");
    assert!(!result.warnings_truncated, "{tag}");
    assert!(
        outcome.verification.is_none(),
        "{tag}: no verification report on a dry run"
    );
}

#[test]
fn edit_elements_line_ops_dry_run_is_not_simulated() {
    let vault = temp_vault("line-op-dry-run");
    let path = write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");
    let before = doc_text();
    let display_path = nask_core::graph::vault_relative_path(&vault, &path);

    for (op, tag) in [
        (line_insert("body", "dry line"), "line_insert"),
        (
            ElementOp::LineReplace(LineReplaceOp {
                anchor: Some("body".to_string()),
                line: None,
                content: "dry line".to_string(),
            }),
            "line_replace",
        ),
        (
            ElementOp::LineRemove(LineRemoveOp {
                anchor: Some("body".to_string()),
                line: None,
            }),
            "line_remove",
        ),
    ] {
        let outcome = unified::edit_elements(
            &vault,
            "example",
            &version,
            std::slice::from_ref(&op),
            true,
            true,
        )
        .expect("dry run reports");
        assert_delegated_dry_run(
            &outcome,
            tag,
            &format!("dry run: {tag} not simulated — the line seam re-reads the target"),
            &version,
            &before,
            &display_path,
        );
        let text = fs::read_to_string(&path).expect("read");
        assert_eq!(text, before, "dry runs write nothing");
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_elements_dry_run_simulates_a_text_element_op_without_writing() {
    let vault = temp_vault("element-dry-run-simulate");
    let path = write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");
    let before = doc_text();
    let op = ElementOp::FrontmatterSet(nask_core::element_ops::FrontmatterSetOp {
        field: "owner".to_string(),
        value: "bob".to_string(),
        string: None,
    });
    let outcome = unified::edit_elements(&vault, "example", &version, &[op], true, true)
        .expect("dry-run text element op");
    assert!(outcome.result.dry_run);
    assert!(outcome.result.changed);
    assert_eq!(outcome.result.version, version);
    assert_eq!(
        outcome.result.ops,
        vec![nask_core::edit_batch::OpVerdict::pass(
            0,
            nask_core::edit_batch::EditKind::Update
        )]
    );
    assert_eq!(outcome.result.elements.len(), 1);
    assert!(outcome.result.elements[0].changed);
    assert!(
        outcome
            .result
            .text
            .as_deref()
            .is_some_and(|text| text.contains("owner: \"bob\"")),
        "the simulated result carries the candidate text: {:?}",
        outcome.result.text
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_elements_category_set_dry_run_reports_and_does_not_move() {
    let vault = temp_vault("category-set-dry-run");
    let path = write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");
    let before = doc_text();
    let outcome = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[ElementOp::CategorySet(
            nask_core::element_ops::CategorySetOp {
                category: "../not-validated-on-dry-run".to_string(),
            },
        )],
        true,
        true,
    )
    .expect("category_set dry run reports without validating the category");
    assert_delegated_dry_run(
        &outcome,
        "category_set",
        "dry run: category_set not simulated — the category relocation is not validated or executed",
        &version,
        &before,
        &nask_core::graph::vault_relative_path(&vault, &path),
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    assert!(
        !vault.docs_dir().join("research").exists(),
        "no move landed"
    );
    let missing_token = unified::edit_elements(
        &vault,
        "example",
        "",
        &[ElementOp::CategorySet(
            nask_core::element_ops::CategorySetOp {
                category: "projects".to_string(),
            },
        )],
        true,
        true,
    )
    .expect_err("the token gate still applies to a delegated dry run");
    assert!(
        missing_token.to_string().contains("missing version token"),
        "{missing_token}"
    );
    assert!(
        !vault.docs_dir().join("research").exists(),
        "no move landed on the token rejection"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_elements_supersedes_dry_run_reports_on_elements_without_writing() {
    use nask_core::element_ops::{SupersedesAddOp, SupersedesRemoveOp};

    let vault = temp_vault("supersedes-dry-run");
    let path = write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");
    let before = doc_text();
    let display_path = nask_core::graph::vault_relative_path(&vault, &path);
    for (op, tag, message) in [
        (
            ElementOp::SupersedesAdd(SupersedesAddOp {
                target: "NASK-zzzzzz".to_string(),
            }),
            "supersedes_add",
            "dry run: supersedes_add not simulated — the links seam writes both entities",
        ),
        (
            ElementOp::SupersedesRemove(SupersedesRemoveOp {
                target: "NASK-zzzzzz".to_string(),
            }),
            "supersedes_remove",
            "dry run: supersedes_remove not simulated — the links seam writes both entities",
        ),
    ] {
        let outcome = unified::edit_elements(
            &vault,
            "example",
            &version,
            std::slice::from_ref(&op),
            true,
            true,
        )
        .expect("supersedes dry run reports without resolving the edge target");
        assert_delegated_dry_run(&outcome, tag, message, &version, &before, &display_path);
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_elements_issue_supersedes_dry_run_reports_on_elements_without_writing() {
    use nask_core::element_ops::{SupersedesAddOp, SupersedesRemoveOp};

    let vault = temp_vault("issue-supersedes-dry-run");
    let issue = create_issue(&vault, "Dry supersedes issue");
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).expect("issue path");
    let before = fs::read_to_string(&path).unwrap();
    let before_text = nask_core::issue::render_issue(
        &nask_core::issue::read_issue(&vault, &issue.id).expect("read issue"),
    );
    let version = read_doc_version(&vault, &issue.id);
    let display_path = nask_core::graph::vault_relative_path(&vault, &path);
    for (op, tag, message) in [
        (
            ElementOp::SupersedesAdd(SupersedesAddOp {
                target: "NASK-zzzzzz".to_string(),
            }),
            "supersedes_add",
            "dry run: supersedes_add not simulated — the links seam writes both entities",
        ),
        (
            ElementOp::SupersedesRemove(SupersedesRemoveOp {
                target: "NASK-zzzzzz".to_string(),
            }),
            "supersedes_remove",
            "dry run: supersedes_remove not simulated — the links seam writes both entities",
        ),
    ] {
        let outcome = unified::edit_elements(
            &vault,
            &issue.id,
            &version,
            std::slice::from_ref(&op),
            true,
            true,
        )
        .expect("issue supersedes dry run reports without resolving the edge target");
        assert_eq!(outcome.result.target, TargetKind::LiveIssue);
        assert_delegated_dry_run(
            &outcome,
            tag,
            message,
            &version,
            &before_text,
            &display_path,
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_elements_issue_deps_dry_run_reports_on_elements_without_writing() {
    use nask_core::element_ops::{DepsAddOp, DepsRemoveOp};

    let vault = temp_vault("issue-deps-dry-run");
    let issue = create_issue(&vault, "Dry deps issue");
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).expect("issue path");
    let before = fs::read_to_string(&path).unwrap();
    let before_text = nask_core::issue::render_issue(
        &nask_core::issue::read_issue(&vault, &issue.id).expect("read issue"),
    );
    let version = read_doc_version(&vault, &issue.id);
    let display_path = nask_core::graph::vault_relative_path(&vault, &path);
    for (op, tag, message) in [
        (
            ElementOp::DepsAdd(DepsAddOp {
                target: "NASK-zzzzzz".to_string(),
            }),
            "deps_add",
            "dry run: deps_add not simulated — the links seam writes both entities",
        ),
        (
            ElementOp::DepsRemove(DepsRemoveOp {
                target: "NASK-zzzzzz".to_string(),
            }),
            "deps_remove",
            "dry run: deps_remove not simulated — the links seam writes both entities",
        ),
    ] {
        let outcome = unified::edit_elements(
            &vault,
            &issue.id,
            &version,
            std::slice::from_ref(&op),
            true,
            true,
        )
        .expect("issue deps dry run reports without resolving the edge target");
        assert_eq!(outcome.result.target, TargetKind::LiveIssue);
        assert_delegated_dry_run(
            &outcome,
            tag,
            message,
            &version,
            &before_text,
            &display_path,
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_elements_issue_line_dry_run_reports_without_resolving_the_anchor() {
    let vault = temp_vault("issue-line-dry-run");
    let issue = create_issue(&vault, "Dry line issue");
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).expect("issue path");
    let before = fs::read_to_string(&path).unwrap();
    let before_text = nask_core::issue::render_issue(
        &nask_core::issue::read_issue(&vault, &issue.id).expect("read issue"),
    );
    let version = read_doc_version(&vault, &issue.id);
    let display_path = nask_core::graph::vault_relative_path(&vault, &path);
    for (op, tag) in [
        (
            ElementOp::LineInsert(LineInsertOp {
                anchor: Some("no such anchor".to_string()),
                line: None,
                content: "x".to_string(),
                before: false,
            }),
            "line_insert",
        ),
        (
            ElementOp::LineReplace(LineReplaceOp {
                anchor: Some("no such anchor".to_string()),
                line: None,
                content: "x".to_string(),
            }),
            "line_replace",
        ),
        (
            ElementOp::LineRemove(LineRemoveOp {
                anchor: Some("no such anchor".to_string()),
                line: None,
            }),
            "line_remove",
        ),
    ] {
        let outcome = unified::edit_elements(
            &vault,
            &issue.id,
            &version,
            std::slice::from_ref(&op),
            true,
            true,
        )
        .expect("line dry run does not resolve the anchor");
        assert_eq!(outcome.result.target, TargetKind::LiveIssue);
        assert_delegated_dry_run(
            &outcome,
            tag,
            &format!("dry run: {tag} not simulated — the line seam re-reads the target"),
            &version,
            &before_text,
            &display_path,
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Splice simulate parity: the dry-run branch finalises the candidate the
// way apply persists it, runs the artifact gate on those finalised bytes
// (report-mode delta warnings, block-mode refusal), and returns the
// post-prepare text under the pre-edit snapshot token.
// ---------------------------------------------------------------------------

/// A schema-conformant `doc` whose History timestamp sits in the future so
/// the auto History stamp is deterministic (`last + 1s`) across the
/// dry-run and apply passes of one test.
fn deterministic_doc_text() -> String {
    "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Example\n\n## Details\n\nbody\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Related\n\nrelated\n\n## History\n\n- 2999-01-01T00:00:00Z created\n".to_string()
}

fn delete_section_op(path: &[&str]) -> UnifiedEditOp {
    UnifiedEditOp {
        kind: unified::UnifiedEditKind::Delete,
        text: String::new(),
        range: None,
        section: Some(path.iter().map(|segment| (*segment).to_string()).collect()),
    }
}

fn set_conformance_writes(vault: &Vault, value: &str) {
    let path = vault.root.join(".nask").join("nask.yaml");
    let config = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{config}conformance:\n  writes: {value}\n")).unwrap();
}

/// Wait for the start of a fresh wall-clock second so two consecutive
/// writes that stamp `now_rfc3339()` (issue records) land on the same
/// timestamp.
fn wait_for_fresh_second() {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock");
    let into_second = elapsed.subsec_millis();
    if into_second > 100 {
        std::thread::sleep(std::time::Duration::from_millis(u64::from(
            1000 - into_second,
        )));
    }
}

/// Copy one file from `source`'s vault root to `dest`'s root at the same
/// relative path, so two vaults carry identical target bytes.
fn copy_vault_file(source: &Vault, dest: &Vault, path: &std::path::Path) {
    let relative = path.strip_prefix(&source.root).expect("path under vault");
    let destination = dest.root.join(relative);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::copy(path, destination).unwrap();
}

const REGISTERED_README: &str = "# Project\n\n## What Project is\n\ndesc\n\n## Highlights\n\n- one\n\n## Quick start\n\nrun\n\n## Documentation\n\ndocs\n\n## Feedback and participation\n\nfb\n\n## Status\n\nstable\n\n## Licence\n\nMIT\n";

fn register_readme_as(vault: &Vault, doc_type: &str, text: &str) {
    fs::write(vault.root.join("README.md"), text).unwrap();
    let config_path = vault.root.join(".nask").join("nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: {doc_type}\n"),
    )
    .unwrap();
}

#[test]
fn splice_dry_run_reports_the_same_delta_as_apply_in_report_mode() {
    let vaults = [
        temp_vault("splice-report-dry"),
        temp_vault("splice-report-apply"),
    ];
    for vault in &vaults {
        write_doc(vault, "example", &deterministic_doc_text());
    }
    let dry_path = vaults[0].docs_dir().join("example.md");
    let dry_before = fs::read_to_string(&dry_path).unwrap();
    let version = read_doc_version(&vaults[0], "example");
    let op = delete_section_op(&["Example", "Summary"]);
    let dry = unified::edit(
        &vaults[0],
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: version.clone(),
            operations: vec![op.clone()],
            dry_run: true,
            include_text: true,
        },
    )
    .expect("dry run reports the conformance delta");
    assert!(dry.dry_run);
    assert!(dry.changed);
    assert_eq!(dry.version, version, "pre-edit snapshot token");
    assert!(
        dry.warnings.iter().any(|warning| warning.rule == "SECTIONS"
            && warning.message.contains("Summary")
            && warning.fix == nask_core::warning::WarningFix::DoctorFix),
        "the introduced SECTIONS finding rides the dry run: {:?}",
        dry.warnings
    );
    assert_eq!(
        fs::read_to_string(&dry_path).unwrap(),
        dry_before,
        "a dry run writes zero bytes"
    );

    let apply_version = read_doc_version(&vaults[1], "example");
    let applied = unified::edit(
        &vaults[1],
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: apply_version,
            operations: vec![op],
            dry_run: false,
            include_text: false,
        },
    )
    .expect("apply reports the same delta");
    assert_eq!(
        dry.warnings, applied.warnings,
        "warnings equal apply's field for field"
    );
    assert_eq!(dry.warnings_count, applied.warnings_count);
    assert_eq!(dry.warnings_truncated, applied.warnings_truncated);

    for vault in &vaults {
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[test]
fn splice_dry_run_reports_the_same_delta_on_a_registered_readme() {
    let vaults = [
        temp_vault("splice-registered-dry"),
        temp_vault("splice-registered-apply"),
    ];
    for vault in &vaults {
        register_readme_as(vault, "readme", REGISTERED_README);
    }
    let dry_path = vaults[0].root.join("README.md");
    let dry_before = fs::read_to_string(&dry_path).unwrap();
    let version = read_doc_version(&vaults[0], "./README.md");
    let op = delete_section_op(&["Project", "Highlights"]);
    let dry = unified::edit(
        &vaults[0],
        &unified::UnifiedEditRequest {
            target: "./README.md".to_string(),
            version,
            operations: vec![op.clone()],
            dry_run: true,
            include_text: false,
        },
    )
    .expect("dry run reports the registered delta");
    assert!(dry.dry_run);
    assert!(
        dry.warnings
            .iter()
            .any(|warning| warning.rule == "SECTIONS" && warning.message.contains("Highlights")),
        "the introduced SECTIONS finding rides the dry run: {:?}",
        dry.warnings
    );
    assert_eq!(fs::read_to_string(&dry_path).unwrap(), dry_before);

    let apply_version = read_doc_version(&vaults[1], "./README.md");
    let applied = unified::edit(
        &vaults[1],
        &unified::UnifiedEditRequest {
            target: "./README.md".to_string(),
            version: apply_version,
            operations: vec![op],
            dry_run: false,
            include_text: false,
        },
    )
    .expect("apply reports the same registered delta");
    assert_eq!(dry.warnings, applied.warnings);

    for vault in &vaults {
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[test]
fn splice_dry_run_refuses_under_block_mode_as_apply_does() {
    for registered in [false, true] {
        let vaults = [
            temp_vault(&format!("splice-block-dry-{registered}")),
            temp_vault(&format!("splice-block-apply-{registered}")),
        ];
        for vault in &vaults {
            if registered {
                register_readme_as(vault, "readme", REGISTERED_README);
            } else {
                write_doc(vault, "example", &deterministic_doc_text());
            }
            set_conformance_writes(vault, "block");
        }
        let (target, op, path) = if registered {
            (
                "./README.md",
                delete_section_op(&["Project", "Highlights"]),
                vaults[0].root.join("README.md"),
            )
        } else {
            (
                "example",
                delete_section_op(&["Example", "Summary"]),
                vaults[0].docs_dir().join("example.md"),
            )
        };
        let before = fs::read_to_string(&path).unwrap();
        let version = read_doc_version(&vaults[0], target);
        let dry_error = unified::edit(
            &vaults[0],
            &unified::UnifiedEditRequest {
                target: target.to_string(),
                version,
                operations: vec![op.clone()],
                dry_run: true,
                include_text: false,
            },
        )
        .expect_err("block mode refuses the dry run");
        assert!(
            matches!(dry_error, UnifiedEditError::Batch(_)),
            "whole-batch InvalidOutput shape: {dry_error:?}"
        );
        assert!(
            dry_error.to_string().contains("missing required section"),
            "the refusal names the rule: {dry_error}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        let apply_version = read_doc_version(&vaults[1], target);
        let apply_error = unified::edit(
            &vaults[1],
            &unified::UnifiedEditRequest {
                target: target.to_string(),
                version: apply_version,
                operations: vec![op],
                dry_run: false,
                include_text: false,
            },
        )
        .expect_err("block mode refuses the apply");
        assert_eq!(
            dry_error.to_string(),
            apply_error.to_string(),
            "the dry-run refusal matches apply's"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        for vault in &vaults {
            fs::remove_dir_all(&vault.root).ok();
        }
    }
}

#[test]
fn splice_dry_run_returns_the_post_prepare_text_apply_persists() {
    let vaults = [
        temp_vault("splice-text-dry"),
        temp_vault("splice-text-apply"),
    ];
    for vault in &vaults {
        write_doc(vault, "example", &deterministic_doc_text());
    }
    let dry_path = vaults[0].docs_dir().join("example.md");
    let dry_before = fs::read_to_string(&dry_path).unwrap();
    let version = read_doc_version(&vaults[0], "example");
    let op = UnifiedEditOp::update_lines(14, 14, "planned body".to_string());
    let dry = unified::edit(
        &vaults[0],
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: version.clone(),
            operations: vec![op.clone()],
            dry_run: true,
            include_text: true,
        },
    )
    .expect("dry run returns the candidate text");
    let dry_text = dry.text.expect("include_text returns text");
    assert!(
        dry_text.contains("planned body"),
        "the edit lands in the candidate: {dry_text}"
    );
    assert!(
        dry_text.contains("2999-01-01T00:00:01Z updated"),
        "the auto History entry is applied to the candidate: {dry_text}"
    );
    assert_eq!(dry.version, version, "the pre-edit snapshot token stays");
    assert_eq!(fs::read_to_string(&dry_path).unwrap(), dry_before);

    let apply_version = read_doc_version(&vaults[1], "example");
    let applied = unified::edit(
        &vaults[1],
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: apply_version,
            operations: vec![op],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("apply returns the persisted text");
    assert_eq!(
        dry_text,
        applied.text.expect("apply text"),
        "the dry-run text is byte-identical to the persisted text"
    );
    assert_eq!(
        fs::read_to_string(vaults[1].docs_dir().join("example.md")).unwrap(),
        dry_text
    );

    for vault in &vaults {
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[test]
fn splice_dry_run_normalises_the_trailing_newline_on_registered_and_plain_targets() {
    for registered in [false, true] {
        let vaults = [
            temp_vault(&format!("splice-newline-dry-{registered}")),
            temp_vault(&format!("splice-newline-apply-{registered}")),
        ];
        for vault in &vaults {
            if registered {
                register_readme_as(vault, "raw", "# Readme\n\nBody.\n");
            } else {
                write_doc(vault, "plain-note", "# Plain\n\nbody\n");
            }
        }
        let target = if registered {
            "./README.md".to_string()
        } else {
            "docs/plain-note.md".to_string()
        };
        let path = if registered {
            vaults[0].root.join("README.md")
        } else {
            vaults[0].docs_dir().join("plain-note.md")
        };
        let before = fs::read_to_string(&path).unwrap();
        let version = read_doc_version(&vaults[0], &target);
        let line = 3;
        let op = UnifiedEditOp {
            kind: unified::UnifiedEditKind::Replace,
            text: "changed\n\n".to_string(),
            range: Some((line, line)),
            section: None,
        };
        let dry = unified::edit(
            &vaults[0],
            &unified::UnifiedEditRequest {
                target: target.clone(),
                version: version.clone(),
                operations: vec![op.clone()],
                dry_run: true,
                include_text: true,
            },
        )
        .expect("dry run on the byte-discipline target");
        let dry_text = dry.text.expect("text");
        assert!(
            dry_text.ends_with("changed\n"),
            "exactly one trailing newline: {dry_text:?}"
        );
        assert_eq!(dry.version, version);
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        let apply_version = read_doc_version(&vaults[1], &target);
        let applied = unified::edit(
            &vaults[1],
            &unified::UnifiedEditRequest {
                target,
                version: apply_version,
                operations: vec![op],
                dry_run: false,
                include_text: true,
            },
        )
        .expect("apply on the byte-discipline target");
        assert_eq!(dry_text, applied.text.expect("apply text"));

        for vault in &vaults {
            fs::remove_dir_all(&vault.root).ok();
        }
    }
}

#[test]
fn splice_dry_run_returns_the_rendered_live_issue_record() {
    let vaults = [
        temp_vault("splice-issue-text-dry"),
        temp_vault("splice-issue-text-apply"),
    ];
    let issue =
        nask_core::issue::create_issue(&vaults[0], "Dry issue parity", Some("first paragraph\n"))
            .expect("create issue");
    let path = nask_core::issue::find_issue_path(&vaults[0], &issue.id).expect("issue path");
    copy_vault_file(&vaults[0], &vaults[1], &path);
    let before = fs::read_to_string(&path).unwrap();
    let rendered = nask_core::issue::render_issue(
        &nask_core::issue::read_issue(&vaults[0], &issue.id).expect("read issue"),
    );
    let line = rendered
        .lines()
        .position(|text| text == "first paragraph")
        .expect("body line")
        + 1;
    let version = read_doc_version(&vaults[0], &issue.id);
    let op = UnifiedEditOp::update_lines(line, line, "planned paragraph".to_string());

    wait_for_fresh_second();
    let dry = unified::edit(
        &vaults[0],
        &unified::UnifiedEditRequest {
            target: issue.id.clone(),
            version: version.clone(),
            operations: vec![op.clone()],
            dry_run: true,
            include_text: true,
        },
    )
    .expect("dry run on the live issue");
    let dry_text = dry.text.expect("text");
    assert!(
        dry_text.contains("planned paragraph"),
        "the edit lands in the rendered record: {dry_text}"
    );
    assert!(
        dry_text.contains("batch edit: 1 operation(s)"),
        "the history action is applied to the rendered record: {dry_text}"
    );
    assert_eq!(dry.version, version, "the pre-edit snapshot token stays");
    assert_eq!(fs::read_to_string(&path).unwrap(), before);

    let version_b = read_doc_version(&vaults[1], &issue.id);
    let applied = unified::edit(
        &vaults[1],
        &unified::UnifiedEditRequest {
            target: issue.id,
            version: version_b,
            operations: vec![op],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("apply on the live issue");
    assert_eq!(
        dry_text,
        applied.text.expect("apply text"),
        "the dry-run record render equals the persisted render"
    );

    for vault in &vaults {
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[test]
fn splice_dry_run_returns_the_corrected_archived_record_render() {
    let vaults = [
        temp_vault("splice-archived-text-dry"),
        temp_vault("splice-archived-text-apply"),
    ];
    let issue =
        nask_core::issue::create_issue(&vaults[0], "Archived parity", Some("archived paragraph\n"))
            .expect("create issue");
    let mut closed = nask_core::issue::read_issue(&vaults[0], &issue.id).expect("read issue");
    closed
        .close("archived for parity", "2026-08-04T10:00:00Z", false)
        .expect("close issue");
    nask_core::issue::write_issue(&vaults[0], &closed).expect("write closed issue");
    let archive_log = vaults[0].issues_dir().join(".archive").join("closed.jsonl");
    let archive_before = fs::read_to_string(&archive_log).expect("archive log");
    copy_vault_file(&vaults[0], &vaults[1], &archive_log);

    let rendered = nask_core::issue::render_issue(
        &nask_core::archive::read_archived(&vaults[0], &issue.id)
            .expect("read archived")
            .expect("archived record"),
    );
    let line = rendered
        .lines()
        .position(|text| text == "archived paragraph")
        .expect("body line")
        + 1;
    let version = read_doc_version(&vaults[0], &issue.id);
    let op = UnifiedEditOp::update_lines(line, line, "planned archived".to_string());

    wait_for_fresh_second();
    let dry = unified::edit(
        &vaults[0],
        &unified::UnifiedEditRequest {
            target: issue.id.clone(),
            version: version.clone(),
            operations: vec![op.clone()],
            dry_run: true,
            include_text: true,
        },
    )
    .expect("dry run on the archived issue");
    let dry_text = dry.text.expect("text");
    assert!(
        dry_text.contains("planned archived"),
        "the edit lands in the corrected record render: {dry_text}"
    );
    assert!(
        dry_text.contains("batch edit: 1 operation(s)"),
        "the history action is applied to the corrected record: {dry_text}"
    );
    assert_eq!(dry.version, version, "the pre-edit snapshot token stays");
    assert_eq!(
        fs::read_to_string(&archive_log).unwrap(),
        archive_before,
        "a dry run leaves the archive log byte-identical"
    );
    assert!(
        nask_core::issue::find_issue_path(&vaults[0], &issue.id).is_err(),
        "a dry run materialises no markdown file"
    );

    let version_b = read_doc_version(&vaults[1], &issue.id);
    let applied = unified::edit(
        &vaults[1],
        &unified::UnifiedEditRequest {
            target: issue.id,
            version: version_b,
            operations: vec![op],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("apply on the archived issue");
    assert_eq!(
        dry_text,
        applied.text.expect("apply text"),
        "the dry-run corrected-record render equals apply's"
    );

    for vault in &vaults {
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[test]
fn element_dry_run_returns_the_canonical_candidate_that_apply_persists() {
    let vaults = [
        temp_vault("element-text-dry"),
        temp_vault("element-text-apply"),
    ];
    for vault in &vaults {
        write_doc(vault, "example", &deterministic_doc_text());
    }
    let dry_path = vaults[0].docs_dir().join("example.md");
    let dry_before = fs::read_to_string(&dry_path).unwrap();
    let version = read_doc_version(&vaults[0], "example");
    let op = ElementOp::SectionAdd(SectionAddOp {
        content: "## Added\n\nnew\n".into(),
        position: Some("end".into()),
        path: Vec::new(),
    });
    let dry = unified::edit_elements(
        &vaults[0],
        "example",
        &version,
        std::slice::from_ref(&op),
        true,
        true,
    )
    .expect("dry run returns the canonical candidate");
    let dry_text = dry.result.text.clone().expect("text");
    assert!(
        dry_text.contains("## Added"),
        "the edit lands in the candidate: {dry_text}"
    );
    assert!(
        dry_text.contains("2999-01-01T00:00:01Z updated"),
        "the canonical preparation is applied to the candidate: {dry_text}"
    );
    assert_eq!(
        dry.result.version, version,
        "the pre-edit snapshot token stays"
    );
    assert_eq!(fs::read_to_string(&dry_path).unwrap(), dry_before);

    let apply_version = read_doc_version(&vaults[1], "example");
    let applied = unified::edit_elements(&vaults[1], "example", &apply_version, &[op], false, true)
        .expect("apply returns the persisted text");
    assert_eq!(
        dry_text,
        applied.result.text.expect("apply text"),
        "the dry-run candidate is byte-identical to the persisted text"
    );
    assert_eq!(dry.result.warnings, applied.result.warnings);
    assert_eq!(
        fs::read_to_string(vaults[1].docs_dir().join("example.md")).unwrap(),
        dry_text
    );

    for vault in &vaults {
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[test]
fn issue_text_element_dry_run_returns_the_rendered_apply_text() {
    let vaults = [
        temp_vault("issue-element-text-dry"),
        temp_vault("issue-element-text-apply"),
    ];
    let issue = content_issue(&vaults[0], "Issue element parity");
    let path = nask_core::issue::find_issue_path(&vaults[0], &issue.id).expect("issue path");
    copy_vault_file(&vaults[0], &vaults[1], &path);
    let before = fs::read_to_string(&path).unwrap();
    let version = read_doc_version(&vaults[0], &issue.id);
    let op = ElementOp::SectionAdd(SectionAddOp {
        content: "## Added\n\nnew\n".into(),
        position: Some("end".into()),
        path: Vec::new(),
    });

    wait_for_fresh_second();
    let dry = unified::edit_elements(
        &vaults[0],
        &issue.id,
        &version,
        std::slice::from_ref(&op),
        true,
        true,
    )
    .expect("dry run on the issue text element");
    assert_eq!(dry.result.target, TargetKind::LiveIssue);
    let dry_text = dry.result.text.clone().expect("text");
    assert!(
        dry_text.contains("## Added"),
        "the edit lands in the rendered issue text: {dry_text}"
    );
    assert!(
        dry_text.contains("body: updated"),
        "the body edit records its history entry in the render: {dry_text}"
    );
    assert_eq!(
        dry.result.version, version,
        "the pre-edit snapshot token stays"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);

    let version_b = read_doc_version(&vaults[1], &issue.id);
    let applied = unified::edit_elements(&vaults[1], &issue.id, &version_b, &[op], false, true)
        .expect("apply on the issue text element");
    assert_eq!(
        dry_text,
        applied.result.text.expect("apply text"),
        "the dry-run render equals the applied render"
    );
    assert_eq!(dry.result.warnings, applied.result.warnings);

    for vault in &vaults {
        fs::remove_dir_all(&vault.root).ok();
    }
}

// ---------------------------------------------------------------------------
// One wire contract for the edit family.
//
// The rejection envelope carries the pre-edit snapshot version on both
// outcomes when a snapshot exists. Result text is omitted by default
// (`include_text`, `text_omitted`). Splice edits on lint-dirty docs
// succeed when they introduce no NEW findings. Stale wording names the
// caller's token. Suggestions are transport-neutral.
// ---------------------------------------------------------------------------

#[test]
fn edit_result_omits_text_by_default_and_reports_text_omitted() {
    let vault = temp_vault("text-policy-default");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    let request = unified::UnifiedEditRequest {
        target: "example".to_string(),
        version,
        operations: vec![UnifiedEditOp::update_lines(14, 14, "body edited")],
        dry_run: false,
        include_text: false,
    };
    let result = unified::edit(&vault, &request).expect("edit");
    assert_eq!(result.text, None, "text is omitted by default");
    assert!(result.text_omitted, "the omission is reported on the wire");
    assert!(result.changed);
    assert!(
        result.version.starts_with("sha256:"),
        "the version token is still computed: {}",
        result.version
    );
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).expect("read");
    assert!(text.contains("body edited"), "the edit was written: {text}");
}

#[test]
fn edit_result_include_text_restores_full_document() {
    let vault = temp_vault("text-policy-opt-in");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    let request = unified::UnifiedEditRequest {
        target: "example".to_string(),
        version,
        operations: vec![UnifiedEditOp::update_lines(14, 14, "body edited")],
        dry_run: false,
        include_text: true,
    };
    let result = unified::edit(&vault, &request).expect("edit");
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).expect("read");
    assert_eq!(result.text.as_deref(), Some(text.as_str()));
    assert!(!result.text_omitted);
}

#[test]
fn dry_run_honors_the_text_policy() {
    let vault = temp_vault("text-policy-dry-run");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    let request = unified::UnifiedEditRequest {
        target: "example".to_string(),
        version,
        operations: vec![UnifiedEditOp::update_lines(14, 14, "would be")],
        dry_run: true,
        include_text: false,
    };
    let result = unified::edit(&vault, &request).expect("dry run");
    assert_eq!(result.text, None, "dry run omits text by default too");
    assert!(result.text_omitted);
}

#[test]
fn rejection_envelope_carries_the_current_version_token() {
    let vault = temp_vault("envelope-version");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    let request = unified::UnifiedEditRequest {
        target: "example".to_string(),
        version: version.clone(),
        operations: vec![
            UnifiedEditOp::update_lines(14, 14, "fine"),
            UnifiedEditOp::delete_lines(9999, 9999),
        ],
        dry_run: false,
        include_text: false,
    };
    let error = unified::edit(&vault, &request).unwrap_err();
    let UnifiedEditError::Rejected(rejection) = error else {
        panic!("expected a rejection, got {error}");
    };
    assert!(!rejection.applied);
    assert_eq!(
        rejection.version.as_deref(),
        Some(version.as_str()),
        "the pre-edit snapshot version rides the envelope so the agent can re-read"
    );
    assert_eq!(rejection.ops.len(), 2);
}

#[test]
fn stale_version_wording_names_the_sender_token_and_the_current_one() {
    let vault = temp_vault("stale-wording");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    let op = LineEditOp::replace(None, Some(14), "x");
    let error = unified::line_edit(&vault, "example", "sha256:stale", std::slice::from_ref(&op))
        .unwrap_err();
    let text = error.to_string();
    assert!(text.contains("you sent"), "{text}");
    assert!(text.contains("current is"), "{text}");
    assert!(!text.contains("expected"), "{text}");

    // The per-op verdict reason carries the same vocabulary.
    let error = unified::line_edit(&vault, "example", "sha256:stale", std::slice::from_ref(&op))
        .unwrap_err();
    let UnifiedEditError::Rejected(rejection) = error else {
        panic!("expected a rejection, got {error}");
    };
    let reason = rejection.ops[0].reason.as_deref().expect("reason");
    assert!(reason.contains("you sent sha256:stale"), "{reason}");
    assert!(reason.contains("current is"), "{reason}");
    assert_eq!(rejection.version.as_deref(), Some(version.as_str()));
}

#[test]
fn line_edit_porcelain_seam_keeps_the_full_text() {
    // The CLI porcelain (doc line) prints --json results whose text IS
    // the primary output: the public line seam passes include_text: true
    // by default (transport-appropriate default, one seam).
    let vault = temp_vault("porcelain-text");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    let result = unified::line_edit_with_op(
        &vault,
        "example",
        &version,
        LineEditOp::replace(None, Some(14), "body edited"),
    )
    .expect("line edit");
    assert_eq!(
        result.text.as_deref(),
        Some(
            fs::read_to_string(vault.docs_dir().join("example.md"))
                .expect("read")
                .as_str()
        ),
        "the porcelain seam keeps the full document"
    );
    assert!(!result.text_omitted);
}

#[test]
fn element_edit_result_honors_include_text() {
    let vault = temp_vault("element-text-policy");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    let outcome = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[nask_core::element_ops::ElementOp::FrontmatterSet(
            nask_core::element_ops::FrontmatterSetOp {
                field: "owner".to_string(),
                value: "bob".to_string(),
                string: None,
            },
        )],
        false,
        false,
    )
    .expect("element edit");
    assert_eq!(outcome.result.text, None);
    assert!(outcome.result.text_omitted);
}

// Splice edits on lint-dirty docs succeed when they introduce no NEW
// findings (pre-existing findings tolerated, new findings rejected); the
// splice-path deadlock — create mints a dirty doc its own line editor
// refuses to touch — dies.

#[test]
fn splice_edit_fixing_preexisting_lint_findings_succeeds() {
    // MD022-dirty doc (no blank lines above headings): every heading
    // finding is PRE-EXISTING. The blank-line fix introduces none.
    let dirty = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Dirty\ncreated: now\nupdated: now\n---\n# Dirty\n## Summary\nsummary text\n## Context\ncontext text\n## Details\ndetails text\n## Related\nrelated text\n## History\n- 2026-08-01T10:00:00Z created\n";
    let vault = temp_vault("dirty-fix");
    write_doc(&vault, "dirty", dirty);
    let version = read_doc_version(&vault, "dirty");

    // Insert the blank line above `## Summary` (after the `# Dirty` line).
    let result = unified::line_edit_with_op(
        &vault,
        "dirty",
        &version,
        LineEditOp::insert_after(Some("# Dirty".to_string()), None, "\n"),
    )
    .expect("the lint-fixing splice edit must succeed on a pre-dirty doc");
    assert!(result.changed);
    let text = fs::read_to_string(vault.docs_dir().join("dirty.md")).expect("read");
    assert!(
        text.contains("# Dirty\n\n## Summary"),
        "the blank-line fix landed: {text}"
    );
}

#[test]
fn splice_edit_introducing_new_lint_findings_lands_with_a_warning() {
    // The splice seam's markdown gate is delta-based and its default
    // disposition is a warning — the introduced finding rides the
    // payload and the write lands.
    let vault = temp_vault("dirty-new-findings");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    // A CLEAN doc: deleting the blank line between `# Example` and
    // `## Details` INTRODUCES an MD022 finding — reported, not refused.
    let result = unified::line_edit_with_op(
        &vault,
        "example",
        &version,
        LineEditOp::remove(None, Some(11)),
    )
    .expect("the demoted lint finding must not refuse the splice edit");
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.rule.starts_with("MD")),
        "the introduced finding rides the payload: {:?}",
        result.warnings
    );
    let on_disk = fs::read_to_string(vault.docs_dir().join("example.md")).expect("read");
    assert!(
        on_disk.contains("# Example\n## Details"),
        "the demoted write lands: {on_disk}"
    );
}

// Suggestions name the read views, never CLI verbs.

#[test]
fn element_op_suggestions_are_transport_neutral() {
    let vault = temp_vault("views");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    // table_insert_row into a section without a table → the suggestion
    // names the read views (`view: section` / `view: table`), not the
    // CLI verbs.
    let error = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[nask_core::element_ops::ElementOp::TableInsertRow(
            nask_core::element_ops::TableInsertRowOp {
                path: vec!["Example".to_string(), "Summary".to_string()],
                row: vec!["1".to_string()],
            },
        )],
        false,
        false,
    )
    .unwrap_err();
    let UnifiedEditError::Rejected(rejection) = error else {
        panic!("expected a rejection, got {error}");
    };
    let suggestion = rejection.ops[0]
        .suggestion
        .as_deref()
        .expect("recovery suggestion");
    assert!(suggestion.contains("view: section"), "{suggestion}");
    assert!(suggestion.contains("view: table"), "{suggestion}");
    assert!(!suggestion.contains("nask doc "), "{suggestion}");
}

// Element ops stand on the SAME new-findings-vs-baseline lint gate as
// splice ops — equal footing, not skipped. By default a newly introduced
// rumdl finding rides the payload as a warning (the write lands); under
// `conformance.writes: block` both seams refuse it. Pre-existing
// findings pass through either way, so element edits on a pre-dirty
// (MD022) doc that introduce nothing new succeed.

#[test]
fn element_op_introducing_a_new_lint_finding_lands_with_a_warning() {
    let listy = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Listy\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Listy\n\n## Notes\n\n- alpha\n";
    let vault = temp_vault("dirty-element-new-finding");
    write_doc(&vault, "listy", listy);
    let version = read_doc_version(&vault, "listy");

    // A `*` marker against an established `-` list introduces MD004
    // (inconsistent unordered list marker style) — a NEW finding, so it
    // is reported on the payload and the element edit lands.
    let outcome = unified::edit_elements(
        &vault,
        "listy",
        &version,
        &[nask_core::element_ops::ElementOp::ItemAdd(
            nask_core::element_ops::ItemAddOp {
                path: vec!["Listy".to_string(), "Notes".to_string()],
                item: "beta".to_string(),
                bullet: Some("*".to_string()),
            },
        )],
        false,
        false,
    )
    .expect("the demoted lint finding must not refuse the element edit");
    assert!(
        outcome
            .result
            .warnings
            .iter()
            .any(|warning| warning.rule == "MD004"),
        "the introduced finding rides the payload: {:?}",
        outcome.result.warnings
    );
    let on_disk = fs::read_to_string(vault.docs_dir().join("listy.md")).unwrap();
    assert!(
        on_disk.contains("* beta"),
        "the demoted element write lands: {on_disk}"
    );
}

#[test]
fn element_edit_on_a_predirty_doc_with_consistent_marker_succeeds() {
    // The MD022-dirty doc (every finding pre-existing). The element op
    // keeps the established `-` marker, so it introduces nothing new —
    // the baseline rule passes it through. The element family must not
    // grow its own create-side deadlock.
    let dirty = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Dirty\ncreated: now\nupdated: now\n---\n# Dirty\n## Notes\n- alpha\n## History\n- 2026-08-01T10:00:00Z created\n";
    let vault = temp_vault("dirty-element-ok");
    write_doc(&vault, "dirty", dirty);
    let version = read_doc_version(&vault, "dirty");

    let outcome = unified::edit_elements(
        &vault,
        "dirty",
        &version,
        &[nask_core::element_ops::ElementOp::ItemAdd(
            nask_core::element_ops::ItemAddOp {
                path: vec!["Dirty".to_string(), "Notes".to_string()],
                item: "beta".to_string(),
                bullet: None,
            },
        )],
        false,
        false,
    )
    .expect("the equal-footing baseline rule must pass pre-existing findings through");
    assert!(outcome.result.changed);
    // Delta-only reporting: the pre-dirty findings do not ride the
    // payload — the element op introduced nothing new.
    assert!(
        outcome.result.warnings.is_empty(),
        "no finding was introduced, so the payload carries none: {:?}",
        outcome.result.warnings
    );
}

// EVERY element-op failure suggestion is transport-neutral — the CLI
// porcelain verbs never leak into a wire-facing suggestion. Listed reads
// are named by their `view:` vocabulary (elements) or the read
// views.

#[test]
fn codeblock_and_details_index_suggestions_are_transport_neutral() {
    let vault = temp_vault("block-indices");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    let error = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[nask_core::element_ops::ElementOp::CodeblockEdit(
            nask_core::element_ops::CodeblockEditOp {
                index: 99,
                lang: None,
                content: Some("x".to_string()),
            },
        )],
        false,
        false,
    )
    .unwrap_err();
    let UnifiedEditError::Rejected(rejection) = error else {
        panic!("expected a rejection, got {error}");
    };
    let suggestion = rejection.ops[0].suggestion.as_deref().expect("suggestion");
    assert!(suggestion.contains("view: codeblock"), "{suggestion}");
    assert!(
        !suggestion.contains("nask doc"),
        "CLI verbs must not leak: {suggestion}"
    );

    let error = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[nask_core::element_ops::ElementOp::DetailsEdit(
            nask_core::element_ops::DetailsEditOp {
                index: 99,
                summary: None,
                content: Some("x".to_string()),
            },
        )],
        false,
        false,
    )
    .unwrap_err();
    let UnifiedEditError::Rejected(rejection) = error else {
        panic!("expected a rejection, got {error}");
    };
    let suggestion = rejection.ops[0].suggestion.as_deref().expect("suggestion");
    assert!(suggestion.contains("view: details"), "{suggestion}");
    assert!(!suggestion.contains("nask doc"), "{suggestion}");
}

#[test]
fn link_and_relations_suggestions_are_transport_neutral() {
    let vault = temp_vault("link-fallbacks");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    // Link-edit index failure: the LINK_FALLBACK names the view:
    // link / view: wikilink listings, never CLI verbs.
    let error = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[nask_core::element_ops::ElementOp::LinkEdit(
            nask_core::element_ops::LinkEditOp {
                index: 99,
                label: None,
                uri: None,
                path: vec!["Example".to_string(), "Related".to_string()],
            },
        )],
        false,
        false,
    )
    .unwrap_err();
    let UnifiedEditError::Rejected(rejection) = error else {
        panic!("expected a rejection, got {error}");
    };
    let suggestion = rejection.ops[0].suggestion.as_deref().expect("suggestion");
    assert!(suggestion.contains("view: link"), "{suggestion}");
    assert!(suggestion.contains("view: wikilink"), "{suggestion}");
    assert!(!suggestion.contains("nask doc"), "{suggestion}");
}

// ---------------------------------------------------------------------------
// edit-outcome classification + local telemetry
// ---------------------------------------------------------------------------

#[test]
fn the_match_taxonomy_reserves_healed_for_stage_c() {
    // The taxonomy carries the reserved `healed` arm on the wire, but
    // the current cascade never produces it.
    use nask_core::line_edit::MatchKind;
    assert_eq!(MatchKind::Healed.as_str(), "healed");
    assert!(
        MatchKind::Healed.is_approximate(),
        "healed results must be verified"
    );
    assert_eq!(
        serde_json::to_value(MatchKind::Healed).unwrap(),
        serde_json::Value::String("healed".to_string())
    );

    // The tolerant cascade never yields the reserved arm.
    let vault = temp_vault("telemetry-healed");
    let doc = vault.root.join("docs").join("t.md");
    fs::create_dir_all(vault.root.join("docs")).unwrap();
    fs::write(&doc, "# T\n\nalpha beta\n").unwrap();
    for anchor in ["alpha beta", "alpha  beta", "alpha beta!", "zzz"] {
        let Ok(resolved) =
            nask_core::line_edit::resolve_line_tolerant("# T\n\nalpha beta\n", Some(anchor), None)
        else {
            continue;
        };
        assert_ne!(
            resolved.kind,
            MatchKind::Healed,
            "the Stage A/B cascade must never produce the reserved arm"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_results_carry_the_did_heal_slot() {
    let vault = temp_vault("telemetry-did-heal");
    let doc = vault.root.join("docs").join("t.md");
    fs::create_dir_all(vault.root.join("docs")).unwrap();
    fs::write(&doc, "# T\n\nalpha beta\n").unwrap();

    let request = unified::UnifiedEditRequest {
        target: "t".to_string(),
        version: unified::read(&vault, "t", UnifiedReadOptions::default())
            .unwrap()
            .read
            .version,
        operations: vec![UnifiedEditOp {
            kind: unified::UnifiedEditKind::Update,
            text: "alpha gamma".to_string(),
            range: Some((3, 3)),
            section: None,
        }],
        dry_run: false,
        include_text: false,
    };
    let result = unified::edit(&vault, &request).expect("edit");
    assert!(
        !result.did_heal,
        "Stage A/B never heals — the slot is reserved"
    );
    let json = serde_json::to_value(&result).unwrap();
    // Absent-when-false keeps the wire shape unchanged for the default
    // flow.
    assert!(json.get("did_heal").is_none() || json["did_heal"] == false);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_edit_seam_emits_a_bounded_local_telemetry_event() {
    let vault = temp_vault("telemetry-event");
    let doc = vault.root.join("docs").join("t.md");
    fs::create_dir_all(vault.root.join("docs")).unwrap();
    fs::write(&doc, "# T\n\nalpha beta\n").unwrap();
    let version = unified::read(&vault, "t", UnifiedReadOptions::default())
        .unwrap()
        .read
        .version;

    // Success: the event classifies the match.
    let request = unified::UnifiedEditRequest {
        target: "t".to_string(),
        version,
        operations: vec![UnifiedEditOp {
            kind: unified::UnifiedEditKind::Update,
            text: "alpha gamma".to_string(),
            range: Some((3, 3)),
            section: None,
        }],
        dry_run: false,
        include_text: false,
    };
    let event =
        nask_core::telemetry::edit_outcome("edit", &unified::edit(&vault, &request).expect("edit"));
    let parsed: serde_json::Value = serde_json::from_str(&event).expect("one JSON line");
    assert_eq!(parsed["event"], "editToolOutcome");
    assert_eq!(parsed["tool"], "edit");
    assert_eq!(parsed["match_kind"], "exact");
    assert_eq!(parsed["did_heal"], false);
    // The file has no frontmatter id — it classifies as `plain` (the
    // bounded target-kind token).
    assert_eq!(parsed["doc_type"], "plain");
    let fields: Vec<_> = parsed.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        vec![
            "event",
            "tool",
            "match_kind",
            "did_heal",
            "doc_type",
            "class"
        ],
        "the event schema is bounded — exactly the six metadata fields: {fields:?}"
    );
    assert_eq!(
        parsed["class"], "none",
        "success carries no precondition class"
    );

    // Failure: the rejection classifies as match_kind "none".
    let stale = unified::UnifiedEditRequest {
        target: "t".to_string(),
        version: "sha256:stale".to_string(),
        operations: vec![UnifiedEditOp {
            kind: unified::UnifiedEditKind::Update,
            text: "x".to_string(),
            range: Some((3, 3)),
            section: None,
        }],
        dry_run: false,
        include_text: false,
    };
    let _ = unified::edit(&vault, &stale).expect_err("stale token must reject");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// edit results as verification reports
// ---------------------------------------------------------------------------

#[test]
fn edit_result_reports_reparse_and_zero_new_lint_findings() {
    // A successful mutation returns the verification report — the result
    // re-parses and the post-edit lint count is zero on a clean
    // structural edit.
    let vault = temp_vault("verify-clean");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let version = read.version.clone();

    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version,
            operations: vec![UnifiedEditOp::update_lines(
                14,
                14,
                "edited body".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("applied");
    assert!(applied.changed);
    assert!(applied.reparse_ok, "the result must re-parse");
    assert_eq!(
        applied.new_lint_findings, 0,
        "clean edit: no new lint findings ({})",
        applied.new_lint_findings
    );
    assert!(
        applied.version.starts_with("sha256:"),
        "new version reported"
    );
    assert!(
        applied.history_entry.is_some(),
        "history appended for a doc edit"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_result_reports_resolved_and_broken_links() {
    // The report classifies the edited document's forward links through
    // the post-edit graph.
    let vault = temp_vault("verify-links");
    // A target doc the edited doc will link.
    write_doc(&vault, "other", "# Other\n\nbody\n");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let version = read.version.clone();

    // Replace the Details body to introduce one resolved + one broken
    // wikilink.
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version,
            operations: vec![UnifiedEditOp::update_lines(
                14,
                14,
                "see [[other]] and [[no-such-target]]".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("applied");
    assert!(applied.changed);
    assert!(
        applied.links_resolved >= 1,
        "the resolving wikilink counts ({})",
        applied.links_resolved
    );
    assert!(
        applied.links_broken >= 1,
        "the dangling wikilink counts ({})",
        applied.links_broken
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn line_edit_tolerant_result_carries_verification_report() {
    // The tolerant line seam's result carries the same verification
    // report (reparse/lint/links) as the batch seam.
    let vault = temp_vault("verify-tolerant");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let version = read.version.clone();

    // A whitespace-variant anchor resolve through the tolerant tier
    // (whitespace-normalized match).
    let op = LineEditOp::replace(Some("  body".to_string()), None, "replaced-prose");
    let applied = unified::line_edit(&vault, "example", &version, &[op]).expect("line edit");
    assert!(applied.changed);
    assert_ne!(
        applied.match_kind,
        nask_core::line_edit::MatchKind::Exact,
        "the whitespace-variant anchor is a tolerant match"
    );
    assert!(applied.reparse_ok, "tolerant result re-parses");
    assert!(
        applied.links_resolved == 0 && applied.links_broken == 0,
        "no links in the replaced prose ({},{})",
        applied.links_resolved,
        applied.links_broken
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn failed_edit_reports_diagnostics_without_partial_writes() {
    // A rejected batch reports diagnostics (the one envelope) and writes
    // zero bytes — the "failed mutations report diagnostics without
    // partial writes" contract.
    let vault = temp_vault("verify-rejected");
    write_doc(&vault, "example", &doc_text());
    let before = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();

    // A stale token rejects with a per-op verdict carrying the tokens.
    let err = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: "sha256:stale".to_string(),
            operations: vec![UnifiedEditOp::update_lines(14, 14, "boom".to_string())],
            dry_run: false,
            include_text: true,
        },
    )
    .expect_err("stale version must reject");
    let message = err.to_string();
    assert!(
        message.contains("stale") && message.contains("re-read"),
        "diagnostic names the stale token and recovery: {message}"
    );
    assert_eq!(
        fs::read_to_string(vault.docs_dir().join("example.md")).unwrap(),
        before,
        "no partial write on rejection"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// one token/CAS rule on both transports — any current token applies,
// only a CAS-stale token rejects; no session read state exists.
// ---------------------------------------------------------------------------

#[test]
fn current_token_applies_to_a_splice_without_session_state() {
    // A current token from a bare `unified::read` (which never enters
    // session state) applies at the write boundary; the mutation result's
    // own token continues the edit->edit chain.
    let vault = temp_vault("cas-current");
    write_doc(&vault, "example", &doc_text());
    let first = read_doc_version(&vault, "example");
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: first,
            operations: vec![UnifiedEditOp::update_lines(
                14,
                14,
                "changed once".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("a current token applies");
    assert!(applied.changed);

    let second = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: applied.version,
            operations: vec![UnifiedEditOp::update_lines(
                14,
                14,
                "changed twice".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("the mutation result token continues the edit->edit chain");
    assert!(second.changed, "the second edit must change the file");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn stale_token_rejects_at_the_write_boundary() {
    // Staleness is the only rejection class — the verdict carries both
    // tokens and nothing is written.
    let vault = temp_vault("cas-stale");
    write_doc(&vault, "example", &doc_text());
    let stale = read_doc_version(&vault, "example");
    // The file advances without the token being consumed.
    let path = vault.docs_dir().join("example.md");
    let advanced = fs::read_to_string(&path)
        .unwrap()
        .replace("body", "advanced");
    fs::write(&path, &advanced).unwrap();

    let err = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version: stale,
            operations: vec![UnifiedEditOp::update_lines(14, 14, "boom".to_string())],
            dry_run: false,
            include_text: true,
        },
    )
    .expect_err("a stale token must reject");
    let message = err.to_string();
    assert!(
        message.contains("stale"),
        "the verdict names staleness: {message}"
    );
    assert!(
        message.contains("re-read"),
        "the verdict carries the recovery: {message}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        advanced,
        "no partial write on the stale rejection"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_applies_with_a_current_token_without_session_state() {
    // The prose fast-follow keeps its own CAS — a current token applies
    // with no session read behind it, and the pre-edit token rejects once
    // stale.
    let vault = temp_vault("cas-search-replace");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");
    let applied =
        unified::search_replace(&vault, "example", &version, "body", "replaced body", false)
            .expect("a current token applies");
    assert!(applied.changed);
    let reread = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(reread.contains("replaced body"), "{reread}");

    let err = unified::search_replace(&vault, "example", &version, "replaced body", "again", false)
        .expect_err("a stale token must reject");
    assert!(err.to_string().contains("stale"), "{err}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_elements_applies_with_a_current_token_without_session_state() {
    // The element-op seam keeps its own CAS — a current token applies
    // with no session read behind it, and a stale token rejects per op.
    let vault = temp_vault("cas-elements");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");
    let ops = [ElementOp::FrontmatterSet(
        nask_core::element_ops::FrontmatterSetOp {
            field: "owner".into(),
            value: "bob".into(),
            string: None,
        },
    )];
    let applied = unified::edit_elements(&vault, "example", &version, &ops, false, false)
        .expect("a current token applies");
    assert!(applied.result.changed);
    let err = unified::edit_elements(&vault, "example", &version, &ops, false, false)
        .expect_err("a stale token must reject");
    assert!(err.to_string().contains("stale"), "{err}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn every_version_returning_view_token_applies_without_session_state() {
    // A token served by ANY version-returning read view is a valid
    // freshness proof — the write boundary CASes it and no session state
    // is involved.
    let doc = concat!(
        "---\nid: NASK-cccccc\ntype: doc\ntitle: Views\ncreated: now\nupdated: now\n---\n",
        "\n# Views\n\n## Summary\n\nsummary text\n\n",
        "## Data\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n",
        "## History\n\n- 2026-08-01T10:00:00Z created\n"
    );
    let section = |title: &str| nask_core::unified::ReadViewOptions {
        section: vec![title.to_string()],
        ..nask_core::unified::ReadViewOptions::default()
    };
    let cases: Vec<(&str, ReadView, ReadViewOptions)> = vec![
        ("full", ReadView::Full, ReadViewOptions::default()),
        (
            "full-range",
            ReadView::Full,
            ReadViewOptions {
                range: Some((1, 4)),
                ..ReadViewOptions::default()
            },
        ),
        ("map", ReadView::Map, ReadViewOptions::default()),
        (
            "slice",
            ReadView::Slice,
            ReadViewOptions {
                range: Some((1, 4)),
                ..ReadViewOptions::default()
            },
        ),
        ("markdown", ReadView::Markdown, ReadViewOptions::default()),
        ("version", ReadView::Version, ReadViewOptions::default()),
        ("meta", ReadView::Meta, ReadViewOptions::default()),
        ("section", ReadView::Section, section("Summary")),
        ("table", ReadView::Table, section("Data")),
        ("toc", ReadView::Toc, ReadViewOptions::default()),
        ("links", ReadView::Links, ReadViewOptions::default()),
        ("integrity", ReadView::Integrity, ReadViewOptions::default()),
    ];
    for (name, view, options) in cases {
        let vault = temp_vault(&format!("cas-view-{name}"));
        write_doc(&vault, "views", doc);
        let result = unified::read_view(&vault, "views", view, &options)
            .unwrap_or_else(|error| panic!("{name} view read: {error}"));
        let version = match &result {
            ReadViewResult::Full(payload) => payload.version.clone(),
            ReadViewResult::Map(payload) => payload.version.clone(),
            ReadViewResult::Slice(payload) => payload.version.clone(),
            ReadViewResult::Markdown(payload) => payload.version.clone(),
            ReadViewResult::Version(payload) => payload.version.clone(),
            ReadViewResult::Meta(payload) => payload.version.clone(),
            ReadViewResult::Section(payload) => payload.version.clone(),
            ReadViewResult::Table(payload) => payload.version.clone(),
            ReadViewResult::Toc(payload) => payload.version.clone(),
            ReadViewResult::Links(payload) => payload.version.clone(),
            ReadViewResult::Integrity(payload) => payload.version.clone(),
            other => panic!("{name}: unexpected result {other:?}"),
        };
        let text = fs::read_to_string(vault.docs_dir().join("views.md")).unwrap();
        let probe = text
            .lines()
            .position(|line| line == "summary text")
            .expect("probe line")
            + 1;
        let applied = unified::edit(
            &vault,
            &unified::UnifiedEditRequest {
                target: "views".to_string(),
                version,
                operations: vec![UnifiedEditOp::update_lines(
                    probe,
                    probe,
                    format!("changed by {name}"),
                )],
                dry_run: false,
                include_text: true,
            },
        )
        .unwrap_or_else(|error| panic!("{name}: its served token must apply: {error}"));
        assert!(applied.changed, "{name}: the edit must change the file");
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[test]
fn issue_read_token_applies_without_session_state() {
    // Issue targets obey the same rule — a read token applies at the
    // write boundary with no session state involved.
    let vault = temp_vault("cas-issue");
    let issue =
        nask_core::issue::create_issue(&vault, "cas issue", Some("body")).expect("create issue");
    let read = unified::read(&vault, &issue.id, UnifiedReadOptions::default()).expect("issue read");
    let applied = unified::edit_elements(
        &vault,
        &issue.id,
        &read.version,
        &[ElementOp::LineReplace(LineReplaceOp {
            anchor: Some("body".into()),
            line: None,
            content: "changed issue body".into(),
        })],
        false,
        false,
    )
    .expect("a current issue token applies");
    assert!(
        applied.result.changed,
        "the edit must change the issue file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_section_splice_that_would_demote_the_next_heading_is_refused() {
    // The splice hazard on an issue target: a section-scoped `update`
    // whose payload drops the range's trailing separator would glue the
    // following heading onto the payload's last line, demote it to body
    // text, and report zero new lint findings. Refused loudly with the
    // fix named; the separator-carrying payload stays valid.
    let vault = temp_vault("issue-splice-demotion");
    let issue = nask_core::issue::create_issue(
        &vault,
        "splice demotion",
        Some("## Context\n\nCONTEXT-MARKER\n\n## Evidence\n\nEVIDENCE-MARKER"),
    )
    .expect("create issue");
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).expect("issue path");
    let before = fs::read_to_string(&path).expect("read");
    let read = unified::read(&vault, &issue.id, UnifiedReadOptions::default()).expect("issue read");

    let demoting = UnifiedEditOp {
        kind: nask_core::unified::UnifiedEditKind::Update,
        text: "## Context\n\nCONTEXT-VIA-EDIT-NONL".to_string(),
        range: None,
        section: Some(vec!["Context".to_string()]),
    };
    let error = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: issue.id.clone(),
            version: read.version.clone(),
            operations: vec![demoting],
            dry_run: false,
            include_text: true,
        },
    )
    .expect_err("the demotion must be refused");
    let message = error.to_string();
    assert!(
        message.contains("merges the following heading") && message.contains("separator"),
        "the refusal names the merge and the separator contract: {message}"
    );
    assert_eq!(
        fs::read_to_string(&path).expect("re-read"),
        before,
        "nothing written by the refusal"
    );

    // The separator-carrying payload stays valid and keeps `## Evidence`
    // a heading.
    let read = unified::read(&vault, &issue.id, UnifiedReadOptions::default()).expect("re-read");
    let valid = UnifiedEditOp {
        kind: nask_core::unified::UnifiedEditKind::Update,
        text: "## Context\n\nCONTEXT-VIA-EDIT\n\n".to_string(),
        range: None,
        section: Some(vec!["Context".to_string()]),
    };
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: issue.id,
            version: read.version.clone(),
            operations: vec![valid],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("the separator-carrying payload stays valid");
    assert!(applied.changed);
    let after = fs::read_to_string(&path).expect("read after");
    assert!(after.contains("## Evidence"), "{after}");
    assert!(after.contains("CONTEXT-VIA-EDIT"), "{after}");
    fs::remove_dir_all(&vault.root).ok();
}

#[expect(
    clippy::too_many_lines,
    reason = "the scenario reads as one sequence; splitting would scatter the fixtures and assertions"
)]
#[test]
fn replace_drops_the_trailing_separator_with_a_warning_while_update_preserves_it() {
    // `replace` writes the payload exactly as supplied — a payload
    // without the selected range's trailing separator drops it, the
    // following line joins the payload's last line, and later line
    // numbers shift. A loud advisory names the class; `update` preserves
    // the termination and warns nothing.
    // The probe region is plain prose so the separator drop stays
    // lint-clean (a heading below the consumed blank would trip MD022).
    let probe_doc = concat!(
        "---\nid: NASK-eeeeee\ntype: doc\ntitle: Probe\ncreated: now\nupdated: now\n---\n",
        "\n# Probe\n\n## Summary\n\nP1\n\nMID\n\nP2\n\nTAIL\n\n",
        "## Context\n\nctx\n\n## Details\n\ndet\n\n## Related\n\nrel\n\n",
        "## History\n\n- 2026-08-01T10:00:00Z created\n"
    );
    let vault = temp_vault("replace-separator-warn");
    write_doc(&vault, "probe", probe_doc);
    let version = read_doc_version(&vault, "probe");
    let replace_op = UnifiedEditOp {
        kind: nask_core::unified::UnifiedEditKind::Replace,
        text: "r1\nr2".to_string(),
        range: Some((15, 15)),
        section: None,
    };
    // Dry run: the advisory rides the simulated result.
    let dry = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "probe".to_string(),
            version: version.clone(),
            operations: vec![replace_op.clone()],
            dry_run: true,
            include_text: true,
        },
    )
    .expect("dry-run replace");
    assert_eq!(
        dry.advisories.len(),
        1,
        "one advisory: {:?}",
        dry.advisories
    );
    assert!(
        dry.advisories[0].contains("drops the trailing line separator"),
        "the class is named: {}",
        dry.advisories[0]
    );
    assert!(
        dry.advisories[0].contains("kind=update"),
        "the alternative is named: {}",
        dry.advisories[0]
    );
    // The following line stays put (the payload's missing newline is
    // absorbed by the consumed blank separator) — the advisory must not
    // claim a phantom +1 shift.
    assert!(
        !dry.advisories[0].contains("shift by +1"),
        "the drop-class shift is not overstated: {}",
        dry.advisories[0]
    );
    assert!(
        dry.advisories[0].contains("no following line-number shift"),
        "the real (zero) shift is reported: {}",
        dry.advisories[0]
    );
    assert!(
        dry.advisories[0].contains("blank separator is consumed"),
        "the consumed blank class is named when a blank follows: {}",
        dry.advisories[0]
    );

    // Apply the replace: the following blank separator is consumed.
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "probe".to_string(),
            version,
            operations: vec![replace_op],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("apply replace");
    assert_eq!(applied.advisories.len(), 1);
    let text = fs::read_to_string(vault.docs_dir().join("probe.md")).expect("reread");
    assert!(
        text.contains("\n\nr1\nr2\nP2"),
        "the following blank is consumed by the exact payload: {text}"
    );

    // `update` on the same shape preserves the following blank line and
    // carries no advisory.
    let vault2 = temp_vault("update-separator-preserve");
    write_doc(&vault2, "probe", probe_doc);
    let version2 = read_doc_version(&vault2, "probe");
    let updated = unified::edit(
        &vault2,
        &unified::UnifiedEditRequest {
            target: "probe".to_string(),
            version: version2,
            operations: vec![UnifiedEditOp {
                kind: nask_core::unified::UnifiedEditKind::Update,
                text: "u1\nu2".to_string(),
                range: Some((15, 15)),
                section: None,
            }],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("apply update");
    assert!(
        updated.advisories.is_empty(),
        "update preserves the separation, no advisory: {:?}",
        updated.advisories
    );
    let text2 = fs::read_to_string(vault2.docs_dir().join("probe.md")).expect("reread");
    assert!(
        text2.contains("u1\nu2\n\nP2"),
        "update preserves the following blank line: {text2}"
    );
}

#[test]
fn replace_line_count_change_carries_the_advisory_too() {
    // A terminated 1-line -> 2-line replace keeps every separator but
    // still shifts the following line numbers; the advisory names the
    // count change.
    let probe_doc = concat!(
        "---\nid: NASK-eeeeee\ntype: doc\ntitle: Probe\ncreated: now\nupdated: now\n---\n",
        "\n# Probe\n\n## Summary\n\nP1\n\nMID\n\nP2\n\nTAIL\n\n",
        "## Context\n\nctx\n\n## Details\n\ndet\n\n## Related\n\nrel\n\n",
        "## History\n\n- 2026-08-01T10:00:00Z created\n"
    );
    let vault = temp_vault("replace-line-count-warn");
    write_doc(&vault, "probe", probe_doc);
    let version = read_doc_version(&vault, "probe");
    let result = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "probe".to_string(),
            version,
            operations: vec![UnifiedEditOp {
                kind: nask_core::unified::UnifiedEditKind::Replace,
                text: "r1\nr2\n".to_string(),
                range: Some((15, 15)),
                section: None,
            }],
            dry_run: true,
            include_text: true,
        },
    )
    .expect("dry-run line-count replace");
    assert_eq!(result.advisories.len(), 1, "{:?}", result.advisories);
    assert!(
        result.advisories[0].contains("changes the following line count"),
        "the line-count class is named: {}",
        result.advisories[0]
    );
}

#[test]
fn replace_without_a_line_structure_change_carries_no_advisory() {
    // A byte-exact no-op replace and a same-structure content replacement
    // change nothing about the line structure — neither may carry the
    // "1 selected line(s) become 1; shift by +0" false positive.
    let probe_doc = concat!(
        "---\nid: NASK-eeeeee\ntype: doc\ntitle: Probe\ncreated: now\nupdated: now\n---\n",
        "\n# Probe\n\n## Summary\n\nP1\n\nMID\n\nP2\n\nTAIL\n\n",
        "## Context\n\nctx\n\n## Details\n\ndet\n\n## Related\n\nrel\n\n",
        "## History\n\n- 2026-08-01T10:00:00Z created\n"
    );
    let vault = temp_vault("replace-structure-noop");
    write_doc(&vault, "probe", probe_doc);
    let version = read_doc_version(&vault, "probe");
    let replace = |text: &str| UnifiedEditOp {
        kind: nask_core::unified::UnifiedEditKind::Replace,
        text: text.to_string(),
        range: Some((15, 15)),
        section: None,
    };
    // Byte-exact no-op: the selected line is `MID\n`.
    let noop = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "probe".to_string(),
            version: version.clone(),
            operations: vec![replace("MID\n")],
            dry_run: true,
            include_text: true,
        },
    )
    .expect("dry-run no-op replace");
    assert!(
        noop.advisories.is_empty(),
        "a byte-exact no-op must not warn: {:?}",
        noop.advisories
    );
    // Same-structure content change: one terminated line for one
    // terminated line — no advisory either.
    let same_structure = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "probe".to_string(),
            version,
            operations: vec![replace("Other\n")],
            dry_run: true,
            include_text: true,
        },
    )
    .expect("dry-run same-structure replace");
    assert!(
        same_structure.advisories.is_empty(),
        "a same-structure replacement must not warn: {:?}",
        same_structure.advisories
    );
}

#[test]
fn coordinate_edit_refuses_a_trashed_issue() {
    // A body splice on a trashed target must not materialize a live file
    // over the deletion.
    let vault = temp_vault("trash-coord-edit");
    let issue =
        nask_core::issue::create_issue(&vault, "Trash coord", Some("body")).expect("create issue");
    let token = issue.version();
    nask_core::issue::delete_issue_checked(&vault, &issue.id, &token).expect("delete");
    let trashed = nask_core::archive::read_trashed(&vault, &issue.id)
        .unwrap()
        .expect("trash record");
    assert_eq!(trashed.version(), token, "the delete preserves the fold");
    let error = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: issue.id.clone(),
            version: trashed.version(),
            operations: vec![UnifiedEditOp::update_lines(14, 14, "rewritten".to_string())],
            dry_run: false,
            include_text: true,
        },
    )
    .expect_err("a body splice on a trashed issue must refuse");
    assert!(
        error.to_string().contains("trashed"),
        "the refusal is loud: {error}"
    );
    assert!(
        nask_core::issue::find_issue_path(&vault, &issue.id).is_err(),
        "no live file may be resurrected"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn element_edit_refuses_a_trashed_issue() {
    // The element-op archived path refuses a trash record — a
    // comment_add must not mutate the deleted record in place.
    let vault = temp_vault("trash-element-edit");
    let issue = nask_core::issue::create_issue(&vault, "Trash element", Some("body"))
        .expect("create issue");
    let token = issue.version();
    nask_core::issue::delete_issue_checked(&vault, &issue.id, &token).expect("delete");
    let trashed = nask_core::archive::read_trashed(&vault, &issue.id)
        .unwrap()
        .expect("trash record");
    let error = unified::edit_elements(
        &vault,
        &issue.id,
        &trashed.version(),
        &[ElementOp::CommentAdd(
            nask_core::element_ops::CommentAddOp {
                body: "comment on trash".to_string(),
                reply_to: None,
            },
        )],
        false,
        false,
    )
    .expect_err("an element edit on a trashed issue must refuse");
    assert!(
        error.to_string().contains("trashed"),
        "the refusal is loud: {error}"
    );
    assert!(
        nask_core::issue::find_issue_path(&vault, &issue.id).is_err(),
        "no live file may be resurrected"
    );
    let after = nask_core::archive::read_trashed(&vault, &issue.id)
        .unwrap()
        .expect("trash record");
    assert!(
        after.comments.is_empty(),
        "the deleted record is untouched: {:?}",
        after.comments
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// search_replace fast-follow (exact-first + tolerant)
// ---------------------------------------------------------------------------

#[test]
fn search_replace_exact_replaces_a_unique_anchor() {
    // The prose fast-follow replaces a unique anchor through the
    // versioned snapshot and returns the verification report.
    let vault = temp_vault("sreplace-exact");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let applied = unified::search_replace(
        &vault,
        "example",
        &read.version,
        "body",
        "replaced prose",
        false,
    )
    .expect("exact search_replace");
    assert!(applied.changed);
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(text.contains("replaced prose"), "{text}");
    assert!(!text.contains("body"), "{text}");
    // The verification report rides the result.
    assert!(applied.reparse_ok);
    assert_eq!(applied.links_broken, 0);
    assert_eq!(
        applied.match_kind,
        nask_core::line_edit::MatchKind::Exact,
        "an exact anchor is an exact match"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_tolerant_tier_matches_with_whitespace() {
    // Exact-first, then the tolerant tier — a whitespace-variant anchor
    // still resolves and replaces, classified as a tolerant match with
    // the verify hint.
    let vault = temp_vault("sreplace-tolerant");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let applied = unified::search_replace(
        &vault,
        "example",
        &read.version,
        "  body",
        "tolerant result",
        false,
    )
    .expect("tolerant search_replace");
    assert!(applied.changed);
    assert_ne!(
        applied.match_kind,
        nask_core::line_edit::MatchKind::Exact,
        "the whitespace-variant anchor is a tolerant match"
    );
    assert!(
        applied.verify_hint.is_some(),
        "tolerant matches carry the verify hint"
    );
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(text.contains("tolerant result"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_ambiguous_anchor_rejects_without_a_write() {
    // A non-unique anchor is a loud rejection with candidates, never a
    // silent or partial write.
    let vault = temp_vault("sreplace-ambiguous");
    // Two identical "body" lines from creation (the doc body + a
    // duplicated copy) so the fixture's version already covers them.
    let mut text = doc_text();
    text.push_str("\nbody\n");
    write_doc(&vault, "example", &text);
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");

    let err = unified::search_replace(&vault, "example", &read.version, "body", "x", false)
        .expect_err("ambiguous anchor must reject");
    let message = err.to_string();
    assert!(message.contains("ambiguous"), "{message}");
    let path = vault.docs_dir().join("example.md");
    let on_disk = fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains("body"), "no partial write on ambiguity");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_unmatched_anchor_rejects_with_suggestion() {
    // An unmatched anchor fails loudly with closest-line recovery and
    // nothing written.
    let vault = temp_vault("sreplace-unmatched");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let err = unified::search_replace(
        &vault,
        "example",
        &read.version,
        "no such prose anywhere",
        "x",
        false,
    )
    .expect_err("unmatched anchor must reject");
    let message = err.to_string();
    assert!(
        message.contains("suggest") || message.contains("closest"),
        "recovery guidance: {message}"
    );
    let on_disk = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(!on_disk.contains("\nx"), "nothing written");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_rejects_stale_version() {
    // The mandatory version token is validated; a stale token rejects
    // before any anchor resolution with the op-0 envelope carrying the
    // real current version.
    let vault = temp_vault("sreplace-stale");
    let path = write_doc(&vault, "example", &doc_text());
    let before = fs::read_to_string(&path).unwrap();
    let version = read_doc_version(&vault, "example");
    let err = unified::search_replace(&vault, "example", "sha256:stale", "body", "x", false)
        .expect_err("stale version must reject");
    assert!(err.to_string().contains("stale"), "{}", err);
    let UnifiedEditError::Rejected(rejection) = &err else {
        panic!("expected the op-0 rejection envelope, got {err:?}");
    };
    assert_eq!(rejection.ops.len(), 1, "{:?}", rejection.ops);
    assert_eq!(rejection.ops[0].op, 0);
    assert_eq!(
        rejection.ops[0].kind,
        nask_core::edit_batch::EditKind::Update
    );
    assert!(!rejection.ops[0].ok);
    assert_eq!(
        rejection.version.as_deref(),
        Some(version.as_str()),
        "the stale rejection carries the real current version"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_rejects_managed_protected_range() {
    // A protected-range guard — an anchor inside the managed History
    // tail is rejected loudly, never edited.
    let vault = temp_vault("sreplace-protected");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let err = unified::search_replace(
        &vault,
        "example",
        &read.version,
        "2026-08-01T10:00:00Z",
        "2020-01-01T00:00:00Z",
        false,
    )
    .expect_err("protected History anchor must reject");
    let message = err.to_string();
    assert!(
        message.contains("protected") || message.contains("History"),
        "{message}"
    );
    let on_disk = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(
        on_disk.contains("2026-08-01T10:00:00Z"),
        "the managed History entry is untouched"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_empty_anchor_is_a_loud_error() {
    // An empty anchor is a caller error, not a sweep: it keeps the per-op
    // rejection envelope.
    let vault = temp_vault("sreplace-empty");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let err = unified::search_replace(&vault, "example", &read.version, "", "x", false)
        .expect_err("empty anchor must reject");
    assert!(err.to_string().contains("non-empty anchor"), "{}", err);
    let UnifiedEditError::Rejected(rejection) = &err else {
        panic!("expected the per-op rejection envelope, got {err:?}");
    };
    assert_eq!(rejection.ops.len(), 1, "{:?}", rejection.ops);
    assert_eq!(rejection.ops[0].op, 0);
    assert!(!rejection.ops[0].ok);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// search_replace anchor-only opt-out pilot
// ---------------------------------------------------------------------------

#[test]
fn search_replace_anchor_only_applies_with_no_token() {
    // With the opt-out set and no token, the live unique anchor is the
    // ONLY freshness carrier — the call applies without a read-then-edit
    // ceremony, exact-first.
    let vault = temp_vault("sreplace-anchor-only");
    write_doc(&vault, "example", &doc_text());
    let applied =
        unified::search_replace_anchor_only(&vault, "example", "", "body", "opted in", false)
            .expect("anchor-only applies without a token");
    assert!(applied.changed, "{applied:?}");
    assert_eq!(
        applied.match_kind,
        nask_core::line_edit::MatchKind::Exact,
        "exact-first matching stays"
    );
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(text.contains("opted in"), "{text}");
    assert!(!text.contains("\nbody\n"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_anchor_only_tolerant_tier_matches_with_whitespace() {
    // The anchor-only opt-out shares the exact-first + tolerant cascade:
    // a whitespace-variant anchor still resolves with no token, and the
    // result is classified as a tolerant match carrying the verify hint.
    let vault = temp_vault("sreplace-anchor-only-tolerant");
    write_doc(&vault, "example", &doc_text());
    let applied = unified::search_replace_anchor_only(
        &vault,
        "example",
        "",
        "  body",
        "anchor-only tolerant",
        false,
    )
    .expect("anchor-only tolerant applies without a token");
    assert!(applied.changed, "{applied:?}");
    assert_ne!(
        applied.match_kind,
        nask_core::line_edit::MatchKind::Exact,
        "the whitespace-variant anchor is a tolerant match"
    );
    assert!(
        applied.verify_hint.is_some(),
        "tolerant matches carry the verify hint"
    );
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(text.contains("anchor-only tolerant"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_anchor_only_supplied_token_is_still_enforced() {
    // When a token IS supplied it is still compared and enforced,
    // whatever the opt-out — a stale token rejects loudly, a current one
    // passes.
    let vault = temp_vault("sreplace-anchor-only-token");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");

    let stale = unified::search_replace_anchor_only(
        &vault,
        "example",
        "sha256:stale",
        "body",
        "must not land",
        false,
    )
    .expect_err("a stale supplied token rejects on the anchor-only path too");
    assert!(stale.to_string().contains("stale"), "{stale}");
    let on_disk = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(
        !on_disk.contains("must not land"),
        "zero bytes on the stale rejection"
    );

    let current = unified::search_replace_anchor_only(
        &vault,
        "example",
        &read.version,
        "body",
        "current ok",
        false,
    )
    .expect("a current supplied token applies");
    assert!(current.changed);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_anchor_only_ambiguous_anchor_rejects_with_candidates() {
    // Ambiguity is a hard reject on the opt-out path too — with the
    // numbered candidates and nothing written.
    let vault = temp_vault("sreplace-anchor-only-ambiguous");
    let mut text = doc_text();
    text.push_str("\nbody\n");
    write_doc(&vault, "example", &text);

    let err = unified::search_replace_anchor_only(&vault, "example", "", "body", "x", false)
        .expect_err("ambiguous anchor must reject");
    let message = err.to_string();
    assert!(message.contains("ambiguous"), "{message}");
    assert!(message.contains("candidates"), "{message}");
    let on_disk = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert_eq!(on_disk, text, "zero bytes on the ambiguity rejection");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_anchor_only_miss_rejects_with_named_recovery() {
    // An anchor miss rejects with the closest-line recovery on the
    // opt-out path too, and writes nothing.
    let vault = temp_vault("sreplace-anchor-only-miss");
    write_doc(&vault, "example", &doc_text());
    let err =
        unified::search_replace_anchor_only(&vault, "example", "", "no such line", "x", false)
            .expect_err("anchor miss must reject");
    let message = err.to_string();
    assert!(
        message.contains("closest") || message.contains("suggest"),
        "the named recovery survives: {message}"
    );
    let on_disk = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(!on_disk.contains("\nx"), "zero bytes on the miss rejection");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_anchor_only_is_region_blind_to_unrelated_drift() {
    // The anchor-only contract: whole-file freshness is knowingly given
    // up for the opted-in call. Drift OUTSIDE the anchor does not
    // reject; the token-bound default (same stale base) still does.
    let vault = temp_vault("sreplace-anchor-only-drift");
    write_doc(&vault, "example", &doc_text());
    let read = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    // Unrelated drift: replace another line with the token-bound seam.
    let op = LineEditOp::replace(Some("summary".to_string()), None, "summary moved on");
    unified::line_edit(&vault, "example", &read.version, &[op]).expect("unrelated drift lands");

    // Token-bound default with the now-stale base: rejected (the
    // whole-file false-reject class the opt-out removes).
    let stale =
        unified::search_replace(&vault, "example", &read.version, "body", "default x", false)
            .expect_err("the default is still whole-file token-bound");
    assert!(stale.to_string().contains("stale"), "{stale}");

    // Anchor-only with the same stale base and NO token: applies,
    // replaces only the matched region.
    let applied =
        unified::search_replace_anchor_only(&vault, "example", "", "body", "region edit", false)
            .expect("anchor-only ignores unrelated drift");
    assert!(applied.changed);
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(text.contains("region edit"), "{text}");
    assert!(
        text.contains("summary moved on"),
        "the concurrent region survives: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_default_still_rejects_without_a_token() {
    // The default behaviour is unchanged: the token-bound default still
    // produces the typed `precondition_required` class with no token,
    // through the op-0 envelope carrying the real current version.
    let vault = temp_vault("sreplace-default-token");
    let path = write_doc(&vault, "example", &doc_text());
    let before = fs::read_to_string(&path).unwrap();
    let version = read_doc_version(&vault, "example");
    let err = unified::search_replace(&vault, "example", "", "body", "x", false)
        .expect_err("the default requires a token");
    let message = err.to_string();
    assert!(message.contains("missing version token"), "{message}");
    let UnifiedEditError::Rejected(rejection) = &err else {
        panic!("expected the per-op rejection envelope, got {err:?}");
    };
    assert!(!rejection.applied);
    assert_eq!(rejection.ops.len(), 1, "{:?}", rejection.ops);
    assert_eq!(rejection.ops[0].op, 0);
    assert_eq!(
        rejection.ops[0].kind,
        nask_core::edit_batch::EditKind::Update
    );
    assert!(!rejection.ops[0].ok);
    assert_eq!(
        rejection.class.as_deref(),
        Some("precondition_required"),
        "the typed class rides the envelope"
    );
    assert_eq!(
        rejection.version.as_deref(),
        Some(version.as_str()),
        "the missing-token rejection carries the real current version"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_dry_run_rejects_with_op_zero_envelope_and_writes_nothing() {
    // `dry_run` + `search_replace` rejects loudly before anchor
    // resolution and token checks, in both the token-bound default and
    // the anchor-only opt-out, carrying the target's current version and
    // writing zero bytes — even when the supplied token is stale or
    // missing.
    let vault = temp_vault("sreplace-dry-run-reject");
    let path = write_doc(&vault, "example", &doc_text());
    let before = fs::read_to_string(&path).unwrap();
    let version = read_doc_version(&vault, "example");
    let assert_dry_run_rejection = |err: &UnifiedEditError, case: &str| {
        let UnifiedEditError::Rejected(rejection) = err else {
            panic!("{case}: expected the op-0 rejection envelope, got {err:?}");
        };
        assert!(!rejection.applied, "{case}");
        assert_eq!(rejection.ops.len(), 1, "{case}: {:?}", rejection.ops);
        let verdict = &rejection.ops[0];
        assert_eq!(verdict.op, 0, "{case}");
        assert_eq!(
            verdict.kind,
            nask_core::edit_batch::EditKind::Update,
            "{case}"
        );
        assert!(!verdict.ok, "{case}");
        assert_eq!(
            verdict.reason.as_deref(),
            Some(
                "dry_run is not supported for search_replace (the prose fast-follow applies through the single-op line seam)"
            ),
            "{case}"
        );
        assert_eq!(
            verdict.suggestion.as_deref(),
            Some(
                "drop dry_run to apply the replacement, or use a coordinate splice or element op for a simulated edit"
            ),
            "{case}"
        );
        assert_eq!(
            rejection.version.as_deref(),
            Some(version.as_str()),
            "{case}: the rejection carries the target's current token"
        );
    };
    for (case, anchor_only, supplied_version) in [
        ("token-bound current token", false, version.as_str()),
        ("token-bound stale token", false, "sha256:stale"),
        ("token-bound missing token", false, ""),
        ("anchor-only missing token", true, ""),
        ("anchor-only stale token", true, "sha256:stale"),
    ] {
        let err = if anchor_only {
            unified::search_replace_anchor_only(
                &vault,
                "example",
                supplied_version,
                "no such anchor resolves nowhere",
                "x",
                true,
            )
            .expect_err("the anchor-only class rejects dry_run too")
        } else {
            unified::search_replace(
                &vault,
                "example",
                supplied_version,
                "no such anchor resolves nowhere",
                "x",
                true,
            )
            .expect_err("the token-bound default rejects dry_run")
        };
        assert_dry_run_rejection(&err, case);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            before,
            "{case}: the dry-run rejection writes nothing"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_anchor_only_pilot_counters_are_per_class() {
    // The counters are process-global statics, so the EXACT per-class
    // deltas are proven in the dedicated `search_replace_counters_test.rs`
    // binary (isolation); this shared binary proves the direction of each
    // fault class.
    use nask_core::telemetry::{SearchReplaceClass, search_replace_counters};
    let vault = temp_vault("sreplace-counters");
    write_doc(&vault, "example", &doc_text());

    let before = search_replace_counters(SearchReplaceClass::AnchorOnly);

    // Success: calls bump, no fault.
    unified::search_replace_anchor_only(&vault, "example", "", "body", "counter one", false)
        .expect("anchor-only applies");
    let after_success = search_replace_counters(SearchReplaceClass::AnchorOnly);
    assert!(after_success.calls > before.calls, "calls bump per class");

    // Miss: the anchor-miss fault bumps.
    let _ = unified::search_replace_anchor_only(&vault, "example", "", "no such line", "x", false)
        .expect_err("miss rejects");
    let after_miss = search_replace_counters(SearchReplaceClass::AnchorOnly);
    assert!(
        after_miss.anchor_miss > before.anchor_miss,
        "anchor-miss counted for the anchor-only class"
    );

    // Ambiguity: the ambiguity fault bumps (two identical anchors).
    let mut text = doc_text();
    text.push_str("\nbody\n");
    write_doc(&vault, "example", &text);
    let _ = unified::search_replace_anchor_only(&vault, "example", "", "body", "x", false)
        .expect_err("ambiguity rejects");
    let after_ambiguous = search_replace_counters(SearchReplaceClass::AnchorOnly);
    assert!(
        after_ambiguous.ambiguity > before.ambiguity,
        "ambiguity counted for the anchor-only class"
    );

    // Stale + false reject on the token-bound class: the rejection is
    // stale AND its unique anchor still resolves clean against the live
    // bytes — the friction the opt-out exists to remove.
    let token_bound_before = search_replace_counters(SearchReplaceClass::TokenBound);
    let _ = unified::search_replace(&vault, "example", "sha256:stale", "summary", "x", false)
        .expect_err("stale token-bound rejects");
    let token_bound_after = search_replace_counters(SearchReplaceClass::TokenBound);
    assert!(
        token_bound_after.stale > token_bound_before.stale,
        "stale counted for the token-bound class"
    );
    assert!(
        token_bound_after.false_reject > token_bound_before.false_reject,
        "a stale rejection whose anchor still applies is the false-reject class"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// verification link counts ride a FRESH graph, flagged on failure
// ---------------------------------------------------------------------------

#[test]
fn edit_verification_rides_fresh_post_edit_graph_under_notify_policy() {
    // with_edit_verification must not compute link counts from the CACHED
    // vault graph: under `graph.stale_policy = notify` a persisted edit's
    // counts would ride the PRE-edit graph, so a link to a node created
    // after the cache prime would be reported broken (the stale graph
    // lacks it). The report rides a FRESH post-mutation graph like
    // `rename_report` does.
    let root = nask_core::test_support::scratch_path(format!(
        "nask-unified-verify-notify-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let vault = Vault::init(&root, "NASK").unwrap();
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(
        root.join(".nask").join("nask.yaml"),
        "version: 1\nprefix: NASK\ngraph:\n  stale_policy: notify\n",
    )
    .unwrap();
    write_doc(&vault, "example", &doc_text());
    // Prime the cache with example-only state (before `other` exists).
    nask_core::graph::build_vault_graph_cached(&vault).expect("cache prime");
    // Create the linked node AFTER the prime: the stale cached graph
    // has no `other` node.
    write_doc(&vault, "other", "# Other\n\nbody\n");
    let version = read_doc_version(&vault, "example");
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version,
            operations: vec![UnifiedEditOp::update_lines(
                14,
                14,
                "see [[other]]".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("applied");
    assert_eq!(
        applied.links_resolved, 1,
        "the FRESH post-edit graph resolves the new `other` node ({},{})",
        applied.links_resolved, applied.links_broken
    );
    assert_eq!(
        applied.links_broken, 0,
        "the post-edit link must not be reported broken against a stale graph"
    );
    assert!(applied.links_verified, "a successful fresh build verifies");
    fs::remove_dir_all(&root).ok();
}

#[test]
fn edit_verification_flags_skipped_link_check_when_graph_build_fails() {
    // A graph-build failure must not leave `links_resolved`/`links_broken`
    // at their 0/0 initialization unflagged — a failed link verification
    // would be indistinguishable from "no forward links present". The
    // report FLAGS the skipped verification.
    let vault = temp_vault("verify-graph-fail");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");
    // A non-UTF-8 `.md` file breaks the vault graph build (NotUtf8).
    fs::write(
        vault.docs_dir().join("garbage.md"),
        [0xFFu8, 0xFE, 0x00, 0x01],
    )
    .unwrap();
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version,
            operations: vec![UnifiedEditOp::update_lines(
                14,
                14,
                "see [[other]]".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("applied");
    assert!(
        !applied.links_verified,
        "a failed graph build must flag the skipped link check"
    );
    assert_eq!(
        applied.links_resolved, 0,
        "counts sit at 0/0 but are FLAGGED unreliable"
    );
    assert_eq!(applied.links_broken, 0);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn edit_verification_counts_markdown_links_source_relative() {
    // The edit-verification surface classifies forward markdown links
    // through the same strict source-relative resolver: a link that only
    // resolves at the vault root is reported BROKEN, and the canonical
    // relative form resolves.
    let vault = temp_vault("verify-source-relative");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    write_doc(&vault, "other", "# Other\n\nbody\n");
    let text = doc_text().replace("## Details\n\nbody", "## Details\n\n[o](./other.md)");
    write_doc(&vault, "example", &text);

    // The canonical relative form resolves.
    let version = read_doc_version(&vault, "example");
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version,
            operations: vec![UnifiedEditOp::update_lines(
                14,
                14,
                "[o](./other.md)".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("applied");
    assert_eq!(
        (applied.links_resolved, applied.links_broken),
        (1, 0),
        "the canonical source-relative form resolves against the source file"
    );

    // The vault-root form does not resolve relative to the source file.
    let version = read_doc_version(&vault, "example");
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version,
            operations: vec![UnifiedEditOp::update_lines(
                14,
                14,
                "[o](docs/other.md)".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("applied");
    assert_eq!(
        (applied.links_resolved, applied.links_broken),
        (0, 1),
        "the vault-root form is broken relative to its source file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// new_lint_findings is the TRUE delta vs the pre-edit lint state
// ---------------------------------------------------------------------------

#[test]
fn edit_result_new_lint_findings_is_the_delta_not_the_absolute_count() {
    // `new_lint_findings` must be the delta the mutation introduced vs
    // the pre-edit lint state, not the ABSOLUTE lint count of the
    // resulting text: a doc that starts dirty (imported or pre-gate
    // content) would otherwise report its pre-existing findings as "new"
    // on every later edit, falsifying the "0 new" gate.
    let vault = temp_vault("verify-lint-delta");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    // A PRE-EXISTING-DIRTY doc (MD022: no blank before `## Details`),
    // written directly — a dirty import, not a mutation introducing it.
    let dirty = doc_text().replacen("\n# Example\n\n## Details", "\n# Example\n## Details", 1);
    write_doc(&vault, "example", &dirty);
    let version = read_doc_version(&vault, "example");
    // A clean structural edit of the body: it introduces NO new lint
    // finding (the MD022 predates the edit).
    let applied = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "example".to_string(),
            version,
            operations: vec![UnifiedEditOp::update_lines(
                13,
                13,
                "edited body".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("applied");
    assert_eq!(
        applied.new_lint_findings, 0,
        "a mutation of an already-dirty doc introduces no NEW findings ({})",
        applied.new_lint_findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The unified issue element-edit path derives the
/// issue's CONFIGURED self path — a `related_add` doc link to the
/// issue's own real path under a custom `paths.issues` layout rejects as
/// a self-link.
#[test]
fn edit_elements_related_add_rejects_configured_self_path() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-unified-custom-self-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let _seeded = Vault::init(&dir, "NASK").expect("vault init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let issue = nask_core::issue::create_issue(&vault, "Anchor", None).unwrap();
    let self_file = format!("board/open/{}-{}.md", issue.id, issue.slug);
    let version = nask_core::issue::read_issue(&vault, &issue.id)
        .unwrap()
        .version();

    let ops = vec![nask_core::element_ops::ElementOp::RelatedAdd(
        nask_core::element_ops::RelatedAddOp {
            issue: Some(self_file),
            doc: None,
            uri: None,
            label: None,
        },
    )];
    let error = unified::edit_elements(&vault, &issue.id, &version, &ops, false, false)
        .expect_err("a wikilink to the issue's own configured path must reject as a self-link");
    assert!(error.to_string().contains("self-link"), "{error}");
    fs::remove_dir_all(&dir).ok();
}

/// A `related_add` of a TRASHED issue under a custom
/// `paths.issues` layout names the CONFIGURED trash archive in the
/// rejection — the element-op path threads the vault's real archive
/// through `LinkTargets`, never the default literal.
#[test]
fn edit_elements_related_add_names_configured_trash_archive() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-unified-trash-custom-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let _seeded = Vault::init(&dir, "NASK").expect("vault init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let issue = nask_core::issue::create_issue(&vault, "Doomed", None).unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();
    nask_core::issue::delete_issue(&vault, &issue.id).unwrap();

    let body = Some("# Probe\n\nbody\n");
    let probe = nask_core::doc::create_doc_with(&vault, "doc", "Probe", body, None::<&str>)
        .expect("probe doc");
    let probe_id = probe.field_str("id").expect("doc id");
    let version = nask_core::doc::read_doc(&vault, &probe_id)
        .expect("read probe")
        .version();
    let ops = vec![nask_core::element_ops::ElementOp::RelatedAdd(
        nask_core::element_ops::RelatedAddOp {
            issue: Some(issue.id),
            doc: None,
            uri: None,
            label: None,
        },
    )];
    let error = unified::edit_elements(&vault, &probe_id, &version, &ops, false, false)
        .expect_err("a related_add of a trashed issue must reject");
    let message = error.to_string();
    assert!(
        message.contains("board/.archive/trash.jsonl"),
        "the configured trash archive is named: {message}"
    );
    assert!(
        !message.contains("issues/.archive/trash.jsonl"),
        "the default literal must not leak: {message}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// section ops around a non-canonical managed Related must keep
// the folded managed tail intact, and the edit output gate must reject fold
// damage (stray `</details>` closers) as an error.
// ---------------------------------------------------------------------------

use nask_core::element_ops::{
    CommentAddOp, CommentUpdateOp, RelatedAddOp, SectionAddOp, SectionDeleteOp,
};
use nask_core::target::ManagedSection;

/// The finding's precondition: a doc whose managed `### Related` was
/// imported at H3 (directly under the H1 title), with a canonical folded
/// History tail.
const H3_RELATED_DOC: &str = "---\nid: \"NASK-aaaaaa\"\ntype: \"doc\"\ntitle: \"Example\"\ncreated: \"2026-08-01T10:00:00Z\"\nupdated: \"2026-08-01T10:00:00Z\"\n---\n\n# Example\n\nIntro.\n\n### Related\n\n- [[NASK-bbbbbb]] — note\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-08-01T10:00:00Z created\n\n</details>\n";

/// Assert the doc body carries exactly one well-formed folded managed
/// History block, last in the body, with no stray closers and no orphaned
/// entry after the fold; return the block's entry count.
fn assert_single_folded_history_tail(text: &str) -> usize {
    let body = nask_core::parse::Document::parse(text)
        .expect("output parses")
        .body;
    let scan = nask_core::details::details_blocks(&body);
    assert!(
        scan.stray_closes.is_empty(),
        "stray closers: {scan:?}\n{text}"
    );
    assert_eq!(scan.blocks.len(), 1, "one details block: {scan:?}\n{text}");
    assert!(scan.blocks[0].closed, "fold closed: {scan:?}\n{text}");
    let folded = nask_core::fold::folded_managed_sections(&body);
    assert_eq!(
        folded.len(),
        1,
        "one folded managed block: {folded:?}\n{text}"
    );
    assert_eq!(folded[0].section, ManagedSection::History, "{text}");
    // The fold is the last content: nothing (no orphaned History entry,
    // no second closer) trails it.
    let block = &scan.blocks[0];
    assert!(
        body[block.end..].trim().is_empty(),
        "nothing trails the fold: {:?}\n{text}",
        &body[block.end..]
    );
    // Exactly one opener/closer pair and one History heading in the body.
    assert_eq!(body.matches("<details>").count(), 1, "{text}");
    assert_eq!(body.matches("</details>").count(), 1, "{text}");
    assert_eq!(body.matches("## History").count(), 1, "{text}");
    // The summary's count agrees with the entries actually inside the fold.
    let entries = block
        .content
        .lines()
        .filter(|line| line.trim_start().starts_with("- "))
        .count();
    assert_eq!(folded[0].count, entries, "summary count vs entries\n{text}");
    assert!(
        folded[0]
            .summary
            .contains(&format!("History ({entries} entries)")),
        "summary carries the count\n{text}"
    );
    entries
}

#[test]
fn section_ops_on_h3_managed_related_keep_folded_tail_intact_across_writes() {
    let vault = temp_vault("h3-related-fold");
    write_doc(&vault, "example", H3_RELATED_DOC);
    let path = vault.docs_dir().join("example.md");

    // The op sequence: delete the non-canonical H3 Related and re-add it
    // at the end, in one batch. A delete swallowing the fold's opener
    // would leave every later write re-folding a stray closer.
    let version = read_doc_version(&vault, "example");
    let outcome = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[
            ElementOp::SectionDelete(SectionDeleteOp {
                path: vec!["Example".into(), "Related".into()],
            }),
            ElementOp::SectionAdd(SectionAddOp {
                content: "## Related\n".into(),
                position: Some("end".into()),
                path: Vec::new(),
            }),
        ],
        false,
        false,
    )
    .expect("delete + re-add batch applies");
    assert!(outcome.result.changed, "the batch changed the doc");

    let after_batch = fs::read_to_string(&path).unwrap();
    let count_after_batch = assert_single_folded_history_tail(&after_batch);
    // The re-added Related is canonical (H2, before the fold).
    // `find("## Related")` would also match the H3 form, so the
    // assertion checks the heading LEVEL, not the byte substring.
    let related = nask_core::parse::flat_headings(&after_batch)
        .into_iter()
        .find(|heading| heading.title == "Related")
        .expect("related re-added");
    assert_eq!(
        related.level, 2,
        "the re-added Related is canonical H2\n{after_batch}"
    );
    let details_at = after_batch.find("<details>").expect("fold");
    assert!(related.start < details_at, "{after_batch}");

    // Write 2: a related entry — a second write against the same tail.
    let version = read_doc_version(&vault, "example");
    unified::edit_elements(
        &vault,
        "example",
        &version,
        &[ElementOp::RelatedAdd(RelatedAddOp {
            issue: None,
            doc: None,
            uri: Some("https://example.com".into()),
            label: None,
        })],
        false,
        false,
    )
    .expect("related add applies");
    let after_add = fs::read_to_string(&path).unwrap();
    let count_after_add = assert_single_folded_history_tail(&after_add);
    assert_eq!(
        count_after_add,
        count_after_batch + 1,
        "a changed write appends exactly one History entry\n{after_add}"
    );

    // Write 3: another section op at the end — the repeated-write loop.
    let version = read_doc_version(&vault, "example");
    unified::edit_elements(
        &vault,
        "example",
        &version,
        &[ElementOp::SectionAdd(SectionAddOp {
            content: "## Notes\n\nn\n".into(),
            position: Some("end".into()),
            path: Vec::new(),
        })],
        false,
        false,
    )
    .expect("second section add applies");
    let after_notes = fs::read_to_string(&path).unwrap();
    let count_after_notes = assert_single_folded_history_tail(&after_notes);
    assert_eq!(
        count_after_notes,
        count_after_add + 1,
        "each changed write appends exactly one entry\n{after_notes}"
    );

    // Surrounding content is byte-stable: the leading title + intro (and
    // every byte outside the fold except changes the ops themselves made)
    // survives repeated fold cycles untouched.
    for text in [&after_batch, &after_add, &after_notes] {
        assert!(
            text.contains("# Example\n\nIntro.\n"),
            "leading content untouched:\n{text}"
        );
    }
    let notes_at = after_notes.find("## Notes").expect("notes added");
    assert!(
        notes_at < after_notes.find("<details>").unwrap(),
        "{after_notes}"
    );
}

#[test]
fn edit_gate_rejects_new_stray_details_closer() {
    // DoD item 3: a mutation that introduces a stray `</details>` closer
    // (fold damage) is rejected as an error by the shared edit output
    // gate — zero bytes written — never accepted with a warning.
    let vault = temp_vault("stray-gate");
    write_doc(&vault, "example", &doc_text());
    let path = vault.docs_dir().join("example.md");
    let before = fs::read_to_string(&path).unwrap();

    let version = read_doc_version(&vault, "example");
    let error = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[line_insert("body", "</details>")],
        false,
        false,
    )
    .expect_err("an output that introduces a stray closer must be rejected");
    let message = error.to_string();
    assert!(
        message.contains("stray") && message.contains("</details>"),
        "the rejection names the fold damage: {message}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a rejected batch writes zero bytes"
    );
}

// ---------------------------------------------------------------------------
// A write on a PRE-DAMAGED tail — a folded
// History, an orphaned entry and a stray `</details>` after it — must heal
// the tail. A count-only delta gate would tolerate damage RELOCATION (the
// new entry lands outside the fold, strays 1->1, `new_lint_findings: 0`),
// so the input is normalised at the fold boundary instead.
// ---------------------------------------------------------------------------

/// A canonically folded History plus an orphaned
/// `- … updated` entry and a stray `</details>` after the fold.
const DAMAGED_TAIL_DOC: &str = "---\nid: \"NASK-cccccc\"\ntype: \"doc\"\ntitle: \"Damaged\"\ncreated: \"2026-08-01T10:00:00Z\"\nupdated: \"2026-08-01T10:00:00Z\"\n---\n\n# Damaged\n\nIntro.\n\n## Probe\n\np\n\n<details>\n<summary>History (4 entries) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-08-01T10:00:00Z created\n- 2026-08-01T11:00:00Z updated\n- 2026-09-16T20:26:08Z updated\n\n</details>\n\n- 2026-09-16T20:30:04Z updated\n\n</details>\n";

#[test]
fn write_on_pre_damaged_folded_tail_heals_it_without_relocating_damage() {
    // Precondition: the fixture carries one pre-existing stray closer
    // inside the tail region.
    let vault = temp_vault("damaged-tail-heal");
    write_doc(&vault, "damaged", DAMAGED_TAIL_DOC);
    let path = vault.docs_dir().join("damaged.md");
    let before = fs::read_to_string(&path).unwrap();
    assert_eq!(
        nask_core::details::details_blocks(&before)
            .stray_closes
            .len(),
        1,
        "fixture precondition: one pre-existing stray\n{before}"
    );

    // A legitimate `section_add(position: end, SpanOwnership::Managed)` on the damaged doc.
    let version = read_doc_version(&vault, "damaged");
    let outcome = unified::edit_elements(
        &vault,
        "damaged",
        &version,
        &[ElementOp::SectionAdd(SectionAddOp {
            content: "## ProbeTwo\n\nbody\n".into(),
            position: Some("end".into()),
            path: Vec::new(),
        })],
        false,
        false,
    )
    .expect("the write on a damaged doc applies");
    assert!(outcome.result.changed, "the write changed the doc");

    // The output is healed, not merely relocated: no strays, one closed
    // fold, every History entry (including the write's appended one)
    // inside it, nothing trailing the fold.
    let after = fs::read_to_string(&path).unwrap();
    let entries = assert_single_folded_history_tail(&after);
    // 3 fixture entries + the orphan + the write's appended entry.
    assert_eq!(entries, 5, "every entry lives inside the fold\n{after}");
    assert!(after.contains("## ProbeTwo"), "the write landed\n{after}");
    let probe_at = after.find("## ProbeTwo").expect("new section present");
    assert!(
        probe_at < after.find("<details>").expect("fold present"),
        "the new section stays before the fold\n{after}"
    );
}

// ---------------------------------------------------------------------------
// a balanced user `<details>` whose opener lies
// OUTSIDE the managed section slice must survive a write — the normaliser
// only deletes DOCUMENT-level strays; the shared gate must also reject an
// introduced UNCLOSED details block, not only new stray closers.
// ---------------------------------------------------------------------------

/// The user's `<details>` opens in `## Foo` and
/// closes inside the managed History slice — balanced at document level.
const CROSS_SECTION_USER_BLOCK_DOC: &str = "---\nid: \"NASK-dddddd\"\ntype: \"doc\"\ntitle: \"Crossing\"\ncreated: \"2026-08-01T10:00:00Z\"\nupdated: \"2026-08-01T10:00:00Z\"\n---\n\n# Crossing\n\nIntro.\n\n## Foo\n\n<details>\n<summary>user block</summary>\n\n## History\n\n- 2026-08-01T10:00:00Z created\n\n</details>\n";

/// Assert the crossing fixture's user block is intact: one opener and one
/// closer, no strays, every block closed.
fn assert_crossing_block_intact(text: &str) {
    let body = nask_core::parse::Document::parse(text)
        .expect("output parses")
        .body;
    let scan = nask_core::details::details_blocks(&body);
    assert!(
        scan.stray_closes.is_empty(),
        "no stray closers: {scan:?}\n{text}"
    );
    assert!(
        scan.blocks.iter().all(|block| block.closed),
        "every block stays closed: {scan:?}\n{text}"
    );
    assert_eq!(body.matches("<details>").count(), 1, "{text}");
    assert_eq!(
        body.matches("</details>").count(),
        1,
        "the document-matched closer survives: {text}"
    );
    assert!(body.contains("<summary>user block</summary>"), "{text}");
}

#[test]
fn cross_section_user_block_survives_writes_on_both_seams() {
    // The write must not delete the closer: dropping the whole line would
    // leave the user's block unclosed on an accepted write, on both
    // seams. A second write across the other seam stays stable — no
    // nested managed fold churn.
    let vault = temp_vault("crossing-block");
    write_doc(&vault, "crossing", CROSS_SECTION_USER_BLOCK_DOC);
    let path = vault.docs_dir().join("crossing.md");

    // Write 1 — the element seam.
    let version = read_doc_version(&vault, "crossing");
    unified::edit_elements(
        &vault,
        "crossing",
        &version,
        &[ElementOp::LineReplace(LineReplaceOp {
            anchor: Some("Intro.".into()),
            line: None,
            content: "Intro one.".into(),
        })],
        false,
        false,
    )
    .expect("the element write applies");
    let after_element = fs::read_to_string(&path).unwrap();
    assert_crossing_block_intact(&after_element);
    assert!(after_element.contains("Intro one."), "{after_element}");

    // Write 2 — the splice seam (stability across seams).
    let version = read_doc_version(&vault, "crossing");
    unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "crossing".to_string(),
            version,
            operations: vec![UnifiedEditOp::update_lines(
                11,
                11,
                "Intro two.".to_string(),
            )],
            dry_run: false,
            include_text: false,
        },
    )
    .expect("the splice write applies");
    let after_splice = fs::read_to_string(&path).unwrap();
    assert_crossing_block_intact(&after_splice);
    assert!(after_splice.contains("Intro two."), "{after_splice}");
}

#[test]
fn edit_gate_rejects_new_unclosed_details_block() {
    // The fold-integrity delta must count introduced UNCLOSED
    // `<details>` openers too: counting new stray CLOSERS only would pass
    // the mirror-image corruption through the gate on both seams while
    // `vault lint` reports the new native DETAILS error.
    let vault = temp_vault("unclosed-gate");
    write_doc(&vault, "example", &doc_text());
    let path = vault.docs_dir().join("example.md");
    let before = fs::read_to_string(&path).unwrap();

    let version = read_doc_version(&vault, "example");
    let error = unified::edit_elements(
        &vault,
        "example",
        &version,
        &[line_insert("body", "<details>")],
        false,
        false,
    )
    .expect_err("an introduced unclosed details block must be rejected");
    let message = error.to_string();
    assert!(
        message.contains("</details>"),
        "the rejection names the details structure: {message}"
    );
    assert!(
        message.contains("unclosed"),
        "the rejection names the unclosed block: {message}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a rejected batch writes zero bytes"
    );
}

#[test]
fn comment_reply_is_validated_after_managed_tail_canonicalization() {
    // Full-suite regression: `comment_add` replaces the inner `## Comments`
    // section of an already folded comment block. The op-chain text is
    // temporarily unclosed because the old outer `</details>` lies beyond
    // the replaced section range; `prepare_doc_text` canonically unfolds
    // and refolds it before persistence. Gate the canonical candidate, not
    // that temporary intermediate, while genuine introduced damage remains
    // covered by `edit_gate_rejects_new_unclosed_details_block` above.
    let vault = temp_vault("comment-reply-details-gate");
    write_doc(&vault, "commented", &doc_text());

    let version = read_doc_version(&vault, "commented");
    let added = unified::edit_elements(
        &vault,
        "commented",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "First question".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("first comment applies");

    let replied = unified::edit_elements(
        &vault,
        "commented",
        &added.result.version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "Good answer".into(),
            reply_to: Some("c1".into()),
        })],
        false,
        false,
    )
    .expect("valid reply applies after canonical details validation");
    assert!(replied.result.changed);

    let text = fs::read_to_string(vault.docs_dir().join("commented.md")).unwrap();
    let scan = nask_core::details::details_blocks(&text);
    assert!(
        scan.stray_closes.is_empty(),
        "no stray closers: {scan:?}\n{text}"
    );
    assert!(
        scan.blocks.iter().all(|block| block.closed),
        "every persisted block is closed: {scan:?}\n{text}"
    );
    assert_eq!(text.matches("<details>").count(), 2, "{text}");
    assert_eq!(text.matches("</details>").count(), 2, "{text}");
    assert!(text.contains("c1-r1"), "reply persisted: {text}");
}

#[test]
fn comment_add_with_a_heading_body_keeps_the_fold_count_and_reads_back() {
    // A level-1/2 heading line in a comment body is legal content: the fold
    // must wrap the whole section (never truncate at the body heading), the
    // summary count must agree, and a second add must not duplicate it.
    let vault = temp_vault("comment-heading-body");
    write_doc(&vault, "headings", &doc_text());
    let version = read_doc_version(&vault, "headings");
    let added = unified::edit_elements(
        &vault,
        "headings",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "intro\n\n## Body heading\n\noutro".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("heading lines are legal body content");
    assert!(added.result.changed);
    let text = fs::read_to_string(vault.docs_dir().join("headings.md")).unwrap();
    assert!(text.contains("Comments (1 entry)"), "{text}");
    let listed = unified::comments(
        &vault,
        "headings",
        CommentOp::List,
        None,
        None,
        None,
        None,
        None,
        0,
    )
    .expect("list");
    assert_eq!(listed.comments.len(), 1, "{listed:?}");
    let shown = unified::comments(
        &vault,
        "headings",
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show");
    assert_eq!(
        shown.comment.as_ref().map(|comment| comment.body.as_str()),
        Some("intro\n\n## Body heading\n\noutro"),
        "{shown:?}"
    );
    let second = unified::edit_elements(
        &vault,
        "headings",
        &listed.version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "second".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("second add");
    assert!(second.result.changed);
    let text = fs::read_to_string(vault.docs_dir().join("headings.md")).unwrap();
    assert_eq!(text.matches("## Body heading").count(), 1, "{text}");
    let listed = unified::comments(
        &vault,
        "headings",
        CommentOp::List,
        None,
        None,
        None,
        None,
        None,
        0,
    )
    .expect("list");
    assert_eq!(listed.comments.len(), 2, "{listed:?}");
    let shown = unified::comments(
        &vault,
        "headings",
        CommentOp::Show,
        Some("c2"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show");
    assert_eq!(
        shown.comment.as_ref().map(|comment| comment.body.as_str()),
        Some("second"),
        "{shown:?}"
    );
}

// ---------------------------------------------------------------------------
// comments {op: list} — the index-only, windowed listing
// ---------------------------------------------------------------------------

/// A doc with five top-level comments (`c1` carries one reply).
fn doc_with_long_thread() -> String {
    let mut thread = String::new();
    for index in 1..=5 {
        let entry = format!(
            "- id: c{index}\n  author: alice\n  at: \"2026-08-20T1{index}:00:00Z\"\n  \
             body: Body {index}.\n"
        );
        thread.push_str(&entry);
        if index == 1 {
            thread.push_str(
                "  replies:\n    - id: c1-r1\n      author: bob\n      \
                 at: \"2026-08-20T11:30:00Z\"\n      body: Reply one.\n",
            );
        }
    }
    format!(
        "---\nid: NASK-tttt01\ntype: doc\ntitle: Thread\ncreated: now\nupdated: now\n---\n\n\
         # Thread\n\n## Comments\n\n```yaml\n{thread}```\n"
    )
}

#[test]
fn comment_list_is_an_index_only_windowed_listing() {
    let vault = temp_vault("list-window");
    write_doc(&vault, "thread", &doc_with_long_thread());

    // The listing is index-only: identity and attribution per top-level
    // entry (replies nest as index entries too) — never bodies. The
    // uncapped default echoes the pre-window top-level count.
    let listed = unified::comments(
        &vault,
        "thread",
        CommentOp::List,
        None,
        None,
        None,
        None,
        None,
        0,
    )
    .expect("list");
    assert_eq!(listed.op, CommentOp::List);
    assert_eq!(listed.total, Some(6), "{listed:?}");
    assert_eq!(listed.limit, None, "uncapped: {listed:?}");
    assert_eq!(listed.offset, Some(0), "{listed:?}");
    assert_eq!(listed.comments.len(), 6, "{listed:?}");
    assert_eq!(listed.comments[0].id, "c1");
    assert_eq!(listed.comments[0].author, "alice");
    assert_eq!(listed.comments[0].at, "2026-08-20T11:00:00Z");
    assert_eq!(listed.comments[0].reply_to, None, "{listed:?}");
    // The reply follows its parent and carries the parent link.
    assert_eq!(listed.comments[1].id, "c1-r1", "{listed:?}");
    assert_eq!(
        listed.comments[1].reply_to.as_deref(),
        Some("c1"),
        "{listed:?}"
    );

    // The window: skip one, keep two — counted over every entry.
    let windowed = unified::comments(
        &vault,
        "thread",
        CommentOp::List,
        None,
        None,
        None,
        None,
        Some(2),
        1,
    )
    .expect("windowed list");
    assert_eq!(windowed.limit, Some(2), "{windowed:?}");
    assert_eq!(windowed.offset, Some(1), "{windowed:?}");
    assert_eq!(windowed.total, Some(6), "{windowed:?}");
    let ids: Vec<&str> = windowed
        .comments
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(ids, ["c1-r1", "c2"], "{windowed:?}");

    // An offset past the end yields an empty page; the count still reports.
    let past = unified::comments(
        &vault,
        "thread",
        CommentOp::List,
        None,
        None,
        None,
        None,
        Some(2),
        99,
    )
    .expect("past-the-end page");
    assert!(past.comments.is_empty(), "{past:?}");
    assert_eq!(past.total, Some(6), "{past:?}");

    // `limit: 0` is the shared loud paginate misuse, on every op.
    let error = unified::comments(
        &vault,
        "thread",
        CommentOp::List,
        None,
        None,
        None,
        None,
        Some(0),
        0,
    )
    .expect_err("a zero limit rejects");
    assert!(error.to_string().contains("limit must be >= 1"), "{error}");

    // The body reads back verbatim through `show` — the read-one path.
    let shown = unified::comments(
        &vault,
        "thread",
        CommentOp::Show,
        Some("c3"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show");
    assert_eq!(
        shown.comment.as_ref().map(|comment| comment.body.as_str()),
        Some("Body 3."),
        "{shown:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// comments {op: show} — the single-comment read path (the equivalence
// the retired element selector provided)
// ---------------------------------------------------------------------------

/// A doc with a threaded comment: `c1` with a reply, and `c2`.
fn doc_with_thread() -> String {
    "---\nid: NASK-tttt00\ntype: doc\ntitle: Thread\ncreated: now\nupdated: now\n---\n\n# Thread\n\n## Comments\n\n```yaml\n- id: c1\n  author: alice\n  at: \"2026-08-20T10:00:00Z\"\n  body: Top note.\n  replies:\n    - id: c1-r1\n      author: bob\n      at: \"2026-08-20T11:00:00Z\"\n      body: First reply.\n- id: c2\n  author: dave\n  at: \"2026-08-20T13:00:00Z\"\n  body: Second top.\n```\n".to_string()
}

#[test]
fn comment_show_selects_a_top_level_comment_with_its_reply_subtree() {
    let vault = temp_vault("show-top");
    write_doc(&vault, "thread", &doc_with_thread());
    let shown = unified::comments(
        &vault,
        "thread",
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show selects one comment");
    assert_eq!(shown.comments.len(), 2, "selected index: {shown:?}");
    assert_eq!(shown.comments[0].id, "c1");
    assert_eq!(shown.comments[0].reply_to, None, "{shown:?}");
    assert_eq!(shown.comments[1].id, "c1-r1", "{shown:?}");
    assert_eq!(
        shown.comments[1].reply_to.as_deref(),
        Some("c1"),
        "{shown:?}"
    );
    // The single-comment arm carries the verbatim comment for direct
    // consumers (the listing index carries no body).
    let selected = shown.comment.as_ref().expect("the selected comment");
    assert_eq!(selected.id, "c1");
    assert_eq!(selected.body, "Top note.");
    assert_eq!(selected.replies.len(), 1, "{selected:?}");
    assert!(shown.version.starts_with("sha256:"));
    assert_eq!(shown.id, "NASK-tttt00");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn comment_show_selects_a_reply_by_its_own_id_with_empty_replies() {
    let vault = temp_vault("show-reply");
    write_doc(&vault, "thread", &doc_with_thread());
    let shown = unified::comments(
        &vault,
        "thread",
        CommentOp::Show,
        Some("c1-r1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("a reply selects by its own id");
    assert_eq!(shown.comments.len(), 1, "{shown:?}");
    assert_eq!(shown.comments[0].id, "c1-r1");
    let selected = shown.comment.as_ref().expect("the selected reply");
    assert_eq!(selected.body, "First reply.");
    assert!(selected.replies.is_empty(), "{shown:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn comment_show_unknown_id_rejects_loudly_naming_target_id_and_count() {
    let vault = temp_vault("show-missing");
    write_doc(&vault, "thread", &doc_with_thread());
    let error = unified::comments(
        &vault,
        "thread",
        CommentOp::Show,
        Some("c9"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect_err("an unknown comment id must reject loudly");
    let message = error.to_string();
    assert!(message.contains("c9"), "names the id: {message}");
    assert!(message.contains("thread"), "names the target: {message}");
    assert!(
        message.contains("3 comment(s)"),
        "names the thread count: {message}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn comment_show_selects_live_and_archived_issue_comments() {
    let vault = temp_vault("show-issue");
    let mut issue = create_issue(&vault, "Threaded");
    issue
        .add_comment("Top.", "alice", "2026-08-20T10:00:00Z", None)
        .expect("add top");
    issue
        .add_comment("Reply.", "bob", "2026-08-20T11:00:00Z", Some("c1"))
        .expect("add reply");
    nask_core::issue::write_issue(&vault, &issue).expect("write issue");

    let shown = unified::comments(
        &vault,
        &issue.id,
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("live show");
    assert_eq!(shown.comments[0].id, "c1");
    assert_eq!(shown.comments[1].id, "c1-r1", "{shown:?}");
    assert_eq!(
        shown.comments[1].reply_to.as_deref(),
        Some("c1"),
        "{shown:?}"
    );
    assert_eq!(shown.target, TargetKind::LiveIssue);

    // The archived record selects the same way.
    let id = archive_an_issue(&vault, &issue.id);
    let shown = unified::comments(
        &vault,
        &id,
        CommentOp::Show,
        Some("c1-r1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("archived show");
    assert_eq!(shown.comments[0].id, "c1-r1");
    assert_eq!(
        shown.comment.as_ref().map(|entry| entry.body.as_str()),
        Some("Reply.")
    );
    assert_eq!(shown.target, TargetKind::ArchivedIssue);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn comment_add_with_an_unpaired_fence_body_lands_and_reads_back() {
    // A fence marker is legal body content, paired or unpaired; the parser
    // is not fence-based. The write must land and the body read back
    // verbatim.
    let vault = temp_vault("comment-unpaired-fence");
    write_doc(&vault, "unpaired", &doc_text());
    let version = read_doc_version(&vault, "unpaired");
    let body = "text line\n\n```\nunclosed fence content\nmore content";
    let added = unified::edit_elements(
        &vault,
        "unpaired",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: body.into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("an unpaired fence in a comment body must not be refused");
    assert!(added.result.changed);
    let listed = unified::comments(
        &vault,
        "unpaired",
        CommentOp::List,
        None,
        None,
        None,
        None,
        None,
        0,
    )
    .expect("list");
    assert_eq!(listed.comments.len(), 1, "{listed:?}");
    let shown = unified::comments(
        &vault,
        "unpaired",
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show");
    assert_eq!(
        shown.comment.as_ref().map(|comment| comment.body.as_str()),
        Some(body),
        "{shown:?}"
    );
}

#[test]
fn comment_add_with_a_fence_final_body_lands_on_docs_and_issues() {
    // The body ends AT a bare fence line (nothing after it): the
    // verbatim-body render path must land the write on both managed
    // kinds — this shape previously aborted the process in the block
    // scanner.
    let vault = temp_vault("comment-fence-final");
    write_doc(&vault, "fence-final", &doc_text());
    let issue = create_issue(&vault, "Fence final");
    let issue_version = nask_core::issue::read_issue(&vault, &issue.id)
        .expect("read issue")
        .version();
    let body = "x\n```";

    for (label, target, version) in [
        (
            "doc",
            "fence-final".to_string(),
            read_doc_version(&vault, "fence-final"),
        ),
        ("issue", issue.id, issue_version),
    ] {
        let added = unified::edit_elements(
            &vault,
            &target,
            &version,
            &[ElementOp::CommentAdd(CommentAddOp {
                body: body.into(),
                reply_to: None,
            })],
            false,
            false,
        )
        .unwrap_or_else(|error| panic!("{label}: a fence-final body must land: {error}"));
        assert!(added.result.changed, "{label}");
        let shown = unified::comments(
            &vault,
            &target,
            CommentOp::Show,
            Some("c1"),
            None,
            None,
            None,
            None,
            0,
        )
        .expect("show");
        assert_eq!(
            shown.comment.as_ref().map(|comment| comment.body.as_str()),
            Some(body),
            "{label}: the body reads back verbatim"
        );
    }
}

#[test]
fn an_identical_crlf_comment_update_is_a_byte_stable_no_op() {
    // The accepted CRLF document class: a no-op read/write round-trip is
    // byte-identical — no history entry, no `updated` bump, no version
    // churn.
    let vault = temp_vault("comment-crlf-noop");
    write_doc(&vault, "crlf", &doc_text());
    let version = read_doc_version(&vault, "crlf");
    let added = unified::edit_elements(
        &vault,
        "crlf",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "First question".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("first comment");
    assert!(added.result.changed);
    let path = vault.docs_dir().join("crlf.md");
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n")
        .replace('\n', "\r\n");
    fs::write(&path, &text).unwrap();

    let version = read_doc_version(&vault, "crlf");
    let first = unified::edit_elements(
        &vault,
        "crlf",
        &version,
        &[ElementOp::CommentUpdate(CommentUpdateOp {
            comment_id: "c1".into(),
            body: "First question".into(),
        })],
        false,
        false,
    )
    .expect("identical update");
    assert!(
        !first.result.changed,
        "an identical update is a no-op: {first:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        text,
        "byte-identical after the no-op"
    );
    let second = unified::edit_elements(
        &vault,
        "crlf",
        &first.result.version,
        &[ElementOp::CommentUpdate(CommentUpdateOp {
            comment_id: "c1".into(),
            body: "First question".into(),
        })],
        false,
        false,
    )
    .expect("second identical update");
    assert!(!second.result.changed);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        text,
        "still byte-identical"
    );
}

#[test]
fn codeblock_add_on_a_doc_cannot_enter_the_comments_span() {
    let vault = temp_vault("codeblock-span-guard");
    write_doc(&vault, "guard", &doc_text());
    let version = read_doc_version(&vault, "guard");
    let added = unified::edit_elements(
        &vault,
        "guard",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "hello".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("comment");
    assert!(added.result.changed);
    let path = vault.docs_dir().join("guard.md");
    let before = fs::read_to_string(&path).unwrap();

    let error = unified::edit_elements(
        &vault,
        "guard",
        &added.result.version,
        &[ElementOp::CodeblockAdd(CodeblockAddOp {
            index: None,
            lang: Some("text".into()),
            content: "plain content".into(),
            path: Vec::new(),
        })],
        false,
        false,
    )
    .expect_err("appending into the comments span is refused");
    assert!(error.to_string().contains("## Comments"), "{error}");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a rejected batch writes zero bytes"
    );
}

#[test]
fn codeblock_add_on_an_issue_still_lands_before_the_managed_tail() {
    let vault = temp_vault("codeblock-issue-tail");
    let issue = create_issue(&vault, "codeblock issue");
    let version = read_doc_version(&vault, &issue.id);
    let added = unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "hello".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("comment");
    let outcome = unified::edit_elements(
        &vault,
        &issue.id,
        &added.result.version,
        &[ElementOp::CodeblockAdd(CodeblockAddOp {
            index: None,
            lang: Some("text".into()),
            content: "plain content".into(),
            path: Vec::new(),
        })],
        false,
        false,
    )
    .expect("an issue append stays legal");
    assert!(outcome.result.changed);
    let read = unified::read(
        &vault,
        &issue.id,
        UnifiedReadOptions {
            all: true,
            ..UnifiedReadOptions::default()
        },
    )
    .expect("issue read");
    let text = fs::read_to_string(vault.root.join(&read.path)).unwrap();
    let block = text.find("plain content").expect("block persisted");
    let comments = text.find("## Comments").expect("comments tail");
    assert!(
        block < comments,
        "the block lands before the managed tail: {text}"
    );
    let listed = unified::comments(
        &vault,
        &issue.id,
        CommentOp::List,
        None,
        None,
        None,
        None,
        None,
        0,
    )
    .expect("list");
    assert_eq!(listed.comments.len(), 1, "{listed:?}");
    let shown = unified::comments(
        &vault,
        &issue.id,
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show");
    assert_eq!(
        shown.comment.as_ref().map(|comment| comment.body.as_str()),
        Some("hello"),
        "{shown:?}"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario covers add, demotion, and removal through the comments seam"
)]
fn a_doc_comment_body_heading_can_be_demoted_or_removed_through_comments_update() {
    let vault = temp_vault("doc-comment-heading");
    write_doc(&vault, "commented", &doc_text());
    let version = read_doc_version(&vault, "commented");
    let heading_body = "## Probe heading\n\nFirst body line.\n\nA second paragraph.";
    let added = unified::edit_elements(
        &vault,
        "commented",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: heading_body.into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("add comment with heading");
    assert!(added.result.changed);
    let replied = unified::edit_elements(
        &vault,
        "commented",
        &added.result.version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "Reply body.".into(),
            reply_to: Some("c1".into()),
        })],
        false,
        false,
    )
    .expect("add reply");
    assert!(replied.result.changed);
    let before = unified::comments(
        &vault,
        "commented",
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show before")
    .comment
    .expect("c1 exists");

    let demoted_body = "### Probe heading\n\nFirst body line.\n\nA second paragraph.";
    let demoted = unified::edit_elements(
        &vault,
        "commented",
        &replied.result.version,
        &[ElementOp::CommentUpdate(CommentUpdateOp {
            comment_id: "c1".into(),
            body: demoted_body.into(),
        })],
        false,
        false,
    )
    .expect("demote a body heading");
    assert!(demoted.result.changed);
    let shown = unified::comments(
        &vault,
        "commented",
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show demoted")
    .comment
    .expect("c1 exists");
    assert_eq!(shown.id, before.id);
    assert_eq!(shown.author, before.author);
    assert_eq!(shown.at, before.at);
    assert_eq!(shown.body, demoted_body);
    assert_eq!(shown.replies.len(), 1);
    assert_eq!(shown.replies[0].body, "Reply body.");

    let removed_body = "First body line.\n\nA second paragraph.";
    let removed = unified::edit_elements(
        &vault,
        "commented",
        &demoted.result.version,
        &[ElementOp::CommentUpdate(CommentUpdateOp {
            comment_id: "c1".into(),
            body: removed_body.into(),
        })],
        false,
        false,
    )
    .expect("remove a body heading");
    assert!(removed.result.changed);
    let shown = unified::comments(
        &vault,
        "commented",
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show removed")
    .comment
    .expect("c1 exists");
    assert_eq!(shown.body, removed_body);
    assert_eq!(shown.author, before.author);
    assert_eq!(shown.at, before.at);
    assert_eq!(shown.replies.len(), 1, "the reply survives the body edit");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario covers live and archived issue comment heading updates"
)]
fn an_issue_comment_body_heading_can_be_demoted_or_removed_through_comments_update() {
    let vault = temp_vault("issue-comment-heading");
    let issue = create_issue(&vault, "Comment heading issue");
    let version = read_doc_version(&vault, &issue.id);
    let heading_body = "## Issue heading\n\nIssue body.";
    let added = unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: heading_body.into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("add issue comment with heading");
    assert!(added.result.changed);
    let before = unified::comments(
        &vault,
        &issue.id,
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show issue before")
    .comment
    .expect("c1 exists");

    let demoted_body = "### Issue heading\n\nIssue body.";
    let demoted = unified::edit_elements(
        &vault,
        &issue.id,
        &added.result.version,
        &[ElementOp::CommentUpdate(CommentUpdateOp {
            comment_id: "c1".into(),
            body: demoted_body.into(),
        })],
        false,
        false,
    )
    .expect("demote an issue comment body heading");
    assert!(demoted.result.changed);
    let shown = unified::comments(
        &vault,
        &issue.id,
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show issue demoted")
    .comment
    .expect("c1 exists");
    assert_eq!(shown.author, before.author);
    assert_eq!(shown.at, before.at);
    assert_eq!(shown.body, demoted_body);

    let removed_body = "Issue body.";
    let removed = unified::edit_elements(
        &vault,
        &issue.id,
        &demoted.result.version,
        &[ElementOp::CommentUpdate(CommentUpdateOp {
            comment_id: "c1".into(),
            body: removed_body.into(),
        })],
        false,
        false,
    )
    .expect("remove an issue comment body heading");
    assert!(removed.result.changed);
    let shown = unified::comments(
        &vault,
        &issue.id,
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show issue removed")
    .comment
    .expect("c1 exists");
    assert_eq!(shown.body, removed_body);

    // The archived record routes the same rendered-pre-text seam.
    let archived_issue = create_issue(&vault, "Archived comment heading");
    let archived_version = read_doc_version(&vault, &archived_issue.id);
    let archived_added = unified::edit_elements(
        &vault,
        &archived_issue.id,
        &archived_version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "## Archived heading\n\nArchived body.".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("add archived comment heading");
    assert!(archived_added.result.changed);
    let archived_id = archive_an_issue(&vault, &archived_issue.id);
    let archived_version = read_doc_version(&vault, &archived_id);
    let archived_demoted = unified::edit_elements(
        &vault,
        &archived_id,
        &archived_version,
        &[ElementOp::CommentUpdate(CommentUpdateOp {
            comment_id: "c1".into(),
            body: "### Archived heading\n\nArchived body.".into(),
        })],
        false,
        false,
    )
    .expect("demote an archived comment body heading");
    assert!(archived_demoted.result.changed);
    let shown = unified::comments(
        &vault,
        &archived_id,
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show archived demoted")
    .comment
    .expect("c1 exists");
    assert_eq!(shown.body, "### Archived heading\n\nArchived body.");
}

#[test]
fn a_reply_comment_body_heading_can_be_demoted() {
    let vault = temp_vault("reply-comment-heading");
    write_doc(&vault, "thread", &doc_text());
    let version = read_doc_version(&vault, "thread");
    let parent_body = "## Parent heading\n\nParent body.";
    let added = unified::edit_elements(
        &vault,
        "thread",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: parent_body.into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("add parent comment");
    let reply_body = "## Reply heading\n\nReply body.";
    let replied = unified::edit_elements(
        &vault,
        "thread",
        &added.result.version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: reply_body.into(),
            reply_to: Some("c1".into()),
        })],
        false,
        false,
    )
    .expect("add reply with heading");
    assert!(replied.result.changed);
    let before = unified::comments(
        &vault,
        "thread",
        CommentOp::Show,
        Some("c1-r1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show reply before")
    .comment
    .expect("reply exists");

    let demoted_body = "### Reply heading\n\nReply body.";
    let demoted = unified::edit_elements(
        &vault,
        "thread",
        &replied.result.version,
        &[ElementOp::CommentUpdate(CommentUpdateOp {
            comment_id: "c1-r1".into(),
            body: demoted_body.into(),
        })],
        false,
        false,
    )
    .expect("demote a reply body heading");
    assert!(demoted.result.changed);
    let thread = unified::comments(
        &vault,
        "thread",
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show parent after reply edit")
    .comment
    .expect("parent exists");
    assert_eq!(thread.body, parent_body, "the parent body is untouched");
    assert_eq!(thread.replies.len(), 1);
    assert_eq!(thread.replies[0].id, "c1-r1");
    assert_eq!(thread.replies[0].author, before.author);
    assert_eq!(thread.replies[0].at, before.at);
    assert_eq!(thread.replies[0].body, demoted_body);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario: every typed op against the same span fixture plus its content-section control"
)]
fn typed_ops_refuse_span_internal_targets_with_zero_bytes() {
    use nask_core::edit_ops::SpanOwnership;
    use nask_core::element_ops::{CalloutAddOp, ItemAddOp};

    let vault = temp_vault("span-target-refusals");
    write_doc(&vault, "span", &doc_text());
    let version = read_doc_version(&vault, "span");
    let added = unified::edit_elements(
        &vault,
        "span",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "hello".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("comment");
    assert!(added.result.changed);
    let path = vault.docs_dir().join("span.md");
    let before = fs::read_to_string(&path).unwrap();

    // `item add` targeting an element inside the span: a loud refusal,
    // never a slice panic and never a clamp into the surrounding section.
    let err = unified::edit_elements(
        &vault,
        "span",
        &added.result.version,
        &[ElementOp::ItemAdd(ItemAddOp {
            item: "PROBE".into(),
            bullet: None,
            path: vec!["Comments".into(), "comment-c1".into()],
        })],
        false,
        false,
    )
    .expect_err("a span-internal item add is refused");
    assert!(
        err.to_string().contains("cannot write into the managed"),
        "{err}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a refused batch writes zero bytes"
    );

    // `callout add` targeting the same path: refused, not silently
    // relocated with a success message naming the requested section.
    let err = unified::edit_elements(
        &vault,
        "span",
        &added.result.version,
        &[ElementOp::CalloutAdd(CalloutAddOp {
            kind: "NOTE".into(),
            text: "PROBE".into(),
            path: vec!["Comments".into(), "comment-c1".into()],
        })],
        false,
        false,
    )
    .expect_err("a span-internal callout add is refused");
    assert!(
        err.to_string().contains("cannot write into the managed"),
        "{err}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a refused batch writes zero bytes"
    );

    // A path naming the span heading and continuing into a nonexistent
    // element id is refused with the same door, not `section not found`.
    let err = unified::edit_elements(
        &vault,
        "span",
        &added.result.version,
        &[ElementOp::ItemAdd(ItemAddOp {
            item: "PROBE".into(),
            bullet: None,
            path: vec!["Comments".into(), "comment-nope".into()],
        })],
        false,
        false,
    )
    .expect_err("a span path with a nonexistent id is refused");
    assert!(
        err.to_string().contains("cannot write into the managed"),
        "{err}"
    );

    // A content section stays writable — the guard does not over-block.
    let ok = unified::edit_elements(
        &vault,
        "span",
        &added.result.version,
        &[ElementOp::ItemAdd(ItemAddOp {
            item: "item".into(),
            bullet: None,
            path: vec!["Details".into()],
        })],
        false,
        false,
    )
    .expect("a content section target still applies");
    assert!(ok.result.changed);

    // The refusal is a write door, not a lock-out: reads of the span
    // HEADING itself stay served, while a path continuing into the span is
    // refused at the boundary with the address door — the section exists,
    // it is simply inside a span the view does not address.
    let text = fs::read_to_string(&path).unwrap();
    let body = nask_core::parse::Document::parse(&text).unwrap().body;
    let served = nask_core::edit_ops::section_read(&body, &["Comments"], SpanOwnership::Managed)
        .expect("the span heading itself stays served");
    // The managed span-heading read runs to the shared span end (EOF
    // here), never a truncating heading-tree range.
    let span_start = body.find("## Comments").expect("span heading");
    assert_eq!(
        served,
        body[span_start..],
        "the span-heading read runs to the span end"
    );
    let err = nask_core::edit_ops::section_read(
        &body,
        &["Comments", "comment-c1"],
        SpanOwnership::Managed,
    )
    .expect_err("a span-continuing path is refused");
    let message = err.to_string();
    assert!(
        message.contains("cannot address the managed ## Comments span"),
        "{message}"
    );
    assert!(
        message.contains("op show with comment_id"),
        "the address door names op `show`: {message}"
    );
}

#[test]
fn read_faces_refuse_span_paths_with_the_address_door() {
    use nask_core::element_ops::CommentAddOp;
    use nask_core::unified::read_view;

    let vault = temp_vault("span-address-door");
    write_doc(&vault, "span", &doc_text());
    let version = read_doc_version(&vault, "span");
    let added = unified::edit_elements(
        &vault,
        "span",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            // A level-2 heading line inside the verbatim body: the span
            // still ends at the shared terminator, never at this line.
            body: "hello\n\n## Hazard\n\nhazard body".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("comment");
    assert!(added.result.changed);

    let options = |section: &[&str]| ReadViewOptions {
        section: section
            .iter()
            .map(|segment| (*segment).to_string())
            .collect(),
        ..ReadViewOptions::default()
    };

    // The span heading itself stays served, as one protected leaf.
    let served = read_view(&vault, "span", ReadView::Section, &options(&["Comments"]))
        .expect("the span heading itself is served");
    let rendered = format!("{served:?}");
    assert!(rendered.contains("### comment-c1"), "{served:?}");
    // The span-heading read runs to the shared span end, past the
    // `## Hazard` heading line inside the comment body — a truncating
    // heading-tree range would stop there.
    assert!(rendered.contains("hazard body"), "{served:?}");

    // A path naming the span heading and continuing is refused with the
    // address door — a nonexistent element id included, never
    // `section not found` or a candidate list.
    for section in [["Comments", "comment-c1"], ["Comments", "comment-nope"]] {
        let error = read_view(&vault, "span", ReadView::Section, &options(&section))
            .expect_err("a span-continuing path is refused");
        let message = error.to_string();
        assert!(
            message.contains("cannot address the managed ## Comments span"),
            "{section:?}: {message}"
        );
        assert!(
            message.contains("read a comment through the comments tool: op show with comment_id"),
            "{section:?}: {message}"
        );
        assert!(
            !message.contains("addressable sections"),
            "{section:?}: no candidate enumeration: {message}"
        );
    }

    // The slice and table views take the same door.
    let error = read_view(
        &vault,
        "span",
        ReadView::Slice,
        &options(&["Comments", "comment-c1"]),
    )
    .expect_err("a span-continuing slice is refused");
    assert!(
        error
            .to_string()
            .contains("cannot address the managed ## Comments span"),
        "{error}"
    );
    let error = read_view(
        &vault,
        "span",
        ReadView::Table,
        &options(&["Comments", "comment-c1"]),
    )
    .expect_err("a span-continuing table read is refused");
    assert!(
        error
            .to_string()
            .contains("cannot address the managed ## Comments span"),
        "{error}"
    );

    // A legal content section stays addressable.
    read_view(&vault, "span", ReadView::Section, &options(&["Details"]))
        .expect("a content section stays addressable");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_span_door_fires_on_issue_targets_in_the_read_form() {
    use nask_core::element_ops::CommentAddOp;
    use nask_core::unified::read_view;

    let vault = temp_vault("span-address-door-issue");
    // Live issue with one comment: its rendered form carries the managed
    // `## Comments` span (the same span authority as docs).
    let mut issue = create_issue(&vault, "Span door");
    issue.body = "## Alpha\n\ncontent\n".to_string();
    nask_core::issue::write_issue(&vault, &issue).expect("write body");
    let version = nask_core::issue::read_issue(&vault, &issue.id)
        .expect("read")
        .version();
    let added = unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "hello".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("comment");
    assert!(added.result.changed);
    let archived = archive_an_issue(&vault, &issue.id);

    let options = |section: &[&str]| ReadViewOptions {
        section: section
            .iter()
            .map(|segment| (*segment).to_string())
            .collect(),
        ..ReadViewOptions::default()
    };

    for (target, label) in [(&issue.id, "live"), (&archived, "archived")] {
        // The span heading itself stays served, as one protected leaf.
        let served = read_view(&vault, target, ReadView::Section, &options(&["Comments"]))
            .unwrap_or_else(|error| panic!("{label}: the span heading itself is served: {error}"));
        assert!(
            format!("{served:?}").contains("### comment-c1"),
            "{label}: {served:?}"
        );

        // A path naming the span heading and continuing refuses before
        // not-found resolution — a nonexistent element id included.
        for section in [["Comments", "c1"], ["Comments", "comment-nope"]] {
            let error =
                read_view(&vault, target, ReadView::Section, &options(&section)).unwrap_err();
            let message = error.to_string();
            assert!(
                message.contains("cannot address the managed ## Comments span"),
                "{label} {section:?}: {message}"
            );
            assert!(
                message.contains("op show with comment_id"),
                "{label} {section:?}: the one door is named: {message}"
            );
            assert!(
                !message.contains("addressable sections") && !message.contains("not found"),
                "{label} {section:?}: the refusal precedes not-found resolution: {message}"
            );
        }

        // The table scanner takes the same door.
        let error = read_view(
            &vault,
            target,
            ReadView::Table,
            &options(&["Comments", "comment-nope"]),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cannot address the managed ## Comments span"),
            "{label}: {error}"
        );

        // A legal content section stays addressable on the issue.
        read_view(&vault, target, ReadView::Section, &options(&["Alpha"])).unwrap_or_else(
            |error| panic!("{label}: a content section stays addressable: {error}"),
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn plain_markdown_serves_its_user_comments_section_in_read_views() {
    use nask_core::unified::read_view;

    // A plain target owns no managed span, so a user section named
    // `Comments` is ordinary content: every address-resolution view
    // serves its paths — nested headings included — instead of taking
    // the managed-span address door, and `section` serves exactly the
    // user section even when a sibling follows (the span-end extension
    // is managed-kind only).
    let vault = temp_vault("plain-user-comments");
    let path = vault.root.join("notes/user-comments.md");
    fs::create_dir_all(path.parent().expect("parent")).unwrap();
    fs::write(
        &path,
        "# User Comments File\n\n## Comments\n\n### Sub\n\nuser body line\n\n\
         | Name | Qty |\n| --- | --- |\n| p | 9 |\n\n\
         ## After Section\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n",
    )
    .unwrap();

    let options = |section: &[&str]| ReadViewOptions {
        section: section
            .iter()
            .map(|segment| (*segment).to_string())
            .collect(),
        ..ReadViewOptions::default()
    };

    // `section`: the nested heading path serves, and the heading-only
    // path serves the whole user section (no protected-leaf reading).
    let served = match read_view(
        &vault,
        "notes/user-comments.md",
        ReadView::Section,
        &options(&["Comments", "Sub"]),
    )
    .expect("a plain user `Comments` section is addressable")
    {
        ReadViewResult::Section(section) => section,
        other => panic!("section payload expected, got {other:?}"),
    };
    assert_eq!(served.id, None, "plain Markdown carries no id");
    assert!(
        served.content.contains("user body line"),
        "{}",
        served.content
    );
    let served = match read_view(
        &vault,
        "notes/user-comments.md",
        ReadView::Section,
        &options(&["Comments"]),
    )
    .expect("the user section heading itself serves")
    {
        ReadViewResult::Section(section) => section,
        other => panic!("section payload expected, got {other:?}"),
    };
    assert!(served.content.contains("### Sub"), "{}", served.content);
    // Exactly the user section: the sibling `## After Section` and its
    // table stay outside — the span-end extension is managed-kind only.
    let text = fs::read_to_string(&path).unwrap();
    let user_start = text.find("## Comments").expect("user heading");
    let sibling_start = text.find("## After Section").expect("sibling heading");
    assert_eq!(
        served.content,
        text[user_start..sibling_start],
        "`section` serves exactly the user section"
    );

    // `table`: the nested path reaches the table inside the user
    // section.
    let served = match read_view(
        &vault,
        "notes/user-comments.md",
        ReadView::Table,
        &options(&["Comments", "Sub"]),
    )
    .expect("the user section's table is addressable")
    {
        ReadViewResult::Table(table) => table,
        other => panic!("table payload expected, got {other:?}"),
    };
    assert_eq!(served.rows, vec![vec!["p", "9"]]);

    // `slice`: the same span-continuing path serves a numbered slice.
    let served = match read_view(
        &vault,
        "notes/user-comments.md",
        ReadView::Slice,
        &options(&["Comments", "Sub"]),
    )
    .expect("the user section slices")
    {
        ReadViewResult::Slice(slice) => slice,
        other => panic!("slice payload expected, got {other:?}"),
    };
    assert!(
        served
            .lines
            .iter()
            .any(|line| line.text.contains("user body line")),
        "{served:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario: section-path doors, the span-heading write, and the protected-range clause on one fixture"
)]
fn section_target_splices_refuse_span_paths_with_the_write_door() {
    use nask_core::element_ops::CommentAddOp;
    use nask_core::unified::{UnifiedEditKind, UnifiedEditRequest};

    let vault = temp_vault("span-write-door");
    write_doc(&vault, "span", &doc_text());
    let version = read_doc_version(&vault, "span");
    let added = unified::edit_elements(
        &vault,
        "span",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "hello".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("comment");
    let path = vault.docs_dir().join("span.md");
    let before = fs::read_to_string(&path).unwrap();
    let version = added.result.version;

    let splice = |section: &[&str]| UnifiedEditRequest {
        target: "span".to_string(),
        version: version.clone(),
        operations: vec![UnifiedEditOp {
            kind: UnifiedEditKind::Update,
            text: "MUTATED".to_string(),
            range: None,
            section: Some(
                section
                    .iter()
                    .map(|segment| (*segment).to_string())
                    .collect(),
            ),
        }],
        dry_run: false,
        include_text: true,
    };

    // Continuing into the span: the write door, never the false
    // `matched no heading` hint with a closest-path suggestion.
    let error = unified::edit(&vault, &splice(&["Comments", "comment-c1"]))
        .expect_err("a span-continuing section splice is refused");
    let message = error.to_string();
    assert!(
        message.contains("cannot write into the managed ## Comments span"),
        "{message}"
    );
    assert!(!message.contains("matched no heading"), "{message}");

    // The span heading itself on a write: the same door.
    let error = unified::edit(&vault, &splice(&["Comments"]))
        .expect_err("the span heading itself is a write door");
    assert!(
        error
            .to_string()
            .contains("cannot write into the managed ## Comments span"),
        "{error}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "refused splices write zero bytes"
    );

    // A line splice intersecting the span keeps the protected-range
    // refusal, whose suggestion gains the comments door clause.
    let span_line = before
        .lines()
        .position(|line| line == "hello")
        .expect("comment body line")
        + 1;
    let error = unified::edit(
        &vault,
        &UnifiedEditRequest {
            target: "span".to_string(),
            version: version.clone(),
            operations: vec![UnifiedEditOp::update_lines(
                span_line,
                span_line,
                "X".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect_err("a line splice into the span is refused");
    let UnifiedEditError::Rejected(rejection) = &error else {
        panic!("expected a structured rejection, got {error:?}");
    };
    let reason = rejection.ops[0].reason.as_deref().unwrap_or_default();
    assert!(reason.contains("overlaps protected range"), "{reason}");
    let suggestion = rejection.ops[0].suggestion.as_deref().unwrap_or_default();
    assert!(
        suggestion.contains("op update replaces a comment body"),
        "the span hit carries the comments door clause: {suggestion}"
    );

    // A History hit keeps the generic wording (no comments door clause).
    let history_line = before
        .lines()
        .position(|line| line == "## History")
        .expect("history heading")
        + 1;
    let error = unified::edit(
        &vault,
        &UnifiedEditRequest {
            target: "span".to_string(),
            version: version.clone(),
            operations: vec![UnifiedEditOp::update_lines(
                history_line,
                history_line,
                "X".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect_err("a line splice into History is refused");
    assert!(
        !error
            .to_string()
            .contains("op update replaces a comment body"),
        "the History refusal keeps the generic wording: {error}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "refused splices write zero bytes"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn plain_markdown_accepts_a_section_splice_into_its_user_comments_section() {
    use nask_core::unified::UnifiedEditRequest;

    // The write-form door is keyed on span ownership too: a plain
    // target owns no managed span, so a section splice into a user
    // `## Comments` section applies instead of taking the write door.
    let vault = temp_vault("plain-user-comments-write");
    let path = vault.root.join("notes/user-comments.md");
    fs::create_dir_all(path.parent().expect("parent")).unwrap();
    let body = "# User Comments File\n\n## Comments\n\n### Sub\n\nuser body line\n";
    fs::write(&path, body).unwrap();
    let version = nask_core::edit_batch::version_for(body);

    let result = unified::edit(
        &vault,
        &UnifiedEditRequest {
            target: "notes/user-comments.md".to_string(),
            version,
            operations: vec![UnifiedEditOp::section(
                vec![
                    "User Comments File".to_string(),
                    "Comments".to_string(),
                    "Sub".to_string(),
                ],
                "replaced user text".to_string(),
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .expect("a plain user `Comments` section is writable");
    assert!(result.changed);
    let after = fs::read_to_string(&path).unwrap();
    assert!(after.contains("replaced user text"), "{after}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn codeblock_add_to_a_span_path_carries_the_write_door() {
    use nask_core::element_ops::{CodeblockAddOp, CommentAddOp};

    let vault = temp_vault("span-codeblock-door");
    write_doc(&vault, "span", &doc_text());
    let version = read_doc_version(&vault, "span");
    let added = unified::edit_elements(
        &vault,
        "span",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "hello".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("comment");
    let path = vault.docs_dir().join("span.md");
    let before = fs::read_to_string(&path).unwrap();

    let error = unified::edit_elements(
        &vault,
        "span",
        &added.result.version,
        &[ElementOp::CodeblockAdd(CodeblockAddOp {
            index: None,
            lang: Some("text".into()),
            content: "PROBE".into(),
            path: vec!["Comments".into(), "comment-c1".into()],
        })],
        false,
        false,
    )
    .expect_err("a codeblock add into the span is refused");
    let message = error.to_string();
    assert!(
        message.contains("cannot write into the managed ## Comments span"),
        "{message}"
    );
    assert!(
        message.contains("comment-c1"),
        "the door names the refused path: {message}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a refused add writes zero bytes"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_section_map_scopes_the_comments_span_in_a_v2_target() {
    use nask_core::element_ops::CommentAddOp;

    // A clean tool-written issue: the first comment body carries a level-2
    // heading line — the class whose heading-tree range truncates the
    // `## Comments` section — and a second comment follows it. The map
    // must serve `Comments` as one protected leaf running to the span end
    // (EOF), with every span heading omitted and no mis-nesting.
    let vault = temp_vault("map-span-scope");
    let issue = create_issue(&vault, "map span scope");
    let version = read_doc_version(&vault, &issue.id);
    let first = unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "intro\n\n## Body heading one\n\noutro".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("first comment");
    let read = unified::edit_elements(
        &vault,
        &issue.id,
        &first.result.version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "second comment".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("second comment");
    assert!(read.result.changed);

    let read = unified::read(
        &vault,
        &issue.id,
        UnifiedReadOptions {
            all: true,
            ..UnifiedReadOptions::default()
        },
    )
    .expect("issue read");

    let comments = read
        .map
        .iter()
        .find(|entry| entry.path == ["Comments".to_string()])
        .unwrap_or_else(|| panic!("Comments entry: {:?}", read.map));
    assert!(comments.protected, "{:?}", read.map);
    assert_eq!(
        comments.end_line, read.read.total_lines,
        "the Comments section runs to the span end (EOF): {:?}",
        read.map
    );
    assert!(
        read.map
            .iter()
            .all(|entry| entry.path.iter().all(|segment| {
                segment != "comment-c1"
                    && segment != "comment-c1-r1"
                    && segment != "comment-c2"
                    && segment != "Body heading one"
            })),
        "no span heading may appear in the map: {:?}",
        read.map
    );

    // The numbered read's line attribution follows the same heading tree:
    // the body heading line inside the span belongs to `Comments`, never
    // to a section of its own; the element heading does too.
    for text in ["## Body heading one", "### comment-c2"] {
        let line = read
            .read
            .lines
            .iter()
            .find(|line| line.text == text)
            .unwrap_or_else(|| panic!("{text:?} line"));
        assert!(line.protected, "span lines stay protected: {line:?}");
        assert_eq!(line.section.as_deref(), Some("Comments"), "{line:?}");
    }
}

#[test]
fn span_refusals_are_identical_on_a_live_issue_target() {
    use nask_core::element_ops::{CalloutAddOp, CommentAddOp, ItemAddOp};

    // The span door is kind-uniform: the same refusal text and the same
    // zero-byte guarantee on a live issue target as on a doc.
    let vault = temp_vault("span-issue-door");
    let issue = create_issue(&vault, "span issue door");
    let version = read_doc_version(&vault, &issue.id);
    let added = unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "hello".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("comment");
    let read = unified::read(
        &vault,
        &issue.id,
        UnifiedReadOptions {
            all: true,
            ..UnifiedReadOptions::default()
        },
    )
    .expect("issue read");
    let before = fs::read_to_string(vault.root.join(&read.path)).unwrap();

    let err = unified::edit_elements(
        &vault,
        &issue.id,
        &added.result.version,
        &[ElementOp::ItemAdd(ItemAddOp {
            item: "PROBE".into(),
            bullet: None,
            path: vec!["Comments".into(), "comment-c1".into()],
        })],
        false,
        false,
    )
    .expect_err("an issue-side span target is refused");
    assert!(
        err.to_string()
            .contains("cannot write into the managed ## Comments span"),
        "{err}"
    );
    let err = unified::edit_elements(
        &vault,
        &issue.id,
        &added.result.version,
        &[ElementOp::CalloutAdd(CalloutAddOp {
            kind: "NOTE".into(),
            text: "PROBE".into(),
            path: vec!["Comments".into(), "comment-nope".into()],
        })],
        false,
        false,
    )
    .expect_err("an issue-side span path with a nonexistent id is refused");
    assert!(
        err.to_string()
            .contains("cannot write into the managed ## Comments span"),
        "{err}"
    );
    assert_eq!(
        fs::read_to_string(vault.root.join(&read.path)).unwrap(),
        before,
        "a refused batch writes zero bytes"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn comment_add_after_post_wrapper_prose_leaves_it_once() {
    // Content appended after the folded wrapper (a tolerated hand edit) is
    // absorbed into the last body — never duplicated into the newly added
    // comment, and the wrapper's own `</details>` never reaches a body.
    let vault = temp_vault("comment-post-wrapper-prose");
    write_doc(&vault, "residue", &doc_text());
    let version = read_doc_version(&vault, "residue");
    let added = unified::edit_elements(
        &vault,
        "residue",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "AAA".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("first comment");
    assert!(added.result.changed);
    let path = vault.docs_dir().join("residue.md");
    let with_prose = format!("{}\nPROSE-TAIL\n", fs::read_to_string(&path).unwrap());
    fs::write(&path, &with_prose).unwrap();

    let version = read_doc_version(&vault, "residue");
    let second = unified::edit_elements(
        &vault,
        "residue",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "BBB".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("add after the post-wrapper prose");
    assert!(second.result.changed);
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(
        text.matches("PROSE-TAIL").count(),
        1,
        "the prose appears exactly once: {text}"
    );
    assert_eq!(
        text.matches("</details>").count(),
        2,
        "the wrapper's own closer is not absorbed: {text}"
    );
    let listed = unified::comments(
        &vault,
        "residue",
        CommentOp::List,
        None,
        None,
        None,
        None,
        None,
        0,
    )
    .expect("list");
    assert_eq!(listed.comments.len(), 2, "{listed:?}");
    let first = unified::comments(
        &vault,
        "residue",
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show c1");
    assert_eq!(
        first.comment.as_ref().map(|comment| comment.body.as_str()),
        Some("AAA\n\nPROSE-TAIL"),
        "{first:?}"
    );
    let second = unified::comments(
        &vault,
        "residue",
        CommentOp::Show,
        Some("c2"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show c2");
    assert_eq!(
        second.comment.as_ref().map(|comment| comment.body.as_str()),
        Some("BBB"),
        "{second:?}"
    );
}

#[test]
fn issue_comment_add_with_a_heading_body_round_trips() {
    // The issue path shares the fold: a level-2 heading line in a legal
    // comment body must not truncate the wrapper, and the managed tail
    // validation must not refuse the write.
    let vault = temp_vault("issue-heading-body");
    let issue = create_issue(&vault, "heading body issue");
    let version = read_doc_version(&vault, &issue.id);
    let added = unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "intro\n\n## Routing\n\noutro".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("a heading line in an issue comment body is legal");
    assert!(added.result.changed);
    let read = unified::read(
        &vault,
        &issue.id,
        UnifiedReadOptions {
            all: true,
            ..UnifiedReadOptions::default()
        },
    )
    .expect("issue read");
    let text = fs::read_to_string(vault.root.join(&read.path)).unwrap();
    assert!(text.contains("Comments (1 entry)"), "{text}");
    assert_eq!(text.matches("## Routing").count(), 1, "{text}");
    let listed = unified::comments(
        &vault,
        &issue.id,
        CommentOp::List,
        None,
        None,
        None,
        None,
        None,
        0,
    )
    .expect("list");
    assert_eq!(listed.comments.len(), 1, "{listed:?}");
    let shown = unified::comments(
        &vault,
        &issue.id,
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show");
    assert_eq!(
        shown.comment.as_ref().map(|comment| comment.body.as_str()),
        Some("intro\n\n## Routing\n\noutro"),
        "{shown:?}"
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "one scenario: the literal-line body, its read-back through both the show and the \
              index channel, and the zero-residue control all need the same fixture"
)]
#[test]
fn comment_add_with_a_literal_details_line_body_lands_and_reads_back() {
    // A literal `</details>` line is legal verbatim body content. The fold
    // leaves the section bare when it cannot wrap it, and the write gate
    // must not treat the body's own line as introduced fold damage.
    let vault = temp_vault("comment-details-body");
    write_doc(&vault, "details-body", &doc_text());
    let version = read_doc_version(&vault, "details-body");
    let body = "before\n\n</details>\n\nafter";
    let added = unified::edit_elements(
        &vault,
        "details-body",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: body.into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("a literal details line in a comment body must not be refused");
    assert!(added.result.changed);
    let path = vault.docs_dir().join("details-body.md");
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(
        text.matches("</details>").count(),
        2,
        "the History wrapper's closer plus the body's own line: {text}"
    );
    assert!(
        !nask_core::fold::folded_managed_sections(&text)
            .iter()
            .any(|folded| folded.section == nask_core::target::ManagedSection::Comments),
        "the Comments section stays bare: {text}"
    );
    let listed = unified::comments(
        &vault,
        "details-body",
        CommentOp::List,
        None,
        None,
        None,
        None,
        None,
        0,
    )
    .expect("list");
    assert_eq!(listed.comments.len(), 1, "{listed:?}");
    let shown = unified::comments(
        &vault,
        "details-body",
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show");
    assert_eq!(
        shown.comment.as_ref().map(|comment| comment.body.as_str()),
        Some(body),
        "{shown:?}"
    );

    // A second write keeps the line exactly once.
    let second = unified::edit_elements(
        &vault,
        "details-body",
        &listed.version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "second".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("the section stays writable");
    assert!(second.result.changed);
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(
        text.matches("</details>").count(),
        2,
        "still the History closer plus one body line: {text}"
    );
    let listed = unified::comments(
        &vault,
        "details-body",
        CommentOp::List,
        None,
        None,
        None,
        None,
        None,
        0,
    )
    .expect("list");
    assert_eq!(listed.comments.len(), 2, "{listed:?}");
    let shown = unified::comments(
        &vault,
        "details-body",
        CommentOp::Show,
        Some("c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect("show");
    assert_eq!(
        shown.comment.as_ref().map(|comment| comment.body.as_str()),
        Some(body),
        "{shown:?}"
    );
}

#[test]
fn generic_edits_into_a_bare_comments_span_are_refused_with_zero_bytes() {
    // A BARE Comments section (the steady state for hazard bodies) is
    // protected through its whole span: the `## Probe heading` line in a
    // body closes the heading-tree range, but the post-heading span lines
    // stay inside the shared span — the read surface flags them and the
    // generic `line_replace` and `search_replace` seams refuse them with
    // zero bytes. The comment surface remains the only writer.
    let vault = temp_vault("bare-span-protection");
    write_doc(&vault, "bare-gap", &doc_text());
    let version = read_doc_version(&vault, "bare-gap");
    let added = unified::edit_elements(
        &vault,
        "bare-gap",
        &version,
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "before\n\n</details>\n\n## Probe heading\n\ntail after heading".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("comment");
    assert!(added.result.changed);
    let path = vault.docs_dir().join("bare-gap.md");
    let before = fs::read_to_string(&path).unwrap();

    // Read surface: every span line is flagged protected.
    let read = unified::read(
        &vault,
        "bare-gap",
        UnifiedReadOptions {
            all: true,
            ..UnifiedReadOptions::default()
        },
    )
    .expect("read");
    for text in [
        "## Comments",
        "### comment-c1",
        "before",
        "## Probe heading",
        "tail after heading",
    ] {
        let line = read
            .lines
            .iter()
            .find(|line| line.text == text)
            .unwrap_or_else(|| panic!("{text:?} is in the span: {read:?}"));
        assert!(
            line.protected,
            "the span line {text:?} is flagged protected: {line:?}"
        );
    }

    // Probe 1 — the `line_replace` seam on the post-heading span line.
    let error = unified::edit_elements(
        &vault,
        "bare-gap",
        &added.result.version,
        &[ElementOp::LineReplace(LineReplaceOp {
            anchor: Some("tail after heading".into()),
            line: None,
            content: "MUTATED BY GENERIC EDIT".into(),
        })],
        false,
        false,
    )
    .expect_err("a line replace inside the bare comments span is refused");
    match error {
        UnifiedEditError::Rejected(rejection) => {
            let reason = rejection.ops[0].reason.as_deref().unwrap_or_default();
            assert!(
                reason.contains("protected"),
                "the protected range is named: {reason}"
            );
        }
        other => panic!("expected a protected-range rejection, got {other:?}"),
    }
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a rejected batch writes zero bytes"
    );

    // Probe 2 — the `search_replace` seam on the same span line.
    let error = unified::search_replace(
        &vault,
        "bare-gap",
        &added.result.version,
        "tail after heading",
        "SECOND GENERIC MUTATION",
        false,
    )
    .expect_err("a search_replace inside the bare comments span is refused");
    assert!(error.to_string().contains("protected"), "{error}");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the second refusal also writes zero bytes"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// the relaxed/mandatory class policy on the element seam.
// ---------------------------------------------------------------------------

#[test]
fn b1_relaxed_class_applies_without_a_token_through_the_in_call_cas() {
    // A relaxed append class with NO token
    // applies through the internal in-call CAS read-modify-write — the
    // seam binds the write to the token of the bytes it read, so the
    // checked writer's lock-held re-check is the CAS.
    let vault = temp_vault("b1-relaxed");
    write_doc(&vault, "example", &doc_text());
    let before = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");

    let outcome = unified::edit_elements(
        &vault,
        "example",
        "",
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "tokenless append".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect("a relaxed class applies without a token");
    assert!(outcome.result.changed, "the comment landed: {outcome:?}");

    let after = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    assert_ne!(
        before.version, after.version,
        "the in-call CAS-RMW advanced the token"
    );
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(text.contains("tokenless append"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn b1_relaxed_class_still_enforces_a_supplied_stale_token() {
    // A SUPPLIED token on a relaxed class is still compared
    // and enforced — a stale one rejects with the typed failed class.
    let vault = temp_vault("b1-stale-supplied");
    write_doc(&vault, "example", &doc_text());
    let error = unified::edit_elements(
        &vault,
        "example",
        "sha256:stale",
        &[ElementOp::CommentAdd(CommentAddOp {
            body: "stale token".into(),
            reply_to: None,
        })],
        false,
        false,
    )
    .expect_err("a stale supplied token rejects even on a relaxed class");
    let UnifiedEditError::Rejected(rejection) = error else {
        panic!("expected the structured stale rejection, got {error:?}");
    };
    assert!(!rejection.applied);
    assert!(rejection.error.contains("stale"), "{rejection:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn b1_mandatory_class_with_no_token_is_typed_precondition_required() {
    // A missing token on a MANDATORY class is the typed
    // `precondition_required` outcome through the ONE policy seam —
    // never a transport error — carrying the current token and the
    // named recovery call.
    let vault = temp_vault("b1-mandatory-required");
    write_doc(&vault, "example", &doc_text());
    let before = unified::read(&vault, "example", UnifiedReadOptions::default()).expect("read");
    let error = unified::edit_elements(
        &vault,
        "example",
        "",
        &[ElementOp::FrontmatterSet(
            nask_core::element_ops::FrontmatterSetOp {
                field: "owner".into(),
                value: "agent".into(),
                string: Some(true),
            },
        )],
        false,
        false,
    )
    .expect_err("a mandatory class with no token rejects");
    let precondition = match error {
        UnifiedEditError::Precondition(precondition) => precondition,
        UnifiedEditError::Rejected(rejection) => {
            // The per-op verdict shape carries the same typed outcome.
            assert!(!rejection.applied);
            assert_eq!(
                rejection.version.as_deref(),
                Some(before.version.as_str()),
                "the rejection carries the current token for the re-read: {rejection:?}"
            );
            assert!(
                rejection.error.contains("missing version token"),
                "{rejection:?}"
            );
            fs::remove_dir_all(&vault.root).ok();
            return;
        }
        other => panic!("expected the typed precondition_required, got {other:?}"),
    };
    assert_eq!(precondition.class(), "precondition_required");
    assert_eq!(
        precondition.current().map(str::to_string).as_deref(),
        Some(before.version.as_str()),
        "the rejection carries the current token for the re-read"
    );
    assert_eq!(precondition.recovery().read, "read");
    // Nothing was written.
    let text = fs::read_to_string(vault.docs_dir().join("example.md")).unwrap();
    assert!(!text.contains("owner:"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn b1_mixed_mandatory_batch_with_no_token_rejects_per_op() {
    // A tokenless batch mixing a relaxed op with a mandatory one is
    // rejected per operation — the relaxed op cannot smuggle a
    // mandatory op past the guard.
    let vault = temp_vault("b1-mixed");
    write_doc(&vault, "example", &doc_text());
    let error = unified::edit_elements(
        &vault,
        "example",
        "",
        &[
            ElementOp::CommentAdd(CommentAddOp {
                body: "relaxed".into(),
                reply_to: None,
            }),
            ElementOp::FrontmatterRemove(nask_core::element_ops::FrontmatterRemoveOp {
                field: "owner".into(),
            }),
        ],
        false,
        false,
    )
    .expect_err("a mixed batch with no token rejects");
    let UnifiedEditError::Rejected(rejection) = error else {
        panic!("expected the structured rejection, got {error:?}");
    };
    assert_eq!(rejection.ops.len(), 2);
    assert!(
        rejection.ops.iter().all(|verdict| !verdict.ok),
        "the mandatory op fails the batch: {rejection:?}"
    );
    assert!(
        rejection.error.contains("missing version token"),
        "{rejection:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn b1_index_addressed_add_stays_mandatory_without_a_token() {
    // The append-mode-only relaxation: an INDEX-addressed add stays
    // mandatory.
    let vault = temp_vault("b1-index-add");
    write_doc(&vault, "example", &doc_text());
    let error = unified::edit_elements(
        &vault,
        "example",
        "",
        &[ElementOp::DetailsAdd(
            nask_core::element_ops::DetailsAddOp {
                index: Some(1),
                summary: "why?".into(),
                content: "because".into(),
            },
        )],
        false,
        false,
    )
    .expect_err("an index-addressed add with no token rejects");
    // A single-op batch rejects as the structured per-op verdict (the
    // whole-batch precondition shape is the EMPTY-batch form); the
    // verdict carries the seam's typed reason either way.
    let UnifiedEditError::Rejected(rejection) = error else {
        panic!("expected the structured rejection, got {error:?}");
    };
    assert!(!rejection.applied);
    assert!(
        rejection.error.contains("missing version token"),
        "{rejection:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn b1_line_insert_relaxes_only_when_anchored() {
    // The anchored-only relaxation: an anchored line_insert is relaxed,
    // a line-number-only address stays mandatory (the address is the
    // coordinate-splice form).
    let vault = temp_vault("b1-anchored-insert");
    write_doc(&vault, "example", &doc_text());
    // Anchor INSIDE the body (never the blank line below a heading —
    // the MD022 output gate would reject a splice touching it).
    let anchored = ElementOp::LineInsert(LineInsertOp {
        anchor: Some("body".into()),
        line: None,
        content: "inserted via anchor".into(),
        before: false,
    });
    let outcome = unified::edit_elements(&vault, "example", "", &[anchored], false, false)
        .expect("an anchored line_insert applies without a token");
    assert!(outcome.result.changed, "{outcome:?}");

    let numbered = ElementOp::LineInsert(LineInsertOp {
        anchor: None,
        line: Some(7),
        content: "inserted via line".into(),
        before: false,
    });
    let error = unified::edit_elements(&vault, "example", "", &[numbered], false, false)
        .expect_err("a line-number insert with no token rejects");
    assert!(
        error.to_string().contains("missing version token"),
        "{error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_precondition_rejection_emits_the_typed_class_event() {
    // A precondition rejection carries its bounded class on
    // the editToolOutcome event and bumps the per-class counter.
    let vault = temp_vault("telemetry-class");
    write_doc(&vault, "example", &doc_text());
    let required_before = nask_core::telemetry::class_required_count();

    let request = unified::UnifiedEditRequest {
        target: "example".to_string(),
        version: String::new(),
        operations: vec![UnifiedEditOp::update_lines(14, 14, "x".to_string())],
        dry_run: false,
        include_text: false,
    };
    let _ = unified::edit(&vault, &request).expect_err("missing token rejects");
    // The counters are process-global and other tests in this binary run
    // concurrently (and now emit through the element seam too), so the
    // evidence is a strict increase, not an exact delta.
    assert!(
        nask_core::telemetry::class_required_count() > required_before,
        "the required-class counter bumped"
    );

    let failed_before = nask_core::telemetry::class_failed_count();
    let stale = unified::UnifiedEditRequest {
        target: "example".to_string(),
        version: "sha256:stale".to_string(),
        operations: vec![UnifiedEditOp::update_lines(14, 14, "x".to_string())],
        dry_run: false,
        include_text: false,
    };
    let _ = unified::edit(&vault, &stale).expect_err("stale token rejects");
    assert!(
        nask_core::telemetry::class_failed_count() > failed_before,
        "the failed-class counter bumped"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_element_seam_emits_the_typed_class_event() {
    // The element seam is the primary mutation path
    // for agents — its precondition rejections must reach the class
    // counters, exactly like the splice seam.
    let vault = temp_vault("element-telemetry");
    write_doc(&vault, "example", &doc_text());
    let before = nask_core::telemetry::class_required_count();

    let error = unified::edit_elements(
        &vault,
        "example",
        "",
        &[ElementOp::FrontmatterSet(
            nask_core::element_ops::FrontmatterSetOp {
                field: "owner".into(),
                value: "agent".into(),
                string: Some(true),
            },
        )],
        false,
        false,
    )
    .expect_err("a guarded class with no token rejects");
    assert!(matches!(error, UnifiedEditError::Rejected(_)), "{error:?}");
    assert!(
        nask_core::telemetry::class_required_count() > before,
        "the element seam bumped the required-class counter"
    );

    // A stale supplied token on the element seam bumps the failed class.
    let failed_before = nask_core::telemetry::class_failed_count();
    let _ = unified::edit_elements(
        &vault,
        "example",
        "sha256:stale",
        &[ElementOp::FrontmatterSet(
            nask_core::element_ops::FrontmatterSetOp {
                field: "owner".into(),
                value: "agent".into(),
                string: Some(true),
            },
        )],
        false,
        false,
    )
    .expect_err("a stale token rejects");
    assert!(
        nask_core::telemetry::class_failed_count() > failed_before,
        "the element seam bumped the failed-class counter"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn search_replace_text_policy_omits_by_default_and_restores_on_opt_in() {
    // The fast-follow seam honours the caller's response text
    // policy — the MCP `edit` tool threads its `include_text` here,
    // while the CLI porcelain keeps the text (`search_replace`'s own
    // default: the full document IS its primary output).
    let vault = temp_vault("sreplace-text-policy");
    write_doc(&vault, "example", &doc_text());
    let version = read_doc_version(&vault, "example");

    let omitted = unified::search_replace_with_text_policy(
        &vault,
        "example",
        &version,
        "body",
        "replaced body",
        false,
        false,
    )
    .expect("the policy-taking seam applies");
    assert!(omitted.text_omitted, "the text is omitted by policy");
    assert!(omitted.text.is_none(), "no document rides the payload");
    assert!(
        omitted.version.starts_with("sha256:"),
        "the resulting version token still rides: {}",
        omitted.version
    );
    assert_eq!(
        omitted.ops,
        vec![nask_core::edit_batch::OpVerdict::pass(
            0,
            nask_core::edit_batch::EditKind::Update
        )],
        "the per-op verdicts survive the omission"
    );

    // The anchor-only opt-out threads the same policy.
    let anchor_only = unified::search_replace_anchor_only_with_text_policy(
        &vault,
        "example",
        "",
        "replaced body",
        "anchor-only body",
        false,
        false,
    )
    .expect("the anchor-only policy seam applies");
    assert!(anchor_only.text_omitted);
    assert!(anchor_only.text.is_none());

    // The CLI-default entry points keep the text (transport default,
    // unchanged by the policy-taking variants).
    let version = read_doc_version(&vault, "example");
    let kept = unified::search_replace(
        &vault,
        "example",
        &version,
        "anchor-only body",
        "body",
        false,
    )
    .expect("the default seam applies");
    assert!(!kept.text_omitted);
    assert!(kept.text.is_some(), "the porcelain default keeps the text");
}

// ---------------------------------------------------------------------------
// The body-content and link families on live issue targets — the ops route
// through the issue pipeline (single-site constructor), sibling sections
// survive, and a changed batch records exactly one semantic `body: updated`
// History entry. Archived records stay out of the families; the splice route
// keeps its own `batch edit: N operation(s)` vocabulary.
// ---------------------------------------------------------------------------

use nask_core::element_ops::{
    CalloutAddOp, CodeblockAddOp, CodeblockEditOp, CodeblockRemoveOp, DetailsAddOp, DetailsEditOp,
    DetailsRemoveOp, ItemAddOp, LinkAddOp, LinkEditOp, LinkRemoveOp, SectionMoveOp,
    TableInsertColumnOp, TableInsertRowOp, WikilinkAddOp, WikilinkEditOp, WikilinkRemoveOp,
};

/// The seeded live-issue body: sibling sections (the live-probe shape)
/// plus the table / list / code-block / details fixtures the content ops
/// address.
const CONTENT_ISSUE_BODY: &str = "## Context\n\nintro\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n```text\nold code\n```\n\n<details>\n<summary>More</summary>\n\nold details\n</details>\n\n## Acceptance\n\n- [ ] pending\n\n## Notes\n\nnotes\n";

fn content_issue(vault: &Vault, title: &str) -> nask_core::issue::Issue {
    nask_core::issue::create_issue(vault, title, Some(CONTENT_ISSUE_BODY)).expect("seed issue")
}

/// One row per content-op variant: the tag and the op that changes the
/// seeded body.
fn content_op_cases() -> Vec<(&'static str, ElementOp)> {
    vec![
        (
            "section_add",
            ElementOp::SectionAdd(SectionAddOp {
                content: "## Added\n\nnew\n".into(),
                position: Some("end".into()),
                path: Vec::new(),
            }),
        ),
        (
            "section_move",
            ElementOp::SectionMove(SectionMoveOp {
                from: vec!["Notes".into()],
                to: vec!["Context".into()],
            }),
        ),
        (
            "section_delete",
            ElementOp::SectionDelete(SectionDeleteOp {
                path: vec!["Notes".into()],
            }),
        ),
        (
            "table_insert_row",
            ElementOp::TableInsertRow(TableInsertRowOp {
                row: vec!["3".into(), "4".into()],
                path: vec!["Context".into()],
            }),
        ),
        (
            "table_insert_column",
            ElementOp::TableInsertColumn(TableInsertColumnOp {
                header: "C".into(),
                values: vec!["5".into()],
                path: vec!["Context".into()],
            }),
        ),
        (
            "item_add",
            ElementOp::ItemAdd(ItemAddOp {
                item: "more".into(),
                bullet: None,
                path: vec!["Acceptance".into()],
            }),
        ),
        (
            "callout_add",
            ElementOp::CalloutAdd(CalloutAddOp {
                kind: "note".into(),
                text: "careful".into(),
                path: vec!["Context".into()],
            }),
        ),
        (
            "codeblock_add",
            ElementOp::CodeblockAdd(CodeblockAddOp {
                index: None,
                lang: Some("text".into()),
                content: "new code".into(),
                path: Vec::new(),
            }),
        ),
        (
            "codeblock_edit",
            ElementOp::CodeblockEdit(CodeblockEditOp {
                index: 1,
                lang: None,
                content: Some("new code".into()),
            }),
        ),
        (
            "codeblock_remove",
            ElementOp::CodeblockRemove(CodeblockRemoveOp { index: 1 }),
        ),
        (
            "details_add",
            ElementOp::DetailsAdd(DetailsAddOp {
                index: None,
                summary: "Extra".into(),
                content: "x".into(),
            }),
        ),
        (
            "details_edit",
            ElementOp::DetailsEdit(DetailsEditOp {
                index: 1,
                summary: None,
                content: Some("new details".into()),
            }),
        ),
        (
            "details_remove",
            ElementOp::DetailsRemove(DetailsRemoveOp { index: 1 }),
        ),
    ]
}

#[test]
fn every_content_op_applies_to_live_issue_targets_with_one_body_updated_entry() {
    for (tag, op) in content_op_cases() {
        let vault = temp_vault(&format!("content-op-{tag}"));
        let issue = content_issue(&vault, "content ops");
        let version = read_doc_version(&vault, &issue.id);
        let outcome = unified::edit_elements(&vault, &issue.id, &version, &[op], false, false)
            .unwrap_or_else(|error| panic!("{tag} must apply at a live issue target: {error}"));
        assert!(outcome.result.changed, "{tag}: the batch reports a change");
        assert_eq!(outcome.result.target, TargetKind::LiveIssue, "{tag}");
        let after = nask_core::issue::read_issue(&vault, &issue.id).expect("reread");
        assert_eq!(
            after
                .history
                .iter()
                .filter(|entry| entry.ends_with("body: updated"))
                .count(),
            1,
            "{tag}: exactly one `body: updated` entry — {:?}",
            after.history
        );
        assert!(
            !after
                .history
                .iter()
                .any(|entry| entry.contains("batch edit:")),
            "{tag}: the element route never records the splice vocabulary — {:?}",
            after.history
        );
    }
}

#[test]
fn section_add_on_live_issue_preserves_sibling_sections() {
    // A section-scoped write through `edit` must not replace the whole
    // body container; siblings must survive.
    let vault = temp_vault("content-op-siblings");
    let issue = content_issue(&vault, "siblings");
    let version = read_doc_version(&vault, &issue.id);
    let ops = vec![ElementOp::SectionAdd(SectionAddOp {
        content: "### Notes\n\nmore\n".into(),
        position: None,
        path: vec!["Context".into()],
    })];
    let outcome = unified::edit_elements(&vault, &issue.id, &version, &ops, false, false)
        .expect("section add applies to the issue target");
    assert!(outcome.result.changed);
    let after = nask_core::issue::read_issue(&vault, &issue.id).expect("reread");
    assert!(
        after.body.contains("### Notes"),
        "the added section landed: {:?}",
        after.body
    );
    for sibling in ["## Context", "## Acceptance", "- [ ] pending", "## Notes"] {
        assert!(
            after.body.contains(sibling),
            "sibling {sibling:?} survives: {:?}",
            after.body
        );
    }
}

#[test]
fn section_move_on_a_live_issue_keeps_the_output_lint_clean() {
    // The moved section is the body's last, so the issue body ends with
    // a single newline: the move must keep the blank line before the
    // heading that follows (MD022) — otherwise the produced-text gate
    // reports the finding, and a strict vault refuses the batch.
    let vault = temp_vault("issue-section-move");
    let issue = nask_core::issue::create_issue(
        &vault,
        "move last section",
        Some("## Context\n\nintro\n\n## Acceptance\n\n- [ ] pending\n\n## Notes\n\nnotes\n"),
    )
    .expect("seed issue");
    let version = read_doc_version(&vault, &issue.id);
    let outcome = unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::SectionMove(SectionMoveOp {
            from: vec!["Notes".into()],
            to: vec!["Context".into()],
        })],
        false,
        false,
    )
    .expect("the move applies at the issue target");
    assert!(outcome.result.changed);
    assert!(
        outcome.result.warnings.is_empty(),
        "no produced-text finding rides the payload: {:?}",
        outcome.result.warnings
    );
    let after = nask_core::issue::read_issue(&vault, &issue.id).expect("reread");
    assert!(
        after.body.contains("notes\n\n## Acceptance"),
        "the blank line before the following heading survives: {:?}",
        after.body
    );
}

#[test]
fn section_move_on_a_live_issue_lands_under_block_mode() {
    // The strict vault opt-in: the same move must not be refused
    // whole-batch by a produced-text finding (the single-newline body
    // must keep its MD022 blank line).
    let vault = temp_vault("issue-section-move-block");
    fs::write(
        vault.root.join(".nask").join("nask.yaml"),
        "version: \"1\"\nprefix: NASK\nconformance:\n  writes: block\n",
    )
    .unwrap();
    let issue = nask_core::issue::create_issue(
        &vault,
        "move under block",
        Some("## Context\n\nintro\n\n## Acceptance\n\n- [ ] pending\n\n## Notes\n\nnotes\n"),
    )
    .expect("seed issue");
    let version = read_doc_version(&vault, &issue.id);
    let outcome = unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::SectionMove(SectionMoveOp {
            from: vec!["Notes".into()],
            to: vec!["Context".into()],
        })],
        false,
        false,
    )
    .expect("block mode accepts the clean output");
    assert!(outcome.result.changed);
    assert_eq!(
        outcome.result.warnings,
        [] as [nask_core::warning::Warning; 0]
    );
}

#[test]
fn content_op_batch_records_exactly_one_body_updated_entry() {
    let vault = temp_vault("content-op-batch-history");
    let issue = content_issue(&vault, "batch history");
    let version = read_doc_version(&vault, &issue.id);
    // Two body-changing ops in ONE batch: the semantic entry is the
    // batch's, not the op's — exactly one `body: updated`.
    let ops = vec![
        ElementOp::ItemAdd(ItemAddOp {
            item: "first".into(),
            bullet: None,
            path: vec!["Acceptance".into()],
        }),
        ElementOp::ItemAdd(ItemAddOp {
            item: "second".into(),
            bullet: None,
            path: vec!["Acceptance".into()],
        }),
    ];
    let outcome = unified::edit_elements(&vault, &issue.id, &version, &ops, false, false)
        .expect("the two-op batch applies");
    assert!(outcome.result.changed);
    let after = nask_core::issue::read_issue(&vault, &issue.id).expect("reread");
    assert_eq!(
        after
            .history
            .iter()
            .filter(|entry| entry.ends_with("body: updated"))
            .count(),
        1,
        "one entry for the batch — {:?}",
        after.history
    );
    assert!(
        after.body.contains("first") && after.body.contains("second"),
        "both ops applied: {:?}",
        after.body
    );
}

#[test]
fn content_ops_reject_on_archived_issue_records() {
    let vault = temp_vault("content-op-archived");
    let issue = content_issue(&vault, "archived content");
    let id = archive_an_issue(&vault, &issue.id);
    let version = read_doc_version(&vault, &id);
    let ops = vec![ElementOp::SectionAdd(SectionAddOp {
        content: "## Added\n\nnew\n".into(),
        position: Some("end".into()),
        path: Vec::new(),
    })];
    let error = unified::edit_elements(&vault, &id, &version, &ops, false, false)
        .expect_err("archived records stay out of the body-content family");
    match error {
        UnifiedEditError::Rejected(rejection) => {
            assert!(!rejection.applied);
            assert_eq!(rejection.ops.len(), 1, "one verdict per input op");
            let reason = rejection.ops[0].reason.as_deref().unwrap_or_default();
            assert!(
                reason.contains("live issue"),
                "the verdict names the live-issue boundary: {reason}"
            );
        }
        other => panic!("expected a structured rejection: {other:?}"),
    }
}

#[test]
fn related_batches_keep_their_own_history_entries_without_a_generic_body_entry() {
    // The relationships family records its own semantic entry; the
    // batch-level `body: updated` fact is the content family's (its ops
    // carry no entry of their own). Pinned so a change to this
    // division is deliberate, not drift.
    let vault = temp_vault("content-op-related-history");
    let issue = content_issue(&vault, "related history");
    write_doc(&vault, "history-target", &doc_text());
    let version = read_doc_version(&vault, &issue.id);
    let ops = vec![ElementOp::RelatedAdd(RelatedAddOp {
        issue: None,
        doc: Some("docs/history-target.md".into()),
        uri: None,
        label: Some("target".into()),
    })];
    let outcome = unified::edit_elements(&vault, &issue.id, &version, &ops, false, false)
        .expect("related add applies");
    assert!(outcome.result.changed);
    let after = nask_core::issue::read_issue(&vault, &issue.id).expect("reread");
    assert!(
        after
            .history
            .iter()
            .any(|entry| entry.contains("related: doc")),
        "the family's own entry is recorded: {:?}",
        after.history
    );
    assert_eq!(
        after
            .history
            .iter()
            .filter(|entry| entry.ends_with("body: updated"))
            .count(),
        0,
        "the generic entry is for ops that carry no entry of their own: {:?}",
        after.history
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "the resolution matrix reads as one sequence over one seeded issue; \
              splitting would scatter the version tokens and body assertions"
)]
#[test]
fn link_and_wikilink_ops_apply_to_live_issue_targets() {
    let vault = temp_vault("link-issue-success");
    let issue = content_issue(&vault, "link targets");
    let peer_doc = write_doc(&vault, "peer", &doc_text());
    let peer_issue =
        nask_core::issue::create_issue(&vault, "Peer issue", None).expect("peer issue");
    let archived_id = {
        let other =
            nask_core::issue::create_issue(&vault, "Archived peer", None).expect("archived peer");
        archive_an_issue(&vault, &other.id)
    };

    // link_add into a body section; the destination resolves and is
    // written in the canonical source-relative form.
    let version = read_doc_version(&vault, &issue.id);
    unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::LinkAdd(LinkAddOp {
            label: "Peer".into(),
            uri: "docs/peer.md".into(),
            related: None,
            path: vec!["Notes".into()],
        })],
        false,
        false,
    )
    .expect("link_add applies at the issue target");

    // link_edit then link_remove round-trip on the same indexed link.
    let version = read_doc_version(&vault, &issue.id);
    unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::LinkEdit(LinkEditOp {
            index: 1,
            label: Some("Renamed".into()),
            uri: None,
            path: vec!["Notes".into()],
        })],
        false,
        false,
    )
    .expect("link_edit applies");
    let after = nask_core::issue::read_issue(&vault, &issue.id).expect("reread");
    assert!(
        after.body.contains("[Renamed]")
            && after
                .body
                .contains(&peer_doc.file_name().unwrap().to_string_lossy().to_string()),
        "the edited label and emitted destination landed: {:?}",
        after.body
    );
    let version = read_doc_version(&vault, &issue.id);
    unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::LinkRemove(LinkRemoveOp {
            index: 1,
            path: vec!["Notes".into()],
        })],
        false,
        false,
    )
    .expect("link_remove applies");
    let after = nask_core::issue::read_issue(&vault, &issue.id).expect("reread");
    assert!(
        !after.body.contains("[Renamed]"),
        "the link was removed: {:?}",
        after.body
    );

    // wikilink_add to a live issue id, alias edit, then a closed-archived
    // id (archive-aware resolution).
    let version = read_doc_version(&vault, &issue.id);
    unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::WikilinkAdd(WikilinkAddOp {
            target: peer_issue.id.clone(),
            alias: None,
            path: vec!["Notes".into()],
        })],
        false,
        false,
    )
    .expect("wikilink_add to a live issue id");
    let version = read_doc_version(&vault, &issue.id);
    unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::WikilinkEdit(WikilinkEditOp {
            index: 1,
            target: None,
            alias: Some("buddy".into()),
            path: vec!["Notes".into()],
        })],
        false,
        false,
    )
    .expect("wikilink_edit applies");
    let version = read_doc_version(&vault, &issue.id);
    unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::WikilinkAdd(WikilinkAddOp {
            target: archived_id.clone(),
            alias: None,
            path: vec!["Notes".into()],
        })],
        false,
        false,
    )
    .expect("wikilink_add to a closed-archived id");
    let version = read_doc_version(&vault, &issue.id);
    unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::WikilinkRemove(WikilinkRemoveOp {
            index: 1,
            path: vec!["Notes".into()],
        })],
        false,
        false,
    )
    .expect("wikilink_remove applies");

    let after = nask_core::issue::read_issue(&vault, &issue.id).expect("reread");
    assert!(
        after.body.contains(&format!("[[{archived_id}]]")),
        "the archived wikilink remains: {:?}",
        after.body
    );
    assert!(
        !after.body.contains(&format!("[[{}|buddy]]", peer_issue.id)),
        "the aliased wikilink was removed: {:?}",
        after.body
    );
    // The changed batches record the semantic `body: updated` fact. The
    // issue History's identical-last-entry rule (the same-second
    // duplicate-write signature) may collapse repeated identical
    // entries, so the count is a lower bound here; the single-batch
    // count is pinned by the dedicated content-op test.
    assert!(
        after
            .history
            .iter()
            .any(|entry| entry.ends_with("body: updated")),
        "the semantic entry is recorded: {:?}",
        after.history
    );
    assert!(
        !after
            .history
            .iter()
            .any(|entry| entry.contains("batch edit:")),
        "the element route never records the splice vocabulary: {:?}",
        after.history
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "one refusal matrix: the cases share the seeded vault and the \
              verdict-shape assertions"
)]
#[test]
fn link_family_o2_refusals_on_issue_targets() {
    let vault = temp_vault("link-issue-refusals");
    let issue = content_issue(&vault, "o2 refusals");
    write_doc(&vault, "peer", &doc_text());

    let cases: Vec<(&str, ElementOp, &str)> = vec![
        (
            "related placement",
            ElementOp::LinkAdd(LinkAddOp {
                label: "P".into(),
                uri: "https://example.com/x".into(),
                related: Some(true),
                path: Vec::new(),
            }),
            "related_add",
        ),
        (
            "Related path",
            ElementOp::LinkAdd(LinkAddOp {
                label: "P".into(),
                uri: "https://example.com/x".into(),
                related: None,
                path: vec!["Related".into()],
            }),
            "related_add",
        ),
        (
            "Wikilink Related path",
            ElementOp::WikilinkAdd(WikilinkAddOp {
                target: "docs/peer.md".into(),
                alias: None,
                path: vec!["Related".into()],
            }),
            "related_add",
        ),
        (
            "Subtasks path",
            ElementOp::LinkAdd(LinkAddOp {
                label: "P".into(),
                uri: "https://example.com/x".into(),
                related: None,
                path: vec!["Subtasks".into()],
            }),
            "subtask",
        ),
        (
            "Wikilink Subtasks path",
            ElementOp::WikilinkAdd(WikilinkAddOp {
                target: "docs/peer.md".into(),
                alias: None,
                path: vec!["Subtasks".into()],
            }),
            "subtask",
        ),
    ];
    for (label, op, pointer) in cases {
        let version = read_doc_version(&vault, &issue.id);
        let error = unified::edit_elements(&vault, &issue.id, &version, &[op], false, false)
            .expect_err("the O2-managed placement must reject on issues");
        match error {
            UnifiedEditError::Rejected(rejection) => {
                assert!(!rejection.applied, "{label}: nothing written");
                let verdict = &rejection.ops[0];
                let reason = verdict.reason.as_deref().unwrap_or_default();
                let suggestion = verdict.suggestion.as_deref().unwrap_or_default();
                assert!(
                    reason.contains(pointer) || suggestion.contains(pointer),
                    "{label}: the recovery names {pointer}: {reason} / {suggestion}"
                );
            }
            other => panic!("{label}: expected a structured rejection: {other:?}"),
        }
    }

    // A wikilink to the issue's own id is a self-link, rejected through
    // the shared resolution trio.
    let version = read_doc_version(&vault, &issue.id);
    let error = unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[ElementOp::WikilinkAdd(WikilinkAddOp {
            target: issue.id.clone(),
            alias: None,
            path: vec!["Notes".into()],
        })],
        false,
        false,
    )
    .expect_err("a self-link must reject");
    match error {
        UnifiedEditError::Rejected(rejection) => {
            let reason = rejection.ops[0].reason.as_deref().unwrap_or_default();
            assert!(
                reason.contains("self-link") || reason.contains("self"),
                "self-link rejection: {reason}"
            );
        }
        other => panic!("expected a structured rejection: {other:?}"),
    }

    // Archived issue records reject the link family (live issues only).
    let archived_id = archive_an_issue(&vault, &issue.id);
    let version = read_doc_version(&vault, &archived_id);
    let error = unified::edit_elements(
        &vault,
        &archived_id,
        &version,
        &[ElementOp::LinkAdd(LinkAddOp {
            label: "P".into(),
            uri: "https://example.com/x".into(),
            related: None,
            path: vec!["Notes".into()],
        })],
        false,
        false,
    )
    .expect_err("archived records stay out of the link family");
    match error {
        UnifiedEditError::Rejected(rejection) => {
            let reason = rejection.ops[0].reason.as_deref().unwrap_or_default();
            assert!(
                reason.contains("live issue"),
                "the verdict names the live-issue boundary: {reason}"
            );
        }
        other => panic!("expected a structured rejection: {other:?}"),
    }
}

#[test]
fn issue_gate_rejection_enumerates_the_supported_families() {
    let vault = temp_vault("issue-gate-message");
    let issue = content_issue(&vault, "gate message");
    let version = read_doc_version(&vault, &issue.id);
    let error = unified::edit_elements(
        &vault,
        &issue.id,
        &version,
        &[frontmatter_set("owner", "alice")],
        false,
        false,
    )
    .expect_err("frontmatter stays doc-only");
    match error {
        UnifiedEditError::Rejected(rejection) => {
            let verdict = &rejection.ops[0];
            assert!(!verdict.ok);
            let reason = verdict.reason.as_deref().unwrap_or_default();
            for family in [
                "links",
                "wikilinks",
                "sections",
                "tables",
                "items",
                "callouts",
                "code blocks",
                "details",
                "lines",
                "related",
                "supersedes",
                "comments",
            ] {
                assert!(
                    reason.contains(family),
                    "the reason enumerates {family}: {reason}"
                );
            }
            assert!(
                reason.contains("frontmatter") && reason.contains("category"),
                "the reason names the doc-only exclusions: {reason}"
            );
            let suggestion = verdict.suggestion.as_deref().unwrap_or_default();
            assert!(
                suggestion.contains("issue_update"),
                "the suggestion points at the issue tool: {suggestion}"
            );
            assert!(
                suggestion.contains("subtask"),
                "the suggestion keeps the subtask pointer: {suggestion}"
            );
            assert!(
                !reason.contains("  ") && !suggestion.contains("  "),
                "wire strings carry no interior whitespace runs: {reason:?} / {suggestion:?}"
            );
        }
        other => panic!("expected a structured rejection: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// the frontmatter operations' shape ownership
// ---------------------------------------------------------------------------

#[test]
fn frontmatter_set_still_writes_and_keeps_the_block() {
    // The leading `---` block is the frontmatter operations' surface: a
    // set lands, the block opens the document before and after, and no
    // body-edit shape guard reaches this seam.
    let vault = temp_vault("element-frontmatter-set");
    let path = write_doc(&vault, "frontmatter-set", &doc_text());
    let version = read_doc_version(&vault, "frontmatter-set");

    let outcome = unified::edit_elements(
        &vault,
        "frontmatter-set",
        &version,
        &[frontmatter_set("status", "draft")],
        false,
        false,
    )
    .expect("a frontmatter set is the block's own surface");

    assert!(outcome.result.changed, "{:?}", outcome.result);
    let after = fs::read_to_string(&path).unwrap();
    assert!(
        after.starts_with("---\n"),
        "the block still opens the document: {after}"
    );
    assert!(
        after.contains("status: \"draft\""),
        "the set key lands: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The refusal seam: a register entry bounds the surfaces that would write
// nask metadata into the repository-authored file.
// ---------------------------------------------------------------------------

/// Write a root `README.md` and declare it in the register. Returns the
/// file's bytes as the byte-equality reference every refusal asserts.
fn register_readme(vault: &Vault, body: &str) -> String {
    fs::write(vault.root.join("README.md"), body).unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();
    fs::read_to_string(vault.root.join("README.md")).unwrap()
}

/// The frontmatter family is refused on a register entry, and the refusal
/// names the register rather than the resolvable kind. Every spelling of
/// the family — set, set-json, remove and the two delegated edge pairs —
/// fails before any write, and each op's message is the register clause
/// (the file carries no frontmatter and nask will not create one).
#[test]
fn registered_target_refuses_every_frontmatter_op_naming_the_register() {
    use nask_core::element_ops::{
        DepsAddOp, DepsRemoveOp, ElementOp, FrontmatterRemoveOp, FrontmatterSetJsonOp,
        FrontmatterSetOp, SupersedesAddOp, SupersedesRemoveOp,
    };

    let vault = temp_vault("registered-frontmatter-ops");
    let before = register_readme(&vault, "# Readme\n\nBody prose.\n");

    let ops = vec![
        ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "title".to_string(),
            value: "Readme".to_string(),
            string: None,
        }),
        ElementOp::FrontmatterSetJson(FrontmatterSetJsonOp {
            json: "{\"title\": \"Readme\"}".to_string(),
        }),
        ElementOp::FrontmatterRemove(FrontmatterRemoveOp {
            field: "title".to_string(),
        }),
        ElementOp::SupersedesAdd(SupersedesAddOp {
            target: "NASK-aaaaaa".to_string(),
        }),
        ElementOp::SupersedesRemove(SupersedesRemoveOp {
            target: "NASK-aaaaaa".to_string(),
        }),
        ElementOp::DepsAdd(DepsAddOp {
            target: "NASK-aaaaaa".to_string(),
        }),
        ElementOp::DepsRemove(DepsRemoveOp {
            target: "NASK-aaaaaa".to_string(),
        }),
    ];

    // Every spelling names the same register entry now that the resolver
    // is live: the bare stem, the `.md` name and the explicit path.
    for reference in ["README", "README.md", "./README.md"] {
        for op in &ops {
            let tag = op.tag();
            // The empty token proves the refusal precedes the version gate:
            // the operation is inadmissible, not stale.
            let error = unified::edit_elements(
                &vault,
                reference,
                "",
                std::slice::from_ref(op),
                false,
                false,
            )
            .unwrap_err();
            let rendered = error.to_string();
            assert!(
                rendered.contains("registered file"),
                "{tag} for {reference:?} names the register: {rendered}"
            );
            assert!(
                rendered.contains("managed_paths"),
                "{tag} for {reference:?} names the register the entry is declared in: {rendered}"
            );
            assert!(
                !rendered.contains("plain Markdown"),
                "{tag} for {reference:?} no longer refuses by kind: {rendered}"
            );
            assert_eq!(
                fs::read_to_string(vault.root.join("README.md")).unwrap(),
                before,
                "{tag} for {reference:?} left the file byte-identical"
            );
        }
    }
}

/// The frontmatter invariant is a RESULT check: a body operation that
/// would leave a frontmatter block at byte 0 is refused, naming the
/// block's first key, and the file stays byte-identical. The delta guard
/// alone would pass the second half of this test (the block exists before
/// and after), so the absolute register invariant is what refuses it.
#[test]
fn registered_target_refuses_a_frontmatter_block_a_body_op_would_write() {
    let vault = temp_vault("registered-frontmatter-result");
    let before = register_readme(&vault, "# Readme\n\nBody prose.\n");

    // A splice insert at line 1 whose content is a `---` block would give
    // the file the frontmatter it must never carry.
    let read = unified::read(&vault, "./README.md", UnifiedReadOptions::default()).unwrap();
    let error = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "./README.md".to_string(),
            version: read.version.clone(),
            operations: vec![unified::UnifiedEditOp::insert_at(
                1,
                "---\ntitle: Readme\n---\n",
            )],
            dry_run: false,
            include_text: true,
        },
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("registered file"),
        "the result check names the register: {error}"
    );
    assert!(
        error.contains("first key title"),
        "the refusal names the block's first key: {error}"
    );
    assert_eq!(
        fs::read_to_string(vault.root.join("README.md")).unwrap(),
        before,
        "the refused insert left the file byte-identical"
    );

    // A file that already carries a block is not writable either: the
    // invariant is about the file, not about the verb, so a body edit that
    // would keep the block is refused. The delta guard passes this shape.
    fs::write(
        vault.root.join("README.md"),
        "---\ntitle: Readme\n---\n\n# Readme\n\nBody prose.\n",
    )
    .unwrap();
    let before = fs::read_to_string(vault.root.join("README.md")).unwrap();
    let read = unified::read(&vault, "./README.md", UnifiedReadOptions::default()).unwrap();
    let error = unified::edit(
        &vault,
        &unified::UnifiedEditRequest {
            target: "./README.md".to_string(),
            version: read.version.clone(),
            operations: vec![unified::UnifiedEditOp::update_lines(7, 7, "Changed prose.")],
            dry_run: false,
            include_text: true,
        },
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("registered file"),
        "the absolute invariant refuses a kept block too: {error}"
    );
    assert_eq!(
        fs::read_to_string(vault.root.join("README.md")).unwrap(),
        before,
        "the refused update left the file byte-identical"
    );
}

/// The comment surface on a register entry: the read ops are served and
/// report an empty thread WITHOUT parsing the file's authored `## Comments`
/// heading, while `add` and `update` are refused naming the register.
#[test]
fn registered_target_serves_an_empty_comment_thread_and_refuses_comment_writes() {
    let vault = temp_vault("registered-comments");
    let before = register_readme(
        &vault,
        "# Readme\n\n## Comments\n\nThis prose is not a thread.\n\n### comment-c1\n\nStill prose.\n",
    );

    let read = unified::read(&vault, "./README.md", UnifiedReadOptions::default()).unwrap();
    for reference in ["README", "README.md", "./README.md"] {
        let listed = unified::comments(
            &vault,
            reference,
            CommentOp::List,
            None,
            None,
            None,
            None,
            None,
            0,
        )
        .expect("a registered target serves the comment listing");
        assert!(
            listed.comments.is_empty(),
            "{reference:?}: the authored heading is not a thread: {:?}",
            listed.comments
        );
        assert_eq!(listed.total, Some(0));
        assert!(!listed.changed);
        assert_eq!(
            listed.version, read.version,
            "{reference:?}: the empty thread still carries the file's current version token"
        );
    }

    let shown = unified::comments(
        &vault,
        "./README.md",
        CommentOp::Show,
        Some("comment-c1"),
        None,
        None,
        None,
        None,
        0,
    )
    .expect_err("a registered target has no comment to show");
    assert!(
        shown.to_string().contains("comment-c1"),
        "show reports the id it could not find: {shown}"
    );

    for reference in ["README", "README.md", "./README.md"] {
        for (op, comment_id, body) in [
            (CommentOp::Add, None, Some("a comment")),
            (
                CommentOp::Update,
                Some("comment-c1"),
                Some("replacement body"),
            ),
        ] {
            let error =
                unified::comments(&vault, reference, op, comment_id, body, None, None, None, 0)
                    .unwrap_err()
                    .to_string();
            assert!(
                error.contains("registered file"),
                "{op:?} for {reference:?} names the register: {error}"
            );
            assert_eq!(
                fs::read_to_string(vault.root.join("README.md")).unwrap(),
                before,
                "{op:?} for {reference:?} left the file byte-identical"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The end-to-end register pin: a hand-written registered README is a doc on
// every surface, and its managed-titled headings are ordinary content. The
// fixture is resolved through the public entry (`target::resolve`), never a
// hand-built `Target`, so a kind-keyed resolver or a kind-keyed protection
// seam fails this test.
// ---------------------------------------------------------------------------

const REGISTERED_README_PIN: &str = "# Readme\n\nIntro prose.\n\n## History\n\nAuthored history prose.\n\n## Comments\n\nAuthored comment prose.\n\n## Related\n\n- [Example](https://example.com)\n";

#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end pin over one fixture: the resolved read, the three authored-section edits, the related add and the negative half are one sequential story; splitting it would re-create the vault per half and lose the shared state"
)]
#[test]
fn a_registered_readme_serves_its_authored_sections_end_to_end() {
    let vault = temp_vault("registered-e2e");
    let path = vault.root.join("README.md");
    let _ = register_readme(&vault, REGISTERED_README_PIN);

    // The bare name and the `.md` name are one stem tier; the explicit
    // path goes through the classifier. All three name the root registered
    // file as a doc — never plain.
    for spelling in ["README", "README.md", "./README.md"] {
        let target = nask_core::target::resolve(&vault, spelling).unwrap();
        assert_eq!(target.kind(), TargetKind::ImportedDoc, "{spelling}");
        assert_eq!(target.identifier(), None, "{spelling}");
        assert_eq!(
            target.path(),
            fs::canonicalize(&path).unwrap(),
            "{spelling}"
        );
    }

    // The snapshot's protected set is empty: nothing on the file is nask's.
    let resolved = nask_core::target::resolve(&vault, "README").unwrap();
    let snapshot = nask_core::edit_batch::Snapshot::read(&vault, &resolved).unwrap();
    assert!(
        snapshot.protected_ranges().is_empty(),
        "a registered target owns no protected range: {:?}",
        snapshot.protected_ranges()
    );

    // A default read shows every authored heading, hides nothing and
    // carries no managed marker.
    let read = unified::read(&vault, "README", UnifiedReadOptions::default()).unwrap();
    assert_eq!(read.target, TargetKind::ImportedDoc);
    assert!(read.read.hidden.is_empty(), "{:?}", read.read.hidden);
    assert_eq!(read.read.hidden_hint, None);
    for heading in ["## History", "## Comments", "## Related"] {
        let line = read
            .read
            .lines
            .iter()
            .find(|line| line.text == heading)
            .unwrap_or_else(|| panic!("`{heading}` is served: {:?}", read.read.lines));
        assert!(!line.protected, "`{heading}` is ordinary content");
    }
    assert!(
        !read
            .read
            .lines
            .iter()
            .any(|line| line.text.contains("nask managed")),
        "no compaction marker is written into the payload"
    );
    assert!(
        read.read
            .lines
            .iter()
            .any(|line| line.text == "Authored comment prose."),
        "the authored comment prose is served"
    );

    // An edit into each authored managed-titled section succeeds and
    // changes the body. Persistence appends no auto History entry and
    // folds no tail: the authored section stays the only `## History`.
    for (heading, replacement) in [
        ("History", "## History\n\nRevised history prose.\n"),
        ("Comments", "## Comments\n\nRevised comment prose.\n"),
        (
            "Related",
            "## Related\n\n- [Example](https://example.com)\n- [Rust](https://rust-lang.org)\n",
        ),
    ] {
        let current = nask_core::target::resolve(&vault, "README").unwrap();
        let read = nask_core::edit_batch::Snapshot::read(&vault, &current).unwrap();
        let version = read.version().to_string();
        let request = nask_core::unified::UnifiedEditRequest {
            target: "README".to_string(),
            version,
            operations: vec![UnifiedEditOp::section(
                vec!["Readme".to_string(), heading.to_string()],
                replacement,
            )],
            dry_run: false,
            include_text: false,
        };
        let result = unified::edit(&vault, &request)
            .unwrap_or_else(|error| panic!("a registered `## {heading}` edit is served: {error}"));
        assert!(result.changed, "`## {heading}` changed");
        assert_eq!(result.history_entry, None, "no auto History entry");
    }
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("## History").count(), 1, "{text}");
    assert!(
        !text.contains("<details>"),
        "no managed tail was folded: {text}"
    );
    assert!(text.contains("Revised history prose."), "{text}");
    assert!(text.contains("Revised comment prose."), "{text}");
    assert!(text.contains("[Rust](https://rust-lang.org)"), "{text}");

    // `related_add` appends inside the authored `## Related` and the bytes
    // still parse.
    let current = nask_core::target::resolve(&vault, "README").unwrap();
    let read = nask_core::edit_batch::Snapshot::read(&vault, &current).unwrap();
    let version = read.version().to_string();
    let id = current.path().display().to_string();
    nask_core::links::doc_related_add(
        &vault,
        &id,
        nask_core::links::RelatedKind::Uri,
        "https://example.org",
        None,
        &version,
    )
    .expect("related_add is served on a registered target");
    let text = fs::read_to_string(&path).unwrap();
    let related = text.find("## Related").expect("Related");
    let entry = text
        .find("https://example.org")
        .expect("the new related entry");
    assert!(
        related < entry,
        "the entry appends inside the authored section: {text}"
    );
    assert!(
        nask_core::parse::Document::parse(&text).is_ok(),
        "the written bytes still parse"
    );

    // The negative half: an unregistered root file stays plain and every
    // doc surface refuses it by name.
    fs::write(vault.root.join("NOTES.md"), REGISTERED_README_PIN).unwrap();
    let plain = nask_core::target::resolve(&vault, "./NOTES.md").unwrap();
    assert_eq!(plain.kind(), TargetKind::PlainMarkdown);
    assert!(nask_core::target::resolve_doc(&vault, "./NOTES.md").is_err());
    assert!(nask_core::doc::read_doc(&vault, "./NOTES.md").is_err());
    let error = unified::read_view(
        &vault,
        "./NOTES.md",
        ReadView::Meta,
        &ReadViewOptions::default(),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("the meta view serves doc and live issue targets")
            && error.to_string().contains("PlainMarkdown"),
        "the meta view refuses the plain target by name: {error}"
    );
}

/// The `doc_sections` gate on the element seam attributes a register
/// entry's DECLARED type. A `doc` override does not bound a `raw` entry —
/// the write lands — and a `raw` override refuses it with the gate's
/// message shape. Both directions ride the constructor the CLI porcelain
/// and the MCP `edit` tool call.
#[test]
fn edit_elements_gates_a_register_entry_by_its_declared_type() {
    use nask_core::element_ops::{ElementOp, RelatedAddOp};

    let vault = temp_vault("registered-doc-sections");
    let _ = register_readme(&vault, REGISTERED_README_PIN);
    let config_path = vault.root.join(".nask/nask.yaml");

    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}doc_sections:\n  doc:\n    related: false\n"),
    )
    .unwrap();
    let version = nask_core::doc::read_doc(&vault, "README")
        .unwrap()
        .version();
    let ops = vec![ElementOp::RelatedAdd(RelatedAddOp {
        issue: None,
        doc: None,
        uri: Some("https://example.net".to_string()),
        label: None,
    })];
    unified::edit_elements(&vault, "README", &version, &ops, false, false)
        .expect("a `doc` override does not bound a `raw` entry");
    assert!(
        fs::read_to_string(vault.root.join("README.md"))
            .unwrap()
            .contains("https://example.net"),
        "the entry lands in the register entry's file"
    );

    let config = fs::read_to_string(&config_path).unwrap();
    let config = config.replace(
        "doc_sections:\n  doc:\n    related: false\n",
        "doc_sections:\n  raw:\n    related: false\n",
    );
    fs::write(&config_path, config).unwrap();
    let version = nask_core::doc::read_doc(&vault, "README")
        .unwrap()
        .version();
    let ops = vec![ElementOp::RelatedAdd(RelatedAddOp {
        issue: None,
        doc: None,
        uri: Some("https://example.org".to_string()),
        label: None,
    })];
    let error = unified::edit_elements(&vault, "README", &version, &ops, false, false)
        .expect_err("a `raw` override bounds the raw entry");
    let message = error.to_string();
    assert!(
        message.contains("related section is disabled for doc type raw"),
        "the gate names the declared type: {message}"
    );
    assert!(
        !fs::read_to_string(vault.root.join("README.md"))
            .unwrap()
            .contains("https://example.org"),
        "a refused write lands nothing"
    );
}

/// The read seam takes its storage refusal from the one root-qualified
/// set, so the surfaces agree: a register key naming a repository-root
/// `templates/` file is served, an `issues/templates/` file is ordinary
/// content, and only `.nask/`, `.git/`, `docs/.trash`, `issues/.archive`
/// and a `templates` directory below the docs root are refused.
#[test]
fn the_read_seam_refuses_exactly_the_root_qualified_storage_set() {
    use nask_core::unified::read;

    let vault = temp_vault("read-storage-set");
    let root_template = vault.root.join("templates/x.md");
    fs::create_dir_all(root_template.parent().expect("parent")).unwrap();
    fs::write(&root_template, "# Root template\n\nroot level prose\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  templates/x.md: raw\n"),
    )
    .unwrap();
    let issue_template = vault.issues_dir().join("templates/it.md");
    fs::create_dir_all(issue_template.parent().expect("parent")).unwrap();
    fs::write(&issue_template, "# Issue template\n\nissue level prose\n").unwrap();
    let nested_internals = vault.root.join("foo/.nask/y.md");
    fs::create_dir_all(nested_internals.parent().expect("parent")).unwrap();
    fs::write(&nested_internals, "# Nested internal\n\nordinary prose\n").unwrap();

    for (reference, title) in [
        ("./templates/x.md", "Root template"),
        ("issues/templates/it.md", "Issue template"),
        ("foo/.nask/y.md", "Nested internal"),
    ] {
        let read = read(&vault, reference, UnifiedReadOptions::default())
            .unwrap_or_else(|error| panic!("{reference} must read, got: {error}"));
        assert_eq!(read.read.title, title, "{reference}");
    }

    let refused = [
        vault.docs_dir().join("templates/tpl.md"),
        vault.root.join(".nask/note.md"),
        vault.root.join(".git/x.md"),
        vault.docs_dir().join(".trash/gone.md"),
        vault.issues_dir().join(".archive/gone.md"),
        vault.issues_dir().join("project/.archive/gone.md"),
    ];
    for path in refused {
        fs::create_dir_all(path.parent().expect("parent")).unwrap();
        fs::write(&path, "# Storage\n\nnever content\n").unwrap();
        let error = read(
            &vault,
            &path.display().to_string(),
            UnifiedReadOptions::default(),
        )
        .err()
        .unwrap_or_else(|| panic!("{} must be refused", path.display()));
        let message = error.to_string();
        assert!(
            message.contains("invalid target path") || message.contains("outside the vault"),
            "{} must be the storage refusal, got: {message}",
            path.display()
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn archived_supersedes_element_op_appends_a_delta_while_related_re_snapshots() {
    use nask_core::element_ops::{RelatedAddOp, SupersedesAddOp};

    let vault = temp_vault("unified-archived-delta");
    let issue = create_issue(&vault, "Archived delta base");
    let target = create_issue(&vault, "Archived delta supersedes target");
    let related = create_issue(&vault, "Archived delta related target");
    let archived = archive_an_issue(&vault, &issue.id);

    let version = read_doc_version(&vault, &archived);
    let out = unified::edit_elements(
        &vault,
        &archived,
        &version,
        &[ElementOp::SupersedesAdd(SupersedesAddOp {
            target: target.id.clone(),
        })],
        false,
        false,
    )
    .expect("archived supersedes_add");
    assert!(out.result.changed);
    let log = fs::read_to_string(vault.issues_dir().join(".archive/closed.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 2, "one delta line appended: {log}");
    let line = log.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"supersedes_add""#),
        "the archived supersedes seam appends a delta: {line}"
    );
    let record = nask_core::archive::read_archived(&vault, &archived)
        .unwrap()
        .expect("archived record");
    assert!(
        record.supersedes.contains(&target.id),
        "{:?}",
        record.supersedes
    );

    let version = read_doc_version(&vault, &archived);
    let out = unified::edit_elements(
        &vault,
        &archived,
        &version,
        &[ElementOp::RelatedAdd(RelatedAddOp {
            issue: Some(related.id.clone()),
            doc: None,
            uri: None,
            label: None,
        })],
        false,
        false,
    )
    .expect("archived related_add");
    assert!(out.result.changed);
    let log = fs::read_to_string(vault.issues_dir().join(".archive/closed.jsonl")).unwrap();
    assert_eq!(
        log.lines().count(),
        3,
        "a ## Related body edit stays on the snapshot path: {log}"
    );
    let line = log.lines().nth(2).unwrap();
    assert!(
        line.contains(r#""kind":"snapshot""#),
        "the body section edit re-snapshots: {line}"
    );
    let record = nask_core::archive::read_archived(&vault, &archived)
        .unwrap()
        .expect("archived record");
    assert!(
        record.body.contains(&format!("[[{}]]", related.id)),
        "the entry landed in the body: {:?}",
        record.body
    );
    fs::remove_dir_all(&vault.root).ok();
}
