// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doc comment tests: the `## Comments` v2 section — id-bearing element
//! headings (`### comment-<id>` / `#### comment-<id>`), a visible
//! attribution line (`<author>, <at>`; full identity, full RFC3339) and
//! verbatim markdown bodies; the reply tree derived from heading level and
//! id shape; the tolerated drifts (attribution whitespace, an empty
//! section, an empty body on read, a legacy managed `<details>` wrapper);
//! the legacy fenced-YAML read tolerance; the write-time rejections; and
//! body hazards (fences, heading lines, HTML, `## Comments` text).
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::comment::{CommentError, comment_add, comment_update, comments};

const ALICE: &str = "Alice <alice@example.com>";
const BOB: &str = "Bob <bob@example.com>";
const AT1: &str = "2026-08-06T18:17:53Z";
const AT2: &str = "2026-08-06T18:18:00Z";
const AT3: &str = "2026-08-06T18:19:00Z";

/// One canonical element: heading, attribution line, body.
fn element(level: usize, id: &str, author: &str, at: &str, body: &str) -> String {
    format!(
        "{} comment-{id}\n\n{author}, {at}\n\n{body}\n",
        "#".repeat(level)
    )
}

/// Elements joined with the canonical separator blank line.
fn joined(parts: &[String]) -> String {
    parts.join("\n")
}

/// A canonical section: one top-level comment with one reply, plus a
/// second top-level comment — the exact bytes the writer emits after the
/// `## Comments` heading, at the document end.
fn canonical_section() -> String {
    format!(
        "## Comments\n\n{}",
        joined(&[
            element(3, "c1", ALICE, AT1, "First!"),
            element(4, "c1-r1", BOB, AT2, "Answer"),
            element(3, "c2", ALICE, AT3, "Second"),
        ])
    )
}

/// The folded legacy representation every live file carries until the
/// vault migration: `## History` and `## Comments` wrapped in the managed
/// `<details>` blocks, the thread a fenced YAML list with an escaped body
/// and a reply.
const LEGACY_V1: &str = r#"## Description

Body text.

<details>
<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>

## History

- 2026-09-12T19:25:24Z body: updated

</details>

<details>
<summary>Comments (2 entries) — auto-generated; use nask comment tools, do not edit manually</summary>

## Comments

```yaml
- id: "c1"
  author: "sabafshin <15659120+sabafshin@users.noreply.github.com>"
  at: "2026-10-09T23:57:31Z"
  body: "**First dispatchable action.** With `code` and \"quotes\"."
- id: "c2"
  author: "reviewer <reviewer@example.com>"
  at: "2026-10-10T20:14:46Z"
  body: "Line one.\n\nLine two."
  replies:
    - id: "c2-r1"
      author: "author <author@example.com>"
      at: "2026-10-10T20:15:00Z"
      body: "Ack."
```

</details>
"#;

/// The canonical folded emission (ADR-0003): the v2 section inside the
/// managed `<details>` wrapper a full-document write produces.
const FOLDED_V2: &str = "<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nFirst!\n\n</details>\n";

// ---------------------------------------------------------------------------
// Parse: element headings, attribution lines, bodies, reply derivation.
// ---------------------------------------------------------------------------

#[test]
fn missing_section_is_empty() {
    assert_eq!(comments("# Only a title\n").expect("no section"), vec![]);
    assert_eq!(
        comments("## Overview\n\nBody.\n").expect("no comments"),
        vec![]
    );
}

#[test]
fn parses_element_headings_attribution_and_bodies() {
    let parsed = comments(&canonical_section()).expect("parses");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].id, "c1");
    assert_eq!(parsed[0].author, ALICE);
    assert_eq!(parsed[0].at, AT1);
    assert_eq!(parsed[0].body, "First!");
    assert_eq!(parsed[1].id, "c2");
    assert_eq!(parsed[1].body, "Second");
}

#[test]
fn derives_the_reply_tree_from_heading_level_and_id_shape() {
    let parsed = comments(&canonical_section()).expect("parses");
    assert_eq!(parsed[0].replies.len(), 1);
    assert_eq!(parsed[0].replies[0].id, "c1-r1");
    assert_eq!(parsed[0].replies[0].body, "Answer");
    assert_eq!(parsed[1].replies.len(), 0);
}

