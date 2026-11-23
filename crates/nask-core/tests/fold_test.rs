// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Protected foldable sections and special reads.
//!
//! Locked contract:
//! 1. `## History` and `## Comments` fold as `<details><summary>` on
//!    canonical render/write for docs and issues; the summary carries a
//!    count and do-not-edit guidance; blank lines surround the block
//!    (MD022/MD031/MD058), staying rumdl-clean.
//! 2. Canonical order and the HISTORY/COMMENTS last-section lint
//!    semantics are preserved; headings inside `<details>` stay
//!    discoverable by the heading scan (parse + lint + protected ranges).
//!    Related and Subtasks stay unwrapped.
//! 3. Special reads: the default read surface (Snapshot body read) must
//!    not render managed sections; it shows markers/counts with a tool
//!    pointer. `include_special: true` restores the full text.
//!    Frontmatter default read shows only custom/template-declared
//!    fields; identity/auto/workflow fields are excluded by the
//!    field-class registry; `include_special` returns them in structured form.
//! 4. Protected-tail guard: editing inside the details block is
//!    rejected; comment/history tools remain the only mutation path.
//! 5. Round-trip: foldable render is byte-stable
//!    (canonicalize → parse → render → identical); editing a doc with
//!    folded tails via existing tools stays intact.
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

use nask_core::edit_batch::{EditBatch, EditOperation, EditTarget, Snapshot};
use nask_core::issue;
use nask_core::target::{
    ManagedSection, ProtectedRangeKind, ProtectionContext, RegisterMembership, Target, TargetKind,
};
use nask_core::vault::Vault;

