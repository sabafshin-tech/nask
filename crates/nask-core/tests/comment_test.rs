// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doc comment tests: threaded append-only `## Comments` fenced-YAML
//! section — parsing, top-level add, nested replies, id generation,
//! escaping round-trips, and loud errors on malformed sections.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::comment::{CommentError, comment_add, comments};

#[test]
fn comments_missing_section_is_empty() {
    assert_eq!(comments("# Only a title\n").expect("no section"), vec![]);
    assert_eq!(
        comments("## Overview\n\nBody.\n").expect("no comments"),
        vec![]
    );
}

#[test]
fn add_creates_section_and_assigns_sequential_ids() {
    let mut body = "# Doc\n\n## Details\n\nstuff\n".to_string();
    let change =
        comment_add(&body, "First!", "Alice", "2026-08-06T18:17:53Z", None).expect("first comment");
    assert_eq!(change.comment.id, "c1");
    assert_eq!(change.comment.author, "Alice");
    body = change.text;
    assert!(body.ends_with("## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"Alice\"\n  at: \"2026-08-06T18:17:53Z\"\n  body: \"First!\"\n```\n"), "{body}");

    let change =
        comment_add(&body, "Second", "Bob", "2026-08-06T18:18:00Z", None).expect("second comment");
    assert_eq!(change.comment.id, "c2");
    body = change.text;

    let parsed = comments(&body).expect("parses");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].id, "c1");
    assert_eq!(parsed[1].id, "c2");
    assert_eq!(parsed[0].body, "First!");
    assert_eq!(parsed[1].author, "Bob");
}

#[test]
fn reply_nests_under_parent_with_parent_prefixed_ids() {
    let mut body = String::new();
    body = comment_add(&body, "Question", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("first")
        .text;
    let change =
        comment_add(&body, "Answer", "Bob", "2026-08-06T18:18:00Z", Some("c1")).expect("reply");
    assert_eq!(change.comment.id, "c1-r1");
    body = change.text;

    let change = comment_add(
        &body,
        "Follow-up",
        "Alice",
        "2026-08-06T18:18:05Z",
        Some("c1"),
    )
    .expect("second reply");
    assert_eq!(change.comment.id, "c1-r2");
    body = change.text;

    let parsed = comments(&body).expect("parses");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].replies.len(), 2);
    assert_eq!(parsed[0].replies[0].id, "c1-r1");
    assert_eq!(parsed[0].replies[0].body, "Answer");
    assert_eq!(parsed[0].replies[1].id, "c1-r2");
}

