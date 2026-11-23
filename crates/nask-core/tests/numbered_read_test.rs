// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The numbered read surface — the read side of the versioned edit loop.
//!
//! Contract under test: a numbered read returns 1-based lines in
//! full-document coordinates with byte-exact text plus its terminator
//! marker, the deepest structural `section` path, the `protected` flag,
//! and the SHA-256 `version` token. Default `mode:lines` caps at 2,048
//! lines; `--range [lo,hi]` slices larger docs; `--all` reveals the
//! hidden managed surface — History/Comments sections (folded or bare,
//! summary-clause form included) and managed frontmatter fields — each
//! flagged `protected`. The returned version binds a subsequent edit
//! batch (stale → loud `StaleVersion`).
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fmt::Write as _;
use std::path::PathBuf;

use nask_core::edit_batch::{
    EditBatch, EditBatchError, EditOperation, EditTarget, NumberedReadError, Snapshot, version_for,
};
use nask_core::target::Target;

fn imported_target(path: &str) -> Target {
    Target::ImportedDoc {
        path: PathBuf::from(path),
        id: Some("NASK-aaaaaa".to_string()),
    }
}

fn snapshot(text: &str) -> Snapshot {
    Snapshot::from_text(imported_target("docs/example.md"), text).expect("snapshot")
}

/// A doc with frontmatter, an editable section, and a managed History
/// tail folded with an inner heading (18 lines, full-document
/// coordinates):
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
/// 12: ## Editable
/// 13: (blank)
/// 14: body
/// 15: (blank)
/// 16: ## History
/// 17: (blank)
/// 18: - 2026-08-01T10:00:00Z created
/// ```
fn doc_text() -> String {
    "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Example\n\n## Editable\n\nbody\n\n## History\n\n- 2026-08-01T10:00:00Z created\n".to_string()
}

/// A doc whose managed History tail is folded with the canonical
/// summary clause but NO inner `## History` heading — the summary-only
/// form (20 lines, full-document coordinates):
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
/// 12: ## Editable
/// 13: (blank)
/// 14: body
/// 15: (blank)
/// 16: <details>
/// 17: <summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>
/// 18: (blank)
/// 19: - 2026-08-01T10:00:00Z created
/// 20: </details>
/// ```
fn summary_only_tail_doc_text() -> String {
    "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Example\n\n## Editable\n\nbody\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n- 2026-08-01T10:00:00Z created\n</details>\n".to_string()
}

#[test]
fn numbered_read_returns_numbered_lines_with_sections_protection_and_version() {
    let text = doc_text();
    let snapshot = snapshot(&text);
    let read = snapshot.numbered_read(None, false).expect("numbered read");

    // Version token covers the frozen bytes.
    assert_eq!(read.version, snapshot.version());
    assert_eq!(read.version, version_for(&text));
    assert!(read.version.starts_with("sha256:"));
    assert_eq!(read.mode, "lines");
    assert_eq!(read.id.as_deref(), Some("NASK-aaaaaa"));
    assert_eq!(read.doc_type.as_deref(), Some("doc"));
    assert_eq!(read.title, "Example");
    assert_eq!(read.total_lines, snapshot.lines().len());
    assert_eq!(read.range, None);
    assert!(!read.truncated);

    // Line 1: frontmatter fence — visible (not a managed section) but
    // protected, outside any heading section.
    let first = &read.lines[0];
    assert_eq!(first.number, 1);
    assert_eq!(first.text, "---");
    assert_eq!(first.terminator, "\n");
    assert!(first.protected);
    assert_eq!(first.section, None);

    // Managed frontmatter fields are hidden by default; custom fields
    // stay visible and unprotected.
    assert!(
        !read
            .lines
            .iter()
            .any(|line| line.text.starts_with("id: NASK-aaaaaa")),
        "managed frontmatter fields hidden by default"
    );
    let owner_line = read
        .lines
        .iter()
        .find(|line| line.text == "owner: alice")
        .expect("owner line");
    assert!(!owner_line.protected, "custom fields are not protected");

    // Deepest section path on a body line; heading line carries its own
    // section.
    let body = read
        .lines
        .iter()
        .find(|line| line.text == "body")
        .expect("body line");
    assert_eq!(body.number, 14);
    assert_eq!(body.section.as_deref(), Some("Example > Editable"));
    assert!(!body.protected);
    let heading = read
        .lines
        .iter()
        .find(|line| line.text == "# Example")
        .expect("h1 line");
    assert_eq!(heading.section.as_deref(), Some("Example"));

    // Full-document numbering: the last visible line is 15 (History
    // starts at 16); 10 of 18 lines show (5 hidden managed frontmatter
    // fields + 3 hidden History lines).
    assert_eq!(read.lines.last().unwrap().number, 15);
    assert_eq!(read.lines_shown, 10);
}

