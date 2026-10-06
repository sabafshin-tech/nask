// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Line + context-anchored edit tests: the surgical-edit contract.
//!
//! Contract under test:
//! - Anchor resolution: a unique substring of a line resolves that
//!   line; a substring matching nothing errors loudly (`AnchorNotFound`);
//!   a substring matching several lines errors loudly listing the
//!   candidates (`AmbiguousAnchor`); an empty anchor matches every line.
//! - Line-number mode: 1-based; out-of-range errors loudly.
//! - Both modes together: the anchor must resolve to the given line
//!   (`AnchorLineMismatch` otherwise) — agents can disambiguate with a
//!   line number.
//! - insert/replace/remove are byte-preserving outside the target line
//!   and keep the document well-formed (round-trip).
//! - `doc line` edits are lint-clean: the canonical write path
//!   recomputes the auto fields, and a numbered/TOC'd doc stays in its
//!   canonical shape.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::line_edit::{
    AmbiguityCandidate, InsertPosition, LineEditError, line_insert, line_remove, line_replace,
    resolve_line,
};

fn lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

/// A doc whose every block boundary is blank-line separated: a heading,
/// a fence, a list, and a table, each surrounded by prose.
///
/// ```text
/// 1  # T
/// 2  (blank)
/// 3  intro
/// 4  (blank)
/// 5  ```rust
/// 6  fn main() {}
/// 7  ```
/// 8  (blank)
/// 9  - one
/// 10 - two
/// 11 (blank)
/// 12 | a | b |
/// 13 | --- | --- |
/// 14 | 1 | 2 |
/// 15 (blank)
/// 16 tail
/// ```
const BLOCK_DOC: &str = "# T\n\nintro\n\n```rust\nfn main() {}\n```\n\n- one\n- two\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\ntail\n";

// ---------------------------------------------------------------------------
// The blank-separation guard — a line edit must never merge a fenced
// block, list, or table into adjacent content (MD031/MD032/MD058).
// ---------------------------------------------------------------------------

#[test]
fn removing_a_protected_blank_line_is_rejected() {
    // The blank lines after the fence (8), after the list (11), and
    // after the table (15) are separators — removing one merges the
    // block into adjacent content.
    for (line, kind) in [(8, "fence"), (11, "list"), (15, "table")] {
        let error = line_remove(BLOCK_DOC, None, Some(line)).expect_err("must reject");
        match &error {
            LineEditError::BlankSeparationGuard {
                line: rejected,
                detail,
            } => {
                assert_eq!(*rejected, line);
                assert!(
                    detail.contains(kind),
                    "{line} is a {kind} separator: {detail}"
                );
            }
            other => panic!("expected BlankSeparationGuard for line {line}, got {other}"),
        }
        let message = error.to_string();
        assert!(
            message.contains("MD031") || message.contains("MD032") || message.contains("MD058"),
            "the error names the lint rule: {message}"
        );
    }
}

#[test]
fn replacing_a_protected_blank_line_with_content_is_rejected() {
    let error = line_replace(BLOCK_DOC, None, Some(8), "merged").expect_err("must reject");
    assert!(
        matches!(error, LineEditError::BlankSeparationGuard { line: 8, .. }),
        "{error}"
    );
    // Replacing the blank with an empty string keeps the blank line
    // (a no-op-shaped edit) and is allowed.
    let out = line_replace(BLOCK_DOC, None, Some(8), "").expect("blank stays blank");
    assert_eq!(out, BLOCK_DOC);
}

#[test]
fn inserting_before_a_block_boundary_is_rejected() {
    // Content directly before an opening fence (5), the first list
    // item (9), or a table header (12) strips the block of its
    // preceding blank line.
    for (line, label) in [(5, "fence"), (9, "list"), (12, "table")] {
        let error = line_insert(
            BLOCK_DOC,
            None,
            Some(line),
            "merged",
            InsertPosition::Before,
        )
        .expect_err("must reject");
        assert!(
            matches!(
                error,
                LineEditError::BlankSeparationGuard {
                    line: rejected,
                    ..
                } if rejected == line
            ),
            "{label} boundary: {error}"
        );
    }
}