#[test]
fn replies_follow_their_parent_in_reply_order() {
    let section = format!(
        "## Comments\n\n{}",
        joined(&[
            element(3, "c1", ALICE, AT1, "Question"),
            element(4, "c1-r1", BOB, AT2, "First answer"),
            element(4, "c1-r2", ALICE, AT3, "Follow-up"),
            element(3, "c2", BOB, AT3, "Other thread"),
        ])
    );
    let parsed = comments(&section).expect("parses");
    assert_eq!(parsed.len(), 2);
    let reply_ids: Vec<&str> = parsed[0].replies.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(reply_ids, vec!["c1-r1", "c1-r2"]);
}

#[test]
fn a_body_containing_deeper_headings_stays_verbatim() {
    let body = "Body line.\n\n## Notes\n\nnot a terminator.\n\n#### a plain heading line";
    let section = format!("## Comments\n\n{}", element(3, "c1", ALICE, AT1, body));
    let parsed = comments(&section).expect("parses");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].body, body);
}

#[test]
fn section_span_ends_at_the_next_managed_heading() {
    let text = format!(
        "## Comments\n\n{}\n## Related\n\n- [[other-doc]]\n",
        element(
            3,
            "c1",
            ALICE,
            AT1,
            "Body line.\n\n## Notes\n\ninside the body."
        )
    );
    let parsed = comments(&text).expect("parses");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].body, "Body line.\n\n## Notes\n\ninside the body.");
}

#[test]
fn a_deeper_comments_heading_is_user_content_not_the_section() {
    let text = "### Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n";
    assert_eq!(comments(text).expect("no managed section"), vec![]);
}

#[test]
fn arbitrary_top_level_ids_parse_and_the_writer_continues_the_sequence() {
    let section = "## Comments\n\n### comment-foo\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n";
    let parsed = comments(section).expect("parses");
    assert_eq!(parsed[0].id, "foo");
    let change = comment_add(section, "Next", BOB, AT2, None).expect("add");
    assert_eq!(change.comment.id, "c1");
}

// ---------------------------------------------------------------------------
// Canonical write: byte stability, id allocation, update semantics.
// ---------------------------------------------------------------------------

#[test]
fn add_creates_the_canonical_v2_section() {
    let body = "# Doc\n\n## Details\n\nstuff\n";
    let change = comment_add(body, "First!", ALICE, AT1, None).expect("first comment");
    assert_eq!(change.comment.id, "c1");
    let expected = format!(
        "# Doc\n\n## Details\n\nstuff\n\n## Comments\n\n{}",
        element(3, "c1", ALICE, AT1, "First!")
    );
    assert_eq!(change.text, expected);
    assert!(!change.text.contains("```"), "{}", change.text);
    let parsed = comments(&change.text).expect("parses");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].body, "First!");
}

#[test]
fn add_appends_with_sequential_ids() {
    let mut body = comment_add("", "First", ALICE, AT1, None)
        .expect("first")
        .text;
    body = comment_add(&body, "Second", BOB, AT2, None)
        .expect("second")
        .text;
    let parsed = comments(&body).expect("parses");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].id, "c1");
    assert_eq!(parsed[1].id, "c2");
    assert_eq!(parsed[1].author, BOB);
}

#[test]
fn reply_nests_under_parent_with_parent_prefixed_ids() {
    let mut body = comment_add("", "Question", ALICE, AT1, None)
        .expect("first")
        .text;
    let change = comment_add(&body, "Answer", BOB, AT2, Some("c1")).expect("reply");
    assert_eq!(change.comment.id, "c1-r1");
    body = change.text;
    let change = comment_add(&body, "Follow-up", ALICE, AT3, Some("c1")).expect("second reply");
    assert_eq!(change.comment.id, "c1-r2");
    body = change.text;
    let parsed = comments(&body).expect("parses");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].replies.len(), 2);
    assert_eq!(parsed[0].replies[0].id, "c1-r1");
    assert_eq!(parsed[0].replies[1].body, "Follow-up");
}

#[test]
fn reply_to_missing_or_nested_reply_errors() {
    let body = comment_add("", "Alone", ALICE, AT1, None)
        .expect("first")
        .text;
    assert!(matches!(
        comment_add(&body, "x", BOB, AT2, Some("c9")),
        Err(CommentError::ReplyNotFound(_))
    ));
    let body = comment_add(&body, "Nested", BOB, AT2, Some("c1"))
        .expect("reply")
        .text;
    assert!(matches!(
        comment_add(&body, "too deep", BOB, AT3, Some("c1-r1")),
        Err(CommentError::NestedReply(_))
    ));
}

