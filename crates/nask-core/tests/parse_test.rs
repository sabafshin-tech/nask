// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Markdown + frontmatter parsing tests.
//!
//! Property guarantees under test:
//! - `Document::to_markdown()` round-trips the original text byte-for-byte.
//! - `set_frontmatter_key` / `remove_frontmatter_key` never touch body bytes.
//! - Every mutation output re-parses successfully.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::parse::{
    Document, FrontmatterLintKind, MarkdownLink, ParseError, Wikilink, extract_markdown_links,
    extract_wikilinks, frontmatter_lints, headings, merge_frontmatter_json, merge_frontmatter_keys,
    parse_frontmatter, parse_frontmatter_value, remove_frontmatter_key, render_frontmatter_value,
    section_by_path, set_frontmatter_key,
};
use proptest::prelude::*;
use serde_yaml::{Mapping, Value};

/// Fixed key set used by the proptest frontmatter fixtures.
const FIXTURE_KEYS: &[&str] = &["title", "status", "tags", "priority", "id"];

// ---------------------------------------------------------------------------
// Frontmatter parsing
// ---------------------------------------------------------------------------

#[test]
fn no_frontmatter_returns_none_and_whole_text_as_body() {
    let text = "Just a body\nwith lines\n";
    let (frontmatter, body) = parse_frontmatter(text).expect("plain text parses");
    assert!(frontmatter.is_none());
    assert_eq!(body, text);
}

#[test]
fn frontmatter_parses_basic_mapping() {
    let text = "---\ntitle: Hello\ntags:\n- a\n- b\n---\n\nBody\n";
    let (frontmatter, body) = parse_frontmatter(text).expect("frontmatter parses");
    let expected = serde_yaml::from_str::<Mapping>("title: Hello\ntags:\n- a\n- b\n").unwrap();
    assert_eq!(frontmatter, Some(expected));
    assert_eq!(body, "\nBody\n");
}

#[test]
fn empty_frontmatter_block_is_empty_mapping() {
    let text = "---\n---\nbody\n";
    let (frontmatter, body) = parse_frontmatter(text).expect("empty block parses");
    assert_eq!(frontmatter, Some(Mapping::new()));
    assert_eq!(body, "body\n");
}

#[test]
fn closing_delimiter_may_be_dots() {
    let text = "---\ntitle: X\n...\nbody\n";
    let (frontmatter, body) = parse_frontmatter(text).expect("dots closing parses");
    assert!(frontmatter.is_some());
    assert_eq!(body, "body\n");
}

#[test]
fn missing_closing_delimiter_errors() {
    let err = parse_frontmatter("---\ntitle: X\n\nbody\n").expect_err("must fail");
    assert!(matches!(err, ParseError::MissingFrontmatterDelimiter));
}

#[test]
fn invalid_yaml_errors() {
    let err = parse_frontmatter("---\ntitle: [unclosed\n---\nbody\n").expect_err("must fail");
    assert!(matches!(err, ParseError::InvalidYaml(_)));
}

#[test]
fn non_mapping_yaml_errors() {
    let err = parse_frontmatter("---\n- a\n- b\n---\nbody\n").expect_err("must fail");
    assert!(matches!(err, ParseError::InvalidYaml(_)));
}

#[test]
fn crlf_frontmatter_is_recognized() {
    let text = "---\r\ntitle: X\r\n---\r\nbody\r\n";
    let (frontmatter, body) = parse_frontmatter(text).expect("crlf parses");
    assert!(frontmatter.is_some());
    assert_eq!(body, "body\r\n");
}

#[test]
fn frontmatter_must_be_at_the_very_start() {
    let text = "\n---\ntitle: X\n---\nbody\n";
    let (frontmatter, body) = parse_frontmatter(text).expect("no frontmatter");
    assert!(frontmatter.is_none());
    assert_eq!(body, text);
}

#[test]
fn trailing_horizontal_rule_is_not_frontmatter() {
    let text = "text\n---\nmore\n";
    let (frontmatter, body) = parse_frontmatter(text).expect("no frontmatter");
    assert!(frontmatter.is_none());
    assert_eq!(body, text);
}

// ---------------------------------------------------------------------------
// Document-shape edges: BOM frontmatter, frontmatter-only docs, EOF
// without trailing newline
// ---------------------------------------------------------------------------

/// A leading UTF-8 BOM (U+FEFF) must not defeat frontmatter detection:
/// `\u{feff}---\n…` parses as frontmatter, and the BOM is preserved in the
/// raw frontmatter so the round-trip stays byte-stable. (Policy: on-parse
/// recognition + preservation — strip only in the write-canonical
/// re-serialize path, matching the MD071 "write canonical, read both"
/// precedent.)
#[test]
fn bom_prefixed_frontmatter_parses_and_roundtrips_byte_stable() {
    let text = "\u{feff}---\ntitle: Hello\n---\n\nBody\n";
    let doc = Document::parse(text).expect("BOM frontmatter parses");
    assert!(
        doc.frontmatter.is_some(),
        "BOM must not misclassify frontmatter as body"
    );
    assert_eq!(doc.body, "\nBody\n");
    assert_eq!(
        doc.to_markdown(),
        text,
        "byte-stable round-trip must preserve the BOM"
    );
}

/// BOM recognition must survive `parse_frontmatter`'s slice-based surface
/// too (not just `Document::parse`), with the body slice excluding the BOM.
#[test]
fn bom_prefixed_frontmatter_parse_frontmatter_slices_exclude_bom() {
    let text = "\u{feff}---\ntitle: Hello\n---\nbody\n";
    let (frontmatter, body) = parse_frontmatter(text).expect("BOM frontmatter parses");
    assert!(frontmatter.is_some());
    assert_eq!(body, "body\n");
}

/// A mutation that re-serializes the frontmatter mapping is write-canonical:
/// the BOM is dropped, the body bytes are preserved (MD071 precedent).
#[test]
fn bom_frontmatter_mutation_drops_bom_but_keeps_body() {
    let text = "\u{feff}---\ntitle: Hello\n---\nbody\n";
    let out = set_frontmatter_key(text, "status", "draft").expect("set succeeds");
    assert!(
        !out.starts_with('\u{feff}'),
        "write-canonical output must drop the BOM"
    );
    assert_eq!(
        out, "---\ntitle: \"Hello\"\nstatus: \"draft\"\n---\n\nbody\n",
        "canonical re-serialize (MD071 blank line) with body bytes preserved"
    );
}

/// A frontmatter-only document (frontmatter + zero body) parses to an empty
/// body and round-trips byte-stably.
#[test]
fn frontmatter_only_document_roundtrips_byte_stable() {
    let text = "---\ntitle: Hello\n---\n";
    let doc = Document::parse(text).expect("frontmatter-only parses");
    assert!(doc.frontmatter.is_some());
    assert_eq!(doc.body, "");
    assert_eq!(doc.to_markdown(), text, "byte-stable round-trip");
}

/// EOF without a trailing newline (closing `---` immediately followed by
/// end-of-input) parses deterministically to the same frontmatter + body.
#[test]
fn eof_without_trailing_newline_parses_deterministically() {
    let text = "---\ntitle: Hello\n---";
    let doc = Document::parse(text).expect("EOF-no-newline parses");
    assert!(doc.frontmatter.is_some());
    assert_eq!(doc.body, "");
    assert_eq!(
        doc.to_markdown(),
        text,
        "round-trip must reproduce the exact input"
    );

    let (frontmatter, body) = parse_frontmatter(text).expect("EOF-no-newline parses");
    assert!(frontmatter.is_some());
    assert_eq!(body, "");
}

/// EOF-no-newline with a body: the body must survive byte-identically.
#[test]
fn eof_without_trailing_newline_keeps_body_bytes() {
    let text = "---\ntitle: Hello\n---\nBody line";
    let doc = Document::parse(text).expect("EOF-no-newline parses");
    assert_eq!(doc.body, "Body line");
    assert_eq!(doc.to_markdown(), text);
}

// ---------------------------------------------------------------------------
// set_frontmatter_key
// ---------------------------------------------------------------------------

#[test]
fn set_new_key_appends_and_preserves_body_bytes() {
    let text = "---\ntitle: Hello\n---\n\nBody\nsecond line\n";
    let out = set_frontmatter_key(text, "status", "draft").expect("set succeeds");
    assert_eq!(
        out,
        "---\ntitle: \"Hello\"\nstatus: \"draft\"\n---\n\nBody\nsecond line\n"
    );
    let (frontmatter, body) = parse_frontmatter(&out).expect("output re-parses");
    let expected = serde_yaml::from_str::<Mapping>("title: Hello\nstatus: draft\n").unwrap();
    assert_eq!(frontmatter, Some(expected));
    assert_eq!(body, "\nBody\nsecond line\n");
}

#[test]
fn set_existing_key_replaces_in_place_keeping_order() {
    let text = "---\nb: 1\na: 2\nc: 3\n---\nBODY\n";
    let out = set_frontmatter_key(text, "a", 9).expect("set succeeds");
    // Re-serialization is canonical: one blank line after the fence.
    assert_eq!(out, "---\nb: 1\na: 9\nc: 3\n---\n\nBODY\n");
    let (_, body) = parse_frontmatter(&out).expect("output re-parses");
    assert_eq!(body, "\nBODY\n");
}