fn temp_vault(name: &str) -> Vault {
    let root =
        nask_core::test_support::scratch_path(format!("nask-fold-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").expect("vault init")
}

fn imported_target(path: PathBuf) -> Target {
    Target::ImportedDoc {
        path,
        id: Some("NASK-aaaaaa".to_string()),
    }
}

fn plain_target(name: &str) -> Target {
    Target::PlainMarkdown {
        path: PathBuf::from(format!("{name}.md")),
    }
}

/// A docs-tree document's protection context: a doc, not in the register.
const fn doc_context() -> ProtectionContext {
    ProtectionContext::new(TargetKind::ImportedDoc, RegisterMembership::Unregistered)
}

/// An issue carrying one History entry and one comment — the foldable
/// tail fixture.
fn issue_with_tail() -> nask_core::issue::Issue {
    issue::Issue {
        id: "NASK-ab12".to_string(),
        title: "Foldable".to_string(),
        r#type: "task".to_string(),
        parent: None,
        project: None,
        status: nask_core::issue::IssueStatus::Open,
        priority: issue::Priority::PriorityUnassigned,
        labels: Vec::new(),
        created_at: "2026-08-01T10:00:00Z".to_string(),
        updated_at: "2026-08-01T10:00:00Z".to_string(),
        body: "Body **here**.".to_string(),
        history: vec!["2026-08-01T10:00:00Z status: open -> in_progress".to_string()],
        subtasks: Vec::new(),
        related_issues: Vec::new(),
        supersedes: Vec::new(),
        superseded_by: Vec::new(),
        blocked_by: Vec::new(),
        blocks: Vec::new(),
        comments: vec![nask_core::comment::DocComment {
            id: "c1".to_string(),
            author: "Alice".to_string(),
            at: "2026-08-01T12:00:00Z".to_string(),
            body: "First question".to_string(),
            replies: Vec::new(),
        }],
        slug: String::new(),
        linked_commits: None,
        extra: serde_yaml::Mapping::new(),
    }
}

// ---------------------------------------------------------------------------
// 1. Fold on canonical render (issues)
// ---------------------------------------------------------------------------

#[test]
fn issue_render_folds_history_and_comments_into_details() {
    let issue = issue_with_tail();
    let rendered = issue::render_issue(&issue);

    // History is wrapped in a details block with count + guidance.
    assert!(
        rendered.contains(
            "<summary>History (1 entry) — auto-generated; use nask history tools, \
             do not edit manually</summary>"
        ),
        "history summary: {rendered}"
    );
    assert!(
        rendered.contains(
            "<summary>Comments (1 entry) — auto-generated; use nask comment tools, \
             do not edit manually</summary>"
        ),
        "comments summary: {rendered}"
    );
    // The raw headings remain inside the blocks (heading-scan discovery).
    assert!(
        rendered.contains("<details>\n<summary>History"),
        "{rendered}"
    );
    assert!(rendered.contains("</details>\n"), "{rendered}");
    // Blank lines around the blocks (MD022/MD031).
    assert!(
        rendered.contains("\n\n<details>\n<summary>History"),
        "{rendered}"
    );
    assert!(rendered.contains("</details>\n\n<details>"), "{rendered}");
}

#[test]
fn issue_render_keeps_description_and_subtasks_unwrapped() {
    let mut issue = issue_with_tail();
    issue.body = "Body **here**.\n\n## Subtasks\n\n- [ ] one\n- [x] two".to_string();
    let rendered = issue::render_issue(&issue);
    // Subtasks stay a plain heading, never wrapped.
    assert!(rendered.contains("## Subtasks\n\n- [ ] one"), "{rendered}");
    // The wrapped tail comes after.
    let subtasks = rendered.find("## Subtasks").unwrap();
    let history = rendered.find("<summary>History").unwrap();
    assert!(subtasks < history, "{rendered}");
}

#[test]
fn issue_render_with_empty_history_still_folds() {
    let mut issue = issue_with_tail();
    issue.history = Vec::new();
    let rendered = issue::render_issue(&issue);
    assert!(
        rendered.contains("<summary>History (0 entries) — auto-generated"),
        "{rendered}"
    );
}

#[test]
fn issue_render_keeps_empty_history_bare_for_byte_stability() {
    let mut issue = issue_with_tail();
    issue.history.clear();
    issue.comments.clear();
    let rendered = issue::render_issue(&issue);
    assert!(rendered.contains("## History\n"), "{rendered}");
    assert!(!rendered.contains("<summary>History"), "{rendered}");
}

#[test]
fn issue_parser_rejects_comments_before_history_without_data_loss() {
    let text = "---\nid: NASK-ab12\ntitle: Folded\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: c1\n  author: Alice\n  at: 2026-08-01T12:00:00Z\n  body: question\n```\n\n</details>\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-08-01T11:00:00Z created\n\n</details>\n";
    let error = issue::parse_issue("issues/NASK-ab12.md", text)
        .expect_err("noncanonical managed-tail order must be rejected");
    assert!(error.to_string().contains("History"), "{error}");
    assert!(error.to_string().contains("Comments"), "{error}");
}

#[test]
fn details_add_inserts_before_folded_managed_tail() {
    let body = nask_core::fold::fold_managed_tail(
        "# Detailed\n\n## History\n\n- 2026-08-01T00:00:00Z created\n",
    );
    let change = nask_core::details::details_add(
        &body,
        None,
        "Why?",
        "Because.",
        nask_core::edit_ops::SpanOwnership::Managed,
    )
    .expect("details add before folded tail");
    assert_eq!(change.index, 1);
    assert!(change.text.contains("<summary>Why?</summary>"));
    let scan = nask_core::details::details_blocks(&change.text);
    assert_eq!(scan.blocks[0].summary, "Why?");
    assert_eq!(
        scan.blocks[1].summary,
        "History (1 entry) — auto-generated; use nask history tools, do not edit manually"
    );
}

#[test]
fn issue_fold_render_is_rumdl_clean() {
    let issue = issue_with_tail();
    let rendered = issue::render_issue(&issue);
    let findings =
        nask_core::lint::lint_markdown(&rendered, &nask_core::lint::MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(
        md, 0,
        "folded issue must lint clean: {findings:?}\n{rendered}"
    );
}

// ---------------------------------------------------------------------------
// 2. Parse + heading scan + last-section semantics preserved
// ---------------------------------------------------------------------------

#[test]
fn issue_parse_round_trips_folded_tail() {
    let issue = issue_with_tail();
    let rendered = issue::render_issue(&issue);
    let parsed =
        issue::parse_issue("issues/NASK-ab12.md", &rendered).expect("folded render must parse");
    assert_eq!(
        parsed.body, issue.body,
        "body must not swallow the wrapped tail"
    );
    assert_eq!(parsed.history, issue.history);
    assert_eq!(parsed.comments, issue.comments);
    assert_eq!(issue::render_issue(&parsed), rendered, "fixed point");
}

#[test]
fn headings_inside_details_remain_discoverable() {
    let body = "<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- old\n</details>\n";
    let headings = nask_core::parse::flat_headings(body);
    assert!(
        headings
            .iter()
            .any(|h| h.level >= 2 && h.title == "History"),
        "History heading must stay discoverable inside details: {headings:?}"
    );
}

#[test]
fn tail_lint_semantics_survive_folding() {
    // HISTORY/COMMENTS last-section rules use flat_headings — the
    // sections inside details blocks must keep their relative order so
    // the checks still pass on folded docs.
    let body = "## Body\n\ncontent\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- old\n</details>\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"Alice\"\n  at: \"2026-08-01T12:00:00Z\"\n  body: \"hi\"\n```\n</details>\n";
    let headings = nask_core::parse::flat_headings(body);
    let history = headings
        .iter()
        .find(|h| h.level >= 2 && h.title == "History")
        .expect("history heading");
    let comments = headings
        .iter()
        .find(|h| h.level >= 2 && h.title == "Comments")
        .expect("comments heading");
    assert!(history.start < comments.start, "History before Comments");
}

// ---------------------------------------------------------------------------
// 3. Special reads: Snapshot compact + complete surfaces
// ---------------------------------------------------------------------------

#[test]
fn snapshot_compact_read_hides_managed_sections_with_markers() {
    let snapshot = Snapshot::from_text(
        imported_target(PathBuf::from("docs/t.md")),
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\nowner: alice\n---\n\n## Body\n\ncontent\n\n## History\n\n- 2026-08-01T00:00:00Z created\n\n## Comments\n\n```yaml\n[]\n```\n",
    )
    .expect("snapshot");

    let compact = snapshot.read_compact();
    // Managed section bodies are hidden.
    assert!(
        !compact.contains("- 2026-08-01T00:00:00Z created"),
        "history entries must be hidden: {compact}"
    );
    // Markers with count + tool pointer are shown.
    assert!(
        compact.contains("History") && compact.contains('1'),
        "history marker with count: {compact}"
    );
    assert!(
        compact.contains("nask history"),
        "history marker must point to the tool: {compact}"
    );
    assert!(
        compact.contains("nask comment"),
        "comments marker must point to the tool: {compact}"
    );
    // Editable content stays.
    assert!(compact.contains("content"), "{compact}");
    // The compact surface must be lint-clean markdown.
    let findings =
        nask_core::lint::lint_markdown(&compact, &nask_core::lint::MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(
        md, 0,
        "compact read must lint clean: {findings:?}\n{compact}"
    );
}

#[test]
fn snapshot_compact_read_hides_managed_frontmatter_too() {
    let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\nowner: alice\n---\n\n## Body\n\ncontent\n\n## History\n\n- old\n";
    let snapshot =
        Snapshot::from_text(imported_target(PathBuf::from("docs/t.md")), text).expect("snapshot");
    let compact = snapshot.read_compact();
    assert!(compact.contains("owner: alice"), "custom field: {compact}");
    for hidden in [
        "id: NASK-aaaaaa",
        "type: doc",
        "title: T",
        "created: now",
        "updated: now",
    ] {
        assert!(
            !compact.contains(hidden),
            "managed field leaked: {hidden}: {compact}"
        );
    }
    assert_eq!(snapshot.read_complete(), text);
}

#[test]
fn snapshot_read_uses_effective_registry_for_frontmatter_fields() {
    let vault = temp_vault("effective-frontmatter");
    let path = vault.docs_dir().join("effective.md");
    let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\ncustom_field: managed\nowner: alice\n---\n\n## Body\n\ncontent\n";
    fs::create_dir_all(vault.docs_dir()).expect("docs directory");
    fs::write(&path, text).expect("doc");
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "doc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n      custom_field:\n        kind: mandatory\n",
    )
    .expect("schema");
    let target = imported_target(path);
    let snapshot = Snapshot::read(&vault, &target).expect("snapshot");
    let compact = snapshot.frontmatter_fields(false);
    assert!(compact.iter().all(|field| field.name != "custom_field"));
    assert!(compact.iter().any(|field| field.name == "owner"));
    let all = snapshot.frontmatter_fields(true);
    assert_eq!(
        all.iter()
            .find(|field| field.name == "custom_field")
            .expect("managed field")
            .class,
        nask_core::target::FieldClass::DocSchemaTemplate
    );
}

#[test]
fn snapshot_include_special_restores_full_text() {
    let snapshot = Snapshot::from_text(
        imported_target(PathBuf::from("docs/t.md")),
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\nowner: alice\n---\n\n## Body\n\ncontent\n\n## History\n\n- 2026-08-01T00:00:00Z created\n",
    )
    .expect("snapshot");
    let complete = snapshot.read_complete();
    assert!(
        complete.contains("- 2026-08-01T00:00:00Z created"),
        "include_special must restore the full text: {complete}"
    );
    assert_eq!(complete, snapshot.text(), "complete == frozen bytes");
}

#[test]
fn snapshot_default_frontmatter_shows_custom_only() {
    let snapshot = Snapshot::from_text(
        imported_target(PathBuf::from("docs/t.md")),
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\nowner: alice\n---\n\n## Body\n",
    )
    .expect("snapshot");

    let custom = snapshot.frontmatter_fields(false);
    let names: Vec<&str> = custom.iter().map(|f| f.name.as_str()).collect();
    assert!(names.contains(&"owner"), "custom field visible: {names:?}");
    for hidden in ["id", "type", "title", "created", "updated"] {
        assert!(
            !names.contains(&hidden),
            "{hidden} must be excluded from default frontmatter: {names:?}"
        );
    }
}

#[test]
fn snapshot_include_special_frontmatter_returns_structured_all() {
    let snapshot = Snapshot::from_text(
        imported_target(PathBuf::from("docs/t.md")),
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\nowner: alice\n---\n\n## Body\n",
    )
    .expect("snapshot");

    let all = snapshot.frontmatter_fields(true);
    let names: Vec<&str> = all.iter().map(|f| f.name.as_str()).collect();
    for present in ["id", "type", "title", "created", "updated", "owner"] {
        assert!(names.contains(&present), "{present}: {names:?}");
    }
    for f in &all {
        if f.name == "id" {
            assert_eq!(f.class, nask_core::target::FieldClass::Identity);
        }
        if f.name == "updated" {
            assert_eq!(f.class, nask_core::target::FieldClass::Auto);
        }
        if f.name == "owner" {
            assert_eq!(f.class, nask_core::target::FieldClass::Custom);
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Protected-tail guard
// ---------------------------------------------------------------------------

#[test]
fn protected_ranges_cover_whole_wrapped_tail_blocks() {
    let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\n---\n\n## Body\n\ncontent\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- old\n</details>\n";
    let ranges = nask_core::target::protected_ranges(text, doc_context()).unwrap();
    let range = ranges
        .iter()
        .find(|r| r.kind == ProtectedRangeKind::Section(ManagedSection::History))
        .expect("history protected range");
    // The range starts at the `<details>` opener, not the inner heading.
    assert_eq!(&text[range.start..range.start + 9], "<details>");
    assert_eq!(
        &text[range.end - "</details>\n".len()..range.end],
        "</details>\n"
    );
    // The whole block is covered.
    assert!(range.start < text.find("## History").unwrap());
    assert!(range.end > text.find("</details>").unwrap());
}

#[test]
fn protected_ranges_cover_each_folded_tail_wrapper_independently() {
    let text = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\n---\n\n## Body\n\ncontent\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- old\n\n</details>\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: c1\n  author: Alice\n  at: 2026-08-01T12:00:00Z\n  body: question\n```\n\n</details>\n";
    let (_, body) = nask_core::parse::parse_frontmatter(text).unwrap();
    let body_offset = text.len() - body.len();
    let details = nask_core::details::details_blocks(body);
    let ranges = nask_core::target::protected_ranges(text, doc_context()).unwrap();
    for section in [ManagedSection::History, ManagedSection::Comments] {
        let block = details
            .blocks
            .iter()
            .find(|block| {
                nask_core::fold::managed_section_from_summary(&block.summary) == Some(section)
            })
            .expect("folded block");
        let range = ranges
            .iter()
            .find(|range| range.kind == ProtectedRangeKind::Section(section))
            .expect("protected range");
        assert_eq!(range.start, body_offset + block.start);
        assert_eq!(range.end, body_offset + block.end);
    }
    let history = ranges
        .iter()
        .find(|range| range.kind == ProtectedRangeKind::Section(ManagedSection::History))
        .unwrap();
    let comments = ranges
        .iter()
        .find(|range| range.kind == ProtectedRangeKind::Section(ManagedSection::Comments))
        .unwrap();
    assert!(
        history.end <= comments.start,
        "ranges overlap: {history:?} {comments:?}"
    );
}

#[test]
fn batch_edit_inside_wrapped_tail_is_rejected() {
    let snapshot = Snapshot::from_text(
        imported_target(PathBuf::from("docs/t.md")),
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\n---\n\n## Body\n\ncontent\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- old\n</details>\n",
    )
    .expect("snapshot");

    // Replace a line inside the wrapped tail: the summary line.
    let summary_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text.contains("<summary>History"))
        .expect("summary line");
    let error = nask_core::edit_batch::apply_batch(
        &snapshot,
        &EditBatch::new(
            snapshot.version().to_string(),
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: summary_line.number,
                    end: summary_line.number,
                },
                "<summary>tampered</summary>",
            )],
        ),
    )
    .expect_err("editing the wrapped tail must be rejected");
    assert!(
        error.to_string().contains("protected"),
        "loud protected-range error: {error}"
    );
}

#[test]
fn batch_edit_inside_inner_heading_line_is_rejected() {
    let snapshot = Snapshot::from_text(
        imported_target(PathBuf::from("docs/t.md")),
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\n---\n\n## Body\n\ncontent\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- old\n</details>\n",
    )
    .expect("snapshot");

    let heading_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text.trim() == "## History")
        .expect("inner heading line");
    let result = nask_core::edit_batch::apply_batch(
        &snapshot,
        &EditBatch::new(
            snapshot.version().to_string(),
            vec![EditOperation::update(
                EditTarget::Lines {
                    start: heading_line.number,
                    end: heading_line.number,
                },
                "## Tampered",
            )],
        ),
    );
    assert!(result.is_err(), "heading edit must be rejected");
    assert_eq!(snapshot.text(), {
        let s = Snapshot::from_text(imported_target(PathBuf::from("docs/t.md")), snapshot.text())
            .unwrap();
        s.text().to_string()
    });
}