#[test]
fn empty_body_errors() {
    assert!(matches!(
        comment_add("", "   ", ALICE, AT1, None),
        Err(CommentError::EmptyBody)
    ));
}

#[test]
fn a_write_rejects_an_unparseable_attribution_record() {
    // An empty or multiline author cannot render a parseable line.
    assert!(matches!(
        comment_add("", "Body", "", AT1, None),
        Err(CommentError::Malformed(_))
    ));
    assert!(matches!(
        comment_add("", "Body", "Alice\nBob", AT1, None),
        Err(CommentError::Malformed(_))
    ));
    // A non-RFC3339 timestamp would emit a section that cannot be parsed
    // back, so it is rejected at the write boundary.
    let err = comment_add("", "Body", ALICE, "t1", None).expect_err("rejected");
    assert!(matches!(err, CommentError::Malformed(_)), "{err:?}");
    assert!(err.to_string().contains("t1"), "{err}");
}

#[test]
fn no_op_update_is_byte_identical() {
    let section = canonical_section();
    let change = comment_update(&section, "c1", "First!").expect("no-op update");
    assert_eq!(change.text, section);
    let change = comment_update(&section, "c1-r1", "Answer").expect("no-op reply update");
    assert_eq!(change.text, section);
    let parsed = comments(&change.text).expect("re-parses");
    assert_eq!(parsed, comments(&section).expect("parses"));
}

#[test]
fn add_to_existing_section_keeps_position_and_terminator() {
    let body = format!(
        "# T\n\n## Comments\n\n{}\n## Related\n\n- [[other-doc]]\n",
        element(3, "c1", ALICE, AT1, "First")
    );
    let change = comment_add(&body, "Second", BOB, AT2, None).expect("append in place");
    assert_eq!(change.comment.id, "c2");
    assert!(
        change.text.starts_with("# T\n\n## Comments"),
        "{}",
        change.text
    );
    assert!(
        change.text.contains("Second\n\n## Related"),
        "one separator blank before the terminator: {}",
        change.text
    );
    let parsed = comments(&change.text).expect("parses");
    assert_eq!(parsed.len(), 2);
}

#[test]
fn update_replaces_the_body_and_preserves_identity() {
    let body = comment_add("# Doc\n", "Original", ALICE, AT1, None)
        .expect("first comment")
        .text;
    let body = comment_add(&body, "Reply", BOB, AT2, Some("c1"))
        .expect("reply")
        .text;
    let change = comment_update(&body, "c1", "Revised").expect("update");
    assert_eq!(change.comment.id, "c1");
    assert_eq!(change.comment.author, ALICE, "author preserved");
    assert_eq!(change.comment.at, AT1, "timestamp preserved");
    assert_eq!(change.comment.body, "Revised");
    let parsed = comments(&change.text).expect("parses");
    assert_eq!(parsed[0].body, "Revised");
    assert_eq!(parsed[0].replies.len(), 1, "replies survive the rewrite");

    let change = comment_update(&body, "c1-r1", "Revised reply").expect("reply update");
    assert_eq!(change.comment.id, "c1-r1");
    assert_eq!(change.comment.body, "Revised reply");
    let parsed = comments(&change.text).expect("parses");
    assert_eq!(parsed[0].replies[0].body, "Revised reply");
}

#[test]
fn update_rejects_unknown_ids_and_empty_bodies() {
    let body = comment_add("# Doc\n", "Original", ALICE, AT1, None)
        .expect("first comment")
        .text;
    assert_eq!(
        comment_update(&body, "c9", "x"),
        Err(CommentError::CommentNotFound("c9".to_string()))
    );
    assert_eq!(
        comment_update(&body, "c1", "   "),
        Err(CommentError::EmptyBody)
    );
}

#[test]
fn ids_skip_existing_values() {
    let section = "## Comments\n\n### comment-c3\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nthree\n";
    let change = comment_add(section, "next", BOB, AT2, None).expect("next id");
    assert_eq!(change.comment.id, "c4");
}

