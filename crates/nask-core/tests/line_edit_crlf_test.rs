// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! CRLF EOL-normalization regression tests, mirroring VS Code's
//! `editFileToolUtils.tsx` `applyEdit` EOL normalization and its "fixes
//! bad newlines" behaviour.
//!
//! Contract under test:
//! - An LF anchor against a CRLF file resolves (and edits apply) instead
//!   of failing with `AnchorNotFound`.
//! - `line_insert` / `line_replace` normalize incoming content to the
//!   document's native EOL, so a CRLF document stays CRLF.
//! - Untouched lines are never rewritten (their bytes are preserved
//!   exactly), and the edited region uses the document's native EOL.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::line_edit::{InsertPosition, line_insert, line_remove, line_replace, resolve_line};

/// A small CRLF document whose blank-line separation matches the
/// `BLOCK_DOC` shape of the main line-edit suite, but with `\r\n`
/// terminators.
const CRLF_DOC: &str = "# T\r\n\r\nintro\r\n\r\nlast\r\n";

/// A CRLF document with a `## History`-style user section and a trailing
/// unterminated final line (the EOF case that must be preserved).
const CRLF_EOF_DOC: &str = "# T\r\n\r\nintro\r\n\r\n## History\r\n\r\n- e1\r\nlast";

#[test]
fn lf_anchor_resolves_against_crlf_content() {
    // VS Code semantics: an LF-normalized anchor must match a CRLF line.
    // The line "intro\r\n" has content "intro" once the full `\r\n`
    // terminator is stripped, so an LF anchor resolves instead of
    // `AnchorNotFound`.
    assert_eq!(
        resolve_line(CRLF_DOC, Some("intro"), None).expect("lf anchor"),
        3
    );
    assert_eq!(
        resolve_line(CRLF_DOC, Some("last"), None).expect("lf anchor"),
        5
    );
    assert_eq!(
        resolve_line(CRLF_EOF_DOC, Some("last"), None).expect("lf anchor eof"),
        8
    );
}

#[test]
fn replace_preserves_crlf_terminator_and_untouched_lines() {
    let out = line_replace(CRLF_DOC, Some("intro"), None, "replaced").expect("replace");
    let lines = out.split("\r\n").map(str::to_string).collect::<Vec<_>>();
    // "replaced" carries the CRLF terminator the line had; untouched
    // lines (# T, blank, blank, last) keep their CRLF terminators.
    assert_eq!(
        lines[2], "replaced",
        "replaced line keeps the CRLF terminator: {out:?}"
    );
    assert_eq!(lines[0], "# T", "untouched line 1 byte-identical");
    assert_eq!(lines[4], "last", "untouched trailing line byte-identical");
    assert!(
        !out.contains("\n\n"),
        "no bare-LF blank lines introduced: {out:?}"
    );
}

#[test]
fn replace_multiline_content_uses_native_crlf() {
    let out = line_replace(CRLF_DOC, Some("intro"), None, "a\nb").expect("replace multi");
    // Both replacement lines terminate with the document's CRLF.
    assert!(
        out.contains("a\r\nb\r\n"),
        "multi-line replacement uses CRLF: {out:?}"
    );
}

#[test]
fn insert_after_uses_native_crlf_and_preserves_eof_terminator() {
    let out = line_insert(CRLF_DOC, Some("intro"), None, "a\nb", InsertPosition::After)
        .expect("insert multi");
    assert!(
        out.contains("a\r\nb\r\n"),
        "inserted lines use CRLF: {out:?}"
    );
    // Untouched surrounding lines keep their exact bytes.
    let lines = out.split("\r\n").collect::<Vec<_>>();
    assert_eq!(lines[0], "# T");
    assert_eq!(lines[1], "");
    assert_eq!(lines[3], "a");
    assert_eq!(lines[4], "b");
}

#[test]
fn insert_into_unterminated_crlf_doc_terminates_final_line_with_crlf() {
    // The final line "intro" has no terminator; inserting after it must
    // first terminate it with the document's native EOL (CRLF), then
    // insert the block — the EOF line becomes a normal CRLF-terminated
    // line and the inserted block uses CRLF.
    let out = line_insert(CRLF_DOC, Some("last"), None, "after", InsertPosition::After)
        .expect("insert after final");
    assert_eq!(out, "# T\r\n\r\nintro\r\n\r\nlast\r\nafter\r\n", "{out:?}");
}

#[test]
fn remove_preserves_surrounding_crlf() {
    let out = line_remove(CRLF_DOC, Some("intro"), None).expect("remove");
    assert_eq!(
        out, "# T\r\n\r\n\r\nlast\r\n",
        "surrounding CRLF preserved: {out:?}"
    );
}

#[test]
fn crlf_round_trip_document_prefers_first_crlf_eol() {
    // A mixed document normalizes to the CRLF scheme and untouched lines
    // are not rewritten: only the edited line's terminator is touched.
    let mixed = "# T\n\nintro\r\n\r\nlast\r\n";
    let out = line_replace(mixed, Some("intro"), None, "replaced").expect("replace mixed");
    assert_eq!(out, "# T\n\nreplaced\r\n\r\nlast\r\n", "{out:?}");
}