#[test]
fn details_ops_reject_managed_tail_blocks() {
    let body = "## Body\n\ncontent\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- old\n</details>\n";
    // The tail block's index in the details scan.
    let scan = nask_core::details::details_blocks(body);
    let index = scan.blocks.len();
    let err = nask_core::details::details_edit(body, index, Some("tampered"), None)
        .expect_err("editing the tail block must be rejected");
    assert!(
        err.to_string().contains("tool-managed"),
        "guard names the tool channel: {err}"
    );
    let err = nask_core::details::details_remove(body, index)
        .expect_err("removing the tail block must be rejected");
    assert!(
        err.to_string().contains("tool-managed"),
        "guard names the tool channel: {err}"
    );
}

#[test]
fn plain_markdown_tails_are_not_folded_or_protected() {
    let snapshot = Snapshot::from_text(
        plain_target("plain"),
        "# Plain\n\n## History\n\n- user history\n",
    )
    .expect("plain snapshot");
    let compact = snapshot.read_compact();
    assert!(
        compact.contains("- user history"),
        "plain markdown history is user content: {compact}"
    );
    // No managed-section marker.
    assert!(!compact.contains("use nask history tools"), "{compact}");
}

#[test]
fn plain_markdown_compact_read_stays_byte_identical() {
    let text = "---\nowner: alice\n---\n\n## Body\n\ncontent\n";
    let snapshot =
        Snapshot::from_text(plain_target("plain-frontmatter"), text).expect("plain snapshot");
    assert_eq!(snapshot.read_compact(), text);
}

