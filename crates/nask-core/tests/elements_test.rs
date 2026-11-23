// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The unified `elements` read seam.
//!
//! Contract under test:
//! - [`unified::elements`] resolves any doc/issue target through the
//!   shared target resolver and serves ONE view per call: the `map`
//!   kind catalogue or one of the six element kinds over the existing
//!   scanners (codeblock/details/link/wikilink/related/subtask).
//! - Unsupported view×entity combinations reject LOUDLY per request
//!   (the `edit` seam's `supports()` convention); plain Markdown is never
//!   an element target.
//! - Section scoping exists only for the link/wikilink views; every
//!   other view covers the whole entity and rejects a non-empty section
//!   instead of silently ignoring it.
//! - The `limit`/`offset` window rides the shared `paginate` seam:
//!   `limit: 0` rejects loudly and `total` reports the pre-window count.
//! - The retired views (`comment`, `supersedes`, `deps`) reject loudly
//!   at deserialization, naming their successors (`comments`, `read`).
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fmt::Write as _;
use std::fs;

use nask_core::target::TargetKind;
use nask_core::unified::{ElementView, ElementsError, ElementsResult, PaginateError, elements};
use nask_core::vault::Vault;

/// The generous window most listing tests use; the window itself is
/// exercised by the dedicated tests below.
const WINDOW: usize = 100;