#[test]
fn set_key_without_frontmatter_inserts_block_at_top() {
    let text = "Body line one\nBody line two\n";
    let out = set_frontmatter_key(text, "title", "Doc").expect("set succeeds");
    assert_eq!(
        out,
        "---\ntitle: \"Doc\"\n---\n\nBody line one\nBody line two\n"
    );
    let (frontmatter, body) = parse_frontmatter(&out).expect("output re-parses");
    assert!(frontmatter.is_some());
    assert_eq!(body, format!("\n{text}"));
}

#[test]
fn set_same_value_is_a_no_op() {
    let text = "---\ntitle: Hello\n---\nBody\n";
    let out = set_frontmatter_key(text, "title", "Hello").expect("set succeeds");
    assert_eq!(out, text);
}

#[test]
fn set_supports_structured_values() {
    let text = "---\ntitle: Doc\n---\nBody\n";
    let out = set_frontmatter_key(
        text,
        "tags",
        Value::Sequence(vec![Value::from("x"), Value::from("y")]),
    )
    .expect("set succeeds");
    assert_eq!(
        out,
        "---\ntitle: \"Doc\"\ntags:\n- \"x\"\n- \"y\"\n---\n\nBody\n"
    );
}

#[test]
fn set_on_dots_closing_recanonicalizes_delimiters() {
    let text = "---\ntitle: A\n...\nBody\n";
    let out = set_frontmatter_key(text, "status", "ok").expect("set succeeds");
    assert_eq!(out, "---\ntitle: \"A\"\nstatus: \"ok\"\n---\n\nBody\n");
    let (_, body) = parse_frontmatter(&out).expect("output re-parses");
    assert_eq!(body, "\nBody\n");
}

// ---------------------------------------------------------------------------
// Canonical frontmatter shape: exactly one blank line between the
// closing fence and the body.
// ---------------------------------------------------------------------------

#[test]
fn set_key_normalizes_blank_line_after_frontmatter_fence() {
    // Input without a blank line after the fence: a mutation
    // re-serializes canonically, gaining exactly one blank line — which
    // the parsed body then carries (the serializer owns the blank).
    let text = "---\ntitle: Hello\n---\nBody\n";
    let out = set_frontmatter_key(text, "status", "draft").expect("set succeeds");
    assert_eq!(
        out,
        "---\ntitle: \"Hello\"\nstatus: \"draft\"\n---\n\nBody\n"
    );
    let (_, body) = parse_frontmatter(&out).expect("output re-parses");
    assert_eq!(body, "\nBody\n");
}

#[test]
fn set_key_on_canonical_doc_keeps_single_blank_not_double() {
    // Canonical input (one blank): the serializer owns the blank, so a
    // mutation must not double it.
    let text = "---\ntitle: Hello\n---\n\nBody\n";
    let out = set_frontmatter_key(text, "status", "draft").expect("set succeeds");
    assert_eq!(
        out,
        "---\ntitle: \"Hello\"\nstatus: \"draft\"\n---\n\nBody\n"
    );
}

#[test]
fn remove_key_normalizes_blank_line_after_frontmatter_fence() {
    let text = "---\ntitle: A\nstatus: ok\n---\nBody\n";
    let out = remove_frontmatter_key(text, "status").expect("remove succeeds");
    assert_eq!(out, "---\ntitle: \"A\"\n---\n\nBody\n");
}

// ---------------------------------------------------------------------------
// Canonical quoting: every string scalar renders double-quoted;
// numbers/bools/null keep their YAML type. Values are data — quoting is
// the serializer's job, never the author's.
// ---------------------------------------------------------------------------

#[test]
fn canonical_render_quotes_all_string_scalars_by_default() {
    let text = "---\ntitle: 'A: colon title'\ntype: doc\ncreated: 2026-08-01T10:00:00Z\ntags:\n- x\n- y\nnested:\n  inner: x\ncount: 3\nflag: true\n---\n\nbody\n";
    let out = set_frontmatter_key(text, "status", "draft").expect("set succeeds");
    assert_eq!(
        out,
        concat!(
            "---\n",
            "title: \"A: colon title\"\n",
            "type: \"doc\"\n",
            "created: \"2026-08-01T10:00:00Z\"\n",
            "tags:\n",
            "- \"x\"\n",
            "- \"y\"\n",
            "nested:\n",
            "  inner: \"x\"\n",
            "count: 3\n",
            "flag: true\n",
            "status: \"draft\"\n",
            "---\n\nbody\n",
        ),
        "string scalars quote; typed scalars stay bare"
    );
}

#[test]
fn canonical_render_quotes_on_a_fresh_frontmatter_block() {
    let out = set_frontmatter_key("Body\n", "title", "Doc").expect("set succeeds");
    assert_eq!(out, "---\ntitle: \"Doc\"\n---\n\nBody\n");
}

#[test]
fn canonical_render_quotes_list_items_and_nested_maps() {
    let text = "---\ntitle: T\n---\nbody\n";
    let rows = Value::Sequence(vec![
        Value::Mapping(Mapping::from_iter([
            (Value::String("a".into()), Value::String("x".into())),
            (Value::String("b".into()), Value::Number(1.into())),
        ])),
        Value::Mapping(Mapping::from_iter([(
            Value::String("c".into()),
            Value::Sequence(vec![Value::String("deep".into())]),
        )])),
    ]);
    let out = set_frontmatter_key(text, "rows", rows).expect("set succeeds");
    assert_eq!(
        out,
        concat!(
            "---\n",
            "title: \"T\"\n",
            "rows:\n",
            "- a: \"x\"\n",
            "  b: 1\n",
            "- c:\n",
            "  - \"deep\"\n",
            "---\n\nbody\n",
        )
    );
}

#[test]
fn canonical_render_escapes_special_strings() {
    let text = "---\ntitle: T\n---\nbody\n";
    let cases: &[(&str, &str, &str)] = &[
        ("colon", "a: b", "colon: \"a: b\""),
        ("hash", "# hash", "hash: \"# hash\""),
        ("quote", "al\"ready", "quote: \"al\\\"ready\""),
        ("backslash", "back\\slash", "backslash: \"back\\\\slash\""),
        ("newline", "line1\nline2", "newline: \"line1\\nline2\""),
        ("tab", "a\tb", "tab: \"a\\tb\""),
        ("ampersand", "a & b", "ampersand: \"a & b\""),
        ("star", "*star", "star: \"*star\""),
        ("dash", "- dash", "dash: \"- dash\""),
        ("at", "@at", "at: \"@at\""),
        ("brace", "{brace}", "brace: \"{brace}\""),
        ("unicode", "ünïcødé 日本語", "unicode: \"ünïcødé 日本語\""),
        ("empty", "", "empty: \"\""),
        ("bell", "\u{7}", "bell: \"\\x07\""),
        ("line-sep", "\u{2028}", "line-sep: \"\\u2028\""),
    ];
    for (key, value, expected_line) in cases {
        let out =
            set_frontmatter_key(text, key, Value::String((*value).into())).expect("set succeeds");
        assert!(
            out.contains(expected_line),
            "expected {expected_line:?} in:\n{out}"
        );
        let parsed = Document::parse(&out).expect("mutated output re-parses");
        assert_eq!(
            parsed
                .frontmatter
                .as_ref()
                .expect("frontmatter present")
                .get(Value::String((*key).to_string())),
            Some(&Value::String((*value).into())),
            "escaped value must round-trip for {key}"
        );
    }
}

#[test]
fn canonical_render_escapes_break_bearing_keys() {
    // A KEY carrying U+2028/U+2029 must ride the same escaped
    // double-quoted scalar the string values use: `serde_yaml`'s own
    // styling leaves the separators raw, and the YAML scanner reads them
    // as line breaks — the `key:` entry then fails to re-parse.
    let text = "---\ntitle: T\n---\nbody\n";
    let cases: &[(&str, &str)] = &[
        ("a\u{2028}b", "\"a\\u2028b\": \"v\""),
        ("a\u{2029}b", "\"a\\u2029b\": \"v\""),
    ];
    for (key, expected_line) in cases {
        let out = set_frontmatter_key(text, key, Value::String("v".into()))
            .unwrap_or_else(|error| panic!("key {key:?} must render parseably: {error}"));
        assert!(
            out.contains(expected_line),
            "expected {expected_line:?} in:\n{out}"
        );
        let parsed = Document::parse(&out).expect("mutated output re-parses");
        assert_eq!(
            parsed
                .frontmatter
                .as_ref()
                .expect("frontmatter present")
                .get(Value::String((*key).to_string())),
            Some(&Value::String("v".into())),
            "escaped key must round-trip for {key:?}"
        );
    }
}

#[test]
fn canonical_render_never_double_quotes_on_rewrite() {
    let text = "---\ntitle: 'A: colon title'\n---\nbody\n";
    let once = set_frontmatter_key(text, "status", "draft").expect("set succeeds");
    let twice = set_frontmatter_key(&once, "state", "open").expect("second set succeeds");
    assert_eq!(
        twice,
        concat!(
            "---\n",
            "title: \"A: colon title\"\n",
            "status: \"draft\"\n",
            "state: \"open\"\n",
            "---\n\nbody\n",
        ),
        "a re-render must not accumulate quoting"
    );
}

#[test]
fn canonical_render_is_a_fixed_point_of_parse() {
    // render(parse(render(x))) == render(x): drop a key and set it back;
    // the bytes must land on the exact same canonical form.
    let text = "---\ntitle: 'A: colon title'\ncreated: 2026-08-01T10:00:00Z\n---\nbody\n";
    let canonical = set_frontmatter_key(text, "status", "draft").expect("set succeeds");
    let without = remove_frontmatter_key(&canonical, "status").expect("remove succeeds");
    let back = set_frontmatter_key(&without, "status", "draft").expect("set succeeds");
    assert_eq!(back, canonical, "canonical render must be a fixed point");
}