#[test]
fn inserting_after_a_block_boundary_is_rejected() {
    // Content directly after a closing fence (7) or the last table row
    // (14) strips the block of its following blank line.
    for line in [7, 14] {
        let error = line_insert(BLOCK_DOC, None, Some(line), "merged", InsertPosition::After)
            .expect_err("must reject");
        assert!(
            matches!(
                error,
                LineEditError::BlankSeparationGuard {
                    line: rejected,
                    ..
                } if rejected == line
            ),
            "{error}"
        );
    }
}

#[test]
fn inserting_adjacent_to_a_separator_blank_is_ruled_by_the_other_side() {
    // A separator blank protects the block on its other side: content
    // landing between the blank and a fence/table boundary (or a list
    // item) strips that block of its blank line and is rejected, while
    // content landing on the prose side merges harmlessly.
    // Line 15 separates the table from `tail`: inserting before it
    // lands between the table and the blank — rejected.
    let error = line_insert(BLOCK_DOC, None, Some(15), "merged", InsertPosition::Before)
        .expect_err("before table separator");
    assert!(
        matches!(error, LineEditError::BlankSeparationGuard { .. }),
        "{error}"
    );
    // Line 8 separates the fence from the list: inserting after it
    // lands between the blank and the list — rejected.
    let error = line_insert(BLOCK_DOC, None, Some(8), "merged", InsertPosition::After)
        .expect_err("after fence separator");
    assert!(
        matches!(error, LineEditError::BlankSeparationGuard { .. }),
        "{error}"
    );
    // After the table separator (line 15) the next content is prose:
    // the inserted line merges into the paragraph, the table keeps its
    // blank — legal.
    let out = line_insert(BLOCK_DOC, None, Some(15), "between", InsertPosition::After)
        .expect("after table separator");
    assert!(out.contains("| 2 |\n\nbetween\ntail\n"), "{out}");
    // Before the fence separator (line 4) the previous content is
    // prose — legal; after it the fence loses its blank — rejected.
    let out = line_insert(BLOCK_DOC, None, Some(4), "between", InsertPosition::Before)
        .expect("before fence separator");
    assert!(out.contains("intro\nbetween\n\n```rust"), "{out}");
    let error = line_insert(BLOCK_DOC, None, Some(4), "merged", InsertPosition::After)
        .expect_err("after fence separator");
    assert!(
        matches!(error, LineEditError::BlankSeparationGuard { .. }),
        "{error}"
    );
}

#[test]
fn inserting_inside_a_block_is_legal() {
    // Edits inside blocks stay legal: after an opening fence, before a
    // closing fence, and between list items (lazy continuation).
    let out = line_insert(
        BLOCK_DOC,
        None,
        Some(5),
        "let x = 1;",
        InsertPosition::After,
    )
    .expect("in fence");
    assert!(out.contains("```rust\nlet x = 1;\nfn main() {}\n"), "{out}");
    let out =
        line_insert(BLOCK_DOC, None, Some(10), "between", InsertPosition::Before).expect("in list");
    assert!(out.contains("- one\nbetween\n- two"), "{out}");
    // A blank-line insert (empty content) is always legal — the blank
    // lands inside the fence, after the opening line.
    let out =
        line_insert(BLOCK_DOC, None, Some(5), "", InsertPosition::After).expect("blank insert");
    assert!(out.contains("```rust\n\nfn main() {}\n```\n"), "{out}");
}