#[test]
fn non_ascending_top_level_order_is_accepted_and_sorted_on_write() {
    let out_of_order = format!(
        "## Comments\n\n{}",
        joined(&[
            element(3, "c3", ALICE, AT1, "Three"),
            element(3, "c1", BOB, AT2, "One"),
        ])
    );
    let parsed = comments(&out_of_order).expect("accepted");
    assert_eq!(parsed[0].id, "c3");
    assert_eq!(parsed[1].id, "c1");
    let change = comment_update(&out_of_order, "c3", "Three").expect("rewrite");
    let expected = format!(
        "## Comments\n\n{}",
        joined(&[
            element(3, "c1", BOB, AT2, "One"),
            element(3, "c3", ALICE, AT1, "Three"),
        ])
    );
    assert_eq!(change.text, expected);
}

#[test]
fn bodies_round_trip_verbatim_without_escaping() {
    let body_with_quotes = "He said \"hi\" — path is C:\\tmp\nsecond line";
    let mut body = comment_add("", body_with_quotes, "A\"B\\C", AT1, None)
        .expect("quoted body")
        .text;
    body = comment_add(&body, "reply with \"quotes\"", BOB, AT2, Some("c1"))
        .expect("quoted reply")
        .text;
    let parsed = comments(&body).expect("round-trip parses");
    assert_eq!(parsed[0].body, body_with_quotes);
    assert_eq!(parsed[0].author, "A\"B\\C");
    assert_eq!(parsed[0].replies[0].body, "reply with \"quotes\"");
}

#[test]
fn trailing_blank_lines_in_a_body_survive_a_read_and_a_sibling_write() {
    let section = "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n\n";
    let parsed = comments(section).expect("parses");
    assert_eq!(parsed[0].body, "Body.\n");
    // An added element re-emits the parsed body verbatim...
    let change = comment_add(section, "Second", BOB, AT2, None).expect("add");
    assert_eq!(comments(&change.text).expect("parses")[0].body, "Body.\n");
    // ...while a body handed in for a write is trimmed at the API boundary.
    let change = comment_update(section, "c1", "Body.\n").expect("update");
    assert_eq!(comments(&change.text).expect("parses")[0].body, "Body.");
}

// ---------------------------------------------------------------------------
// Tolerated drifts: attribution text, empty section, empty body, wrapper.
// ---------------------------------------------------------------------------

#[test]
fn attribution_whitespace_drift_normalises_on_the_next_write() {
    let drifted = "## Comments\n\n### comment-c1\n\n  Alice <alice@example.com>  ,   2026-08-06T18:17:53Z   \n\nBody.\n";
    let parsed = comments(drifted).expect("parses");
    assert_eq!(parsed[0].author, "Alice <alice@example.com>");
    assert_eq!(parsed[0].at, "2026-08-06T18:17:53Z");
    let change = comment_update(drifted, "c1", "Body.").expect("rewrite");
    assert_eq!(
        change.text,
        "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n"
    );
}

#[test]
fn a_format_valid_hand_edited_attribution_persists_as_data() {
    let edited = "## Comments\n\n### comment-c1\n\nCarol <carol@example.com>, 2026-01-02T03:04:05+02:00\n\nBody.\n";
    let parsed = comments(edited).expect("parses");
    assert_eq!(parsed[0].author, "Carol <carol@example.com>");
    assert_eq!(parsed[0].at, "2026-01-02T03:04:05+02:00");
    let change = comment_update(edited, "c1", "Body.").expect("no-op");
    assert_eq!(change.text, edited);
}

#[test]
fn empty_section_parses_as_zero_entries() {
    assert_eq!(comments("## Comments\n").expect("empty"), vec![]);
    assert_eq!(comments("## Comments\n\n").expect("empty"), vec![]);
    assert_eq!(comments("## Comments\n\n\n\n").expect("empty"), vec![]);
    assert_eq!(
        comments("## Comments\n\n\n\n## Related\n\n- [[x]]\n").expect("empty section"),
        vec![]
    );
}

#[test]
fn empty_body_is_tolerated_on_read_and_rejected_on_write() {
    let section = "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\n\n### comment-c2\n\nBob <bob@example.com>, 2026-08-06T18:18:00Z\n\nBody\n";
    let parsed = comments(section).expect("empty body tolerated on read");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].body, "");
    assert_eq!(parsed[1].body, "Body");

    assert_eq!(
        comment_add(section, "", ALICE, AT1, None),
        Err(CommentError::EmptyBody)
    );
    assert_eq!(
        comment_update(section, "c1", "   "),
        Err(CommentError::EmptyBody)
    );
    // The update path can repair the record: the new body is non-empty.
    let change = comment_update(section, "c1", "Fixed").expect("repair");
    assert_eq!(comments(&change.text).expect("parses")[0].body, "Fixed");
}