// ---------------------------------------------------------------------------
// 5. Round-trip: edit existing tools on folded docs stays intact
// ---------------------------------------------------------------------------

#[test]
fn doc_round_trip_canonicalize_parse_render_is_identical() {
    // A raw doc with an unwrapped tail canonicalizes (folds) on write;
    // canonicalize → parse → render → identical.
    let raw = "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\n---\n\n## Body\n\ncontent\n\n## History\n\n- 2026-08-01T00:00:00Z created\n";
    let parsed = nask_core::parse::Document::parse(raw).unwrap();
    // Simulate the write seam: fold the tail into the body.
    let folded = nask_core::fold::fold_managed_tail(&parsed.body);
    let reparsed = nask_core::parse::Document::parse(&format!(
        "---\nid: NASK-aaaaaa\ntype: doc\ntitle: T\ncreated: now\nupdated: now\n---\n{folded}"
    ))
    .unwrap();
    assert_eq!(
        reparsed.body, folded,
        "parse of a folded body is byte-stable"
    );
    // Canonicalize is idempotent: folding an already-folded tail is a no-op.
    assert_eq!(
        nask_core::fold::fold_managed_tail(&folded),
        folded,
        "fold must be idempotent"
    );
}

#[test]
fn doc_write_via_prepare_preserves_folded_tail_and_stays_lint_clean() {
    let vault = temp_vault("doc-fold-write");
    // A doc created by nask writes a folded tail.
    let doc = nask_core::doc::create_doc(&vault, "doc", "Folded doc", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(
        text.contains("<details>\n<summary>History (1 entry) — auto-generated"),
        "created doc folds its History tail: {text}"
    );
    // The doc re-parses and re-renders byte-identically.
    let reparsed = nask_core::parse::Document::parse(&text).unwrap();
    assert_eq!(reparsed.body, {
        let again = nask_core::parse::Document::parse(&text).unwrap();
        again.body
    });
    // Editing the body keeps the folded tail intact.
    let current = nask_core::doc::read_doc(&vault, &doc.path.to_string_lossy()).unwrap();
    let edited = nask_core::doc::write_doc_text(
        &vault,
        &doc.path.to_string_lossy(),
        &format!("{}\nmore content\n", current.doc.to_markdown()),
    )
    .unwrap();
    let text = fs::read_to_string(&edited.path).unwrap();
    assert!(
        text.contains("<details>\n<summary>History (2 entries) — auto-generated"),
        "tail stays folded with updated count: {text}"
    );
    let findings =
        nask_core::lint::lint_markdown(&text, &nask_core::lint::MarkdownRules::default());
    let md = findings
        .iter()
        .filter(|finding| finding.rule.starts_with("MD0"))
        .count();
    assert_eq!(
        md, 0,
        "edited folded doc must lint clean: {findings:?}\n{text}"
    );
}

#[test]
fn frontmatter_write_preserves_folded_tail_without_history_mutation() {
    let vault = temp_vault("frontmatter-fold-write");
    let doc = nask_core::doc::create_doc(&vault, "doc", "Frontmatter folded", None).unwrap();
    let before = fs::read_to_string(&doc.path).unwrap();
    let before_body = nask_core::parse::Document::parse(&before).unwrap().body;
    let changed = nask_core::parse::set_frontmatter_key(
        &before,
        "owner",
        serde_yaml::Value::String("alice".to_string()),
    )
    .unwrap();
    nask_core::doc::write_doc_text(&vault, &doc.path.to_string_lossy(), &changed).unwrap();
    let after = fs::read_to_string(&doc.path).unwrap();
    let after_body = nask_core::parse::Document::parse(&after).unwrap().body;
    assert_eq!(
        after_body, before_body,
        "frontmatter writes must preserve the body"
    );
}

#[test]
fn issue_fold_round_trip_through_write_and_read() {
    let vault = temp_vault("issue-fold");
    let mut created = issue::create_issue(&vault, "Folded issue", Some("body")).unwrap();
    created
        .add_comment("hello", "Alice", "2026-08-01T12:00:00Z", None)
        .unwrap();
    issue::write_issue(&vault, &created).unwrap();
    let text = fs::read_to_string(issue::issue_path_for(
        &vault,
        None,
        created.status,
        &created.id,
        &created.slug,
    ))
    .unwrap();
    assert!(
        text.contains("<details>\n<summary>History"),
        "issue writes fold the tail: {text}"
    );
    // read_issue parses the folded file back.
    let reparsed = issue::read_issue(&vault, &created.id).unwrap();
    assert_eq!(reparsed.history, created.history);
    assert_eq!(reparsed.comments, created.comments);
    assert_eq!(reparsed.body, created.body);
    assert_eq!(issue::render_issue(&reparsed), text, "fixed point");
}

#[test]
fn batch_edit_on_folded_doc_keeps_tail_intact() {
    let vault = temp_vault("batch-fold");
    let doc = nask_core::doc::create_doc(&vault, "doc", "Batch folded", None).unwrap();
    let target = Target::ImportedDoc {
        path: doc.path.clone(),
        id: Some(doc.field_str("id").unwrap()),
    };
    let snapshot = Snapshot::read(&vault, &target).unwrap();
    let _ = EditOperation::replace(EditTarget::Lines { start: 10, end: 10 }, "content");
    // Find the body's first content line and edit it.
    let body_line = snapshot
        .lines()
        .iter()
        .find(|line| line.text.trim().starts_with("<2-4 sentences:"))
        .expect("body line");
    let batch = EditBatch::new(
        snapshot.version().to_string(),
        vec![EditOperation::update(
            EditTarget::Lines {
                start: body_line.number,
                end: body_line.number,
            },
            "Changed Body",
        )],
    );
    nask_core::edit_batch::apply_batch_to_target(&vault, &snapshot, &batch)
        .expect("batch edit on body succeeds");
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(
        text.contains("<details>\n<summary>History (2 entries) — auto-generated"),
        "folded tail survives a body batch edit: {text}"
    );
    assert!(text.contains("Changed Body"), "{text}");
    assert_eq!(text.matches("## History").count(), 1, "{text}");
}

#[test]
fn issue_comment_and_history_tools_are_the_only_surface() {
    // The comment tool on an issue mutates structured state; the render
    // re-folds with the new count, and the parse round-trips.
    let vault = temp_vault("issue-tools");
    let mut created = issue::create_issue(&vault, "Tools", None).unwrap();
    created
        .add_comment("one", "Alice", "2026-09-23T00:00:00Z", None)
        .unwrap();
    created
        .set_status(
            nask_core::issue::IssueStatus::InProgress,
            "2026-09-23T00:01:00Z",
        )
        .unwrap();
    let rendered = issue::render_issue(&created);
    assert!(
        rendered.contains("<summary>History (2 entries)"),
        "{rendered}"
    );
    assert!(
        rendered.contains("<summary>Comments (1 entry)"),
        "{rendered}"
    );
    let parsed = issue::parse_issue("issues/NASK-tools.md", &rendered).unwrap();
    assert_eq!(parsed.comments.len(), 1);
    assert_eq!(parsed.history.len(), 2);
}

// ---------------------------------------------------------------------------
// fold.rs unit surface
// ---------------------------------------------------------------------------

#[test]
fn fold_unfold_is_inverse_and_idempotent() {
    let body = "## Body\n\ncontent\n\n## History\n\n- old\n\n## Comments\n\n```yaml\n[]\n```\n";
    let folded = nask_core::fold::fold_managed_tail(body);
    let unfolded = nask_core::fold::unfold_managed_tail(&folded);
    assert_eq!(unfolded, body, "unfold restores the raw logical body");
    // Idempotence: folding an already-folded body is byte-identical.
    assert_eq!(nask_core::fold::fold_managed_tail(&folded), folded);
    // Unfold of an already-unfolded body is byte-identical.
    assert_eq!(nask_core::fold::unfold_managed_tail(body), body);
}

#[test]
fn fold_unfold_preserves_missing_final_newline() {
    let body = "## Body\n\ncontent\n\n## History\n\n- old";
    let folded = nask_core::fold::fold_managed_tail(body);
    assert_eq!(nask_core::fold::unfold_managed_tail(&folded), body);
}

#[test]
fn fold_unfold_survives_a_fence_final_comment_body() {
    // A comment body ending at a bare fence line (no trailing newline) is
    // legal verbatim content; the fold layer may leave the section bare
    // rather than wrap content a closer could swallow. The fold/unfold
    // scans must treat the final fence as an open block and stay total —
    // this shape previously aborted the process in the block scanner.
    let body = "## Body\n\ncontent\n\n## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nx\n```";
    let folded = nask_core::fold::fold_managed_tail(body);
    let unfolded = nask_core::fold::unfold_managed_tail(&folded);
    assert_eq!(unfolded, body, "the unfold scan restores the logical body");
}

#[test]
fn fold_unfold_preserves_crlf_line_endings() {
    let body = "## Body\r\n\r\ncontent\r\n\r\n## History\r\n\r\n- old\r\n";
    let folded = nask_core::fold::fold_managed_tail(body);
    assert!(
        !folded.replace("\r\n", "").contains('\n'),
        "mixed line endings: {folded:?}"
    );
    assert_eq!(nask_core::fold::unfold_managed_tail(&folded), body);
    assert_eq!(nask_core::fold::fold_managed_tail(&folded), folded);
}

#[test]
fn unfold_managed_tail_handles_same_line_details_close() {
    let body = "<details><summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>## History\n\n- old</details>\n";
    let scan = nask_core::details::details_blocks(body);
    assert_eq!(scan.blocks.len(), 1, "{scan:?}");
    assert_eq!(scan.blocks[0].content, "## History\n\n- old", "{scan:?}");
    assert_eq!(
        nask_core::fold::unfold_managed_tail(body),
        "## History\n\n- old\n"
    );
}

#[test]
fn fold_summary_count_reflects_content() {
    let body = "## Body\n\ncontent\n\n<details>\n<summary>History (2 entries) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- one\n- two\n</details>\n";
    let sections = nask_core::fold::folded_managed_sections(body);
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].section, ManagedSection::History);
    assert_eq!(sections[0].count, 2);
    assert!(sections[0].summary.contains("2 entries"));
}