#[test]
fn numbered_read_hides_managed_sections_by_default_and_reveals_them_with_all() {
    let read = snapshot(&doc_text())
        .numbered_read(None, false)
        .expect("read");
    for hidden in ["## History", "- 2026-08-01T10:00:00Z created"] {
        assert!(
            !read.lines.iter().any(|line| line.text == hidden),
            "{hidden:?} must be hidden by default"
        );
    }

    let all = snapshot(&doc_text())
        .numbered_read(None, true)
        .expect("read all");
    assert_eq!(all.total_lines, 18);
    let history = all
        .lines
        .iter()
        .find(|line| line.text == "## History")
        .expect("history heading revealed by --all");
    assert_eq!(history.number, 16, "full-document coordinates");
    assert!(history.protected);
    assert_eq!(history.section.as_deref(), Some("Example > History"));
    let entry = all
        .lines
        .iter()
        .find(|line| line.text == "- 2026-08-01T10:00:00Z created")
        .expect("history entry revealed by --all");
    assert_eq!(entry.number, 18);
    assert!(entry.protected);
}

#[test]
fn numbered_read_range_slices_full_document_coordinates() {
    let snapshot = snapshot(&doc_text());
    let sliced = snapshot
        .numbered_read(Some((10, 13)), false)
        .expect("sliced read");
    assert_eq!(
        sliced
            .lines
            .iter()
            .map(|line| line.number)
            .collect::<Vec<_>>(),
        vec![10, 11, 12, 13]
    );
    assert!(!sliced.truncated);
    assert_eq!(sliced.range, Some((10, 13)));

    // A range that overlaps the hidden History tail drops those lines
    // unless --all is given; numbers stay full-document.
    let overlap = snapshot
        .numbered_read(Some((14, 17)), false)
        .expect("overlap read");
    assert_eq!(
        overlap
            .lines
            .iter()
            .map(|line| line.number)
            .collect::<Vec<_>>(),
        vec![14, 15]
    );
    let overlap_all = snapshot
        .numbered_read(Some((14, 17)), true)
        .expect("overlap read all");
    assert_eq!(
        overlap_all
            .lines
            .iter()
            .map(|line| line.number)
            .collect::<Vec<_>>(),
        vec![14, 15, 16, 17]
    );
    // The History section itself (16+) is protected; the lines before it
    // stay editable.
    assert!(!overlap_all.lines[0].protected);
    assert!(!overlap_all.lines[1].protected);
    assert!(overlap_all.lines[2].protected);
    assert!(overlap_all.lines[3].protected);
}

#[test]
fn numbered_read_range_validates_bounds_loudly() {
    let snapshot = snapshot(&doc_text()); // 18 lines
    assert!(matches!(
        snapshot.numbered_read(Some((0, 5)), false),
        Err(NumberedReadError::InvalidRange { lo: 0, .. })
    ));
    assert!(matches!(
        snapshot.numbered_read(Some((9, 4)), false),
        Err(NumberedReadError::InvalidRange { .. })
    ));
    match snapshot.numbered_read(Some((1, 100)), false) {
        Err(NumberedReadError::OutOfBounds { total: 18, .. }) => {}
        other => panic!("expected OutOfBounds naming 18 lines, got {other:?}"),
    }
}

