// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The unified `list_elements` read seam.
//!
//! Contract under test:
//! - [`unified::list_elements`] resolves any doc/issue target through the
//!   shared target resolver and lists ONE element kind per call over the
//!   existing scanners (codeblock/details/link/wikilink/comment/related/
//!   supersedes/subtask — the `*_list` MCP tool capabilities).
//! - Unsupported element×entity combinations reject LOUDLY per request
//!   (the `edit` seam's `supports()` convention); plain Markdown is never
//!   an element-listing target.
//! - Section scoping exists only for the link/wikilink lists; other
//!   elements reject a non-empty section instead of silently ignoring it.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::target::TargetKind;
use nask_core::unified::{ListElement, list_elements};
use nask_core::vault::Vault;

fn temp_vault(name: &str) -> Vault {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-listelem-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").expect("vault init")
}

fn write_doc(vault: &Vault, stem: &str, text: &str) {
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(vault.docs_dir().join(format!("{stem}.md")), text).unwrap();
}

fn create_issue(vault: &Vault, title: &str) -> nask_core::issue::Issue {
    nask_core::issue::create_issue(vault, title, None).expect("create issue")
}

fn archive_an_issue(vault: &Vault, id: &str) -> String {
    let mut issue = nask_core::issue::read_issue(vault, id).expect("read issue");
    issue
        .close("archived for test", "2026-08-04T10:00:00Z", false)
        .expect("close issue");
    nask_core::issue::write_issue(vault, &issue).expect("write closed issue");
    id.to_string()
}

/// A doc with one of every listable element: a fenced code block, a
/// details block, a link and a wikilink inside named sections, and a
/// threaded comment in the managed `## Comments` section (written as the
/// canonical fenced-YAML form the comment scanner parses).
fn doc_with_elements() -> String {
    "---\nid: NASK-bbbb00\ntype: doc\ntitle: Elements\ncreated: now\nupdated: now\nsupersedes:\n  - NASK-aaaa00\nsuperseded_by:\n  - NASK-cccc00\n---\n\n# Elements\n\n## Code\n\n```rust\nfn main() {}\n```\n\n## Fold\n\n<details>\n<summary>Gate output</summary>\nAll green.\n</details>\n\n</details>\n\n## References\n\n[spec](https://example.com/spec)\n\n## Wiki\n\n[[NASK-aaaa00|the epic]]\n\n## Comments\n\n```yaml\n- id: c1\n  author: alice\n  at: \"2026-08-20T10:00:00Z\"\n  body: First note.\n```\n".to_string()
}

// ---------------------------------------------------------------------------
// Doc-side listings
// ---------------------------------------------------------------------------

#[test]
fn doc_codeblock_listing_reports_blocks_version_and_target() {
    let vault = temp_vault("codeblocks");
    write_doc(&vault, "elements", &doc_with_elements());

    let out = list_elements(&vault, "elements", ListElement::Codeblock, &[], None)
        .expect("codeblock listing");
    assert_eq!(out.id, "NASK-bbbb00");
    assert_eq!(out.target, TargetKind::ImportedDoc);
    assert_eq!(out.element, ListElement::Codeblock);
    assert!(out.version.starts_with("sha256:"), "{}", out.version);
    assert!(out.stray_closes.is_empty());
    let serde_json::Value::Array(items) = serde_json::to_value(&out.items).unwrap() else {
        panic!("items serialize to an array");
    };
    // Two fenced blocks: the rust block in `## Code` AND the managed
    // `## Comments` fenced-YAML block.
    assert_eq!(items.len(), 2, "{items:?}");
    let block = &items[0];
    assert_eq!(block["element"], "codeblock", "{items:?}");
    assert_eq!(block["index"], 1);
    assert_eq!(block["lang"], "rust");
    assert_eq!(block["content"], "fn main() {}\n");
    assert_eq!(block["closed"], true);
    assert!(block["start_line"].is_u64() && block["end_line"].is_u64());
    assert!(block["start_offset"].is_u64() && block["end_offset"].is_u64());
}