#[test]
fn complex_key_frontmatter_refuses_a_lossy_rerewrite() {
    // A hand-written complex (mapping) key cannot ride the canonical
    // render: the rendered entry re-parses to a DIFFERENT mapping, so any
    // re-render of the frontmatter is refused loudly instead of silently
    // restructuring the entry — a lossy render is data loss even when the
    // text still parses.
    let text = "---\nid: \"x\"\n? [a, b]: \"v\"\n---\n\nbody\n";
    for (label, error) in [
        (
            "set",
            set_frontmatter_key(text, "updated", "t").expect_err("a lossy set is refused"),
        ),
        (
            "remove",
            remove_frontmatter_key(text, "id").expect_err("a lossy remove is refused"),
        ),
    ] {
        assert!(
            matches!(error, ParseError::EditFailed { .. }),
            "{label}: the refusal is a loud edit failure: {error:?}"
        );
    }
    let merge_keys: Mapping = serde_yaml::from_str("zz: 1\n").unwrap();
    let merge_error =
        merge_frontmatter_keys(text, &merge_keys).expect_err("a lossy merge is refused");
    assert!(
        matches!(merge_error, ParseError::EditFailed { .. }),
        "merge: {merge_error:?}"
    );

    // Control: scalar keys — string and non-string — render faithfully
    // and keep working.
    let plain = "---\nid: \"x\"\n3: \"v\"\n---\n\nbody\n";
    let out = set_frontmatter_key(plain, "updated", "t").expect("scalar keys render faithfully");
    let (frontmatter, _) = parse_frontmatter(&out).expect("the output parses");
    let expected: Mapping = serde_yaml::from_str("id: x\n3: v\nupdated: t\n").unwrap();
    assert_eq!(frontmatter, Some(expected));
}

// ---------------------------------------------------------------------------
// remove_frontmatter_key
// ---------------------------------------------------------------------------

#[test]
fn remove_key_keeps_other_keys_and_body() {
    let text = "---\ntitle: A\nstatus: ok\ntags: [x]\n---\n\nBody\n";
    let out = remove_frontmatter_key(text, "status").expect("remove succeeds");
    // Remaining mapping is re-serialized canonically (flow-style tags becomes
    // block-style); the body is untouched.
    assert_eq!(out, "---\ntitle: \"A\"\ntags:\n- \"x\"\n---\n\nBody\n");
    let (frontmatter, body) = parse_frontmatter(&out).expect("output re-parses");
    let expected = serde_yaml::from_str::<Mapping>("title: A\ntags: [x]\n").unwrap();
    assert_eq!(frontmatter, Some(expected));
    assert_eq!(body, "\nBody\n");
}

#[test]
fn remove_missing_key_is_a_no_op() {
    let text = "---\ntitle: A\n---\nBody\n";
    let out = remove_frontmatter_key(text, "nope").expect("remove succeeds");
    assert_eq!(out, text);
}

#[test]
fn remove_key_without_frontmatter_is_a_no_op() {
    let text = "Body\n";
    let out = remove_frontmatter_key(text, "title").expect("remove succeeds");
    assert_eq!(out, text);
}

#[test]
fn remove_last_key_drops_the_frontmatter_block() {
    let text = "---\ntitle: A\n---\nBody\n";
    let out = remove_frontmatter_key(text, "title").expect("remove succeeds");
    assert_eq!(out, "Body\n");
    let (frontmatter, body) = parse_frontmatter(&out).expect("output re-parses");
    assert!(frontmatter.is_none());
    assert_eq!(body, "Body\n");
}

#[test]
fn remove_last_key_drops_block_with_dots_closing() {
    let text = "---\ntitle: A\n...\nBody\n";
    let out = remove_frontmatter_key(text, "title").expect("remove succeeds");
    assert_eq!(out, "Body\n");
}

// ---------------------------------------------------------------------------
// Document
// ---------------------------------------------------------------------------

#[test]
fn document_roundtrip_is_byte_stable_without_frontmatter() {
    let text = "# Heading\n\nBody text\n";
    let doc = Document::parse(text).expect("parses");
    assert!(doc.frontmatter.is_none());
    assert_eq!(doc.body, text);
    assert_eq!(doc.to_markdown(), text);
}

#[test]
fn document_roundtrip_is_byte_stable_with_frontmatter() {
    let text = "---\ntitle: Doc\n---\n\n# Heading\n\nBody\n";
    let doc = Document::parse(text).expect("parses");
    assert!(doc.frontmatter.is_some());
    assert_eq!(doc.to_markdown(), text);
}

#[test]
fn document_roundtrip_is_byte_stable_for_weird_yaml() {
    let text = concat!(
        "---\n",
        "title: \"quoted\"\n",
        "list:\n",
        "- 1\n",
        "- 2\n",
        "nested:\n",
        "  a: 1\n",
        "desc: |-\n",
        "  line one\n",
        "  line two\n",
        "---\n",
        "\nBody\n",
    );
    let doc = Document::parse(text).expect("parses");
    assert_eq!(doc.to_markdown(), text);
}

#[test]
fn document_roundtrip_is_byte_stable_for_crlf() {
    let text = "---\r\ntitle: X\r\n---\r\nbody\r\n";
    let doc = Document::parse(text).expect("parses");
    assert_eq!(doc.to_markdown(), text);
}

#[test]
fn document_parse_file_reads_and_roundtrips() {
    let path =
        nask_core::test_support::scratch_path(format!("nask-parse-test-{}.md", std::process::id()));
    let text = "---\ntitle: File\n---\nBody\n";
    fs::write(&path, text).expect("write temp file");
    let doc = Document::parse_file(&path).expect("parse file");
    assert_eq!(doc.to_markdown(), text);
    fs::remove_file(&path).ok();
}

#[test]
fn document_parse_file_missing_errors_with_io() {
    let path = nask_core::test_support::scratch_path(format!(
        "nask-parse-missing-{}.md",
        std::process::id()
    ));
    let err = Document::parse_file(&path).expect_err("missing file must fail");
    assert!(matches!(err, ParseError::Io(_)));
}

// ---------------------------------------------------------------------------
// Headings
// ---------------------------------------------------------------------------

/// Body whose byte layout is used by the range assertions below:
///
/// ```text
/// 0  "# Section One\n"        (14 bytes)
/// 14 "\n"                     (1 byte)
/// 15 "content one\n"          (12 bytes)
/// 27 "\n"                     (1 byte)
/// 28 "## Sub\n"               (7 bytes)
/// 35 "\n"                     (1 byte)
/// 36 "content two\n"          (12 bytes)
/// 48 "\n"                     (1 byte)
/// 49 "# Section Two\n"        (14 bytes) — body len 63
/// ```
const NESTED_BODY: &str =
    "# Section One\n\ncontent one\n\n## Sub\n\ncontent two\n\n# Section Two\n";

#[test]
fn headings_builds_nested_tree() {
    let tree = headings(NESTED_BODY);
    assert_eq!(tree.len(), 2);
    let one = &tree[0];
    assert_eq!(one.level, 1);
    assert_eq!(one.title, "Section One");
    assert_eq!(one.start, 0);
    assert_eq!(one.end, 49);
    assert_eq!(one.children.len(), 1);
    let sub = &one.children[0];
    assert_eq!(sub.level, 2);
    assert_eq!(sub.title, "Sub");
    assert_eq!(sub.start, 28);
    assert_eq!(sub.end, 49);
    assert_eq!(sub.children, [] as [nask_core::parse::Heading; 0]);
    let two = &tree[1];
    assert_eq!(two.title, "Section Two");
    assert_eq!(two.start, 49);
    assert_eq!(two.end, NESTED_BODY.len());
}

#[test]
fn heading_title_strips_inline_markup() {
    let body = "# **Bold** and `code`\n";
    let tree = headings(body);
    assert_eq!(tree.len(), 1);
    assert_eq!(tree[0].title, "Bold and code");
}

#[test]
fn headings_ignores_markers_inside_fenced_code() {
    let body = "```rust\n# Not a heading\n```\n\n# Real\n";
    let tree = headings(body);
    assert_eq!(tree.len(), 1);
    assert_eq!(tree[0].title, "Real");
}

#[test]
fn headings_empty_body_returns_empty() {
    assert_eq!(headings(""), [] as [nask_core::parse::Heading; 0]);
    assert_eq!(headings("\n\n"), [] as [nask_core::parse::Heading; 0]);
}

#[test]
fn section_by_path_finds_nested_section_range() {
    let nested = section_by_path(NESTED_BODY, &["Section One", "Sub"]).expect("path exists");
    assert_eq!(nested, (28, 49));
    let top = section_by_path(NESTED_BODY, &["Section One"]).expect("path exists");
    assert_eq!(top, (0, 49));
    let two = section_by_path(NESTED_BODY, &["Section Two"]).expect("path exists");
    assert_eq!(two, (49, NESTED_BODY.len()));
}

#[test]
fn section_by_path_missing_segments_return_none() {
    let body = "# Section One\n\n## Sub\n\n";
    assert!(section_by_path(body, &["Nope"]).is_none());
    assert!(section_by_path(body, &["Section One", "Nope"]).is_none());
    // "Sub" IS addressable without its root (the doc-root-relative
    // fallback), so only a genuinely unknown second segment misses.
    assert!(section_by_path(body, &["Sub", "Nope"]).is_none());
}