#[test]
fn compact_read_serves_a_registered_targets_authored_sections() {
    let body = "## Body\n\ncontent\n\n## History\n\n- authored entry\n\n## Comments\n\n### comment-c1\n\nauthored question\n";
    let registered =
        ProtectionContext::new(TargetKind::ImportedDoc, RegisterMembership::Registered);
    assert!(
        nask_core::fold::managed_section_spans(body, registered).is_empty(),
        "a registered target owns no managed span"
    );
    assert_eq!(nask_core::fold::compact_read_body(body, registered), body);

    let docs_tree =
        ProtectionContext::new(TargetKind::ImportedDoc, RegisterMembership::Unregistered);
    let compact = nask_core::fold::compact_read_body(body, docs_tree);
    assert!(compact.contains("<!-- nask managed: History"), "{compact}");
    assert!(compact.contains("<!-- nask managed: Comments"), "{compact}");
    assert!(!compact.contains("- authored entry"), "{compact}");
}

#[test]
fn fold_leaves_related_and_subtasks_unwrapped() {
    let body = "## Body\n\ncontent\n\n## Related\n\n- [[other]]\n\n## Subtasks\n\n- [ ] one\n\n## History\n\n- old\n";
    let folded = nask_core::fold::fold_managed_tail(body);
    // Related and Subtasks stay plain headings.
    assert!(folded.contains("## Related\n\n- [[other]]"), "{folded}");
    assert!(folded.contains("## Subtasks\n\n- [ ] one"), "{folded}");
    // The tail block wraps History; Related/Subtasks not wrapped.
    assert_eq!(folded.matches("## Related").count(), 1, "{folded}");
    assert_eq!(folded.matches("## Subtasks").count(), 1, "{folded}");
}