#[test]
fn reply_to_missing_or_nested_reply_errors() {
    let body = comment_add("", "Alone", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("first")
        .text;
    assert!(matches!(
        comment_add(&body, "x", "Bob", "2026-08-06T18:18:00Z", Some("c9")),
        Err(CommentError::ReplyNotFound(_))
    ));
    // Replies nest one level deep; replying to a reply is rejected.
    let body = comment_add(&body, "Nested", "Bob", "2026-08-06T18:18:00Z", Some("c1"))
        .expect("reply")
        .text;
    assert!(matches!(
        comment_add(
            &body,
            "too deep",
            "Bob",
            "2026-08-06T18:19:00Z",
            Some("c1-r1")
        ),
        Err(CommentError::NestedReply(_))
    ));
}

#[test]
fn empty_body_errors() {
    assert!(matches!(
        comment_add("", "   ", "Alice", "2026-08-06T18:17:53Z", None),
        Err(CommentError::EmptyBody)
    ));
}

#[test]
fn add_to_existing_section_appends_in_place() {
    let body = "# T\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"Alice\"\n  at: \"2026-08-06T18:17:53Z\"\n  body: \"First\"\n```\n\n## Related\n\n- [[other-doc]]\n";
    let change =
        comment_add(body, "Second", "Bob", "2026-08-06T18:18:00Z", None).expect("append in place");
    assert_eq!(change.comment.id, "c2");
    // The Comments section keeps its position; Related stays after it.
    assert!(
        change.text.starts_with("# T\n\n## Comments"),
        "{}",
        change.text
    );
    let text = &change.text;
    assert!(text.contains("## Related"), "{text}");
    let parsed = comments(&change.text).expect("parses");
    assert_eq!(parsed.len(), 2);
}

#[test]
fn empty_section_is_replaced_with_canonical_block() {
    let body = "# T\n\n## Comments\n\n";
    let change = comment_add(body, "Kickoff", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("empty section accepted");
    assert_eq!(change.comment.id, "c1");
    let text = &change.text;
    assert!(text.contains("```yaml"), "{text}");
}

#[test]
fn malformed_section_is_loud() {
    let body = "# T\n\n## Comments\n\nThis is prose, not a yaml block.\n";
    let err = comments(body).expect_err("prose section must error");
    assert!(err.to_string().contains("malformed"), "{err}");
    assert!(matches!(
        comment_add(body, "x", "Alice", "2026-08-06T18:17:53Z", None),
        Err(CommentError::Malformed(_))
    ));
}

#[test]
fn render_parse_round_trips_quotes_slashes_and_newlines() {
    let mut body = String::new();
    let body_with_quotes = "He said \"hi\" — path is C:\\tmp\nsecond line";
    body = comment_add(
        &body,
        body_with_quotes,
        "A\"B\\C",
        "2026-08-06T18:17:53Z",
        None,
    )
    .expect("quoted body")
    .text;
    body = comment_add(
        &body,
        "reply with \"quotes\"",
        "Bob",
        "2026-08-06T18:18:00Z",
        Some("c1"),
    )
    .expect("quoted reply")
    .text;
    let parsed = comments(&body).expect("round-trip parses");
    assert_eq!(parsed[0].body, body_with_quotes);
    assert_eq!(parsed[0].author, "A\"B\\C");
    assert_eq!(parsed[0].replies[0].body, "reply with \"quotes\"");
}

#[test]
fn ids_skip_existing_values() {
    // A hand-written c3 forces the next id past it.
    let body = "# T\n\n## Comments\n\n```yaml\n- id: \"c3\"\n  author: \"Alice\"\n  at: \"2026-08-06T18:17:53Z\"\n  body: \"three\"\n```\n";
    let change = comment_add(body, "next", "Bob", "2026-08-06T18:18:00Z", None).expect("next id");
    assert_eq!(change.comment.id, "c4");
}

// ---------------------------------------------------------------------------
// The add replaces the whole `## Comments` section with the canonical
// block, so content the reader does not consume — prose after or before
// the fence, stray wrapper lines — must be refused loudly instead of
// being dropped in silence (the malformed-section contract).
// ---------------------------------------------------------------------------

/// The canonical folded comment section, as the write pipeline emits it.
const FOLDED_SECTION: &str = "# Doc\n\nBody.\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"Alice\"\n  at: \"2026-08-06T18:17:53Z\"\n  body: \"First!\"\n```\n\n</details>\n";

#[test]
fn add_refuses_unmodelled_comments_section_content() {
    let cases = [
        (
            "prose after the block",
            format!("{FOLDED_SECTION}\nProse after the block.\n"),
        ),
        (
            "prose before the fence",
            FOLDED_SECTION.replace(
                "## Comments\n\n",
                "## Comments\n\nA note before the fence.\n\n",
            ),
        ),
        (
            "stray summary",
            format!("{FOLDED_SECTION}\n<summary>keep me</summary>\n"),
        ),
        (
            "stray details pair",
            format!("{FOLDED_SECTION}\n<details>\n<summary>pair</summary>\n</details>\n"),
        ),
        (
            "second fence",
            format!("{FOLDED_SECTION}\n```\nsecond fence\n```\n"),
        ),
    ];
    for (name, body) in cases {
        let err = comment_add(&body, "Second", "Bob", "2026-08-06T18:18:00Z", None)
            .expect_err("unmodelled section content is refused");
        assert!(
            matches!(err, CommentError::Malformed(_)),
            "{name}: the refusal is a malformed-section error: {err:?}"
        );
        assert!(
            err.to_string()
                .contains("accepts only its fenced yaml block"),
            "{name}: the refusal names the rule: {err}"
        );
    }
}

#[test]
fn add_accepts_the_canonical_and_bare_section_shapes() {
    // The canonical folded section writes: the fold's own closer is the
    // block's wrapper, not unmodelled content.
    let change = comment_add(
        FOLDED_SECTION,
        "Second",
        "Bob",
        "2026-08-06T18:18:00Z",
        None,
    )
    .expect("the canonical folded section still writes");
    let parsed = comments(&change.text).expect("parses");
    assert_eq!(parsed.len(), 2, "both comments read back: {parsed:?}");

    // A bare (unfolded) section writes.
    let bare = "# Doc\n\nBody.\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"Alice\"\n  at: \"2026-08-06T18:17:53Z\"\n  body: \"First!\"\n```\n";
    let change = comment_add(bare, "Second", "Bob", "2026-08-06T18:18:00Z", None)
        .expect("the bare section still writes");
    assert_eq!(comments(&change.text).expect("parses").len(), 2);
}

#[test]
fn update_replaces_the_body_and_preserves_identity() {
    use nask_core::comment::comment_update;
    let body = comment_add("# Doc\n", "Original", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("first comment")
        .text;
    let body = comment_add(&body, "Reply", "Bob", "2026-08-06T18:18:00Z", Some("c1"))
        .expect("reply")
        .text;
    let change = comment_update(&body, "c1", "Revised").expect("update");
    assert_eq!(change.comment.id, "c1");
    assert_eq!(change.comment.author, "Alice", "author preserved");
    assert_eq!(
        change.comment.at, "2026-08-06T18:17:53Z",
        "timestamp preserved"
    );
    assert_eq!(change.comment.body, "Revised");
    let parsed = comments(&change.text).expect("parses");
    assert_eq!(parsed[0].body, "Revised");
    assert_eq!(parsed[0].replies.len(), 1, "replies survive the rewrite");

    // A reply updates by its own id.
    let change = comment_update(&body, "c1-r1", "Revised reply").expect("reply update");
    assert_eq!(change.comment.id, "c1-r1");
    assert_eq!(change.comment.body, "Revised reply");
    let parsed = comments(&change.text).expect("parses");
    assert_eq!(parsed[0].replies[0].body, "Revised reply");
}

#[test]
fn update_rejects_unknown_ids_and_empty_bodies() {
    use nask_core::comment::comment_update;
    let body = comment_add("# Doc\n", "Original", "Alice", "2026-08-06T18:17:53Z", None)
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