#[test]
fn section_by_path_uses_byte_offsets_with_unicode() {
    // "# 日本語\n" is 12 bytes: 1 + 1 + 9 (3 chars × 3 bytes) + 1.
    let body = "# 日本語\n\n## サブ\n\n本文\n";
    let tree = headings(body);
    assert_eq!(tree[0].title, "日本語");
    assert_eq!(tree[0].start, 0);
    // The h2 "サブ" is a child, so the h1 section runs to the end of the body;
    // its heading line starts 13 bytes in (12 + the blank line).
    assert_eq!(tree[0].end, body.len());
    let range = section_by_path(body, &["日本語", "サブ"]).expect("path exists");
    assert_eq!(range, (13, body.len()));
}

// ---------------------------------------------------------------------------
// Wikilinks
// ---------------------------------------------------------------------------

#[test]
fn wikilinks_plain_and_offsets() {
    let body = "see [[alpha]] here\n";
    let links = extract_wikilinks(body);
    assert_eq!(
        links,
        vec![Wikilink {
            target: "alpha".into(),
            alias: None,
            start: 4,
            end: 13,
        }]
    );
}

#[test]
fn wikilinks_with_alias() {
    // "[[beta|the beta]]" is 17 bytes: 2 + 13 + 2.
    let body = "[[beta|the beta]]\n";
    let links = extract_wikilinks(body);
    assert_eq!(
        links,
        vec![Wikilink {
            target: "beta".into(),
            alias: Some("the beta".into()),
            start: 0,
            end: 17,
        }]
    );
}

#[test]
fn wikilinks_multiple() {
    let body = "see [[alpha]] and [[beta|the beta]] here\nand [[gamma]]\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 3);
    assert_eq!(links[0].target, "alpha");
    assert_eq!(links[1].target, "beta");
    assert_eq!(links[1].alias.as_deref(), Some("the beta"));
    // 4 + 9 + 5 + 17 + 10 = 45 bytes before "[[gamma]]".
    assert_eq!(links[2].target, "gamma");
    assert_eq!(links[2].start, 45);
    assert_eq!(links[2].end, 54);
}

#[test]
fn wikilinks_escaped_are_skipped() {
    let body = r"escaped \[[foo]] stays";
    assert_eq!(
        extract_wikilinks(body),
        [] as [nask_core::graph::Wikilink; 0]
    );
}

#[test]
fn wikilinks_double_backslash_is_not_escaped() {
    let body = r"\\[[foo]]";
    let links = extract_wikilinks(body);
    assert_eq!(
        links,
        vec![Wikilink {
            target: "foo".into(),
            alias: None,
            start: 2,
            end: 9,
        }]
    );
}

#[test]
fn wikilinks_unclosed_are_skipped() {
    let body = "[[open and no close\n";
    assert_eq!(
        extract_wikilinks(body),
        [] as [nask_core::graph::Wikilink; 0]
    );
}

#[test]
fn wikilinks_none() {
    assert_eq!(
        extract_wikilinks("no links at all\n"),
        [] as [nask_core::graph::Wikilink; 0]
    );
    assert_eq!(extract_wikilinks(""), [] as [nask_core::graph::Wikilink; 0]);
}

// ---------------------------------------------------------------------------
// Code-block filtering
// ---------------------------------------------------------------------------

#[test]
fn wikilinks_inside_html_comments_not_extracted() {
    // Placeholder lines commented out (e.g. template `## Related`
    // skeletons) are not real links — commented-out targets must not
    // trip WIKILINK/RELTARGET lints.
    let body = "real [[keep]] here\n\n<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->\n\nafter [[keep2]]\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].target, "keep");
    assert_eq!(links[1].target, "keep2");
}

#[test]
fn wikilinks_inside_multiline_html_comment_not_extracted() {
    let body = "<!--\n- Related docs: [[nope]]\n- More [[nope2]]\n-->\n\n[[real]]\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, "real");
}

#[test]
fn wikilinks_inside_fenced_code_block_not_extracted() {
    let body = "real [[keep]] here\n\n```\n[[fake]]\n```\n\nmore [[keep2]]\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].target, "keep");
    assert_eq!(links[1].target, "keep2");
}

#[test]
fn wikilinks_inside_indented_code_block_not_extracted() {
    let body = "real [[keep]] here\n\n    [[fake1]]\n    [[fake2]]\n\nafter [[keep2]]\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].target, "keep");
    assert_eq!(links[1].target, "keep2");
}

#[test]
fn wikilinks_inside_inline_code_spans_not_extracted() {
    // Backticked examples quote link syntax; they render as code, not as
    // links, so extraction must not report them.
    let body = "real [[keep]] here, `[[fake]]` in backticks, and `[[fake2|alias]]` too\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, "keep");
}

#[test]
fn wikilinks_inside_multibacktick_code_spans_not_extracted() {
    // A double-backtick span may itself contain single backticks; the whole
    // span is code (CommonMark), so the nested example is not extracted.
    let body = "``code with `[[fake]]` inside`` and [[keep]]\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, "keep");
}

#[test]
fn escaped_backticks_do_not_open_a_code_span() {
    // `\`` is a literal backtick, not a code-span delimiter: the wikilink
    // between the two escaped backticks is real text and stays extracted.
    let body = r"\`[[real]]\`";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, "real");
}

#[test]
fn markdown_links_inside_inline_code_spans_not_extracted() {
    // The same masking contract for standard markdown links.
    let body = "real [keep](docs/a.md), `[fake](docs/b.md)` and `[fake2](docs/c.md)`\n";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].uri, "docs/a.md");
}

#[test]
fn markdown_links_inside_multibacktick_code_spans_not_extracted() {
    let body = "``[fake](docs/b.md)`` and [keep](docs/a.md)\n";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].uri, "docs/a.md");
}

#[test]
fn markdown_link_code_span_label_is_read_unmasked() {
    // The code-span mask governs WHICH links are extracted (a link quoted
    // inside a code span is not a link); it must not blank the label of a
    // link that WAS found — the label is read from the unmasked source
    // span, or the listing and re-render surfaces lose it.
    let body = "| [`docs/sub/target.md`](docs/sub/target.md) and [plain](docs/sub/target.md) |\n";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 2, "{links:?}");
    assert_eq!(links[0].label, "`docs/sub/target.md`");
    assert_eq!(links[0].uri, "docs/sub/target.md");
    assert_eq!(links[1].label, "plain");
    assert_eq!(links[1].uri, "docs/sub/target.md");

    // A mixed label keeps its code span in place.
    let links = extract_markdown_links("[See `gh` docs](docs/a.md)\n");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].label, "See `gh` docs");
}

#[test]
fn wikilink_code_span_alias_and_target_are_read_unmasked() {
    // The code-span mask governs WHICH wikilinks are extracted (a link
    // quoted inside a code span is not a link); it must not blank the
    // alias or target of a link that WAS found — both are read from the
    // unmasked source span, or the listing and re-render surfaces lose
    // them.
    let links = extract_wikilinks("[[target|`alias`]]\n");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].target, "target");
    assert_eq!(links[0].alias.as_deref(), Some("`alias`"));

    // A code-span target is a target like any other — extracted, not
    // dropped.
    let links = extract_wikilinks("[[`target`]]\n");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].target, "`target`");
    assert_eq!(links[0].alias, None);
}

#[test]
fn wikilink_alias_separator_is_the_first_unmasked_pipe() {
    // The masked scan decides WHERE the target ends and the alias begins:
    // a `|` inside a code span is content, not a separator. The field
    // bytes then come from the unmasked source span.
    let links = extract_wikilinks("[[`a|b`|alias]]\n");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].target, "`a|b`");
    assert_eq!(links[0].alias.as_deref(), Some("alias"));

    let links = extract_wikilinks("[[target|`a|b`]]\n");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].target, "target");
    assert_eq!(links[0].alias.as_deref(), Some("`a|b`"));
}

#[test]
fn inline_code_comment_opener_does_not_mask_later_links() {
    // A literal `<!--` inside an inline code span must not
    // start an HTML-comment mask that swallows the rest of the file. The
    // inline span is masked (as code) before the comment stripper runs.
    let body = "The marker `<!--` is quoted, then [[real]] follows\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, "real");

    let body = "The marker `<!--` is quoted, then [real](docs/a.md) follows\n";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].uri, "docs/a.md");
}

#[test]
fn unclosed_inline_comment_opener_is_literal_text() {
    // An unclosed `<!--` in prose is literal text under CommonMark §6.6 —
    // a comment needs its closer in the same block — so later links stay
    // extractable.
    let body = "stray marker <!-- in prose, then [[real-after]]\n\n[[keep-two]]\n";
    let targets: Vec<String> = extract_wikilinks(body)
        .into_iter()
        .map(|link| link.target)
        .collect();
    assert_eq!(targets, ["real-after", "keep-two"]);

    let body = "stray marker <!-- in prose, then [real](docs/a.md) after\n";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].uri, "docs/a.md");
}

#[test]
fn inline_comment_closed_in_same_paragraph_is_masked() {
    // A recognized inline comment (opener + closer in the same block)
    // still hides its contents (§6.6).
    let body = "text <!-- [[hidden]] --> and [[real]]\n";
    let targets: Vec<String> = extract_wikilinks(body)
        .into_iter()
        .map(|link| link.target)
        .collect();
    assert_eq!(targets, ["real"]);
}

#[test]
fn inline_comment_opener_crossing_a_blank_line_is_literal() {
    // Block structure takes precedence: the comment needs both opener
    // and closer in the SAME block, so an opener in one paragraph whose
    // `-->` sits in a later block is literal text.
    let body = "text <!-- [[real-after]]\n\nlater --> more\n";
    let targets: Vec<String> = extract_wikilinks(body)
        .into_iter()
        .map(|link| link.target)
        .collect();
    assert_eq!(targets, ["real-after"]);
}