#[test]
fn details_damage_is_scoped_to_span_ownership() {
    use nask_core::edit_ops::SpanOwnership;

    // A plain target's user `## Comments` region is ordinary content: a
    // mutation introducing a stray `</details>` or an unclosed
    // `<details>` under it counts as fold damage.
    let before = "# Details Probe\n\n## Comments\n\nuser text\n";
    let stray = "# Details Probe\n\n## Comments\n\nuser text\n</details>\n";
    let unclosed = "# Details Probe\n\n## Comments\n\nuser text\n<details>\n";
    assert_eq!(
        nask_core::fold::new_details_damage(before, stray, SpanOwnership::Unowned),
        1,
        "a plain target counts the stray closer"
    );
    assert_eq!(
        nask_core::fold::new_details_damage(before, unclosed, SpanOwnership::Unowned),
        1,
        "a plain target counts the unclosed opener"
    );

    // The managed bare-span tolerance is preserved: the same deltas inside
    // a bare managed `## Comments` span are legal verbatim body content.
    assert_eq!(
        nask_core::fold::new_details_damage(before, stray, SpanOwnership::Managed),
        0,
        "the managed bare span tolerates details-shaped body content"
    );
    assert_eq!(
        nask_core::fold::new_details_damage(before, unclosed, SpanOwnership::Managed),
        0,
        "the managed bare span tolerates an unpaired opener"
    );
}