fn temp_vault(name: &str) -> Vault {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-elements-{name}-{}",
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

/// A doc with one of every doc-legal element: a fenced code block, a
/// details block (with a stray close), a link and a wikilink inside named
/// sections, a `## Related` entry, and a threaded comment in the managed
/// `## Comments` section.
fn doc_with_elements() -> String {
    "---\nid: NASK-bbbb00\ntype: doc\ntitle: Elements\ncreated: now\nupdated: now\nsupersedes:\n  - NASK-aaaa00\nsuperseded_by:\n  - NASK-cccc00\n---\n\n# Elements\n\n## Code\n\n```rust\nfn main() {}\n```\n\n## Fold\n\n<details>\n<summary>Gate output</summary>\nAll green.\n</details>\n\n</details>\n\n## References\n\n[spec](https://example.com/spec)\n\n## Wiki\n\n[[NASK-aaaa00|the epic]]\n\n## Related\n\n- [tracked by](https://example.com/t)\n\n## Comments\n\n```yaml\n- id: c1\n  author: alice\n  at: \"2026-08-20T10:00:00Z\"\n  body: First note.\n```\n".to_string()
}

/// A doc whose `## Refs` section carries `count` markdown links, for the
/// window tests.
fn doc_with_links(count: usize) -> String {
    let mut links = String::new();
    for index in 1..=count {
        let _ = writeln!(links, "[{index}](https://example.com/{index})");
    }
    format!(
        "---\nid: NASK-wind00\ntype: doc\ntitle: Window\ncreated: now\nupdated: now\n---\n\n# Window\n\n## Refs\n\n{links}"
    )
}

// ---------------------------------------------------------------------------
// Doc-side listings
// ---------------------------------------------------------------------------

#[test]
fn doc_codeblock_listing_reports_blocks_version_and_window() {
    let vault = temp_vault("codeblocks");
    write_doc(&vault, "elements", &doc_with_elements());

    let out = elements(&vault, "elements", ElementView::Codeblock, &[], WINDOW, 0)
        .expect("codeblock listing");
    let wire = serde_json::to_value(&out).unwrap();
    assert_eq!(wire["view"], "codeblock", "{wire:?}");
    let ElementsResult::Codeblock(listing) = &out else {
        panic!("expected the codeblock arm: {out:?}");
    };
    assert_eq!(listing.id, "NASK-bbbb00");
    assert_eq!(listing.target, TargetKind::ImportedDoc);
    assert!(
        listing.version.starts_with("sha256:"),
        "{}",
        listing.version
    );
    assert_eq!(listing.limit, WINDOW, "the window echo: {wire:?}");
    assert_eq!(listing.offset, 0, "the window echo: {wire:?}");
    assert_eq!(listing.total, 2, "the pre-window count: {wire:?}");
    assert_eq!(listing.stray_closes, [] as [usize; 0]);
    let serde_json::Value::Array(items) = serde_json::to_value(&listing.items).unwrap() else {
        panic!("items serialize to an array");
    };
    // Two fenced blocks: the rust block in `## Code` AND the legacy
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

    let out = elements(&vault, "elements", ElementView::Details, &[], WINDOW, 0)
        .expect("details listing");
    let wire = serde_json::to_value(&out).unwrap();
    assert_eq!(wire["view"], "details");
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

    // Section paths are ROOT-ANCHORED heading paths (first segment is
    // the H1 title).
    let scoped = elements(
        &vault,
        "elements",
        ElementView::Link,
        &["Elements", "References"],
        WINDOW,
        0,
    )
    .expect("section-scoped link listing");
    let ElementsResult::Link(listing) = &scoped else {
        panic!("expected the link arm: {scoped:?}");
    };
    let wire = serde_json::to_value(&listing.items).unwrap();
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
    let error = elements(&vault, "elements", ElementView::Link, &[], WINDOW, 0).unwrap_err();
    assert!(
        error.to_string().contains("section"),
        "empty section stays a loud section error: {error}"
    );
}

#[test]
fn doc_wikilink_listing_is_section_scoped() {
    let vault = temp_vault("wikilinks");
    write_doc(&vault, "elements", &doc_with_elements());

    let scoped = elements(
        &vault,
        "elements",
        ElementView::Wikilink,
        &["Elements", "Wiki"],
        WINDOW,
        0,
    )
    .expect("section-scoped wikilink listing");
    let ElementsResult::Wikilink(listing) = &scoped else {
        panic!("expected the wikilink arm: {scoped:?}");
    };
    let wire = serde_json::to_value(&listing.items).unwrap();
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
    let out = elements(
        &vault,
        "wikialias",
        ElementView::Wikilink,
        &["Wiki Alias", "Wiki"],
        WINDOW,
        0,
    )
    .expect("wikilink listing");
    let ElementsResult::Wikilink(listing) = &out else {
        panic!("expected the wikilink arm: {out:?}");
    };
    let wire = serde_json::to_value(&listing.items).unwrap();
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
fn doc_related_listing_reports_kind_label_target() {
    let vault = temp_vault("doc-related");
    write_doc(
        &vault,
        "related",
        "---\nid: NASK-cccc00\ntype: doc\ntitle: Related\ncreated: now\nupdated: now\n---\n\n# Related\n\n## Related\n\n- [tracked by](https://example.com/t)\n- [[NASK-bbbb00|sibling]]\n",
    );
    let out =
        elements(&vault, "related", ElementView::Related, &[], WINDOW, 0).expect("related listing");
    let ElementsResult::Related(listing) = &out else {
        panic!("expected the related arm: {out:?}");
    };
    let wire = serde_json::to_value(&listing.items).unwrap();
    assert_eq!(
        wire,
        serde_json::json!([
            {"element": "related", "index": 1, "kind": "link", "label": "tracked by", "target": "https://example.com/t"},
            {"element": "related", "index": 2, "kind": "wikilink", "label": "sibling", "target": "NASK-bbbb00"},
        ]),
        "{wire:?}"
    );
    // The retired edge fields are gone from the envelope entirely.
    let envelope = serde_json::to_value(&out).unwrap();
    for field in [
        "supersedes",
        "superseded_by",
        "blocked_by",
        "blocks",
        "comment",
    ] {
        assert!(
            envelope.get(field).is_none(),
            "the envelope carries no {field}: {envelope:?}"
        );
    }
}

#[test]
fn doc_link_and_related_listings_report_code_span_labels() {
    let vault = temp_vault("code-span-labels");
    write_doc(
        &vault,
        "labels",
        "---\nid: NASK-lab001\ntype: doc\ntitle: Labels\ncreated: now\nupdated: now\n---\n\n# Labels\n\n## Refs\n\n[`docs/a.md`](docs/a.md)\n\n## Related\n\n- [`docs/b.md`](docs/b.md)\n",
    );
    let out = elements(
        &vault,
        "labels",
        ElementView::Link,
        &["Labels", "Refs"],
        WINDOW,
        0,
    )
    .expect("links");
    let ElementsResult::Link(listing) = &out else {
        panic!("expected the link arm: {out:?}");
    };
    assert_eq!(
        serde_json::to_value(&listing.items).unwrap(),
        serde_json::json!([
            {"element": "link", "index": 1, "label": "`docs/a.md`", "uri": "docs/a.md"},
        ])
    );
    let out = elements(&vault, "labels", ElementView::Related, &[], WINDOW, 0).expect("related");
    let ElementsResult::Related(listing) = &out else {
        panic!("expected the related arm: {out:?}");
    };
    assert_eq!(
        serde_json::to_value(&listing.items).unwrap(),
        serde_json::json!([
            {"element": "related", "index": 1, "kind": "link", "label": "`docs/b.md`", "target": "docs/b.md"},
        ])
    );
}

// ---------------------------------------------------------------------------
// The `map` view — the target-scoped kind catalogue
// ---------------------------------------------------------------------------

#[test]
fn map_view_lists_the_doc_legal_kinds_with_section_scoping() {
    let vault = temp_vault("map-doc");
    write_doc(&vault, "elements", &doc_with_elements());

    let out = elements(&vault, "elements", ElementView::Map, &[], WINDOW, 0).expect("map view");
    let wire = serde_json::to_value(&out).unwrap();
    assert_eq!(wire["view"], "map", "{wire:?}");
    assert_eq!(wire["id"], "NASK-bbbb00");
    assert!(
        wire["version"]
            .as_str()
            .is_some_and(|v| v.starts_with("sha256:")),
        "{wire:?}"
    );
    assert_eq!(
        wire["supported"],
        serde_json::json!([
            {"view": "codeblock", "section_scoped": false},
            {"view": "details", "section_scoped": false},
            {"view": "link", "section_scoped": true},
            {"view": "wikilink", "section_scoped": true},
            {"view": "related", "section_scoped": false},
        ]),
        "the doc catalogue is generated from supports(): {wire:?}"
    );
}

#[test]
fn map_view_lists_the_issue_legal_kinds_for_live_and_archived() {
    let vault = temp_vault("map-issue");
    let issue = create_issue(&vault, "catalogue host");

    let out = elements(&vault, &issue.id, ElementView::Map, &[], WINDOW, 0).expect("issue map");
    let wire = serde_json::to_value(&out).unwrap();
    assert_eq!(
        wire["supported"],
        serde_json::json!([
            {"view": "related", "section_scoped": false},
            {"view": "subtask", "section_scoped": false},
        ]),
        "{wire:?}"
    );
    assert_eq!(wire["target"], "issue");

    // The archived record serves the same catalogue.
    let id = archive_an_issue(&vault, &issue.id);
    let out = elements(&vault, &id, ElementView::Map, &[], WINDOW, 0).expect("archived map");
    let wire = serde_json::to_value(&out).unwrap();
    assert_eq!(wire["target"], "archived");
    assert_eq!(
        wire["supported"],
        serde_json::json!([
            {"view": "related", "section_scoped": false},
            {"view": "subtask", "section_scoped": false},
        ]),
        "{wire:?}"
    );
}

#[test]
fn map_view_rejects_plain_markdown_and_section_scoping() {
    let vault = temp_vault("map-reject");
    write_doc(&vault, "plain-note", "# Plain\n\nbody\n");
    let error = elements(
        &vault,
        "docs/plain-note.md",
        ElementView::Map,
        &[],
        WINDOW,
        0,
    )
    .unwrap_err();
    assert!(
        error.to_string().to_lowercase().contains("plain markdown"),
        "plain Markdown is never an element target: {error}"
    );

    write_doc(&vault, "elements", &doc_with_elements());
    let error = elements(&vault, "elements", ElementView::Map, &["Code"], WINDOW, 0).unwrap_err();
    assert!(
        error.to_string().contains("section"),
        "the catalogue covers the whole entity: {error}"
    );
}

// ---------------------------------------------------------------------------
// Issue-side listings (live AND archived — `issue::read_issue` is
// archive-aware, the shared resolution path)
// ---------------------------------------------------------------------------

#[test]
fn issue_related_and_subtask_listings() {
    let vault = temp_vault("issue-elements");
    let issue = create_issue(&vault, "element host");
    // Give the issue a Subtasks checklist and a Related entry.
    let mut fresh = nask_core::issue::read_issue(&vault, &issue.id).expect("read");
    fresh.body = format!(
        "{}\n\n## Subtasks\n\n- [x] one\n- [ ] two\n\n## Related\n\n- [[{}]]\n",
        "First paragraph.", issue.id
    );
    nask_core::issue::write_issue(&vault, &fresh).expect("write issue");

    let subtasks =
        elements(&vault, &issue.id, ElementView::Subtask, &[], WINDOW, 0).expect("subtask listing");
    let ElementsResult::Subtask(listing) = &subtasks else {
        panic!("expected the subtask arm: {subtasks:?}");
    };
    let wire = serde_json::to_value(&listing.items).unwrap();
    assert_eq!(
        wire,
        serde_json::json!([
            {"element": "subtask", "index": 1, "done": true, "text": "one"},
            {"element": "subtask", "index": 2, "done": false, "text": "two"},
        ]),
        "{wire:?}"
    );
    assert_eq!(listing.id, issue.id);
    assert!(listing.version.starts_with("sha256:"));

    let related =
        elements(&vault, &issue.id, ElementView::Related, &[], WINDOW, 0).expect("related listing");
    let ElementsResult::Related(listing) = &related else {
        panic!("expected the related arm: {related:?}");
    };
    let wire = serde_json::to_value(&listing.items).unwrap();
    assert_eq!(wire[0]["element"], "related", "{wire:?}");
    assert_eq!(wire[0]["kind"], "wikilink");
    assert_eq!(wire[0]["target"], issue.id);
}

#[test]
fn archived_issue_still_resolves_for_issue_side_elements() {
    let vault = temp_vault("archived-elements");
    let issue = create_issue(&vault, "to archive");
    let id = archive_an_issue(&vault, &issue.id);

    let out =
        elements(&vault, &id, ElementView::Subtask, &[], WINDOW, 0).expect("archived listing");
    let ElementsResult::Subtask(listing) = &out else {
        panic!("expected the subtask arm: {out:?}");
    };
    assert_eq!(listing.target, TargetKind::ArchivedIssue);
    assert_eq!(listing.id, id);
    assert_eq!(listing.items, [] as [nask_core::unified::ElementItem; 0]);
}

// ---------------------------------------------------------------------------
// The window: limit/offset through the shared paginate seam
// ---------------------------------------------------------------------------

#[test]
fn window_caps_items_and_reports_total_beside_the_echo() {
    let vault = temp_vault("window");
    write_doc(&vault, "window", &doc_with_links(25));

    let out = elements(
        &vault,
        "window",
        ElementView::Link,
        &["Window", "Refs"],
        2,
        1,
    )
    .expect("windowed link listing");
    let wire = serde_json::to_value(&out).unwrap();
    assert_eq!(wire["view"], "link", "{wire:?}");
    assert_eq!(wire["limit"], 2, "{wire:?}");
    assert_eq!(wire["offset"], 1, "{wire:?}");
    assert_eq!(wire["total"], 25, "the pre-window count: {wire:?}");
    let items = wire["items"].as_array().expect("items");
    assert_eq!(items.len(), 2, "the window keeps at most `limit`: {wire:?}");
    assert_eq!(items[0]["uri"], "https://example.com/2", "{wire:?}");

    // An offset past the end yields an empty page (not an error) with
    // the pre-window count intact.
    let out = elements(
        &vault,
        "window",
        ElementView::Link,
        &["Window", "Refs"],
        3,
        25,
    )
    .expect("offset past the end");
    let wire = serde_json::to_value(&out).unwrap();
    assert_eq!(wire["total"], 25, "{wire:?}");
    assert_eq!(
        wire["items"].as_array().expect("items").as_slice(),
        [] as [serde_json::Value; 0]
    );
}

#[test]
fn window_limit_zero_rejects_loudly() {
    let vault = temp_vault("window-zero");
    write_doc(&vault, "window", &doc_with_links(3));

    let error = elements(
        &vault,
        "window",
        ElementView::Link,
        &["Window", "Refs"],
        0,
        0,
    )
    .unwrap_err();
    assert!(
        matches!(error, ElementsError::Paginate(PaginateError::LimitZero)),
        "limit 0 is the typed loud misuse: {error:?}"
    );
    assert!(error.to_string().contains("limit must be >= 1"), "{error}");
}

#[test]
fn map_view_ignores_a_positive_window_and_limit_zero_rejects() {
    let vault = temp_vault("map-window");
    write_doc(&vault, "elements", &doc_with_elements());

    // The catalogue is windowless: a positive limit/offset has no
    // effect (the payload is a fixed, bounded catalogue).
    let plain = elements(&vault, "elements", ElementView::Map, &[], WINDOW, 0).expect("map");
    let windowed = elements(&vault, "elements", ElementView::Map, &[], 3, 2)
        .expect("a positive window on map stays accepted");
    assert_eq!(plain, windowed, "the window has no effect on the catalogue");

    // `limit: 0` rejects loudly on every view — map included.
    let error = elements(&vault, "elements", ElementView::Map, &[], 0, 0).unwrap_err();
    assert!(
        matches!(error, ElementsError::Paginate(PaginateError::LimitZero)),
        "map must reject a zero limit through the shared seam: {error:?}"
    );
}

// ---------------------------------------------------------------------------
// Loud rejections: unsupported combos, retired views, section misuse
// ---------------------------------------------------------------------------

#[test]
fn doc_only_kinds_reject_issue_targets_loudly() {
    let vault = temp_vault("reject-doc-only");
    let issue = create_issue(&vault, "no codeblocks");
    for view in [
        ElementView::Codeblock,
        ElementView::Details,
        ElementView::Link,
        ElementView::Wikilink,
    ] {
        let error = elements(&vault, &issue.id, view, &[], WINDOW, 0).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("issue") && message.contains("doc"),
            "{view:?} must name both entities in the rejection: {message}"
        );
    }
}

#[test]
fn issue_only_subtask_rejects_doc_targets_loudly() {
    let vault = temp_vault("reject-subtask");
    write_doc(&vault, "elements", &doc_with_elements());
    let error = elements(&vault, "elements", ElementView::Subtask, &[], WINDOW, 0).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("doc") && message.contains("issue"),
        "the subtask rejection must name both entities: {message}"
    );
}