#[test]
fn interrupted_paragraph_comment_opener_is_literal() {
    // A block construct interrupts the paragraph, so the opener's block
    // ends before the later `-->`; nothing is a comment and the link
    // between them stays real.
    let body = "text <!-- [[real]]\n- li\nmore -->\n";
    let targets: Vec<String> = extract_wikilinks(body)
        .into_iter()
        .map(|link| link.target)
        .collect();
    assert_eq!(targets, ["real"]);
}

#[test]
fn unclosed_block_comment_masks_to_eof() {
    // A comment that OPENS an HTML block (line start, up to three spaces
    // of indentation) is a CommonMark type-2 block: with no closer it
    // runs to the end of the document — masking to EOF is the SPEC rule
    // here, not a bug.
    let body = "<!-- [[hidden]]\n\n[[also-hidden]]\n";
    assert_eq!(
        extract_wikilinks(body),
        [] as [nask_core::graph::Wikilink; 0]
    );
}

#[test]
fn block_comment_masks_through_its_closing_line() {
    // Type-2 blocks end with the line CONTAINING `-->`, so trailing text
    // on that line is raw HTML too — it renders literally, not as a
    // link.
    let body = "<!-- x --> [[hidden]]\n\n[[real]]\n";
    let targets: Vec<String> = extract_wikilinks(body)
        .into_iter()
        .map(|link| link.target)
        .collect();
    assert_eq!(targets, ["real"]);
}

#[test]
fn same_line_html_block_inner_comment_is_masked() {
    // A comment nested in an HTML block that opened with a tag is still
    // a comment, bounded by the event slice rather than running
    // anywhere-to-EOF.
    let body = "<div><!-- [[hidden]] --></div>\n\n[[real]]\n";
    let targets: Vec<String> = extract_wikilinks(body)
        .into_iter()
        .map(|link| link.target)
        .collect();
    assert_eq!(targets, ["real"]);
}

#[test]
fn inline_code_links_after_fenced_code_still_resolve() {
    // Mixed code forms in one body: fenced and inline spans are both code;
    // surrounding real links stay extracted with valid original offsets.
    let body = "```\n[[fenced]]\n```\n`[[inline]]` and [[real]]\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, "real");
    assert_eq!(&body[links[0].start..links[0].end], "[[real]]");
}

#[test]
fn links_in_frontmatter_values_not_extracted() {
    // Frontmatter values are metadata, not rendered links — a `title:` or
    // `description:` that describes wikilink syntax must not be extracted
    // (the lint rule and the graph both scan bodies).
    let doc = "---\ntitle: \"Uses [[wikilink]] syntax\"\ndescription: \"see [x](docs/y.md) and [[id:]]\"\n---\n\n# Body\n\n[[real]] and [real2](docs/a.md)\n";
    let links = extract_wikilinks(doc);
    assert_eq!(links.len(), 1, "only the body wikilink: {links:?}");
    assert_eq!(links[0].target, "real");
    let links = extract_markdown_links(doc);
    assert_eq!(links.len(), 1, "only the body markdown link: {links:?}");
    assert_eq!(links[0].uri, "docs/a.md");
}

#[test]
fn links_after_malformed_frontmatter_still_extracted() {
    // An unterminated leading `---` block is malformed frontmatter; the
    // masker must not swallow the rest of the document (the parser
    // reports the malformed block separately).
    let body = "---\ntitle: broken\n\n[[real]]\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, "real");
}

#[test]
fn markdown_links_inside_fenced_code_block_not_extracted() {
    let body =
        "real [keep](docs/a.md) here\n\n```\n[fake](docs/b.md)\n```\n\nmore [keep2](docs/c.md)\n";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].uri, "docs/a.md");
    assert_eq!(links[1].uri, "docs/c.md");
}

#[test]
fn markdown_links_inside_indented_code_block_not_extracted() {
    let body = "real [keep](docs/a.md)\n\n    [fake](docs/b.md)\n\nafter [keep2](docs/c.md)\n";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].uri, "docs/a.md");
    assert_eq!(links[1].uri, "docs/c.md");
}

#[test]
fn byte_offsets_preserved_after_code_block_stripping() {
    // The byte offsets of real links must be valid for the *original* body.
    let body = "```\n[[fake]]\n```\n[[real]]\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, "real");
    // "[[real]]" starts right after the "```\n" on line 4.
    let real_start = body.find("[[real]]").unwrap();
    assert_eq!(links[0].start, real_start);
    assert_eq!(&body[links[0].start..links[0].end], "[[real]]");
}

// ---------------------------------------------------------------------------
// Markdown links
// ---------------------------------------------------------------------------

#[test]
fn markdown_links_inside_html_comments_not_extracted() {
    // Commented-out placeholder links (template `## Related` skeletons)
    // must not trip RELTARGET lint.
    let body = "real [keep](docs/a.md) here\n\n<!-- - Related docs: [<related doc>](docs/<related-doc-slug>.md) -->\n\nafter [keep2](docs/c.md)\n";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].uri, "docs/a.md");
    assert_eq!(links[1].uri, "docs/c.md");
}

#[test]
fn markdown_links_inside_multiline_html_comment_not_extracted() {
    let body = "<!--\n- Related docs: [<x>](docs/<x-slug>.md)\n- [<y>](docs/<y-slug>.md)\n-->\n\n[real](docs/z.md)\n";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].uri, "docs/z.md");
}

#[test]
fn links_after_unclosed_html_comment_masked_to_eof() {
    // An unclosed comment span runs to the end of the body: everything
    // after `<!--` is masked (newlines kept for line numbers), so no
    // trailing placeholder can trip WIKILINK/RELTARGET.
    let body = "real [[keep]] [keep](docs/keep.md) here\n\n<!-- - Related: [[PREFIX-xxxx]]\n[[nope]] [no](docs/nope.md)\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, "keep");
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].uri, "docs/keep.md");
}

#[test]
fn nested_html_comment_openers_are_content_not_new_comments() {
    // A `<!--` inside an open comment is content, not a new comment:
    // the span ends at the FIRST `-->`.
    let body = "<!-- outer [[a]] <!-- inner [[b]] -->\n[[real]] after\n";
    let links = extract_wikilinks(body);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, "real");
}

#[test]
fn markdown_links_plain_and_offsets() {
    let body = "see [alpha](docs/a.md) here\n";
    let links = extract_markdown_links(body);
    assert_eq!(
        links,
        vec![MarkdownLink {
            label: "alpha".into(),
            uri: "docs/a.md".into(),
            start: 4,
            end: 22,
        }]
    );
}

#[test]
fn markdown_links_multiple_and_inline() {
    let body = "text [a](docs/a.md) and [b](https://x.y) more\n";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].label, "a");
    assert_eq!(links[0].uri, "docs/a.md");
    assert_eq!(links[1].label, "b");
    assert_eq!(links[1].uri, "https://x.y");
    // "text " (5) + "[a](docs/a.md)" (14: 1+1+1+1+9+1) + " and " (5) = 24
    // bytes before the second link's `[`.
    assert_eq!(links[1].start, 24);
}

#[test]
fn markdown_links_title_and_angle_brackets_are_stripped() {
    assert_eq!(
        extract_markdown_links("[x](docs/a.md \"the doc\")"),
        vec![MarkdownLink {
            label: "x".into(),
            uri: "docs/a.md".into(),
            start: 0,
            end: 24,
        }]
    );
    assert_eq!(
        extract_markdown_links("[x](<docs/a.md>)"),
        vec![MarkdownLink {
            label: "x".into(),
            uri: "docs/a.md".into(),
            start: 0,
            end: 16,
        }]
    );
}

#[test]
fn markdown_links_balanced_parens_in_uri() {
    let body = "[wiki](https://en.wikipedia.org/wiki/Unix_(operating_system))\n";
    let links = extract_markdown_links(body);
    assert_eq!(links.len(), 1);
    assert_eq!(
        links[0].uri,
        "https://en.wikipedia.org/wiki/Unix_(operating_system)"
    );
}

#[test]
fn markdown_links_skip_images_wikilinks_and_escaped() {
    assert_eq!(
        extract_markdown_links("![img](docs/pic.png)\n"),
        [] as [nask_core::graph::MarkdownLink; 0]
    );
    assert_eq!(
        extract_markdown_links("[[foo]]\n"),
        [] as [nask_core::graph::MarkdownLink; 0]
    );
    assert_eq!(
        extract_markdown_links(r"escaped \[x](y) stays"),
        [] as [nask_core::graph::MarkdownLink; 0]
    );
    assert!(
        extract_markdown_links("[x](a(b)\n").is_empty(),
        "unbalanced parens"
    );
    assert_eq!(
        extract_markdown_links("[unclosed\n"),
        [] as [nask_core::graph::MarkdownLink; 0]
    );
    assert_eq!(
        extract_markdown_links("no links at all\n"),
        [] as [nask_core::graph::MarkdownLink; 0]
    );
}

// ---------------------------------------------------------------------------
// Property tests (proptest)
// ---------------------------------------------------------------------------