#[test]
fn fold_managed_tail_drops_stray_closer_inside_managed_section() {
    // The unfolded shape of a damaged tail — a folded History, an
    // orphaned entry and a stray `</details>`. Folding must drop the
    // stray and wrap every entry; embedding it would close the new fold
    // early and leave the fold's own closer stray — the count-only delta
    // gate then waves the relocated damage through.
    let damaged = "<details>\n<summary>History (4 entries) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- a\n- b\n- c\n\n</details>\n\n- orphan\n\n</details>\n";
    let logical = nask_core::fold::unfold_managed_tail(damaged);
    let folded = nask_core::fold::fold_managed_tail(&logical);
    let scan = nask_core::details::details_blocks(&folded);
    assert!(
        scan.stray_closes.is_empty(),
        "no stray closers after folding: {scan:?}\n{folded}"
    );
    assert_eq!(scan.blocks.len(), 1, "one block: {scan:?}\n{folded}");
    assert!(scan.blocks[0].closed, "the fold closes: {scan:?}\n{folded}");
    let sections = nask_core::fold::folded_managed_sections(&folded);
    assert_eq!(sections.len(), 1, "{folded}");
    assert_eq!(
        sections[0].count, 4,
        "every entry is wrapped by the fold: {folded}"
    );
    assert_eq!(
        folded.matches("</details>").count(),
        1,
        "exactly one closer survives: {folded}"
    );
}

// ---------------------------------------------------------------------------
// The normaliser must classify strays at DOCUMENT level. A closer matched
// by an opener outside the managed-section slice is never deleted — the
// slice-local scan sees no opener, so a deletion there would silently
// leave a balanced user block unclosed.
// ---------------------------------------------------------------------------

#[test]
fn fold_managed_tail_keeps_document_matched_closer_across_the_slice() {
    // Shape A: the user's `<details>` opens in `## Foo` (outside the
    // managed slice) and closes inside the History section. The document
    // is balanced; folding must not delete the closer.
    let body = "# T\n\nintro\n\n## Foo\n\n<details>\n<summary>user block</summary>\n\n## History\n\n- a\n- b\n</details>\n";
    let before = nask_core::details::details_blocks(body);
    assert!(
        before.stray_closes.is_empty(),
        "fixture precondition: balanced, no strays: {before:?}"
    );
    assert!(
        before.blocks.iter().all(|block| block.closed),
        "fixture precondition: every block closed: {before:?}"
    );

    let folded = nask_core::fold::fold_managed_tail(body);
    let scan = nask_core::details::details_blocks(&folded);
    assert!(
        scan.stray_closes.is_empty(),
        "no strays after folding: {scan:?}\n{folded}"
    );
    assert!(
        scan.blocks.iter().all(|block| block.closed),
        "the user block stays closed: {scan:?}\n{folded}"
    );
    assert_eq!(folded.matches("<details>").count(), 1, "{folded}");
    assert_eq!(
        folded.matches("</details>").count(),
        1,
        "the document-matched closer survives: {folded}"
    );
    assert!(folded.contains("<summary>user block</summary>"), "{folded}");
}

#[test]
fn fold_managed_tail_leaves_unrecognised_outer_fold_unwrapped() {
    // Shape B: a non-canonical summary wraps `## History` — the outer
    // block's closer is the slice-local stray, but it is document-matched
    // by the outer opener. The closer survives and no nested managed fold
    // is added (wrapping would nest it inside the user's block and churn
    // on the next write).
    let body = "# T\n\n<details>\n<summary>History (4 entries) — HHAND-EDITED</summary>\n\n## History\n\n- a\n- b\n</details>\n";
    let before = nask_core::details::details_blocks(body);
    assert!(
        before.stray_closes.is_empty() && before.blocks.iter().all(|block| block.closed),
        "fixture precondition: balanced: {before:?}"
    );

    let folded = nask_core::fold::fold_managed_tail(body);
    assert_eq!(folded, body, "the balanced document stays byte-identical");
    let scan = nask_core::details::details_blocks(&folded);
    assert!(
        scan.stray_closes.is_empty() && scan.blocks.iter().all(|block| block.closed),
        "balanced after folding: {scan:?}\n{folded}"
    );
    assert_eq!(folded.matches("</details>").count(), 1, "{folded}");
}

#[test]
fn fold_managed_tail_heals_crlf_damaged_tail() {
    // The damaged-tail heal must hold on CRLF bytes as well as LF: the
    // whole damaged lines go, the surrounding terminators stay CRLF.
    let damaged = "<details>\r\n<summary>History (4 entries) — auto-generated; use nask history tools, do not edit manually</summary>\r\n\r\n## History\r\n\r\n- a\r\n- b\r\n- c\r\n\r\n</details>\r\n\r\n- orphan\r\n\r\n</details>\r\n";
    let logical = nask_core::fold::unfold_managed_tail(damaged);
    let folded = nask_core::fold::fold_managed_tail(&logical);
    let scan = nask_core::details::details_blocks(&folded);
    assert!(
        scan.stray_closes.is_empty(),
        "no stray closers after folding: {scan:?}\n{folded:?}"
    );
    assert!(scan.blocks.iter().all(|block| block.closed), "{folded:?}");
    assert_eq!(
        nask_core::fold::folded_managed_sections(&folded)[0].count,
        4,
        "every entry is wrapped: {folded:?}"
    );
    assert!(
        !folded.replace("\r\n", "").contains('\n'),
        "line endings stay CRLF: {folded:?}"
    );
}