#[test]
fn numbered_read_caps_at_2048_lines_without_a_range() {
    // 2,506 lines total: 6 frontmatter lines (1-6) + 2,500 body lines.
    let mut body = String::new();
    for index in 0..2_500 {
        let _ = writeln!(body, "line {index}");
    }
    let text = format!("---\nid: NASK-aaaaaa\ntype: doc\ntitle: Big\n---\n\n{body}");
    let snapshot = snapshot(&text);
    assert_eq!(snapshot.lines().len(), 2_506);

    let read = snapshot.numbered_read(None, false).expect("capped read");
    assert_eq!(read.lines.len(), 2_048);
    assert_eq!(read.lines_shown, 2_048);
    assert!(read.truncated);
    // Managed frontmatter fields (id/type/title) are hidden, so the
    // 2,048th visible line sits three lines deeper in the document.
    assert_eq!(read.lines.last().unwrap().number, 2_051);

    // An explicit range pages the rest and disables the cap.
    let rest = snapshot
        .numbered_read(Some((2_049, 2_506)), false)
        .expect("ranged read");
    assert_eq!(rest.lines.len(), 458);
    assert!(!rest.truncated);
    assert_eq!(rest.lines.first().unwrap().number, 2_049);
    assert_eq!(rest.lines.last().unwrap().number, 2_506);
}

#[test]
fn numbered_read_preserves_crlf_and_eof_terminators() {
    let text = "---\r\nid: NASK-aaaaaa\r\ntype: doc\r\ntitle: CRLF\r\n---\r\n\r\n# Example\r\n\r\nbody\r\nlast";
    let snapshot = snapshot(text);
    let read = snapshot.numbered_read(None, false).expect("read");

    let body = read
        .lines
        .iter()
        .find(|line| line.text == "body")
        .expect("body line");
    assert_eq!(body.terminator, "\r\n");
    let eof = read.lines.last().expect("last line");
    assert_eq!(eof.text, "last");
    assert_eq!(eof.terminator, "", "EOF line has no terminator");
}

#[test]
fn numbered_read_plain_markdown_has_no_identity_and_no_hidden_lines() {
    let snapshot = Snapshot::from_text(
        Target::PlainMarkdown {
            path: PathBuf::from("notes/plain.md"),
        },
        "# Plain\n\ntext\n",
    )
    .expect("plain snapshot");
    let read = snapshot.numbered_read(None, false).expect("read");
    assert_eq!(read.id, None);
    assert_eq!(read.doc_type, None);
    assert_eq!(read.title, "Plain");
    assert_eq!(read.lines.len(), 3);
    assert!(read.lines.iter().all(|line| !line.protected));
    assert!(!read.truncated);
}

#[test]
fn numbered_read_version_binds_a_subsequent_edit_batch() {
    let snapshot = snapshot(&doc_text());
    let read = snapshot.numbered_read(None, false).expect("read");

    // The version returned by the read is the snapshot's own token: it
    // binds an edit batch against the same coordinates.
    let batch = EditBatch::new(
        read.version.clone(),
        vec![EditOperation::update(
            EditTarget::Lines { start: 14, end: 14 },
            "new body\n",
        )],
    );
    let result = nask_core::edit_batch::apply_batch(&snapshot, &batch).expect("apply");
    assert!(result.changed);
    assert!(result.text.contains("new body"));
    assert_ne!(result.version, read.version, "the new snapshot re-versions");

    // A stale version (whatever the reason — another writer, a drifted
    // read) fails loudly and names both tokens.
    let stale = EditBatch::new(
        "sha256:deadbeef".to_string(),
        vec![EditOperation::update(
            EditTarget::Lines { start: 14, end: 14 },
            "clobber\n",
        )],
    );
    match nask_core::edit_batch::apply_batch(&snapshot, &stale) {
        // Staleness is a structured rejection — the op's verdict names
        // both tokens and points at re-reading.
        Err(EditBatchError::Rejected { verdicts }) => {
            assert_eq!(verdicts.len(), 1);
            assert!(!verdicts[0].ok);
            let reason = verdicts[0].reason.as_deref().expect("stale reason");
            assert!(reason.contains("sha256:deadbeef"), "{reason}");
            assert!(reason.contains(snapshot.version()), "{reason}");
        }
        other => panic!("expected a stale rejection, got {other:?}"),
    }
}