/// Strings that exercise YAML quoting decisions: type-lookalikes (`yes`,
/// `true`, `123`), document markers (`---`, `...`), punctuation and unicode.
fn scalar_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        Just("plain".to_string()),
        Just("hello world".to_string()),
        Just("with: colon".to_string()),
        Just("# hash".to_string()),
        Just("quotes \"and\" 'single'".to_string()),
        Just("yes".to_string()),
        Just("true".to_string()),
        Just("null".to_string()),
        Just("123".to_string()),
        Just("3.14".to_string()),
        Just("---".to_string()),
        Just("...".to_string()),
        Just("ünïcode 日本語".to_string()),
        Just("tab\there".to_string()),
        Just("  leading spaces".to_string()),
        Just("trailing  ".to_string()),
    ]
}

/// YAML values: scalars, integers, booleans, small sequences and one-key
/// nested mappings — all of which `serde_yaml` serializes deterministically.
fn value_strategy() -> impl Strategy<Value = Value> {
    prop_oneof![
        scalar_strategy().prop_map(Value::String),
        any::<i64>().prop_map(|n| Value::Number(serde_yaml::Number::from(n))),
        any::<bool>().prop_map(Value::Bool),
        prop::collection::vec(scalar_strategy(), 0..3)
            .prop_map(|items| Value::Sequence(items.into_iter().map(Value::String).collect())),
        (scalar_strategy(), scalar_strategy()).prop_map(|(key, value)| {
            Value::Mapping(Mapping::from_iter([(
                Value::String(key),
                Value::String(value),
            )]))
        }),
    ]
}

/// A full frontmatter fixture: `---\n<canonical yaml>---\n`, generated by
/// serializing a strategy-built mapping with `serde_yaml` itself.
fn frontmatter_fixture() -> impl Strategy<Value = String> {
    prop::collection::vec((prop::sample::select(FIXTURE_KEYS), value_strategy()), 0..5).prop_map(
        |entries| {
            let mut mapping = Mapping::new();
            for (key, value) in entries {
                mapping.insert(Value::String(key.to_string()), value);
            }
            let yaml = serde_yaml::to_string(&mapping).expect("mapping serializes");
            format!("---\n{yaml}---\n")
        },
    )
}

/// Bodies that cannot accidentally open a frontmatter block.
fn body_strategy() -> impl Strategy<Value = String> {
    any::<String>().prop_filter("no frontmatter opener", |s| !s.starts_with("---"))
}

/// A BOM (`\u{feff}`) may prefix a frontmatter document. The
/// seeded round-trip asserts byte-stability (recognition, not strip — the
/// write-canonical strip happens only on mutation, so an untouched document
/// round-trips byte-for-byte even with a leading BOM).
fn bom_frontmatter_fixture() -> impl Strategy<Value = String> {
    (prop::bool::ANY, frontmatter_fixture()).prop_map(|(bom, frontmatter)| {
        if bom {
            format!("\u{feff}{frontmatter}")
        } else {
            frontmatter
        }
    })
}

/// Strip the serializer-owned canonical blank line: a body
/// re-serialized through a frontmatter mutation carries at most one
/// leading newline more than the source body, and its bytes are
/// otherwise preserved.
fn norm_canonical_blank(body: &str) -> &str {
    body.strip_prefix('\n').unwrap_or(body)
}

proptest! {
    #[test]
    fn prop_roundtrip_with_frontmatter(frontmatter in frontmatter_fixture(), body in any::<String>()) {
        let text = format!("{frontmatter}{body}");
        let doc = Document::parse(&text).expect("generated fixture parses");
        prop_assert_eq!(doc.to_markdown(), text);
    }

    #[test]
    fn prop_roundtrip_without_frontmatter(body in body_strategy()) {
        let doc = Document::parse(&body).expect("generated body parses");
        prop_assert!(doc.frontmatter.is_none());
        prop_assert_eq!(doc.to_markdown(), body);
    }

    /// Byte-stable round-trip holds for BOM-prefixed frontmatter too —
    /// recognizing the BOM without stripping keeps `to_markdown`
    /// byte-identical to the input across the seeded fixture space.
    #[test]
    fn prop_roundtrip_with_bom_frontmatter(
        frontmatter in bom_frontmatter_fixture(),
        body in any::<String>(),
    ) {
        let text = format!("{frontmatter}{body}");
        let doc = Document::parse(&text).expect("BOM-prefixed fixture parses");
        prop_assert!(
            doc.frontmatter.is_some(),
            "BOM-prefixed frontmatter must be recognized as frontmatter"
        );
        prop_assert_eq!(doc.to_markdown(), text);
    }

    #[test]
    fn prop_set_key_preserves_body_bytes(
        frontmatter in frontmatter_fixture(),
        body in any::<String>(),
        key in prop::sample::select(FIXTURE_KEYS),
        value in scalar_strategy(),
    ) {
        // Normalize the serializer-owned canonical blank line on both
        // sides: a body gains at most one leading newline when
        // re-serialized, and keeps its bytes otherwise.
        let text = format!("{frontmatter}{body}");
        let before = parse_frontmatter(&text).expect("fixture parses").1;
        let mutated = set_frontmatter_key(&text, key, value).expect("set succeeds");
        let after = parse_frontmatter(&mutated).expect("mutated output re-parses").1;
        prop_assert_eq!(norm_canonical_blank(after), norm_canonical_blank(before));
    }

    #[test]
    fn prop_remove_key_preserves_body_bytes(
        frontmatter in frontmatter_fixture(),
        body in any::<String>(),
        key in prop::sample::select(FIXTURE_KEYS),
    ) {
        let text = format!("{frontmatter}{body}");
        let before = parse_frontmatter(&text).expect("fixture parses").1;
        let mutated = remove_frontmatter_key(&text, key).expect("remove succeeds");
        let after = parse_frontmatter(&mutated).expect("mutated output re-parses").1;
        prop_assert_eq!(norm_canonical_blank(after), norm_canonical_blank(before));
    }

    #[test]
    fn prop_set_key_inserts_frontmatter_and_keeps_body(
        body in body_strategy(),
        value in scalar_strategy(),
    ) {
        let mutated = set_frontmatter_key(&body, "title", value).expect("set succeeds");
        let (frontmatter, after) = parse_frontmatter(&mutated).expect("output re-parses");
        prop_assert!(frontmatter.is_some());
        prop_assert_eq!(after, format!("\n{body}"));
    }
}

// ---------------------------------------------------------------------------
// Frontmatter edit tools: quoting/escaping round-trips, JSON merge,
// value semantics, and the raw-text YAML-syntax lints.
// ---------------------------------------------------------------------------

/// The quoting/escaping matrix: every value must round-trip through a set
/// with the body byte-identical, and the stored frontmatter must re-parse
/// to exactly the value that was set.
#[test]
fn frontmatter_set_roundtrips_quoting_matrix() {
    let body = "# Title\n\nSome body.\n";
    let cases: &[(&str, Value)] = &[
        ("colonized", Value::String("value:with:colons".into())),
        ("hash", Value::String("# hash".into())),
        ("dquotes", Value::String("already \"quoted\"".into())),
        ("squotes", Value::String("it's 'fine'".into())),
        ("newline", Value::String("line one\nline two".into())),
        ("unicode", Value::String("ünïcødé 日本語".into())),
        ("bool", Value::Bool(true)),
        ("null", Value::Null),
        ("number", Value::Number(serde_yaml::Number::from(42))),
        (
            "list",
            Value::Sequence(vec![Value::String("a".into()), Value::String("b".into())]),
        ),
        ("nested", {
            let mut map = Mapping::new();
            map.insert(
                Value::String("inner".into()),
                Value::String("# hash".into()),
            );
            Value::Mapping(map)
        }),
    ];
    for (key, value) in cases {
        let text = format!("---\ntitle: T\n---\n{body}");
        let mutated = set_frontmatter_key(&text, key, value.clone()).expect("set succeeds");
        let parsed = Document::parse(&mutated).expect("mutated output re-parses");
        // The canonical blank line is serializer-owned: the parsed body
        // carries exactly one leading newline, then the original bytes.
        assert_eq!(
            parsed.body,
            format!("\n{body}"),
            "body must be byte-identical (plus the canonical blank) for {key}"
        );
        let stored = parsed
            .frontmatter
            .as_ref()
            .expect("frontmatter present")
            .get(Value::String((*key).to_string()));
        assert_eq!(stored, Some(value), "value must round-trip for {key}");
    }
}

/// Strings are stored double-quoted by default (quote-all): the
/// editor/GitHub/external-reader view is engine-neutral, never dependent
/// on plain-scalar resolution.
#[test]
fn frontmatter_set_quotes_strings_that_need_it_in_the_file() {
    let text = "---\ntitle: T\n---\nbody\n";
    let mutated =
        set_frontmatter_key(text, "note", Value::String("# hash".into())).expect("set succeeds");
    assert!(
        mutated.contains("note: \"# hash\""),
        "expected double-quoted storage: {mutated}"
    );
    // Every string value quotes, even a plain scalar that would parse bare.
    let mutated =
        set_frontmatter_key(text, "title2", Value::String("plain".into())).expect("set succeeds");
    assert!(mutated.contains("title2: \"plain\""), "quoted: {mutated}");
    // A colon followed by a space forces quoting.
    let mutated =
        set_frontmatter_key(text, "note2", Value::String("a: b".into())).expect("set succeeds");
    let parsed = Document::parse(&mutated).expect("re-parses");
    assert_eq!(
        parsed
            .frontmatter
            .unwrap()
            .get(Value::String("note2".into())),
        Some(&Value::String("a: b".into())),
        "round-trip of quoted value: {mutated}"
    );
}