#[test]
fn doc_details_listing_carries_stray_closes() {
    let vault = temp_vault("details");
    write_doc(&vault, "elements", &doc_with_elements());

    let out = list_elements(&vault, "elements", ListElement::Details, &[], None)
        .expect("details listing");
    let wire = serde_json::to_value(&out).unwrap();
    let stray = wire["stray_closes"].as_array().expect("stray_closes array");
    assert_eq!(
        stray.len(),
        1,
        "the stray `</details>` line is reported: {wire:?}"
    );
    let serde_json::Value::Array(items) = wire["items"].clone() else {
        panic!("items are an array");
    };
    assert_eq!(items.len(), 1, "{items:?}");
    let block = &items[0];
    assert_eq!(block["element"], "details");
    assert_eq!(block["summary"], "Gate output");
    assert_eq!(block["has_summary"], true);
    assert_eq!(block["summary_closed"], true);
    assert_eq!(block["content"], "All green.\n");
    assert_eq!(block["closed"], true);
}

#[test]
fn doc_link_listing_is_section_scoped_and_empty_section_stays_loud() {
    let vault = temp_vault("links");
    write_doc(&vault, "elements", &doc_with_elements());

    // Section paths are ROOT-ANCHORED heading paths (the `path` param:
    // first segment is the H1 title).
    let scoped = list_elements(
        &vault,
        "elements",
        ListElement::Link,
        &["Elements", "References"],
        None,
    )
    .expect("section-scoped link listing");
    let wire = serde_json::to_value(&scoped.items).unwrap();
    assert_eq!(
        wire,
        serde_json::json!([{
            "element": "link",
            "index": 1,
            "label": "spec",
            "uri": "https://example.com/spec",
        }]),
        "{wire:?}"
    );

    // A link listing requires a section path: an empty one is the same
    // loud SectionNotFound, never a silent whole-doc scan.
    let error = list_elements(&vault, "elements", ListElement::Link, &[], None).unwrap_err();
    assert!(
        error.to_string().contains("section"),
        "empty section stays a loud section error: {error}"
    );
}

#[test]
fn doc_wikilink_listing_is_section_scoped() {
    let vault = temp_vault("wikilinks");
    write_doc(&vault, "elements", &doc_with_elements());

    let scoped = list_elements(
        &vault,
        "elements",
        ListElement::Wikilink,
        &["Elements", "Wiki"],
        None,
    )
    .expect("section-scoped wikilink listing");
    let wire = serde_json::to_value(&scoped.items).unwrap();
    assert_eq!(
        wire,
        serde_json::json!([{
            "element": "wikilink",
            "index": 1,
            "target": "NASK-aaaa00",
            "alias": "the epic",
        }]),
        "{wire:?}"
    );
}

#[test]
fn doc_wikilink_listing_reports_a_code_span_alias_unmasked() {
    let vault = temp_vault("wikilink-code-span-alias");
    write_doc(
        &vault,
        "wikialias",
        "---\nid: NASK-aaaa00\ntype: doc\ntitle: Wiki Alias\ncreated: now\nupdated: now\n---\n\n# Wiki Alias\n\n## Wiki\n\n[[NASK-aaaa00|`the epic`]]\n",
    );
    let out = list_elements(
        &vault,
        "wikialias",
        ListElement::Wikilink,
        &["Wiki Alias", "Wiki"],
        None,
    )
    .expect("wikilink listing");
    let wire = serde_json::to_value(&out.items).unwrap();
    assert_eq!(
        wire,
        serde_json::json!([{
            "element": "wikilink",
            "index": 1,
            "target": "NASK-aaaa00",
            "alias": "`the epic`",
        }]),
        "{wire:?}"
    );
}

#[test]
fn doc_comment_listing_threads_replies_and_carries_version() {
    let vault = temp_vault("doc-comments");
    write_doc(&vault, "elements", &doc_with_elements());

    let out = list_elements(&vault, "elements", ListElement::Comment, &[], None)
        .expect("comment listing");
    let wire = serde_json::to_value(&out.items).unwrap();
    assert_eq!(wire[0]["element"], "comment", "{wire:?}");
    assert_eq!(wire[0]["id"], "c1");
    assert_eq!(wire[0]["author"], "alice");
    assert_eq!(wire[0]["body"], "First note.");
    assert!(out.version.starts_with("sha256:"));
}

#[test]
fn doc_related_listing_reports_kind_label_target() {
    let vault = temp_vault("doc-related");
    write_doc(
        &vault,
        "related",
        "---\nid: NASK-cccc00\ntype: doc\ntitle: Related\ncreated: now\nupdated: now\n---\n\n# Related\n\n## Related\n\n- [tracked by](https://example.com/t)\n- [[NASK-bbbb00|sibling]]\n",
    );
    let out =
        list_elements(&vault, "related", ListElement::Related, &[], None).expect("related listing");
    let wire = serde_json::to_value(&out.items).unwrap();
    assert_eq!(
        wire,
        serde_json::json!([
            {"element": "related", "index": 1, "kind": "link", "label": "tracked by", "target": "https://example.com/t"},
            {"element": "related", "index": 2, "kind": "wikilink", "label": "sibling", "target": "NASK-bbbb00"},
        ]),
        "{wire:?}"
    );
}