#[test]
fn plain_markdown_is_never_an_element_target() {
    let vault = temp_vault("reject-plain");
    write_doc(&vault, "plain-note", "# Plain\n\nbody\n");
    let error = elements(
        &vault,
        "docs/plain-note.md",
        ElementView::Codeblock,
        &[],
        WINDOW,
        0,
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("plain Markdown") || message.contains("plain markdown"),
        "the plain-markdown rejection must name the target kind: {message}"
    );
}

#[test]
fn section_scoping_on_whole_entity_views_rejects_loudly() {
    let vault = temp_vault("reject-section");
    write_doc(&vault, "elements", &doc_with_elements());
    for view in [ElementView::Codeblock, ElementView::Related] {
        let error = elements(&vault, "elements", view, &["Code"], WINDOW, 0).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("section"),
            "{view:?} must reject section scoping loudly: {message}"
        );
    }
    // The empty section stays the whole-entity default for those.
    let out = elements(&vault, "elements", ElementView::Codeblock, &[], WINDOW, 0)
        .expect("empty section = whole entity");
    let ElementsResult::Codeblock(listing) = &out else {
        panic!("expected the codeblock arm: {out:?}");
    };
    // Two fenced blocks: the rust block plus the managed Comments YAML
    // fence.
    assert_eq!(listing.items.len(), 2);
}