#[test]
fn safe_line_edits_still_work_and_stay_lint_clean() {
    // The guard only protects block separators: ordinary prose edits
    // (and removing the blank between two list items of one list) are
    // unchanged, and the output still lints clean.
    let out = line_remove(BLOCK_DOC, None, Some(10)).expect("remove second item");
    assert_eq!(
        out,
        "# T\n\nintro\n\n```rust\nfn main() {}\n```\n\n- one\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\ntail\n"
    );
    // A blank INSIDE a loose list (between its items) is not a
    // separator — removing it only tightens the list.
    let loose = "intro\n\n- a\n\n- b\n\ntail\n";
    let out = line_remove(loose, None, Some(4)).expect("tighten list");
    assert_eq!(out, "intro\n\n- a\n- b\n\ntail\n");
    // Prose edits pass through untouched.
    let out = line_replace(BLOCK_DOC, Some("intro"), None, "intro now").expect("prose replace");
    assert_eq!(
        out,
        "# T\n\nintro now\n\n```rust\nfn main() {}\n```\n\n- one\n- two\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\ntail\n"
    );
    let findings = nask_core::lint::lint_markdown(&out, &nask_core::lint::MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(
        md, 0,
        "edited doc must stay lint clean: {findings:?}\n{out}"
    );
}

#[test]
fn anchor_resolves_a_unique_substring_line() {
    let text = "---\ntitle: Probe\n---\n\n# Probe\n\n## Notes\n\none\n";
    // "title: Probe" matches only line 2.
    assert_eq!(resolve_line(text, Some("title: Probe"), None), Ok(2));
    // "Notes" matches line 7 only (the body line "one" does not contain
    // it; the level-2 heading is the only match).
    assert_eq!(resolve_line(text, Some("Notes"), None), Ok(7));
    // The whole text line matches exactly.
    assert_eq!(resolve_line(text, Some("## Notes"), None), Ok(7));
}

#[test]
fn anchor_matching_nothing_is_a_loud_error() {
    let text = "a\nb\nc\n";
    let error = resolve_line(text, Some("zzz"), None).expect_err("must fail");
    assert!(
        matches!(error, LineEditError::AnchorNotFound { ref anchor, .. } if anchor == "zzz"),
        "{error}"
    );
    assert!(error.to_string().contains("zzz"), "{error}");
}

#[test]
fn ambiguous_anchor_lists_candidates_with_content() {
    let text = "alpha one\nalpha two\nalpha three\n";
    let error = resolve_line(text, Some("alpha"), None).expect_err("must fail");
    match &error {
        LineEditError::AmbiguousAnchor {
            anchor, candidates, ..
        } => {
            assert_eq!(anchor, "alpha");
            assert_eq!(
                *candidates,
                vec![
                    AmbiguityCandidate {
                        line: 1,
                        content: "alpha one".to_string(),
                    },
                    AmbiguityCandidate {
                        line: 2,
                        content: "alpha two".to_string(),
                    },
                    AmbiguityCandidate {
                        line: 3,
                        content: "alpha three".to_string(),
                    },
                ]
            );
        }
        other => panic!("expected AmbiguousAnchor, got {other}"),
    }
    let message = error.to_string();
    assert!(message.contains("ambiguous"), "{message}");
    assert!(message.contains("line 1"), "{message}");
    assert!(message.contains("alpha one"), "{message}");
}

#[test]
fn empty_anchor_matches_every_line() {
    let text = "a\nb\n";
    let error = resolve_line(text, Some(""), None).expect_err("empty anchor must be ambiguous");
    assert!(
        matches!(error, LineEditError::AmbiguousAnchor { .. }),
        "{error}"
    );
}

#[test]
fn line_number_mode_resolves_and_rejects_out_of_range() {
    let text = "a\nb\nc\n";
    assert_eq!(resolve_line(text, None, Some(2)), Ok(2));
    assert_eq!(resolve_line(text, None, Some(3)), Ok(3));
    let error = resolve_line(text, None, Some(4)).expect_err("line 4 does not exist");
    assert_eq!(error, LineEditError::LineOutOfRange { line: 4, total: 3 });
    // A single trailing newline does not create an extra empty line.
    assert_eq!(
        resolve_line("a\nb\nc\n", None, Some(3)).expect("three lines"),
        3
    );
    // Every further blank line counts: `a\n\n` is two lines (the
    // second is empty).
    assert_eq!(
        resolve_line("a\nb\nc\n\n", None, Some(4)).expect("blank last line"),
        4
    );
    // Zero is not a valid line.
    let error = resolve_line(text, None, Some(0)).expect_err("line 0 does not exist");
    assert!(
        matches!(error, LineEditError::LineOutOfRange { .. }),
        "{error}"
    );
    // An empty document has no lines at all.
    assert_eq!(
        resolve_line("", None, Some(1)).expect_err("empty doc"),
        LineEditError::LineOutOfRange { line: 1, total: 0 }
    );
}

#[test]
fn neither_anchor_nor_line_is_an_error() {
    let error = resolve_line("a\nb\n", None, None).expect_err("no target");
    assert_eq!(error, LineEditError::MissingTarget);
}

#[test]
fn anchor_and_line_must_agree() {
    let text = "a\nb\nc\n";
    // The anchor resolves to line 2; the line number agrees.
    assert_eq!(resolve_line(text, Some("b"), Some(2)), Ok(2));
    // Disagreement is a loud error naming both lines.
    let error = resolve_line(text, Some("b"), Some(3)).expect_err("must disagree");
    assert_eq!(
        error,
        LineEditError::AnchorLineMismatch {
            anchor: "b".to_string(),
            line: 3,
            anchor_line: 2,
        }
    );
}

#[test]
fn line_number_disambiguates_an_ambiguous_anchor() {
    let text = "alpha one\nalpha two\nalpha three\n";
    // The module contract: the line number doubles as a disambiguator
    // for a multi-match anchor. An ambiguous anchor WITH a line number
    // selects that line when it is among the candidates.
    assert_eq!(resolve_line(text, Some("alpha"), Some(2)), Ok(2));
    assert_eq!(resolve_line(text, Some("alpha"), Some(3)), Ok(3));
    // A line that is not among the candidates still errors loudly with
    // the candidate list (the line does not rescue the ambiguity).
    let text = "alpha one\nbeta two\nalpha three\n";
    assert_eq!(resolve_line(text, Some("alpha"), Some(1)), Ok(1));
    assert_eq!(resolve_line(text, Some("alpha"), Some(3)), Ok(3));
    let error = resolve_line(text, Some("alpha"), Some(2)).expect_err("must fail");
    assert!(
        matches!(error, LineEditError::AmbiguousAnchor { ref anchor, .. } if anchor == "alpha"),
        "{error}"
    );
    assert!(error.to_string().contains("line 1"), "{error}");
    assert!(error.to_string().contains("line 3"), "{error}");
}

#[test]
fn insert_after_and_before_are_byte_preserving() {
    let text = "a\nb\nc\n";
    let after = line_insert(text, Some("b"), None, "x", InsertPosition::After).expect("insert");
    assert_eq!(after, "a\nb\nx\nc\n");
    let before = line_insert(text, Some("b"), None, "x", InsertPosition::Before).expect("insert");
    assert_eq!(before, "a\nx\nb\nc\n");
    // Everything outside the inserted block is byte-identical.
    assert_eq!(&after[..4], "a\nb\n", "prefix preserved");
    assert_eq!(&after[6..], "c\n", "suffix preserved");
}

#[test]
fn insert_supports_multiline_content() {
    let text = "a\nb\nc\n";
    let edited = line_insert(text, Some("b"), None, "x\ny", InsertPosition::After).expect("insert");
    assert_eq!(edited, "a\nb\nx\ny\nc\n");
    // Trailing newline in the content is not doubled.
    let edited = line_insert(text, Some("b"), None, "x\n", InsertPosition::After).expect("insert");
    assert_eq!(edited, "a\nb\nx\nc\n");
}

#[test]
fn insert_after_the_final_line_handles_missing_trailing_newline() {
    // Last line without a trailing newline: the insert terminates it.
    let edited = line_insert("a\nb", Some("b"), None, "x", InsertPosition::After).expect("insert");
    assert_eq!(edited, "a\nb\nx\n");
    let edited = line_insert("a\nb", None, Some(2), "x", InsertPosition::Before).expect("insert");
    assert_eq!(edited, "a\nx\nb");
    // A newline-terminated last line inserts directly after it.
    let edited = line_insert("a\nb\n", None, Some(2), "x", InsertPosition::After).expect("insert");
    assert_eq!(edited, "a\nb\nx\n");
}

#[test]
fn replace_keeps_the_line_termination_scheme() {
    let text = "a\nb\nc\n";
    let edited = line_replace(text, Some("b"), None, "B").expect("replace");
    assert_eq!(edited, "a\nB\nc\n");
    // Multi-line replacement.
    let edited = line_replace(text, Some("b"), None, "B1\nB2").expect("replace");
    assert_eq!(edited, "a\nB1\nB2\nc\n");
    // The final line without a trailing newline stays unterminated.
    let edited = line_replace("a\nb", None, Some(2), "B").expect("replace");
    assert_eq!(edited, "a\nB");
    // Replacing with the same content is a no-op (byte-identical).
    let edited = line_replace(text, None, Some(2), "b").expect("replace");
    assert_eq!(edited, text);
}

#[test]
fn remove_deletes_only_the_target_line() {
    let text = "a\nb\nc\n";
    let edited = line_remove(text, Some("b"), None).expect("remove");
    assert_eq!(edited, "a\nc\n");
    // Removing the first line.
    let edited = line_remove(text, None, Some(1)).expect("remove");
    assert_eq!(edited, "b\nc\n");
    // Removing the final newline-terminated line.
    let edited = line_remove("a\nb\nc\n", None, Some(3)).expect("remove");
    assert_eq!(edited, "a\nb\n");
    // Removing the final unterminated line.
    let edited = line_remove("a\nb\nc", None, Some(3)).expect("remove");
    assert_eq!(edited, "a\nb\n");
    // A single-line document without a newline becomes empty.
    let edited = line_remove("only", None, Some(1)).expect("remove");
    assert_eq!(edited, "");
}

#[test]
fn line_errors_propagate_from_ops() {
    let text = "a\nb\nc\n";
    let error =
        line_insert(text, Some("zzz"), None, "x", InsertPosition::After).expect_err("not found");
    assert!(
        matches!(error, LineEditError::AnchorNotFound { .. }),
        "{error}"
    );
    // An anchor matching several lines ("b" appears twice) is
    // ambiguous through the ops too.
    let dup = "a\nb\nc\nb\n";
    let error = line_remove(dup, Some("b"), None).expect_err("ambiguous");
    assert!(
        matches!(error, LineEditError::AmbiguousAnchor { .. }),
        "{error}"
    );
    let error = line_replace(text, None, Some(9), "x").expect_err("out of range");
    assert!(
        matches!(error, LineEditError::LineOutOfRange { .. }),
        "{error}"
    );
}

#[test]
fn edit_round_trips_through_parse() {
    // Every edited document must still parse as a nask document (the
    // canonical write path contract: no tool output may fail to parse).
    let text = "---\ntitle: Probe\ntype: doc\n---\n\n# Probe\n\n## Notes\n\none\n";
    for edited in [
        line_insert(text, Some("one"), None, "two", InsertPosition::After).expect("insert"),
        line_replace(text, Some("one"), None, "uno").expect("replace"),
        line_remove(text, Some("one"), None).expect("remove"),
    ] {
        let parsed = nask_core::parse::Document::parse(&edited).expect("edited doc must parse");
        assert!(parsed.body.contains("## Notes"), "{edited}");
    }
}

/// The doc-level behavior: edits through the canonical write path
/// recompute the auto fields, and a doc with numbering/toc toggles stays
/// in its canonical shape after a line edit.
mod doc_e2e {
    use std::fs;

    use nask_core::doc;
    use nask_core::vault::Vault;

    use super::*;

    fn init_vault(name: &str) -> Vault {
        let root = nask_core::test_support::scratch_path(format!(
            "nask-line-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        Vault::init(&root, "NASK").expect("init")
    }

    fn write_nask_yaml(vault: &Vault, body: &str) {
        fs::write(
            vault.root.join(".nask").join("nask.yaml"),
            format!(
                "version: \"1\"\nprefix: {}\nstatus_fsm: false\n{body}",
                vault.prefix
            ),
        )
        .expect("write nask.yaml");
    }

    #[test]
    fn line_edit_write_path_recomputes_auto_fields() {
        let vault = init_vault("e2e");
        let d = doc::create_doc(&vault, "doc", "Probe", Some("# Probe\n\n## Notes\n\none\n"))
            .expect("create");
        let id = d.field_str("id").expect("id");
        let text = fs::read_to_string(&d.path).expect("read");
        let edited =
            line_insert(&text, Some("one"), None, "two", InsertPosition::After).expect("insert");
        let written = doc::write_doc_text(&vault, &id, &edited).expect("write");
        let final_text = fs::read_to_string(&written.path).expect("read");
        // The edit landed and the doc still parses.
        assert!(final_text.contains("one\ntwo"), "{final_text}");
        assert!(final_text.contains("## Notes"), "{final_text}");
        let reparsed = nask_core::parse::Document::parse(&final_text).expect("parse");
        assert!(reparsed.body.contains("two"), "{final_text}");
        // The written doc carries the auto fields (no content_hash —
        // git-native integrity).
        assert!(reparsed.frontmatter.is_some(), "frontmatter");
        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn line_edit_on_numbered_doc_stays_canonical() {
        let vault = init_vault("e2e-numbered");
        write_nask_yaml(
            &vault,
            "doc_sections:\n  doc:\n    numbering: true\n    toc: true\n",
        );
        let d = doc::create_doc(
            &vault,
            "doc",
            "Probe",
            Some("# Probe\n\n## Alpha\n\napple\n\n## Beta\n\nbanana\n"),
        )
        .expect("create");
        let id = d.field_str("id").expect("id");
        let first = fs::read_to_string(&d.path).expect("read");
        assert!(first.contains("## 1. Alpha"), "{first}");
        assert!(first.contains("Table of Contents"), "{first}");
        // A line edit inside a numbered section: the write path keeps
        // the numbering + TOC canonical (stable no-op on renumber).
        let edited = line_insert(&first, Some("apple"), None, "apple2", InsertPosition::After)
            .expect("insert");
        let written = doc::write_doc_text(&vault, &id, &edited).expect("write");
        let second = fs::read_to_string(&written.path).expect("read");
        assert!(second.contains("apple\napple2"), "{second}");
        assert!(second.contains("## 1. Alpha"), "{second}");
        assert_eq!(second.matches("## 1. Alpha").count(), 1, "{second}");
        assert_eq!(second.matches("Table of Contents").count(), 1, "{second}");
        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn resolution_helpers_agree_with_op_results() {
        let text = "---\nt: x\n---\n\n# T\n\n## Notes\n\none\n";
        assert_eq!(
            resolve_line(text, Some("one"), None),
            Ok(9),
            "{:?}",
            lines(text)
        );
        assert_eq!(
            resolve_line(text, Some("## Notes"), None),
            Ok(7),
            "{:?}",
            lines(text)
        );
        // The frontmatter is part of the line universe (full document
        // text), matching the codeblock tools' line numbering.
        assert_eq!(
            resolve_line(text, Some("t: x"), None),
            Ok(2),
            "{:?}",
            lines(text)
        );
    }
}