#[test]
fn doc_link_and_related_listings_report_code_span_labels() {
    let vault = temp_vault("code-span-labels");
    write_doc(
        &vault,
        "labels",
        "---\nid: NASK-lab001\ntype: doc\ntitle: Labels\ncreated: now\nupdated: now\n---\n\n# Labels\n\n## Refs\n\n[`docs/a.md`](docs/a.md)\n\n## Related\n\n- [`docs/b.md`](docs/b.md)\n",
    );
    let out = list_elements(
        &vault,
        "labels",
        ListElement::Link,
        &["Labels", "Refs"],
        None,
    )
    .expect("links");
    assert_eq!(
        serde_json::to_value(&out.items).unwrap(),
        serde_json::json!([
            {"element": "link", "index": 1, "label": "`docs/a.md`", "uri": "docs/a.md"},
        ])
    );
    let out = list_elements(&vault, "labels", ListElement::Related, &[], None).expect("related");
    assert_eq!(
        serde_json::to_value(&out.items).unwrap(),
        serde_json::json!([
            {"element": "related", "index": 1, "kind": "link", "label": "`docs/b.md`", "target": "docs/b.md"},
        ])
    );
}

#[test]
fn doc_supersedes_listing_reports_both_edge_lists_on_the_envelope() {
    let vault = temp_vault("doc-supersedes");
    write_doc(&vault, "elements", &doc_with_elements());

    let out = list_elements(&vault, "elements", ListElement::Supersedes, &[], None)
        .expect("supersedes listing");
    let wire = serde_json::to_value(&out).unwrap();
    assert_eq!(
        wire["supersedes"],
        serde_json::json!(["NASK-aaaa00"]),
        "{wire:?}"
    );
    assert_eq!(
        wire["superseded_by"],
        serde_json::json!(["NASK-cccc00"]),
        "{wire:?}"
    );
    assert!(wire["items"].as_array().expect("items").is_empty());
    assert!(out.version.starts_with("sha256:"));
}

// ---------------------------------------------------------------------------
// Issue-side listings (live AND archived — `issue::read_issue` is
// archive-aware, the shared resolution path)
// ---------------------------------------------------------------------------

#[test]
fn issue_comment_and_subtask_and_related_listings() {
    let vault = temp_vault("issue-elements");
    let issue = create_issue(&vault, "element host");
    // Give the issue a Subtasks checklist, a Related entry, and a
    // supersedes edge.
    let mut fresh = nask_core::issue::read_issue(&vault, &issue.id).expect("read");
    fresh.body = format!(
        "{}\n\n## Subtasks\n\n- [x] one\n- [ ] two\n\n## Related\n\n- [[{}]]\n",
        "First paragraph.", issue.id
    );
    fresh.supersedes = vec!["NASK-zzzz00".to_string()];
    fresh.superseded_by = vec!["NASK-yyyy00".to_string()];
    nask_core::issue::write_issue(&vault, &fresh).expect("write issue");

    let subtasks =
        list_elements(&vault, &issue.id, ListElement::Subtask, &[], None).expect("subtask listing");
    let wire = serde_json::to_value(&subtasks.items).unwrap();
    assert_eq!(
        wire,
        serde_json::json!([
            {"element": "subtask", "index": 1, "done": true, "text": "one"},
            {"element": "subtask", "index": 2, "done": false, "text": "two"},
        ]),
        "{wire:?}"
    );
    assert_eq!(subtasks.id, issue.id);
    assert!(subtasks.version.starts_with("sha256:"));

    let related =
        list_elements(&vault, &issue.id, ListElement::Related, &[], None).expect("related listing");
    let wire = serde_json::to_value(&related.items).unwrap();
    assert_eq!(wire[0]["element"], "related", "{wire:?}");
    assert_eq!(wire[0]["kind"], "wikilink");
    assert_eq!(wire[0]["target"], issue.id);

    // An issue without comments lists empty (no error).
    let comments =
        list_elements(&vault, &issue.id, ListElement::Comment, &[], None).expect("comment listing");
    assert!(comments.items.is_empty(), "{:?}", comments.items);

    // Issue supersedes lists ride the envelope from the structured
    // frontmatter fields.
    let supersedes = list_elements(&vault, &issue.id, ListElement::Supersedes, &[], None)
        .expect("supersedes listing");
    let wire = serde_json::to_value(&supersedes).unwrap();
    assert_eq!(
        wire["supersedes"],
        serde_json::json!(["NASK-zzzz00"]),
        "{wire:?}"
    );
    assert_eq!(
        wire["superseded_by"],
        serde_json::json!(["NASK-yyyy00"]),
        "{wire:?}"
    );
    assert!(wire["items"].as_array().expect("items").is_empty());
}