#[test]
fn empty_body_at_the_section_end_parses() {
    let section =
        "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\n\n";
    let parsed = comments(section).expect("parses");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].body, "");
}

#[test]
fn folded_v2_section_parses_and_the_wrapper_never_reaches_a_body() {
    let parsed = comments(FOLDED_V2).expect("parses");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].body, "First!");
    assert!(!parsed[0].body.contains("details"), "{:?}", parsed[0].body);
}

#[test]
fn folded_v2_section_normalises_on_the_next_write() {
    let change = comment_add(FOLDED_V2, "Second", BOB, AT2, None).expect("add");
    assert!(!change.text.contains("<details>"), "{}", change.text);
    let expected = format!(
        "## Comments\n\n{}",
        joined(&[
            element(3, "c1", ALICE, AT1, "First!"),
            element(3, "c2", BOB, AT2, "Second"),
        ])
    );
    assert_eq!(change.text, expected);
    assert_eq!(comments(&change.text).expect("parses").len(), 2);
}

#[test]
fn crlf_sections_parse_and_normalise_bodies() {
    let crlf = "## Comments\r\n\r\n### comment-c1\r\n\r\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\r\n\r\nBody line.\r\n\r\nSecond line.\r\n";
    let parsed = comments(crlf).expect("parses");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].body, "Body line.\n\nSecond line.");
    assert_eq!(parsed[0].author, ALICE);
}

#[test]
fn a_crlf_document_stays_crlf_through_a_write() {
    let crlf = "# Doc\r\n\r\n## Comments\r\n\r\n### comment-c1\r\n\r\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\r\n\r\nFirst\r\n";
    let change = comment_add(crlf, "Second", BOB, AT2, None).expect("add to a CRLF document");
    let stripped = change.text.replace("\r\n", "");
    assert!(
        !stripped.contains('\n'),
        "every line keeps the document's CRLF ending: {:?}",
        change.text
    );
    let parsed = comments(&change.text).expect("parses");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].body, "First");
    assert_eq!(parsed[1].body, "Second");
}

// ---------------------------------------------------------------------------
// Legacy fenced-YAML read tolerance (the window until the vault migration).
// ---------------------------------------------------------------------------

#[test]
fn legacy_v1_folded_section_still_parses() {
    let parsed = comments(LEGACY_V1).expect("legacy v1 parses");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].id, "c1");
    assert_eq!(
        parsed[0].author,
        "sabafshin <15659120+sabafshin@users.noreply.github.com>"
    );
    assert_eq!(parsed[0].at, "2026-10-09T23:57:31Z");
    assert_eq!(
        parsed[0].body,
        "**First dispatchable action.** With `code` and \"quotes\"."
    );
    assert_eq!(parsed[1].id, "c2");
    assert_eq!(parsed[1].body, "Line one.\n\nLine two.");
    assert_eq!(parsed[1].replies.len(), 1);
    assert_eq!(parsed[1].replies[0].id, "c2-r1");
    assert_eq!(parsed[1].replies[0].body, "Ack.");
}

#[test]
fn legacy_v1_section_normalises_to_v2_on_the_next_write() {
    let change = comment_add(LEGACY_V1, "New note", BOB, AT3, None).expect("add to legacy");
    assert_eq!(change.comment.id, "c3");
    assert!(!change.text.contains("```"), "{}", change.text);
    // The comment writer emits the logical body: the managed wrappers are
    // the fold layer's concern (re-applied on the full-document write).
    assert!(!change.text.contains("<details>"), "{}", change.text);
    assert!(
        change.text.contains("- 2026-09-12T19:25:24Z body: updated"),
        "the History entries stay: {}",
        change.text
    );
    assert!(change.text.contains("### comment-c3"), "{}", change.text);
    let parsed = comments(&change.text).expect("re-parses");
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[1].replies.len(), 1, "legacy reply survives");
    assert_eq!(
        parsed[0].body,
        "**First dispatchable action.** With `code` and \"quotes\"."
    );
}