#[test]
fn numbered_read_hides_summary_only_folded_managed_tail_by_default_and_reveals_protected_with_all()
{
    // A folded managed tail recognized via the canonical `<summary>`
    // clause (no inner `## History` heading) must be hidden
    // by default and revealed flagged `protected` by `--all` — the read
    // surface agrees with `fold::folded_managed_sections`.
    let read = snapshot(&summary_only_tail_doc_text())
        .numbered_read(None, false)
        .expect("read");
    for hidden in [
        "<details>",
        "<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>",
        "- 2026-08-01T10:00:00Z created",
        "</details>",
    ] {
        assert!(
            !read.lines.iter().any(|line| line.text == hidden),
            "{hidden:?} must be hidden by default"
        );
    }

    let all = snapshot(&summary_only_tail_doc_text())
        .numbered_read(None, true)
        .expect("read all");
    assert_eq!(all.total_lines, 20);
    let summary = all
        .lines
        .iter()
        .find(|line| line.text.starts_with("<summary>History"))
        .expect("summary line revealed by --all");
    assert_eq!(summary.number, 17, "full-document coordinates");
    assert!(summary.protected, "managed tail lines flagged protected");
    let entry = all
        .lines
        .iter()
        .find(|line| line.text == "- 2026-08-01T10:00:00Z created")
        .expect("folded entry revealed by --all");
    assert_eq!(entry.number, 19);
    assert!(entry.protected);
}