#[test]
fn archived_issue_still_resolves_for_issue_side_elements() {
    let vault = temp_vault("archived-elements");
    let issue = create_issue(&vault, "to archive");
    let id = archive_an_issue(&vault, &issue.id);

    let out =
        list_elements(&vault, &id, ListElement::Subtask, &[], None).expect("archived listing");
    assert_eq!(out.target, TargetKind::ArchivedIssue);
    assert_eq!(out.id, id);
    assert!(out.items.is_empty());
}

// ---------------------------------------------------------------------------
// Loud rejections: unsupported combos and section misuse
// ---------------------------------------------------------------------------

#[test]
fn doc_only_elements_reject_issue_targets_loudly() {
    let vault = temp_vault("reject-doc-only");
    let issue = create_issue(&vault, "no codeblocks");
    for element in [
        ListElement::Codeblock,
        ListElement::Details,
        ListElement::Link,
        ListElement::Wikilink,
    ] {
        let error = list_elements(&vault, &issue.id, element, &[], None).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("issue") && message.contains("doc"),
            "{element:?} must name both entities in the rejection: {message}"
        );
    }
}

#[test]
fn issue_only_subtask_rejects_doc_targets_loudly() {
    let vault = temp_vault("reject-subtask");
    write_doc(&vault, "elements", &doc_with_elements());
    let error = list_elements(&vault, "elements", ListElement::Subtask, &[], None).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("doc") && message.contains("issue"),
        "the subtask rejection must name both entities: {message}"
    );
}

#[test]
fn plain_markdown_is_never_an_element_listing_target() {
    let vault = temp_vault("reject-plain");
    write_doc(&vault, "plain-note", "# Plain\n\nbody\n");
    let error = list_elements(
        &vault,
        "docs/plain-note.md",
        ListElement::Codeblock,
        &[],
        None,
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("plain Markdown") || message.contains("plain markdown"),
        "the plain-markdown rejection must name the target kind: {message}"
    );
}

#[test]
fn section_scoping_on_whole_entity_elements_rejects_loudly() {
    let vault = temp_vault("reject-section");
    write_doc(&vault, "elements", &doc_with_elements());
    for element in [
        ListElement::Codeblock,
        ListElement::Comment,
        ListElement::Supersedes,
    ] {
        let error = list_elements(&vault, "elements", element, &["Code"], None).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("section"),
            "{element:?} must reject section scoping loudly: {message}"
        );
    }
    // The empty section stays the whole-entity default for those.
    let out = list_elements(&vault, "elements", ListElement::Codeblock, &[], None)
        .expect("empty section = whole entity");
    // Two fenced blocks: the rust block plus the managed Comments YAML
    // fence (retired-scanner-faithful).
    assert_eq!(out.items.len(), 2);
}

#[test]
fn unknown_targets_stay_loud_not_found() {
    let vault = temp_vault("reject-missing");
    let error = list_elements(&vault, "NASK-zzzzzz", ListElement::Comment, &[], None).unwrap_err();
    assert!(
        error.to_string().to_lowercase().contains("not"),
        "missing targets error loudly: {error}"
    );
}

// ---------------------------------------------------------------------------
// Wire contract
// ---------------------------------------------------------------------------

#[test]
fn element_wire_values_are_the_stable_lowercase_tags() {
    let wire = serde_json::to_value(ListElement::Codeblock).unwrap();
    assert_eq!(wire, "codeblock");
    let wire = serde_json::to_value(ListElement::Wikilink).unwrap();
    assert_eq!(wire, "wikilink");
    let parsed: ListElement = serde_json::from_value(serde_json::json!("supersedes")).unwrap();
    assert_eq!(parsed, ListElement::Supersedes);
}

// ---------------------------------------------------------------------------
// Coordinate-frame parity: codeblock/details listing line and offset
// values must be FILE-relative — the frame the CLI porcelain and the
// edit seam use (both scan `doc.doc.to_markdown()`, which round-trips the
// canonical file byte-for-byte) — never body-relative.
// ---------------------------------------------------------------------------