#[test]
fn legacy_bare_section_still_writes() {
    let bare = "## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"Alice\"\n  at: \"2026-08-06T18:17:53Z\"\n  body: \"First!\"\n```\n";
    let change =
        comment_add(bare, "Second", BOB, AT2, None).expect("the bare legacy section writes");
    assert_eq!(change.comment.id, "c2");
    assert!(!change.text.contains("```"), "{}", change.text);
    assert_eq!(comments(&change.text).expect("parses").len(), 2);
}

/// The legacy write path still refuses content around the fenced block
/// that the reader does not consume — the add replaces the section, so
/// anything else would be dropped in silence.
const FOLDED_V1: &str = "<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"Alice\"\n  at: \"2026-08-06T18:17:53Z\"\n  body: \"First!\"\n```\n\n</details>\n";

#[test]
fn legacy_write_refuses_unmodelled_content_around_the_block() {
    let cases = [
        (
            "prose after the block",
            format!("{FOLDED_V1}\nProse after the block.\n"),
        ),
        (
            "prose before the fence",
            FOLDED_V1.replace(
                "## Comments\n\n",
                "## Comments\n\nA note before the fence.\n\n",
            ),
        ),
        (
            "stray summary",
            format!("{FOLDED_V1}\n<summary>keep me</summary>\n"),
        ),
        (
            "stray details pair",
            format!("{FOLDED_V1}\n<details>\n<summary>pair</summary>\n</details>\n"),
        ),
        (
            "second fence",
            format!("{FOLDED_V1}\n```\nsecond fence\n```\n"),
        ),
    ];
    for (name, body) in cases {
        let err = comment_add(&body, "Second", BOB, AT2, None)
            .expect_err("unmodelled section content is refused");
        assert!(
            matches!(err, CommentError::Malformed(_)),
            "{name}: the refusal is a malformed-section error: {err:?}"
        );
        assert!(
            err.to_string()
                .contains("accepts only its comment elements"),
            "{name}: the refusal names the rule: {err}"
        );
    }
}

// ---------------------------------------------------------------------------
// Malformed sections: rejected loudly with the line and the id.
// ---------------------------------------------------------------------------

#[test]
fn malformed_attribution_is_rejected_with_line_and_id() {
    let cases = [
        (
            "no valid RFC3339 suffix",
            "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>\n\nBody.\n",
            5,
        ),
        (
            "extra content after the timestamp",
            "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z, extra\n\nBody.\n",
            5,
        ),
        (
            "blank where the attribution line must be",
            "## Comments\n\n### comment-c1\n\n\nBody.\n",
            5,
        ),
    ];
    for (name, body, line) in cases {
        let err = comments(body).expect_err("malformed attribution rejected");
        assert!(matches!(err, CommentError::Malformed(_)), "{name}: {err:?}");
        let message = err.to_string();
        assert!(
            message.contains(&format!("line {line}")),
            "{name}: names the line: {message}"
        );
        assert!(
            message.contains("comment-c1"),
            "{name}: names the id: {message}"
        );
    }
}

#[test]
fn missing_structural_blanks_are_rejected() {
    let err = comments(
        "## Comments\n\n### comment-c1\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n",
    )
    .expect_err("no blank after the element heading");
    assert!(err.to_string().contains("comment-c1"), "{err}");

    let err = comments(
        "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\nBody.\n",
    )
    .expect_err("no blank after the attribution line");
    assert!(err.to_string().contains("comment-c1"), "{err}");
}

#[test]
fn prose_before_the_first_element_is_rejected() {
    let err = comments(
        "## Comments\n\nProse first.\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n",
    )
    .expect_err("rejected");
    assert!(err.to_string().contains("line 3"), "{err}");
}

#[test]
fn malformed_section_is_loud() {
    let body = "# T\n\n## Comments\n\nThis is prose, not a comment section.\n";
    let err = comments(body).expect_err("prose section must error");
    assert!(err.to_string().contains("malformed"), "{err}");
    assert!(matches!(
        comment_add(body, "x", ALICE, AT1, None),
        Err(CommentError::Malformed(_))
    ));
}

#[test]
fn reply_before_any_top_level_is_rejected() {
    let err = comments(
        "## Comments\n\n#### comment-x-r1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n",
    )
    .expect_err("rejected");
    let message = err.to_string();
    assert!(message.contains("line 3"), "{message}");
    assert!(message.contains("comment-x-r1"), "{message}");
}