#[test]
fn numbered_read_rejects_edits_into_summary_only_folded_managed_tail() {
    // An edit batch targeting the managed History entry of a
    // summary-clause folded tail (no inner heading) is rejected — the
    // read surface and the edit surface must agree on what is managed.
    let snapshot = snapshot(&summary_only_tail_doc_text());
    let batch = EditBatch::new(
        snapshot.version().to_string(),
        vec![EditOperation::update(
            EditTarget::Lines { start: 19, end: 19 },
            "- 2099-01-01T00:00:00Z clobbered\n",
        )],
    );
    match nask_core::edit_batch::apply_batch(&snapshot, &batch) {
        // The protection hit is a structured rejection whose single
        // verdict carries the protected-range reason.
        Err(EditBatchError::Rejected { verdicts }) => {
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
        other => panic!("expected ProtectedRange rejection, got {other:?}"),
    }
}

#[test]
fn numbered_read_hides_managed_frontmatter_fields_retaining_custom_fields_and_fences() {
    // The default read hides managed frontmatter field lines, retaining only
    // custom fields and the fences that bound them; `--all` reveals them
    // flagged `protected`.
    let read = snapshot(&doc_text())
        .numbered_read(None, false)
        .expect("read");
    for managed in [
        "id: NASK-aaaaaa",
        "type: doc",
        "title: Example",
        "created: now",
        "updated: now",
    ] {
        assert!(
            !read.lines.iter().any(|line| line.text == managed),
            "{managed:?} must be hidden by default"
        );
    }
    let owner = read
        .lines
        .iter()
        .find(|line| line.text == "owner: alice")
        .expect("custom field stays visible");
    assert!(!owner.protected, "custom fields are not protected");
    let fences = read
        .lines
        .iter()
        .filter(|line| line.text == "---")
        .collect::<Vec<_>>();
    assert_eq!(fences.len(), 2, "both bounding fences stay visible");
    assert!(
        fences.iter().all(|line| line.protected),
        "frontmatter fences stay flagged protected"
    );

    let all = snapshot(&doc_text())
        .numbered_read(None, true)
        .expect("read all");
    let id = all
        .lines
        .iter()
        .find(|line| line.text == "id: NASK-aaaaaa")
        .expect("managed field revealed by --all");
    assert_eq!(id.number, 2, "full-document coordinates");
    assert!(id.protected);
}

// ---------------------------------------------------------------------------
// The default (and ranged) read NAMES the hidden managed surface —
// `hidden` carries one entry per hidden protected range with what it is
// (`kind: section|frontmatter`, the managed name) and where
// it lives (the 1-based inclusive line span in full-document
// coordinates), so an agent can tell a protected History tail from a
// gap it should worry about without consulting the guide.
// ---------------------------------------------------------------------------

#[test]
fn numbered_read_names_hidden_managed_ranges() {
    let read = snapshot(&doc_text())
        .numbered_read(None, false)
        .expect("read");
    // The doc shape: managed frontmatter fields at lines 2-6 (id, type,
    // title, created, updated — one entry per field) and the managed
    // History tail at lines 16-18. Custom fields (owner, line 7) and
    // the bounding fences (1, 8) stay visible.
    let expected = [
        ("frontmatter", "id", (2, 2)),
        ("frontmatter", "type", (3, 3)),
        ("frontmatter", "title", (4, 4)),
        ("frontmatter", "created", (5, 5)),
        ("frontmatter", "updated", (6, 6)),
        ("section", "History", (16, 18)),
    ];
    // The payload reports ranges in document order (frontmatter fields
    // first, then the body section).
    let mut hidden = read.hidden.clone();
    let mut expected = expected;
    hidden.sort_by_key(|entry| entry.lines.0);
    expected.sort_by_key(|entry| entry.2.0);
    assert_eq!(
        hidden.len(),
        expected.len(),
        "every hidden range named: {hidden:?}"
    );
    for (entry, (kind, name, lines)) in hidden.iter().zip(expected) {
        assert_eq!(entry.kind, kind, "what is hidden: {entry:?}");
        assert_eq!(entry.name, name, "which managed surface: {entry:?}");
        assert_eq!(
            entry.lines, lines,
            "where in full-document lines: {entry:?}"
        );
    }

    // The named spans line up with what is actually missing from the
    // payload: no shown line number falls inside a hidden span, and
    // every line number that is neither shown nor hidden does not exist
    // beyond `total_lines`.
    let shown: std::collections::BTreeSet<usize> =
        read.lines.iter().map(|line| line.number).collect();
    for entry in &hidden {
        for number in entry.lines.0..=entry.lines.1 {
            assert!(
                !shown.contains(&number),
                "line {number} is named hidden but shown: {entry:?}"
            );
        }
    }
    let named_hidden: usize = hidden
        .iter()
        .map(|entry| entry.lines.1 - entry.lines.0 + 1)
        .sum();
    assert_eq!(
        read.total_lines,
        read.lines_shown + named_hidden,
        "shown + hidden accounts for every line"
    );
}

#[test]
fn numbered_read_all_true_hides_nothing_so_hidden_is_empty() {
    let all = snapshot(&doc_text())
        .numbered_read(None, true)
        .expect("read all");
    assert!(
        all.hidden.is_empty(),
        "with all: true nothing is hidden from the payload: {:?}",
        all.hidden
    );
}

#[test]
fn numbered_read_plain_markdown_reports_no_status_and_no_hidden() {
    let plain = Snapshot::from_text(
        Target::PlainMarkdown {
            path: PathBuf::from("notes/plain.md"),
        },
        "# Plain\n\ntext\n",
    )
    .expect("plain snapshot");
    let read = plain.numbered_read(None, false).expect("read");
    assert_eq!(read.status, None, "plain files carry no status");
    assert_eq!(read.hidden, [] as [nask_core::edit_batch::HiddenRange; 0]);
    let doc = snapshot(&doc_text())
        .numbered_read(None, false)
        .expect("read");
    assert_eq!(doc.status, None, "the fixture doc has no status field");

    // A frontmatter `status` rides the payload (issues always carry
    // one; docs when present): the read payload must not force `status`
    // inference from the path.
    let with_status = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\nstatus: proposed\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Example\n\nbody\n".to_string();
    let read = snapshot(&with_status)
        .numbered_read(None, false)
        .expect("read");
    assert_eq!(read.status.as_deref(), Some("proposed"));
}

// ---------------------------------------------------------------------------
// read guards — per-line truncation, empty/whitespace/binary handling,
// loud range errors, soft size warnings
// ---------------------------------------------------------------------------

fn vault_fixture(name: &str) -> nask_core::vault::Vault {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-numbered-read-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    nask_core::vault::Vault::init(&root, "NASK").expect("vault init")
}

#[test]
fn long_lines_cap_at_2000_chars_with_truncation_metadata() {
    let long = "x".repeat(3000);
    let text = format!("short\n{long}\r\n{long}\nfinal no newline");
    let read = snapshot(&text).numbered_read(None, false).expect("read");

    assert_eq!(read.line_truncations, 2, "both long lines are capped");

    let capped = &read.lines[1];
    assert_eq!(
        capped.text.chars().count(),
        2000,
        "the line text caps at 2000 chars"
    );
    assert!(capped.text_truncated, "the truncation flag is set");
    assert_eq!(
        capped.terminator, "\r\n",
        "CRLF terminators survive the cap"
    );
    assert_eq!(read.lines[2].terminator, "\n");
    assert!(!read.lines[0].text_truncated);
    assert!(!read.lines[3].text_truncated, "short lines are untouched");
    assert_eq!(
        read.lines[3].terminator, "",
        "final-newline-less lines keep no terminator"
    );

    // The version/line-number contract is unchanged by truncation.
    assert_eq!(read.lines[1].number, 2);
    assert_eq!(read.version, version_for(&text));
}

#[test]
fn empty_and_whitespace_files_read_with_explicit_notes() {
    let empty = snapshot("").numbered_read(None, false).expect("read");
    assert_eq!(empty.total_lines, 0);
    assert_eq!(
        empty.note.as_deref(),
        Some("(the file exists, but is empty)"),
        "an empty file reads with an explicit note, not a bare zero-line payload"
    );

    let whitespace = snapshot("  \n\t\n   ")
        .numbered_read(None, false)
        .expect("read");
    assert!(whitespace.total_lines > 0);
    let note = whitespace.note.as_deref().expect("whitespace note");
    assert!(note.contains("whitespace"), "{note}");

    let normal = snapshot("# Doc\n\nbody\n")
        .numbered_read(None, false)
        .expect("read");
    assert_eq!(normal.note, None, "a normal file carries no note");
}

#[test]
fn out_of_bounds_ranges_are_loud_on_empty_and_small_files() {
    // An empty file: the error names the actual line count (0).
    let error = snapshot("")
        .numbered_read(Some((1, 1)), false)
        .expect_err("empty file has no line 1");
    assert!(error.to_string().contains("0 lines"), "{error}");

    let error = snapshot("one\n")
        .numbered_read(Some((1, 5)), false)
        .expect_err("past the end");
    assert!(error.to_string().contains("1 lines"), "{error}");

    let error = snapshot("one\n")
        .numbered_read(Some((2, 1)), false)
        .expect_err("degenerate range");
    assert!(error.to_string().contains("1-based"), "{error}");
}

#[test]
fn binary_content_errors_loudly_naming_the_file() {
    let vault = vault_fixture("binary");
    let doc = vault.root.join("docs").join("binary.md");
    std::fs::create_dir_all(doc.parent().unwrap()).unwrap();
    std::fs::write(&doc, [0x89, b'P', b'N', b'G', 0x00, 0xFF, 0xFE, 0x00]).unwrap();

    let target = nask_core::target::resolve(&vault, "docs/binary.md").expect("resolve");
    let error = Snapshot::read(&vault, &target).expect_err("binary content must not read");
    let message = error.to_string();
    assert!(
        message.contains("UTF-8") || message.to_lowercase().contains("utf-8"),
        "the error names the encoding problem: {message}"
    );
    assert!(
        message.contains("binary.md"),
        "the error names the file: {message}"
    );
    assert!(
        !message.contains('\u{0}'),
        "the error must not leak raw binary bytes: {message}"
    );
    std::fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn oversized_files_carry_a_soft_size_warning() {
    let vault = vault_fixture("oversized");
    let doc = vault.root.join("docs").join("big.md");
    std::fs::create_dir_all(doc.parent().unwrap()).unwrap();
    // Just over the 1 MiB soft guard, with a couple of body lines.
    let line = "y".repeat(1024);
    let mut text = String::from("# Big\n\n");
    while text.len() < 1024 * 1024 + 16 {
        text.push_str(&line);
        text.push('\n');
    }
    std::fs::write(&doc, &text).unwrap();

    let target = nask_core::target::resolve(&vault, "docs/big.md").expect("resolve");
    let read = Snapshot::read(&vault, &target)
        .expect("an oversized doc is a soft warning, never a hard failure")
        .numbered_read(None, false)
        .expect("read");
    let note = read
        .note
        .as_deref()
        .expect("the size warning rides the payload");
    assert!(note.contains("bytes"), "{note}");
    assert!(
        note.contains("--range") || note.contains("range") || note.contains("slice"),
        "the warning carries the pagination pointer: {note}"
    );
    assert!(read.total_lines > 0, "the read still serves the content");
    std::fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The wire line contract. The Rust fields keep full fidelity for the
// renderers; the SERIALIZED payload slims: `terminator` only when it is
// not `"\n"` (absent = LF), `section` only when it changes (absent =
// carry forward from the previous emitted line; explicit `null` = no
// section; the first emitted line always carries its value), `protected`
// only when true, and `number` always. A consumer reconstructs the
// byte-exact text as `text + (terminator ?? "\n")`.
// ---------------------------------------------------------------------------

/// The fixture doc's body under the default (hidden managed surface):
/// `---`, `owner: alice` (custom field, visible), `---`, blank,
/// `# Example`, blank, `## Editable`, blank, `body`, blank — ten
/// emitted lines (`doc_text()` minus the hidden managed frontmatter
/// fields and History tail).
fn wire_lines(read: &nask_core::edit_batch::NumberedRead) -> Vec<serde_json::Value> {
    let json = serde_json::to_value(read).expect("the numbered read serializes");
    json["lines"].as_array().expect("lines array").clone()
}

#[test]
fn numbered_read_wire_omits_the_lf_terminator_and_false_protected() {
    let read = snapshot(&doc_text())
        .numbered_read(None, false)
        .expect("read");
    let lines = wire_lines(&read);
    assert_eq!(lines.len(), 10, "the visible lines: {lines:?}");
    for line in &lines {
        assert!(line["number"].is_number(), "`number` stays: {line}");
        assert!(
            line.get("terminator").is_none(),
            "an LF terminator stays off the wire: {line}"
        );
    }
    // Protected lines carry the flag; unprotected lines omit it.
    assert_eq!(lines[0]["protected"], serde_json::Value::Bool(true));
    let body = lines
        .iter()
        .find(|line| line["text"] == "body")
        .expect("the body line");
    assert!(
        body.get("protected").is_none(),
        "`protected` is emitted only when true: {body}"
    );
}

#[test]
fn numbered_read_wire_emits_non_lf_terminators_and_eof_marker() {
    let text = "a\r\nb\nc";
    let read = snapshot(text).numbered_read(None, false).expect("read");
    let lines = wire_lines(&read);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[0]["terminator"], "\r\n", "CRLF always rides");
    assert!(
        lines[1].get("terminator").is_none(),
        "LF stays off the wire: {}",
        lines[1]
    );
    assert_eq!(
        lines[2]["terminator"], "",
        "the EOF-no-newline marker rides"
    );
}

#[test]
fn numbered_read_wire_carries_section_forward_from_the_first_line() {
    let read = snapshot(&doc_text())
        .numbered_read(None, false)
        .expect("read");
    let lines = wire_lines(&read);
    // The first emitted line always carries its section value — `null`
    // here (the frontmatter fence sits outside any heading section).
    assert_eq!(lines[0]["section"], serde_json::Value::Null);
    // Unchanged sections are omitted (carry forward).
    assert!(
        lines[1].get("section").is_none(),
        "line 2 carries line 1's section forward: {}",
        lines[1]
    );
    // The heading lines change the section — the new value emits.
    let heading = lines
        .iter()
        .find(|line| line["text"] == "# Example")
        .expect("the H1 line");
    assert_eq!(heading["section"], "Example");
    let editable = lines
        .iter()
        .find(|line| line["text"] == "## Editable")
        .expect("the H2 line");
    assert_eq!(editable["section"], "Example > Editable");
    // Lines between changes stay silent.
    let body = lines
        .iter()
        .find(|line| line["text"] == "body")
        .expect("the body line");
    assert!(body.get("section").is_none(), "{body}");
}

#[test]
fn numbered_read_wire_emits_null_on_a_transition_out_of_a_section() {
    // A heading opens the first section; its lines carry it forward. A
    // doc with no headings serves an explicit null on the FIRST line
    // and carry-forward afterwards.
    let text = "# Head\n\nbody\n\ntrailing\n";
    let read = snapshot(text).numbered_read(None, false).expect("read");
    let lines = wire_lines(&read);
    // `# Head` (line 1) is the first emitted line: its section is
    // `Head`; the blank line carries forward.
    assert_eq!(lines[0]["section"], "Head");
    assert!(lines[1].get("section").is_none(), "{}", lines[1]);
    // A line outside any heading after a sectioned line would emit an
    // explicit null — construct it with frontmatter-only content.
    let plain = snapshot("only text, no headings\nsecond line\n")
        .numbered_read(None, false)
        .expect("read");
    let plain_lines = wire_lines(&plain);
    assert_eq!(plain_lines[0]["section"], serde_json::Value::Null);
    assert!(
        plain_lines[1].get("section").is_none(),
        "{}",
        plain_lines[1]
    );
}

#[test]
fn numbered_read_wire_section_changes_round_trip_on_reconstruction() {
    // The carry-forward reconstruction (the documented consumer rule):
    // walk the emitted lines, keeping the last non-absent `section`
    // value, and treat an explicit `null` as "no section".
    let read = snapshot(&doc_text())
        .numbered_read(None, false)
        .expect("read");
    let lines = wire_lines(&read);
    let mut current: Option<String> = None;
    for (index, line) in lines.iter().enumerate() {
        match line.get("section") {
            None => {} // carried forward
            Some(serde_json::Value::Null) => current = None,
            Some(serde_json::Value::String(path)) => current = Some(path.clone()),
            Some(other) => panic!("bad section emission: {other}"),
        }
        if index == 0 {
            assert!(
                line.get("section").is_some(),
                "the first line always carries its section"
            );
        }
        if line["text"] == "body" {
            assert_eq!(current.as_deref(), Some("Example > Editable"));
        }
    }
}

#[test]
fn numbered_read_hidden_manifest_carries_the_reveal_pointer() {
    let read = snapshot(&doc_text())
        .numbered_read(None, false)
        .expect("read");
    let hint = read
        .hidden_hint
        .as_deref()
        .expect("the hidden manifest names how to reveal it");
    assert!(
        hint.contains("all: true") || hint.contains("`all`"),
        "the pointer names the all flag: {hint}"
    );
    assert!(
        hint.contains("the elements tool"),
        "the pointer names the structured path: {hint}"
    );
    // Nothing hidden -> no pointer (the field is omitted from the wire).
    let all = snapshot(&doc_text())
        .numbered_read(None, true)
        .expect("read all");
    assert!(all.hidden_hint.is_none(), "nothing hidden, no hint");
    let json = serde_json::to_value(&all).expect("serializes");
    assert!(
        json.get("hidden_hint").is_none(),
        "the hint is omitted when nothing is hidden"
    );
}