#[test]
fn doc_codeblock_and_details_lines_and_offsets_are_file_relative() {
    let vault = temp_vault("frame-parity");
    let file_text = doc_with_elements();
    write_doc(&vault, "elements", &file_text);

    // Frame pin: the CLI porcelain and the edit seam both operate on
    // `to_markdown()`; the doc is canonical, so the file text on disk IS
    // that frame. Assert the round-trip so a serializer drift surfaces
    // here rather than silently re-basing the wire values.
    let doc = nask_core::doc::read_doc(&vault, "elements").expect("read doc");
    assert_eq!(doc.doc.to_markdown(), file_text, "canonical round-trip");

    // Parity: every listed position must equal what the scanner reports
    // over the full file text — what the CLI prints for the same doc and
    // what the edit seam's codeblock ops address.
    let out = list_elements(&vault, "elements", ListElement::Codeblock, &[], None)
        .expect("codeblock listing");
    let serde_json::Value::Array(wire) = serde_json::to_value(&out.items).unwrap() else {
        panic!("items serialize to an array");
    };
    let expected = nask_core::codeblock::codeblocks(&file_text);
    assert_eq!(wire.len(), expected.len(), "{wire:?}");
    for (item, block) in wire.iter().zip(&expected) {
        assert_eq!(item["index"], serde_json::json!(block.index), "{wire:?}");
        assert_eq!(
            item["start_line"],
            serde_json::json!(block.start_line),
            "{wire:?}"
        );
        assert_eq!(
            item["end_line"],
            serde_json::json!(block.end_line),
            "{wire:?}"
        );
        assert_eq!(
            item["start_offset"],
            serde_json::json!(block.start),
            "{wire:?}"
        );
        assert_eq!(item["end_offset"], serde_json::json!(block.end), "{wire:?}");
    }

    let out = list_elements(&vault, "elements", ListElement::Details, &[], None)
        .expect("details listing");
    let serde_json::Value::Array(wire) = serde_json::to_value(&out.items).unwrap() else {
        panic!("items serialize to an array");
    };
    let expected = nask_core::details::details_blocks(&file_text).blocks;
    assert_eq!(wire.len(), expected.len(), "{wire:?}");
    for (item, block) in wire.iter().zip(&expected) {
        assert_eq!(item["index"], serde_json::json!(block.index), "{wire:?}");
        assert_eq!(
            item["start_line"],
            serde_json::json!(block.start_line),
            "{wire:?}"
        );
        assert_eq!(
            item["end_line"],
            serde_json::json!(block.end_line),
            "{wire:?}"
        );
        assert_eq!(
            item["start_offset"],
            serde_json::json!(block.start),
            "{wire:?}"
        );
        assert_eq!(item["end_offset"], serde_json::json!(block.end), "{wire:?}");
    }
}

// ---------------------------------------------------------------------------
// item_id — the single-comment selector
// ---------------------------------------------------------------------------

/// A doc with a threaded comment: `c1` with two replies, and `c2`.
fn doc_with_thread() -> String {
    "---\nid: NASK-tttt00\ntype: doc\ntitle: Thread\ncreated: now\nupdated: now\n---\n\n# Thread\n\n## Comments\n\n```yaml\n- id: c1\n  author: alice\n  at: \"2026-08-20T10:00:00Z\"\n  body: Top note.\n  replies:\n    - id: c1-r1\n      author: bob\n      at: \"2026-08-20T11:00:00Z\"\n      body: First reply.\n    - id: c1-r2\n      author: carol\n      at: \"2026-08-20T12:00:00Z\"\n      body: Second reply.\n- id: c2\n  author: dave\n  at: \"2026-08-20T13:00:00Z\"\n  body: Second top.\n```\n".to_string()
}