#[test]
fn reply_with_a_mismatched_parent_is_rejected() {
    let section = format!(
        "## Comments\n\n{}",
        joined(&[
            element(3, "c1", ALICE, AT1, "Body"),
            element(4, "c2-r1", BOB, AT2, "Reply"),
        ])
    );
    let err = comments(&section).expect_err("rejected");
    let message = err.to_string();
    assert!(message.contains("comment-c2-r1"), "{message}");
    assert!(message.contains("c1"), "{message}");
}

#[test]
fn duplicate_element_ids_are_rejected() {
    let section = format!(
        "## Comments\n\n{}",
        joined(&[
            element(3, "c1", ALICE, AT1, "One"),
            element(3, "c1", BOB, AT2, "Two"),
        ])
    );
    let err = comments(&section).expect_err("rejected");
    let message = err.to_string();
    assert!(message.contains("c1"), "{message}");
    assert!(message.contains("line"), "{message}");
}

#[test]
fn a_missing_element_separator_is_rejected() {
    // The next element heading directly follows the body line.
    let section = format!(
        "## Comments\n\n{}{}",
        element(3, "c1", ALICE, AT1, "Body"),
        element(3, "c2", BOB, AT2, "Two"),
    );
    let err = comments(&section).expect_err("rejected");
    assert!(err.to_string().contains("c2"), "{err}");
}

// ---------------------------------------------------------------------------
// Body hazards and the write-time collision rejections.
// ---------------------------------------------------------------------------

#[test]
fn body_hazards_round_trip_and_never_split_the_section() {
    let hazard = "Fence:\n\n```rust\nfn main() {}\n```\n\nHeading:\n\n# Top\n\n## Sub\n\nDetails:\n\n<details>\n<summary>user block</summary>\n\ninside\n</details>\n\nInline `## Comments` mention and a `#### comment-c9` mention.";
    let body = comment_add("", hazard, ALICE, AT1, None)
        .expect("hazard body accepted")
        .text;
    let parsed = comments(&body).expect("parses");
    assert_eq!(parsed.len(), 1, "the hazards never split the section");
    assert_eq!(parsed[0].body, hazard);
    // A second element after the hazardous body keeps the section intact.
    let body = comment_add(&body, "Second", BOB, AT2, None)
        .expect("second")
        .text;
    let parsed = comments(&body).expect("parses");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].body, hazard);
}

#[test]
fn element_heading_lines_in_a_body_are_rejected_on_write() {
    let err = comment_add("", "Text\n### comment-c9\nmore", ALICE, AT1, None)
        .expect_err("element-heading body line rejected");
    assert!(matches!(err, CommentError::Malformed(_)), "{err:?}");
    assert!(err.to_string().contains("comment-c9"), "{err}");

    let err = comment_update(
        &comment_add("", "Original", ALICE, AT1, None)
            .expect("first")
            .text,
        "c1",
        "Text\n#### comment-c9-r1\nmore",
    )
    .expect_err("reply-heading body line rejected");
    assert!(matches!(err, CommentError::Malformed(_)), "{err:?}");
}

#[test]
fn managed_heading_lines_in_a_body_are_rejected_on_write() {
    for heading in ["## Comments", "## History", "## Related", "## Subtasks"] {
        let body = format!("Text\n{heading}\nmore");
        let err = comment_add("", &body, ALICE, AT1, None)
            .expect_err("managed-heading body line rejected");
        assert!(
            matches!(err, CommentError::Malformed(_)),
            "{heading}: {err:?}"
        );
        assert!(
            err.to_string()
                .contains(heading.trim_start_matches('#').trim()),
            "{heading}: names the heading: {err}"
        );
    }
    // Fenced or inline mentions are ordinary body content.
    let body = comment_add(
        "",
        "```\n## Comments\n```\n\nInline `## Comments` mention.",
        ALICE,
        AT1,
        None,
    )
    .expect("fenced and inline mentions are content")
    .text;
    assert_eq!(
        comments(&body).expect("parses")[0].body,
        "```\n## Comments\n```\n\nInline `## Comments` mention."
    );
}