#[test]
fn unknown_targets_stay_loud_not_found() {
    let vault = temp_vault("reject-missing");
    let error = elements(&vault, "NASK-zzzzzz", ElementView::Related, &[], WINDOW, 0).unwrap_err();
    assert!(
        error.to_string().to_lowercase().contains("not"),
        "missing targets error loudly: {error}"
    );
}

#[test]
fn retired_views_reject_loudly_naming_their_successors() {
    // `comment` retires to the comments surface.
    let error = serde_json::from_value::<ElementView>(serde_json::json!("comment")).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("comments"),
        "the comment rejection names the comments tool: {message}"
    );

    // `supersedes`/`deps` retire to the read surface.
    for retired in ["supersedes", "deps"] {
        let error = serde_json::from_value::<ElementView>(serde_json::json!(retired)).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("read"),
            "the {retired} rejection names the read tool: {message}"
        );
    }

    // Unknown values name the full valid set.
    let error = serde_json::from_value::<ElementView>(serde_json::json!("bogus")).unwrap_err();
    let message = error.to_string();
    for view in [
        "map",
        "codeblock",
        "details",
        "link",
        "wikilink",
        "related",
        "subtask",
    ] {
        assert!(
            message.contains(view),
            "the unknown-view rejection lists {view}: {message}"
        );
    }
}