/// Merge semantics: existing keys keep their position, new keys append,
/// unknown keys survive, and an all-equal merge is a byte-stable no-op.
#[test]
fn frontmatter_merge_preserves_unknown_keys_and_order() {
    let text = "---\na: 1\nb: 2\n---\nbody\n";
    let mut keys = Mapping::new();
    keys.insert(Value::String("b".into()), Value::String("new".into()));
    keys.insert(Value::String("c".into()), Value::String("3".into()));
    let mutated = merge_frontmatter_keys(text, &keys).expect("merge succeeds");
    assert_eq!(
        mutated, "---\na: 1\nb: \"new\"\nc: \"3\"\n---\n\nbody\n",
        "b replaced in place, c appended, body preserved"
    );
    // All-equal merge returns the input unchanged.
    let same = merge_frontmatter_keys(text, &Mapping::new()).expect("no-op merge");
    assert_eq!(same, text);
    // A document without frontmatter gets a new block at the top.
    let no_fm = merge_frontmatter_keys("body\n", &keys).expect("merge on bare body");
    assert_eq!(no_fm, "---\nb: \"new\"\nc: \"3\"\n---\n\nbody\n");
}

/// JSON merge: nested objects become nested YAML mappings, numbers and
/// bools keep their types, and the conversion is serde's own (no
/// hand-rolled value conversion).
#[test]
fn frontmatter_merge_json_nested_objects() {
    let text = "---\ntitle: T\n---\nbody\n";
    let json: serde_json::Value =
        serde_json::from_str(r#"{"a":1,"nested":{"b":true},"s":"x:y"}"#).unwrap();
    let mutated = merge_frontmatter_json(text, &json).expect("merge succeeds");
    let parsed = Document::parse(&mutated).expect("output re-parses");
    let fm = parsed.frontmatter.expect("frontmatter");
    assert_eq!(
        fm.get(Value::String("title".into())),
        Some(&Value::String("T".into()))
    );
    assert_eq!(
        fm.get(Value::String("a".into())),
        Some(&Value::Number(serde_yaml::Number::from(1)))
    );
    assert_eq!(
        fm.get(Value::String("s".into())),
        Some(&Value::String("x:y".into()))
    );
    let nested = fm
        .get(Value::String("nested".into()))
        .expect("nested map present")
        .as_mapping()
        .expect("nested is a mapping");
    assert_eq!(
        nested.get(Value::String("b".into())),
        Some(&Value::Bool(true))
    );
    // A non-object JSON value is a loud error.
    let err = merge_frontmatter_json(text, &serde_json::json!([1, 2])).unwrap_err();
    assert!(
        err.to_string().contains("JSON object"),
        "expected object requirement: {err}"
    );
}

/// `parse_frontmatter_value`: YAML semantics with the comment-null string
/// fallback, `--string` forcing, and loud errors on malformed YAML.
#[test]
fn frontmatter_value_semantics() {
    // YAML flow: lists, maps, numbers, bools.
    let list = parse_frontmatter_value("[a, b]", false).unwrap();
    assert_eq!(
        list,
        serde_yaml::Value::Sequence(vec![
            serde_yaml::Value::String("a".into()),
            serde_yaml::Value::String("b".into()),
        ])
    );
    assert!(parse_frontmatter_value("3", false).unwrap().is_number());
    assert!(parse_frontmatter_value("true", false).unwrap().is_bool());
    // A comment-only document means the author meant the text itself.
    let hash = parse_frontmatter_value("# hash", false).unwrap();
    assert_eq!(hash, serde_yaml::Value::String("# hash".into()));
    // Explicit null tokens stay null.
    assert!(parse_frontmatter_value("null", false).unwrap().is_null());
    assert!(parse_frontmatter_value("~", false).unwrap().is_null());
    // --string forces a string for anything.
    let forced = parse_frontmatter_value("3", true).unwrap();
    assert_eq!(forced, serde_yaml::Value::String("3".into()));
    let forced_null = parse_frontmatter_value("null", true).unwrap();
    assert_eq!(forced_null, serde_yaml::Value::String("null".into()));
    // Malformed YAML errors loudly (with the --string hint).
    let err = parse_frontmatter_value("[a, b", false).unwrap_err();
    assert!(err.to_string().contains("--string"), "hint in error: {err}");
}

/// The raw-text scanner flags duplicate keys even though the mapping
/// cannot parse, and locates them at the right document line.
#[test]
fn frontmatter_lints_duplicate_keys() {
    let text = "---\ntitle: A\ntitle: B\n---\nbody\n";
    let lints = frontmatter_lints(text);
    let dup: Vec<_> = lints
        .iter()
        .filter(|lint| lint.kind == FrontmatterLintKind::DuplicateKey)
        .collect();
    assert_eq!(dup.len(), 1, "exactly one duplicate finding: {lints:?}");
    assert_eq!(dup[0].text, "title");
    assert_eq!(dup[0].line, 3, "second occurrence is on line 3");
    // The mapping really cannot parse (serde_yaml rejects duplicates).
    assert!(Document::parse(text).is_err());
    // Duplicates in nested maps are found; sibling maps are not confused.
    let nested = "---\na:\n  k: 1\n  k: 2\nb:\n  k: 3\n---\n";
    let nested_lints = frontmatter_lints(nested);
    let dup: Vec<_> = nested_lints
        .iter()
        .filter(|lint| lint.kind == FrontmatterLintKind::DuplicateKey)
        .collect();
    assert_eq!(dup.len(), 1, "nested duplicate only: {nested_lints:?}");
    assert_eq!(dup[0].line, 4);
    // Sequence items are distinct mappings: no false duplicate.
    let seq = "---\nlist:\n  - k: 1\n  - k: 2\n---\n";
    let seq_lints = frontmatter_lints(seq);
    assert!(
        seq_lints
            .iter()
            .all(|lint| lint.kind != FrontmatterLintKind::DuplicateKey),
        "sequence items must not collide: {seq_lints:?}"
    );
}

/// Quoted keys with embedded `: `, `#`, or quote characters are single
/// string keys: distinct quoted keys are never flagged as duplicates
/// (the splitter must not cut quoted keys at the first `: ` inside the
/// quotes), and a real duplicate quoted key still flags with its full
/// text.
#[test]
fn frontmatter_lints_quoted_keys_with_embedded_colons() {
    let text = "---\n\"a: b\": 1\n\"a: c\": 2\n'x: y': 3\n\"a#b\": 4\n\"a \\\"b\\\": c\": 5\n---\n";
    let lints = frontmatter_lints(text);
    assert!(
        lints
            .iter()
            .all(|lint| lint.kind != FrontmatterLintKind::DuplicateKey),
        "distinct quoted keys must not collide: {lints:?}"
    );
    // The full quoted key is the identity: two different quoted keys
    // with the same leading fragment stay distinct.
    assert!(
        lints
            .iter()
            .all(|lint| lint.kind != FrontmatterLintKind::NonStringKey),
        "quoted keys never flag as non-string: {lints:?}"
    );
    // A real duplicate quoted key still flags, with its full text.
    let dup = "---\n\"a: b\": 1\n\"a: b\": 2\n---\n";
    let lints = frontmatter_lints(dup);
    let dup_keys: Vec<_> = lints
        .iter()
        .filter(|lint| lint.kind == FrontmatterLintKind::DuplicateKey)
        .collect();
    assert_eq!(dup_keys.len(), 1, "exactly one duplicate: {lints:?}");
    assert_eq!(dup_keys[0].text, "\"a: b\"");
    assert_eq!(dup_keys[0].line, 3, "second occurrence on line 3");
}

/// Ambiguous bare scalars warn; quoted values and block-scalar content
/// never do.
#[test]
fn frontmatter_lints_ambiguous_scalars() {
    let text =
        "---\na: yes\nb: no\nc: on\nd: off\ne: Null\nf: 'yes'\ng: [yes]\nh: \"no\"\n---\nbody\n";
    let lints = frontmatter_lints(text);
    let ambiguous: Vec<_> = lints
        .iter()
        .filter(|lint| lint.kind == FrontmatterLintKind::AmbiguousScalar)
        .collect();
    let ambiguous_lines: Vec<usize> = ambiguous.iter().map(|lint| lint.line).collect();
    assert_eq!(
        ambiguous_lines,
        vec![2, 3, 4, 5, 6],
        "bare yes/no/on/off/null flag; quoted and flow never: {lints:?}"
    );
    // Block-scalar content is literal text, never inspected.
    let block = "---\ndesc: |\n  yes: no\n  just text\n---\n";
    assert!(
        frontmatter_lints(block)
            .iter()
            .all(|lint| lint.kind != FrontmatterLintKind::AmbiguousScalar),
        "block content must be ignored: {:?}",
        frontmatter_lints(block)
    );
    // A value with a trailing comment still flags the bare token.
    let commented = "---\na: yes # this is the value\n---\n";
    assert!(
        frontmatter_lints(commented)
            .iter()
            .any(|lint| lint.kind == FrontmatterLintKind::AmbiguousScalar)
    );
}

/// Plain sequence items are scalars too: bare yes/no/on/off/null items
/// flag exactly like mapping values; quoted and flow items never do.
#[test]
fn frontmatter_lints_ambiguous_scalar_sequence_items() {
    let text = "---\ntags:\n  - yes\n  - no\n  - on\n  - off\n  - null\n  - ~\n  - 'yes'\n  - \"no\"\n  - [yes]\n---\n";
    let lints = frontmatter_lints(text);
    let ambiguous: Vec<usize> = lints
        .iter()
        .filter(|lint| lint.kind == FrontmatterLintKind::AmbiguousScalar)
        .map(|lint| lint.line)
        .collect();
    assert_eq!(
        ambiguous,
        vec![3, 4, 5, 6, 7, 8],
        "plain items flag; quoted and flow never: {lints:?}"
    );
    // Mapping items keep working: a plain value inside a `- k: value`
    // item still flags.
    let mapped = "---\nlist:\n  - k: yes\n---\n";
    assert!(
        frontmatter_lints(mapped)
            .iter()
            .any(|lint| lint.kind == FrontmatterLintKind::AmbiguousScalar)
    );
    // A block-scalar sequence item (`- |`) hides its content, exactly
    // like a mapping block scalar.
    let block = "---\nlist:\n  - |\n    yes: no\n    off\n---\n";
    assert!(
        frontmatter_lints(block)
            .iter()
            .all(|lint| lint.kind != FrontmatterLintKind::AmbiguousScalar),
        "block content must be ignored: {:?}",
        frontmatter_lints(block)
    );
}

/// Unquoted keys that parse as numbers/bools/null warn; quoted keys and
/// plain keys never do.
#[test]
fn frontmatter_lints_non_string_keys() {
    let text = "---\n1: one\n1.5: float\ntrue: bool\nnull: nil\n\"1\": quoted\nplain: fine\n---\n";
    let lints = frontmatter_lints(text);
    let non_string: Vec<_> = lints
        .iter()
        .filter(|lint| lint.kind == FrontmatterLintKind::NonStringKey)
        .collect();
    let keys: Vec<&str> = non_string.iter().map(|lint| lint.text.as_str()).collect();
    assert_eq!(
        keys,
        vec!["1", "1.5", "true", "null"],
        "quoted and plain keys never flag: {lints:?}"
    );
    // Dates parse as strings — no warning.
    let dated = "---\n2026-08-07: today\n---\n";
    assert!(
        frontmatter_lints(dated)
            .iter()
            .all(|lint| lint.kind != FrontmatterLintKind::NonStringKey)
    );
}

/// Setting on a document whose frontmatter has duplicate keys fails at
/// parse time — the edit path never accepts an ambiguous mapping.
#[test]
fn frontmatter_set_on_duplicate_key_document_errors() {
    let text = "---\na: 1\na: 2\n---\nbody\n";
    let error = set_frontmatter_key(text, "b", Value::String("x".into())).unwrap_err();
    assert!(
        matches!(error, ParseError::InvalidYaml(_)),
        "duplicate keys must fail the edit: {error}"
    );
}

/// `render_frontmatter_value` produces canonical YAML for display and
/// strips the trailing newline.
#[test]
fn frontmatter_render_value() {
    assert_eq!(render_frontmatter_value(&Value::String("x".into())), "x");
    assert_eq!(render_frontmatter_value(&Value::Bool(true)), "true");
    assert_eq!(
        render_frontmatter_value(&Value::String("# hash".into())),
        "'# hash'"
    );
    assert_eq!(
        render_frontmatter_value(&Value::Sequence(vec![Value::String("a".into())])),
        "- a"
    );
}

// ---------------------------------------------------------------------------
// The section path resolver tolerates title-level addressing (strict
// walk first, then title-prefix strip, then doc-root-relative).
// ---------------------------------------------------------------------------

/// The `doc` shape: H1 title with every section under it.
const DOC_SHAPE: &str =
    "# Title\n\n## Summary\n\nsummary body\n\n## Related\n\n- [[x]]\n\n## History\n\n- created\n";

/// The research-note shape: H2 title, H3 children, H2 sibling roots.
const RESEARCH_SHAPE: &str = "## Probe Note\n\n### Summary\n\nsummary body\n\n### Open Questions\n\nwhat\n\n## Related\n\n- [[x]]\n\n## History\n\n- created\n";

#[test]
fn section_path_resolves_doc_root_relative_on_h1_docs() {
    // Strict form keeps working.
    assert!(section_by_path(DOC_SHAPE, &["Title", "Summary"]).is_some());
    assert!(section_by_path(DOC_SHAPE, &["Title", "Related"]).is_some());
    // Tolerant: sections under the doc root addressable without the title.
    assert!(
        section_by_path(DOC_SHAPE, &["Summary"]).is_some(),
        "['Summary'] must resolve on an H1-title doc"
    );
    assert!(
        section_by_path(DOC_SHAPE, &["Related"]).is_some(),
        "['Related'] must resolve on an H1-title doc"
    );
}

#[test]
fn section_path_resolves_title_level_and_root_relative_on_h2_docs() {
    // Strict child paths (already worked).
    assert!(section_by_path(RESEARCH_SHAPE, &["Probe Note", "Summary"]).is_some());
    // Tolerant title-prefix strip: the title segment may address the root.
    assert!(
        section_by_path(RESEARCH_SHAPE, &["Probe Note", "Related"]).is_some(),
        "['<Title>', 'Related'] must resolve on an H2-title doc"
    );
    // Tolerant doc-root-relative: H3 children addressable without the title.
    assert!(
        section_by_path(RESEARCH_SHAPE, &["Summary"]).is_some(),
        "['Summary'] must resolve on an H2-title doc"
    );
    assert!(section_by_path(RESEARCH_SHAPE, &["Open Questions"]).is_some());
    assert!(section_by_path(RESEARCH_SHAPE, &["Related"]).is_some());
}

#[test]
fn section_path_tolerant_forms_still_target_the_right_ranges() {
    let (start, end) = section_by_path(RESEARCH_SHAPE, &["Probe Note", "Related"]).unwrap();
    let resolved = &RESEARCH_SHAPE[start..end];
    assert!(
        resolved.contains("[[x]]"),
        "must be the Related section: {resolved}"
    );
    assert!(!resolved.contains("summary body"));
}

// ---------------------------------------------------------------------------
// property-law trio — idempotence, fold/unfold inverse, canonical-form
// uniqueness
// ---------------------------------------------------------------------------

/// Bodies with a generated managed tail (History/Comments sections with
/// optional content): the fold/unfold domain. The base body is filtered
/// to the law's domain — no details blocks, no pre-existing managed
/// headings, no CR terminators, and canonical spacing (a blank line
/// before every managed heading): fold canonicalizes non-canonical
/// pre-heading separators at fold time, so byte-losslessness there is
/// not achievable by construction.
fn managed_tail_body() -> impl Strategy<Value = String> {
    (
        body_strategy().prop_filter("no details blocks or managed headings", |s| {
            !s.contains("<details")
                && !s.contains("## History")
                && !s.contains("## Comments")
                && !s.contains('\r')
                && !s
                    .lines()
                    .any(|line| line.trim().is_empty() && !line.is_empty())
        }),
        "[a-zA-Z0-9 .,]{0,12}", // optional History content
        prop::bool::ANY,
        "[a-zA-Z0-9 .,]{0,12}", // optional Comments content
        prop::bool::ANY,
    )
        .prop_map(|(base, history, with_history, comments, with_comments)| {
            let mut out = base.trim_end_matches('\n').to_string();
            // Canonical spacing: a blank line before every block-level
            // heading (the law's domain — see the filter note above).
            let push_section = |out: &mut String, title: &str, content: &str| {
                if !out.is_empty() {
                    while out.ends_with('\n') {
                        out.pop();
                    }
                    out.push_str("\n\n");
                }
                out.push_str(title);
                out.push_str("\n\n");
                if !content.trim().is_empty() {
                    out.push_str(content);
                    out.push('\n');
                }
            };
            if with_history {
                push_section(&mut out, "## History", &history);
            }
            if with_comments {
                push_section(&mut out, "## Comments", &comments);
            }
            out
        })
}

proptest! {
    // Law (a) — idempotence: setting the same key to the same value
    // twice is byte-identical to setting it once (the edit loop's
    // retry-with-same-intent must converge).
    #[test]
    fn prop_set_key_is_idempotent(
        frontmatter in frontmatter_fixture(),
        body in any::<String>(),
        key in prop::sample::select(FIXTURE_KEYS),
        value in scalar_strategy(),
    ) {
        let text = format!("{frontmatter}{body}");
        let once = set_frontmatter_key(&text, key, value.clone()).expect("set succeeds");
        let twice = set_frontmatter_key(&once, key, value).expect("second set succeeds");
        prop_assert_eq!(twice, once);
    }

    // Law (a) — idempotence over the fold layer: folding an
    // already-folded body is byte-identical (the documented fold
    // contract, generalized).
    #[test]
    fn prop_fold_is_idempotent(body in managed_tail_body()) {
        let once = nask_core::fold::fold_managed_tail(&body);
        let twice = nask_core::fold::fold_managed_tail(&once);
        prop_assert_eq!(twice, once);
    }

    // Law (b) — inverse: `unfold ∘ fold = identity` — stated as a law
    // instead of hand-written cases.
    #[test]
    fn prop_unfold_fold_is_identity(body in managed_tail_body()) {
        let folded = nask_core::fold::fold_managed_tail(&body);
        let unfolded = nask_core::fold::unfold_managed_tail(&folded);
        prop_assert_eq!(unfolded, body);
    }

    // Law (c) — canonical-form uniqueness: S(P(S(P(x)))) == S(P(x)).
    // The canonical serializer is a projection: re-parsing its output
    // and re-serializing lands on the same canonical form.
    #[test]
    fn prop_canonical_form_is_unique(
        frontmatter in frontmatter_fixture(),
        body in any::<String>(),
    ) {
        let text = format!("{frontmatter}{body}");
        let once = Document::parse(&text).expect("fixture parses").to_markdown();
        let twice = Document::parse(&once).expect("canonical output re-parses").to_markdown();
        prop_assert_eq!(twice, once);
    }
}