#[test]
fn a_yaml_fence_inside_a_v2_body_is_content_not_a_legacy_block() {
    let body = comment_add("", "```yaml\nkey: value\n```", ALICE, AT1, None)
        .expect("a yaml fence in a body is content")
        .text;
    let parsed = comments(&body).expect("parses");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].body, "```yaml\nkey: value\n```");
    // A sibling write keeps the body and the section intact.
    let body = comment_add(&body, "Second", BOB, AT2, None)
        .expect("second")
        .text;
    assert_eq!(comments(&body).expect("parses").len(), 2);
}

#[test]
fn trailing_whitespace_only_lines_are_not_bodies() {
    // A whitespace-only line before the next element is the separator.
    let section = "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nBody.\n   \n### comment-c2\n\nBob <bob@example.com>, 2026-08-06T18:18:00Z\n\nTwo\n";
    let parsed = comments(section).expect("parses");
    assert_eq!(parsed[0].body, "Body.");
    assert_eq!(parsed[1].body, "Two");
}

// ---------------------------------------------------------------------------
// Managed-wrapper residue: the parse and the write work on the logical body.
// ---------------------------------------------------------------------------

/// A canonical folded section followed by hand-written prose: the prose is
/// absorbed into the last body (the accepted positional grammar), while the
/// wrapper's own `<details>`/`<summary>`/`</details>` lines must never reach
/// a body.
#[test]
fn a_folded_section_with_trailing_prose_never_absorbs_wrapper_lines() {
    let logical =
        "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nAAA\n";
    let folded = nask_core::fold::fold_managed_tail(logical);
    let with_prose = format!("{folded}\nPROSE-TAIL\n");
    let parsed = comments(&with_prose).expect("the wrapped section parses");
    assert_eq!(parsed.len(), 1, "{parsed:?}");
    assert_eq!(
        parsed[0].body, "AAA\n\nPROSE-TAIL",
        "the prose is absorbed verbatim; wrapper lines never are: {parsed:?}"
    );
}

/// The write side of the same shape: the next `comment_add` must produce the
/// section a caller-side unfold would produce — the absorbed prose lands in
/// the last pre-existing body exactly once, never in the newly added one.
#[test]
fn comment_add_after_wrapper_residue_does_not_duplicate_content() {
    let logical =
        "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nAAA\n";
    let folded = nask_core::fold::fold_managed_tail(logical);
    let with_prose = format!("{folded}\nPROSE-TAIL\n");
    let change = comment_add(&with_prose, "BBB", BOB, AT2, None).expect("add");
    let refolded = nask_core::fold::fold_managed_tail(&change.text);
    let parsed = comments(&refolded).expect("parses");
    assert_eq!(parsed.len(), 2, "{refolded:?}");
    assert_eq!(parsed[0].body, "AAA\n\nPROSE-TAIL", "{refolded:?}");
    assert_eq!(parsed[1].body, "BBB", "no duplication: {refolded:?}");
    assert_eq!(
        refolded.matches("PROSE-TAIL").count(),
        1,
        "the prose appears once: {refolded:?}"
    );
}

/// A byte-identical canonical re-render is a no-op: an update that repeats
/// the current body returns the document unchanged, so the caller records no
/// history entry and bumps no timestamp — on CRLF bytes exactly as on LF.
#[test]
fn an_identical_update_on_a_crlf_document_is_a_no_op() {
    let body = "# Doc\r\n\r\n## Comments\r\n\r\n### comment-c1\r\n\r\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\r\n\r\nbody one\r\n";
    let change = comment_update(body, "c1", "body one").expect("update");
    assert_eq!(
        change.text, body,
        "an identical update on CRLF bytes is byte-identical"
    );
    let folded = nask_core::fold::fold_managed_tail(body);
    let folded_change = comment_update(&folded, "c1", "body one").expect("update");
    assert_eq!(
        folded_change.text, folded,
        "the folded form stays byte-identical too"
    );
}

/// The tolerated empty-body record after the write path's trailing-newline
/// normalization: the region ends at the attribution line, and the fold
/// still counts one entry.
#[test]
fn an_empty_body_at_the_end_of_the_section_parses_on_read() {
    let section =
        "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n";
    let parsed = comments(section).expect("an empty body at EOF is tolerated on read");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].body, "");
    let folded = nask_core::fold::fold_managed_tail(section);
    assert!(folded.contains("Comments (1 entry)"), "{folded:?}");
}