#[test]
fn item_id_selects_a_top_level_comment_with_its_reply_subtree() {
    let vault = temp_vault("select-top");
    write_doc(&vault, "thread", &doc_with_thread());
    let out = list_elements(&vault, "thread", ListElement::Comment, &[], Some("c1"))
        .expect("selected listing");
    let wire = serde_json::to_value(&out.items).unwrap();
    assert_eq!(wire.as_array().unwrap().len(), 1, "one item only: {wire}");
    assert_eq!(wire[0]["id"], "c1");
    assert_eq!(wire[0]["body"], "Top note.");
    assert_eq!(wire[0]["replies"].as_array().unwrap().len(), 2);
    assert_eq!(wire[0]["replies"][0]["id"], "c1-r1");
    assert_eq!(wire[0]["replies"][1]["id"], "c1-r2");
    // The envelope keeps identity and version.
    assert_eq!(out.id, "NASK-tttt00");
    assert!(out.version.starts_with("sha256:"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn item_id_selects_a_reply_by_its_own_id_with_empty_replies() {
    let vault = temp_vault("select-reply");
    write_doc(&vault, "thread", &doc_with_thread());
    let out = list_elements(&vault, "thread", ListElement::Comment, &[], Some("c1-r1"))
        .expect("selected reply");
    let wire = serde_json::to_value(&out.items).unwrap();
    assert_eq!(wire.as_array().unwrap().len(), 1, "one item only: {wire}");
    assert_eq!(wire[0]["id"], "c1-r1");
    assert_eq!(wire[0]["body"], "First reply.");
    assert!(
        wire[0].get("replies").is_none(),
        "a reply carries no replies key (empty subtree): {wire}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn item_id_selection_reads_parsed_ids_not_the_raw_block_text() {
    // The selector addresses the parsed comment list, so a valid block in
    // a different YAML layout selects identically — the property that
    // keeps it independent of the stored comment format.
    let vault = temp_vault("select-flow-style");
    write_doc(
        &vault,
        "flow",
        "---\nid: NASK-ffff00\ntype: doc\ntitle: Flow\ncreated: now\nupdated: now\n---\n\n# Flow\n\n## Comments\n\n```yaml\n- {id: c1, author: alice, at: \"2026-08-20T10:00:00Z\", body: Flow top.}\n- {id: c2, author: bob, at: \"2026-08-20T11:00:00Z\", body: Flow second.}\n```\n",
    );
    let out = list_elements(&vault, "flow", ListElement::Comment, &[], Some("c2"))
        .expect("selected listing");
    let wire = serde_json::to_value(&out.items).unwrap();
    assert_eq!(wire[0]["id"], "c2");
    assert_eq!(wire[0]["body"], "Flow second.");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn item_id_unknown_rejects_loudly_naming_target_id_and_count() {
    let vault = temp_vault("select-missing");
    write_doc(&vault, "thread", &doc_with_thread());
    let error = list_elements(&vault, "thread", ListElement::Comment, &[], Some("c9"))
        .expect_err("an unknown comment id must reject loudly");
    let message = error.to_string();
    assert!(message.contains("c9"), "names the id: {message}");
    assert!(message.contains("thread"), "names the target: {message}");
    assert!(
        message.contains("4 comment(s)"),
        "names the thread count: {message}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn item_id_on_a_non_comment_element_rejects_loudly() {
    let vault = temp_vault("select-wrong-element");
    write_doc(&vault, "elements", &doc_with_elements());
    let error = list_elements(&vault, "elements", ListElement::Codeblock, &[], Some("c1"))
        .expect_err("item_id applies to the comment element only");
    let message = error.to_string();
    assert!(
        message.contains("item_id") && message.contains("comment"),
        "the rejection names the selector and its scope: {message}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn item_id_selects_live_and_archived_issue_comments() {
    let vault = temp_vault("select-issue");
    let mut issue = create_issue(&vault, "Threaded");
    issue
        .add_comment("Top.", "alice", "2026-08-20T10:00:00Z", None)
        .expect("add top");
    issue
        .add_comment("Reply.", "bob", "2026-08-20T11:00:00Z", Some("c1"))
        .expect("add reply");
    nask_core::issue::write_issue(&vault, &issue).expect("write issue");

    let out = list_elements(&vault, &issue.id, ListElement::Comment, &[], Some("c1"))
        .expect("live selection");
    let wire = serde_json::to_value(&out.items).unwrap();
    assert_eq!(wire[0]["id"], "c1");
    assert_eq!(wire[0]["replies"][0]["id"], "c1-r1");
    assert_eq!(out.target, TargetKind::LiveIssue);

    // The archived record selects the same way.
    let id = archive_an_issue(&vault, &issue.id);
    let out = list_elements(&vault, &id, ListElement::Comment, &[], Some("c1-r1"))
        .expect("archived selection");
    let wire = serde_json::to_value(&out.items).unwrap();
    assert_eq!(wire[0]["id"], "c1-r1");
    assert_eq!(wire[0]["body"], "Reply.");
    assert_eq!(out.target, TargetKind::ArchivedIssue);
    fs::remove_dir_all(&vault.root).ok();
}