// ---------------------------------------------------------------------------
// Wire contract
// ---------------------------------------------------------------------------

#[test]
fn view_wire_values_are_the_stable_lowercase_tags() {
    for (view, tag) in [
        (ElementView::Map, "map"),
        (ElementView::Codeblock, "codeblock"),
        (ElementView::Details, "details"),
        (ElementView::Link, "link"),
        (ElementView::Wikilink, "wikilink"),
        (ElementView::Related, "related"),
        (ElementView::Subtask, "subtask"),
    ] {
        assert_eq!(serde_json::to_value(view).unwrap(), serde_json::json!(tag));
        let parsed: ElementView = serde_json::from_value(serde_json::json!(tag)).unwrap();
        assert_eq!(parsed, view, "the {tag} tag round-trips");
    }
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
    let out = elements(&vault, "elements", ElementView::Codeblock, &[], WINDOW, 0)
        .expect("codeblock listing");
    let ElementsResult::Codeblock(listing) = &out else {
        panic!("expected the codeblock arm: {out:?}");
    };
    let serde_json::Value::Array(wire) = serde_json::to_value(&listing.items).unwrap() else {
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

    let out = elements(&vault, "elements", ElementView::Details, &[], WINDOW, 0)
        .expect("details listing");
    let ElementsResult::Details(listing) = &out else {
        panic!("expected the details arm: {out:?}");
    };
    let serde_json::Value::Array(wire) = serde_json::to_value(&listing.items).unwrap() else {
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

/// A register entry's element listings report the entry, not an identity
/// the caller cannot resolve: on a registered file that still carries a
/// stale `id:` and a differing `type:`, the `map`, `related` and
/// `codeblock` views report the caller's reference, as the comments read
/// does. A frontmatter-free register entry reports its reference too — the
/// stale block changes nothing — and a managed docs-tree doc reports its
/// own frontmatter id.
#[test]
fn every_element_listing_attributes_the_register_entry_not_the_stale_block() {
    let vault = temp_vault("register-elements");
    fs::write(
        vault.root.join("README.md"),
        "---\nid: \"NASK-fm0001\"\ntype: \"adr\"\ntitle: \"Readme\"\n---\n\n\
         # Readme\n\n## Code\n\n```rust\nfn main() {}\n```\n\n\
         ## Related\n\n- [Example](https://example.com)\n",
    )
    .unwrap();
    fs::write(
        vault.root.join("GUIDE.md"),
        "# Guide\n\n## Code\n\n```rust\nfn guide() {}\n```\n\n\
         ## Related\n\n- [Guide](https://example.com/guide)\n",
    )
    .unwrap();
    write_doc(
        &vault,
        "managed",
        "---\nid: NASK-mng001\ntype: doc\ntitle: Managed\n\
         created: now\nupdated: now\n---\n\n# Managed\n\n\
         ## Code\n\n```rust\nfn managed() {}\n```\n\n\
         ## Related\n\n- [Managed](https://example.com/managed)\n",
    );
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n  GUIDE.md: raw\n"),
    )
    .unwrap();

    for view in [
        ElementView::Map,
        ElementView::Related,
        ElementView::Codeblock,
    ] {
        for (reference, expected) in [
            ("README", "README"),
            ("./README.md", "./README.md"),
            ("GUIDE", "GUIDE"),
            ("managed", "NASK-mng001"),
        ] {
            let listing = elements(&vault, reference, view, &[], WINDOW, 0)
                .unwrap_or_else(|error| panic!("{view:?} serves {reference:?}: {error}"));
            assert_eq!(
                element_listing_id(&listing),
                expected,
                "{view:?} on {reference:?} reports the entry, not the frontmatter id"
            );
        }
    }
}

/// The id one element listing reports.
fn element_listing_id(result: &ElementsResult) -> &str {
    match result {
        ElementsResult::Map(map) => map.id.as_str(),
        ElementsResult::Codeblock(listing) | ElementsResult::Related(listing) => {
            listing.id.as_str()
        }
        other => panic!("expected a map/related/codeblock arm: {other:?}"),
    }
}