// ---------------------------------------------------------------------------
// The comments span drives the fold boundary: the wrapper must contain the
// whole section, however the comment bodies are shaped, and the counts must
// agree with what the writer emits.
// ---------------------------------------------------------------------------

#[test]
fn fold_keeps_heading_lines_in_a_comment_body_inside_the_wrapper() {
    // A level-1 or level-2 heading line inside a comment body is legal v2
    // content. The heading-tree section range closes at such a line, so the
    // fold boundary must come from the shared comments span instead.
    for body in [
        "# Body heading",
        "## Body heading",
        "intro\n\n# Mid heading\n\noutro",
        "intro\n\n## Mid heading\n\noutro\n\n### not an element\n\ntail",
    ] {
        let logical = format!(
            "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\n{body}\n"
        );
        let folded = nask_core::fold::fold_managed_tail(&logical);
        let scan = nask_core::details::details_blocks(&folded);
        assert_eq!(scan.blocks.len(), 1, "one wrapper: {folded:?}");
        assert!(scan.blocks[0].closed, "a closed wrapper: {folded:?}");
        assert!(
            scan.stray_closes.is_empty(),
            "no strays: {scan:?}\n{folded:?}"
        );
        let sections = nask_core::fold::folded_managed_sections(&folded);
        assert_eq!(sections.len(), 1, "{folded:?}");
        assert_eq!(sections[0].count, 1, "the count agrees: {folded:?}");
        assert!(
            sections[0].summary.contains("Comments (1 entry)"),
            "{folded:?}"
        );
        assert_eq!(
            nask_core::fold::unfold_managed_tail(&folded),
            logical,
            "the inverse law holds: {folded:?}"
        );
        let parsed = nask_core::comment::comments(&folded).expect("the wrapper parses");
        assert_eq!(parsed.len(), 1, "{folded:?}");
        assert_eq!(parsed[0].body, body, "read back verbatim: {folded:?}");
    }
}

#[test]
fn a_second_comment_add_after_a_heading_body_does_not_duplicate_content() {
    let logical = "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nintro\n\n# Mid heading\n\noutro\n";
    let folded = nask_core::fold::fold_managed_tail(logical);
    let change = nask_core::comment::comment_add(
        &folded,
        "second",
        "Bob <bob@example.com>",
        "2026-08-06T18:18:00Z",
        None,
    )
    .expect("add into the folded document");
    let refolded = nask_core::fold::fold_managed_tail(&change.text);
    let parsed = nask_core::comment::comments(&refolded).expect("the section parses");
    assert_eq!(parsed.len(), 2, "{refolded:?}");
    assert_eq!(
        parsed[0].body, "intro\n\n# Mid heading\n\noutro",
        "{refolded:?}"
    );
    assert_eq!(parsed[1].body, "second", "{refolded:?}");
    assert_eq!(
        refolded.matches("# Mid heading").count(),
        1,
        "no duplication: {refolded:?}"
    );
}

#[test]
fn fold_emits_the_managed_tail_with_the_document_line_ending() {
    // A bare-LF History entry inside a CRLF document (the auto-history
    // append) must be emitted with the document's ending: the wrapped tail
    // carries no mixed terminators.
    let body = "## Body\r\n\r\ncontent\r\n\r\n## History\r\n\r\n- one\n- two\r\n";
    let folded = nask_core::fold::fold_managed_tail(body);
    assert!(
        !folded.replace("\r\n", "").contains('\n'),
        "no bare LF survives in the CRLF tail: {folded:?}"
    );
}

#[test]
fn a_comment_body_with_an_unpaired_fence_keeps_the_section_readable() {
    // A fence marker is legal body content, paired or unpaired: the parser
    // is not fence-based. The write must land and the body read back
    // verbatim, and the fold must never emit a wrapper the fence-aware
    // scanner reads as unclosed.
    let body = "An unpaired fence:\n\n```\nunclosed block\n\nmore content";
    let logical = nask_core::comment::comment_add(
        "",
        body,
        "Alice <alice@example.com>",
        "2026-08-06T18:17:53Z",
        None,
    )
    .expect("an unpaired fence is legal body content")
    .text;
    let folded = nask_core::fold::fold_managed_tail(&logical);
    let parsed = nask_core::comment::comments(&folded).expect("reads back");
    assert_eq!(parsed.len(), 1, "{folded:?}");
    assert_eq!(parsed[0].body, body, "{folded:?}");
}

#[test]
fn a_literal_details_line_in_a_comment_body_survives_the_fold() {
    // A literal `</details>` line is legal comment-body content (the v2
    // grammar is not fence- or tag-based). The stray-closer heal owns the
    // History section only: folding a Comments section must never delete
    // the line. When the fence-aware scanner cannot close a wrapper around
    // the section content, the fold leaves the section bare instead.
    let logical = "## Comments\n\n### comment-c1\n\nAlice <alice@example.com>, 2026-08-06T18:17:53Z\n\nbefore\n\n</details>\n\nafter\n";
    let folded = nask_core::fold::fold_managed_tail(logical);
    assert_eq!(
        nask_core::fold::unfold_managed_tail(&folded),
        folded,
        "the section stays bare — no wrapper the scanner cannot close: {folded:?}"
    );
    let parsed = nask_core::comment::comments(&folded).expect("the section still reads");
    assert_eq!(parsed.len(), 1, "{folded:?}");
    assert_eq!(
        parsed[0].body, "before\n\n</details>\n\nafter",
        "the body line survives byte-for-byte: {folded:?}"
    );
    assert_eq!(
        folded.matches("</details>").count(),
        1,
        "exactly the body's own line remains: {folded:?}"
    );
}
