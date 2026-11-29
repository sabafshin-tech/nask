// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! In-repo issue tracking tests: round-trip, ids, lifecycle.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::ids::generate_id;
use nask_core::issue::{
    Issue, IssueError, IssueStatus, LayoutFindingKind, Priority, create_issue, create_issue_full,
    find_issue_path, now_rfc3339, parse_issue, read_issue, render_issue, retitle_issue_checked,
    validate_issue_version, write_issue, write_issue_checked, write_issue_placed_checked,
};

/// A canonical issue fixture: no `content_hash` key (a stale key is a
/// tolerated unknown, never a parse error).
const FIXTURE: &str = "---\nid: NASK-zz99\ntitle: 'A: colon title'\ntype: task\nstatus: in_progress\npriority: Medium\nlabels:\n  - bug\n  - ui\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T11:00:00Z\n---\n\n## Description\n\nBody **here**.\n\n## History\n\n- 2026-08-01T11:00:00Z status: open -> in_progress\n";

fn make_issue() -> Issue {
    Issue {
        id: "NASK-ab12".to_string(),
        title: "Fix the thing".to_string(),
        r#type: "task".to_string(),
        parent: None,
        status: IssueStatus::Open,
        priority: Priority::PriorityUnassigned,
        labels: vec!["bug".to_string(), "ui".to_string()],
        created_at: "2026-08-01T10:00:00Z".to_string(),
        updated_at: "2026-08-01T10:00:00Z".to_string(),
        body: "Fix the **thing**.\n\n- one\n- two".to_string(),
        history: vec![],
        subtasks: vec![],
        related_issues: vec![],
        supersedes: vec![],
        superseded_by: vec![],
        blocked_by: vec![],
        blocks: vec![],
        comments: vec![],
        project: None,
        slug: String::new(),
        linked_commits: None,
        extra: serde_yaml::Mapping::new(),
    }
}

// ---------------------------------------------------------------------------
// link frontmatter: related_issues / supersedes / superseded_by are
// ID-based, compaction-stable, tool-managed fields
// ---------------------------------------------------------------------------

#[test]
fn link_frontmatter_fields_round_trip_and_stay_absent_when_empty() {
    let mut issue = make_issue();
    issue.related_issues = vec!["NASK-aaaa".to_string()];
    issue.supersedes = vec!["NASK-bbbb".to_string()];
    issue.superseded_by = vec!["NASK-cccc".to_string()];

    let rendered = render_issue(&issue);
    assert!(
        rendered.contains("related_issues:\n- \"NASK-aaaa\""),
        "{rendered}"
    );
    assert!(
        rendered.contains("supersedes:\n- \"NASK-bbbb\""),
        "{rendered}"
    );
    assert!(
        rendered.contains("superseded_by:\n- \"NASK-cccc\""),
        "{rendered}"
    );
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).unwrap();
    assert_eq!(parsed.related_issues, vec!["NASK-aaaa".to_string()]);
    assert_eq!(parsed.supersedes, vec!["NASK-bbbb".to_string()]);
    assert_eq!(parsed.superseded_by, vec!["NASK-cccc".to_string()]);

    // Absent fields parse as empty lists (existing issues stay valid).
    let plain = make_issue();
    let plain_rendered = render_issue(&plain);
    let parsed_plain = parse_issue("issues/NASK-ab12.md", &plain_rendered).unwrap();
    assert_eq!(parsed_plain.related_issues, [] as [std::string::String; 0]);
    assert_eq!(parsed_plain.supersedes, [] as [std::string::String; 0]);
    assert_eq!(parsed_plain.superseded_by, [] as [std::string::String; 0]);
}

#[test]
fn link_frontmatter_fields_are_byte_stable_when_empty() {
    // Empty link lists are omitted, so issues without links render
    // byte-stably.
    let plain = make_issue();
    let with_empty = Issue {
        related_issues: Vec::new(),
        supersedes: Vec::new(),
        superseded_by: Vec::new(),
        blocked_by: Vec::new(),
        blocks: Vec::new(),
        ..plain.clone()
    };
    assert_eq!(render_issue(&plain), render_issue(&with_empty));
}

#[test]
fn archive_line_carries_link_fields_and_parses_legacy_lines() {
    let mut issue = make_issue();
    issue.related_issues = vec!["NASK-aaaa".to_string()];
    let line = serde_json::to_string(&issue).unwrap();
    assert!(
        line.contains("\"related_issues\":[\"NASK-aaaa\"]"),
        "{line}"
    );
    let back: Issue = serde_json::from_str(&line).unwrap();
    assert_eq!(back.related_issues, issue.related_issues);

    // An archive line without link fields parses with defaults.
    let legacy: Issue = serde_json::from_str(
        r#"{"id":"NASK-zzzz","title":"Archived Twin","type":"task","status":"closed","priority":"PriorityUnassigned","labels":[],"parent":null,"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-01T00:00:00Z","content_hash":"","body":"","history":[]}"#,
    )
    .unwrap();
    assert_eq!(legacy.related_issues, [] as [std::string::String; 0]);
    assert_eq!(legacy.supersedes, [] as [std::string::String; 0]);
    assert_eq!(legacy.superseded_by, [] as [std::string::String; 0]);
}

// ---------------------------------------------------------------------------
// content_hash: git-native integrity — the key is not stored, and stale
// derived keys strip on canonical write
// ---------------------------------------------------------------------------

#[test]
fn parse_issue_accepts_files_without_content_hash() {
    // Issue markdown carries no stored content_hash: a file without the
    // key parses, and a file that still carries a stale key parses too —
    // the key is a tolerated unknown, never a parse error.
    let text = "---\nid: NASK-aa00\ntitle: No hash\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n\n## Description\n\nBody.\n";
    let issue = parse_issue("issues/NASK-aa00.md", text).expect("must parse without content_hash");
    assert_eq!(issue.title, "No hash");
    assert_eq!(issue.body, "Body.");

    let stale = text.replacen("---\n", "---\ncontent_hash: sha256:deadbeef\n", 1);
    let issue = parse_issue("issues/NASK-aa00.md", &stale).expect("stale key must be tolerated");
    assert_eq!(issue.title, "No hash");
}

#[test]
fn write_issue_strips_stale_content_hash_and_word_count() {
    // Strip-on-write: a file carrying content_hash (and word_count) in
    // its frontmatter loses them on the next canonical write — the
    // renderer emits only the struct fields, so obsolete derived keys
    // disappear naturally.
    let root =
        nask_core::test_support::scratch_path(format!("nask-issue-strip-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let vault = Vault::init(&root, "NASK").unwrap();
    let issue = nask_core::issue::create_issue(&vault, "Strip me", None).unwrap();
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();

    // Inject the stale keys by hand: drop the hash line the current
    // create wrote, then add the obsolete derived keys back.
    let text = fs::read_to_string(&path).unwrap();
    let without_hash = text
        .lines()
        .filter(|line| !line.starts_with("content_hash:"))
        .collect::<Vec<_>>()
        .join("\n");
    let with_stale = without_hash.replacen(
        "---\n",
        "---\ncontent_hash: sha256:stale\nword_count: 3\n",
        1,
    );
    fs::write(&path, &with_stale).unwrap();

    // A mutation through the canonical write path (status change moves
    // the file to issues/in_progress/ — re-resolve the path).
    let mut live = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    live.set_status(IssueStatus::InProgress, "2026-08-05T00:00:00Z")
        .unwrap();
    nask_core::issue::write_issue(&vault, &live).unwrap();
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();

    let after = fs::read_to_string(&path).unwrap();
    assert!(
        !after.contains("content_hash"),
        "stale content_hash must be stripped on write: {after}"
    );
    assert!(
        !after.contains("word_count"),
        "stale word_count must be stripped on write: {after}"
    );
    // The rewritten file still parses and the mutation landed.
    let reparsed = parse_issue(&path.display().to_string(), &after).unwrap();
    assert_eq!(reparsed.status, IssueStatus::InProgress);
    fs::remove_dir_all(&root).ok();
}

// ---------------------------------------------------------------------------
// round-trip
// ---------------------------------------------------------------------------

#[test]
fn render_then_parse_round_trips() {
    let issue = make_issue();
    let rendered = render_issue(&issue);
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).expect("render must parse");

    assert_eq!(parsed.id, issue.id);
    assert_eq!(parsed.title, issue.title);
    assert_eq!(parsed.status, issue.status);
    assert_eq!(parsed.priority, issue.priority);
    assert_eq!(parsed.labels, issue.labels);
    assert_eq!(parsed.created_at, issue.created_at);
    assert_eq!(parsed.updated_at, issue.updated_at);
    assert_eq!(parsed.body, issue.body);
    assert_eq!(parsed.history, issue.history);
}

#[test]
fn render_parse_render_is_a_fixed_point() {
    let issue = make_issue();
    let rendered = render_issue(&issue);
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).unwrap();
    assert_eq!(render_issue(&parsed), rendered);
    // Full equality holds across a render->parse->render cycle.
    let reparsed = parse_issue("issues/NASK-ab12.md", &render_issue(&parsed)).unwrap();
    assert_eq!(reparsed, parsed);
}

// ---------------------------------------------------------------------------
// Canonical quoting: every string scalar in an issue's frontmatter
// renders double-quoted; typed scalars (priority) keep their YAML type.
// The tricky classes — timestamp colons, escapes, `&`/`#` specials —
// must be covered.
// ---------------------------------------------------------------------------

#[test]
fn render_issue_quotes_all_string_frontmatter_values() {
    let mut issue = make_issue();
    issue.title = "What people write: still fine".to_string();
    issue.parent = Some("NASK-pp00".to_string());
    let rendered = render_issue(&issue);

    assert!(rendered.contains("id: \"NASK-ab12\""), "{rendered}");
    assert!(
        rendered.contains("title: \"What people write: still fine\""),
        "{rendered}"
    );
    assert!(rendered.contains("type: \"task\""), "{rendered}");
    assert!(rendered.contains("parent: \"NASK-pp00\""), "{rendered}");
    assert!(rendered.contains("status: \"open\""), "{rendered}");
    assert!(
        rendered.contains("created_at: \"2026-08-01T10:00:00Z\""),
        "timestamp colons must be quoted: {rendered}"
    );
    assert!(
        rendered.contains("updated_at: \"2026-08-01T10:00:00Z\""),
        "{rendered}"
    );
    assert!(
        rendered.contains("labels:\n- \"bug\"\n- \"ui\""),
        "{rendered}"
    );
    // The named priority is a string scalar — quoted like every string.
    assert!(
        rendered.contains("priority: \"PriorityUnassigned\"\n"),
        "{rendered}"
    );

    // Round-trip: the quoted form parses back to the identical issue.
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).expect("render must parse");
    assert_eq!(parsed, issue);
}

#[test]
fn render_issue_quotes_escapes_and_specials_in_strings() {
    let mut issue = make_issue();
    issue.title = "it's \"quoted\" & #tagged *star @at".to_string();
    issue.extra.insert(
        serde_yaml::Value::String("sprint".into()),
        serde_yaml::Value::String("S:1".into()),
    );
    issue.extra.insert(
        serde_yaml::Value::String("notes".into()),
        serde_yaml::Value::String("line one\nline two".into()),
    );
    let rendered = render_issue(&issue);

    assert!(
        rendered.contains("title: \"it's \\\"quoted\\\" & #tagged *star @at\""),
        "{rendered}"
    );
    assert!(rendered.contains("sprint: \"S:1\""), "{rendered}");
    assert!(
        rendered.contains("notes: \"line one\\nline two\""),
        "{rendered}"
    );
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).expect("render must parse");
    assert_eq!(parsed.title, issue.title);
    assert_eq!(parsed.extra, issue.extra);
}

#[test]
fn render_issue_quotes_nested_linked_commits() {
    let mut issue = make_issue();
    issue.linked_commits = Some(vec![nask_core::git_links::LinkedCommit {
        sha: "abc123".to_string(),
        subject: "fix: quote: it".to_string(),
        date: "2026-08-01".to_string(),
    }]);
    let rendered = render_issue(&issue);

    assert!(
        rendered.contains(
            "linked_commits:\n- sha: \"abc123\"\n  subject: \"fix: quote: it\"\n  date: \"2026-08-01\""
        ),
        "{rendered}"
    );
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).expect("render must parse");
    assert_eq!(parsed.linked_commits, issue.linked_commits);
}

#[test]
fn render_issue_with_empty_history_keeps_pre_change_bytes() {
    // An issue with no history entries renders the bare `## History`
    // heading with exactly one trailing newline — no blank line, no
    // dropped byte.
    let issue = make_issue();
    assert_eq!(issue.history, [] as [std::string::String; 0]);
    let rendered = render_issue(&issue);
    assert!(
        rendered.ends_with("## History\n"),
        "empty-history issue must keep the pre-change tail: {rendered:?}"
    );
    assert!(
        !rendered.contains("## History\n\n"),
        "no blank line may be inserted after an empty History heading: {rendered:?}"
    );
}

#[test]
fn history_render_blank_line_matches_canonical_doc_shape() {
    // The `## History` bullets must be separated from the heading by a
    // blank line — the shape the doc templates and every other
    // tool-managed section (Description, Comments, Subtasks) use.
    // Without it, MD032 (blank lines around lists) fires on every
    // tool-written issue with history entries.
    let mut issue = make_issue();
    issue
        .history
        .push("2026-08-01T11:00:00Z status: open -> in_progress".to_string());
    let rendered = render_issue(&issue);
    assert!(
        rendered.contains("## History\n\n- 2026-08-01T11:00:00Z"),
        "history bullets need a blank line after the heading: {rendered:?}"
    );
    assert!(
        !rendered.contains("## History\n- "),
        "flush bullets are the non-canonical shape: {rendered:?}"
    );
    // The parser still accepts both shapes (write canonical, read both).
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).expect("render must parse");
    assert_eq!(parsed.history, issue.history);
    let legacy = "---\nid: NASK-ab12\ntitle: T\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n\n## Description\n\nBody.\n\n## History\n- 2026-08-01T00:00:00Z created\n";
    let legacy_parsed =
        parse_issue("issues/NASK-ab12.md", legacy).expect("legacy shape must parse");
    assert_eq!(
        legacy_parsed.history,
        vec!["2026-08-01T00:00:00Z created".to_string()]
    );
}

#[test]
fn parses_canonical_fixture() {
    let issue = parse_issue("issues/NASK-zz99.md", FIXTURE).expect("fixture must parse");
    assert_eq!(issue.id, "NASK-zz99");
    assert_eq!(issue.title, "A: colon title");
    assert_eq!(issue.r#type, "task");
    assert_eq!(issue.status, IssueStatus::InProgress);
    assert_eq!(issue.priority, Priority::Medium);
    assert_eq!(issue.labels, vec!["bug".to_string(), "ui".to_string()]);
    assert_eq!(issue.created_at, "2026-08-01T10:00:00Z");
    assert_eq!(issue.updated_at, "2026-08-01T11:00:00Z");
    assert_eq!(issue.body, "Body **here**.");
    assert_eq!(
        issue.history,
        vec!["2026-08-01T11:00:00Z status: open -> in_progress".to_string()]
    );
}

/// Issue hydration rides the canonical BOM/CRLF-aware frontmatter
/// splitter — CRLF, BOM-prefixed, and `...`-closed issue files must
/// parse (a naive `---\n` split would reject them as "missing
/// frontmatter").
#[test]
fn parses_crlf_bom_and_dot_closed_issue_frontmatter() {
    let crlf = "---\r\nid: NASK-crlf01\r\ntitle: CRLF title\r\ntype: task\r\nstatus: open\r\npriority: PriorityUnassigned\r\nlabels: []\r\ncreated_at: 2026-08-01T00:00:00Z\r\nupdated_at: 2026-08-01T00:00:00Z\r\n---\r\n\r\n## Description\r\n\r\nBody.\r\n";
    let issue = parse_issue("issues/NASK-crlf01.md", crlf).expect("CRLF issue must parse");
    assert_eq!(issue.id, "NASK-crlf01");
    assert_eq!(issue.title, "CRLF title");
    assert_eq!(issue.status, IssueStatus::Open);
    assert!(issue.body.starts_with("Body."), "body: {:?}", issue.body);

    let bom = format!("\u{feff}{FIXTURE}");
    let issue = parse_issue("issues/NASK-zz99.md", &bom).expect("BOM issue must parse");
    assert_eq!(issue.id, "NASK-zz99");
    assert_eq!(issue.title, "A: colon title");

    let dots = FIXTURE.replace("\n---\n\n## Description", "\n...\n\n## Description");
    let issue = parse_issue("issues/NASK-zz99.md", &dots).expect("dot-closed issue must parse");
    assert_eq!(issue.id, "NASK-zz99");
    assert_eq!(issue.title, "A: colon title");
}

#[test]
fn parses_issue_without_history_section() {
    let text = "---\nid: NASK-aa00\ntitle: Fresh\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\ncontent_hash: sha256:deadbeef\n---\n\n## Description\n\nNo history yet.\n";
    let issue = parse_issue("issues/NASK-aa00.md", text).expect("must parse");
    assert_eq!(issue.history, Vec::<String>::new());
    assert_eq!(issue.body, "No history yet.");
    assert_eq!(issue.labels, [] as [std::string::String; 0]);
}

// ---------------------------------------------------------------------------
// issue comments: threaded ## Comments after ## History, parse/render
// round-trip, archive serde
// ---------------------------------------------------------------------------

#[test]
fn comments_render_after_history_and_round_trip() {
    let mut issue = make_issue();
    let comment = issue
        .add_comment("First question", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("add comment");
    assert_eq!(comment.id, "c1");

    let rendered = render_issue(&issue);
    let history_idx = rendered.find("## History").expect("history");
    let comments_idx = rendered.find("## Comments").expect("comments");
    assert!(history_idx < comments_idx, "{rendered}");
    // The canonical v2 section: an element heading, the attribution line,
    // then the verbatim body.
    assert!(
        rendered.contains("### comment-c1\n\nAlice, 2026-08-06T18:17:53Z\n\nFirst question"),
        "{rendered}"
    );

    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).unwrap();
    assert_eq!(parsed.comments.len(), 1);
    assert_eq!(parsed.comments[0].id, "c1");
    assert_eq!(parsed.comments[0].author, "Alice");
    assert_eq!(parsed.comments[0].body, "First question");
    // The comment element headings must not leak into the history section.
    assert!(
        parsed
            .history
            .iter()
            .all(|entry| !entry.starts_with("### comment-c1")),
        "history must not swallow comment lines: {:?}",
        parsed.history
    );
}

#[test]
fn comments_stay_absent_when_empty() {
    // Byte-stability: an issue without comments gains no section and no
    // archive key.
    let issue = make_issue();
    let rendered = render_issue(&issue);
    assert!(!rendered.contains("## Comments"), "{rendered}");
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).unwrap();
    assert_eq!(parsed.comments, [] as [nask_core::comment::DocComment; 0]);
    let line = serde_json::to_string(&issue).unwrap();
    assert!(!line.contains("comments"), "{line}");
}

#[test]
fn add_comment_appends_history_entry_and_bumps_updated_at() {
    let mut issue = make_issue();
    let before = issue.history.len();
    issue
        .add_comment("Kickoff", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("add");
    assert_eq!(issue.history.len(), before + 1);
    assert_eq!(
        issue.history.last().unwrap(),
        "2026-08-06T18:17:53Z comment added: c1"
    );
    assert_eq!(issue.updated_at, "2026-08-06T18:17:53Z");
    // The comment survives a render -> parse round-trip.
    let rendered = render_issue(&issue);
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).unwrap();
    assert_eq!(parsed.comments.len(), 1);
}

#[test]
fn comments_survive_unrelated_mutation() {
    let mut issue = make_issue();
    issue
        .add_comment("Question", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("add");
    issue
        .set_status(IssueStatus::Review, "2026-08-06T18:18:00Z")
        .expect("status change");
    let rendered = render_issue(&issue);
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).unwrap();
    assert_eq!(parsed.comments.len(), 1);
    assert_eq!(parsed.comments[0].body, "Question");
    assert_eq!(parsed.status, IssueStatus::Review);
}

#[test]
fn reply_nests_under_issue_comment() {
    let mut issue = make_issue();
    issue
        .add_comment("Question", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("add");
    let reply = issue
        .add_comment("Answer", "Bob", "2026-08-06T18:18:00Z", Some("c1"))
        .expect("reply");
    assert_eq!(reply.id, "c1-r1");
    let rendered = render_issue(&issue);
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).unwrap();
    assert_eq!(parsed.comments.len(), 1);
    assert_eq!(parsed.comments[0].replies.len(), 1);
    assert_eq!(parsed.comments[0].replies[0].id, "c1-r1");
    // A reply to a missing comment errors loudly.
    let err = issue
        .add_comment("x", "Bob", "2026-08-06T18:19:00Z", Some("c9"))
        .expect_err("missing parent must error");
    assert!(err.to_string().contains("not found"), "{err}");
}

#[test]
fn malformed_comments_section_is_a_loud_parse_error() {
    // A hand-edited, broken Comments section fails the parse loudly
    // (never silently overwritten by the next render).
    let issue = make_issue();
    let mut rendered = render_issue(&issue);
    rendered.push_str("## Comments\n\nThis is prose, not yaml.\n");
    let err = parse_issue("issues/NASK-ab12.md", &rendered).expect_err("malformed section");
    assert!(
        err.to_string().contains("malformed comments section"),
        "{err}"
    );

    // A valid section placed after History parses fine.
    let mut issue = make_issue();
    issue
        .add_comment("Fine", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("add");
    let rendered = render_issue(&issue);
    assert!(parse_issue("issues/NASK-ab12.md", &rendered).is_ok());
}

#[test]
fn comments_heading_inside_description_is_a_loud_parse_error() {
    // A `## Comments` heading inside `## Description` (e.g. a template
    // that documents the threaded section) must never be mistaken for
    // the comments section — a first-match-anywhere parser would read
    // the wrong comments while the next render emitted a duplicate
    // section. Loud parse error instead — the section belongs after
    // `## History`.
    let mut issue = make_issue();
    issue
        .add_comment("Real comment", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("add");
    let mut rendered = render_issue(&issue);
    // Splice a fenced `## Comments` block into the description — the
    // kind of content a first-match-anywhere parser would accept as the
    // threaded section.
    let marker = "## Description\n\n";
    let at = rendered.find(marker).expect("description") + marker.len();
    rendered.insert_str(
        at,
        "## Comments\n\n```yaml\n- id: \"x1\"\n  author: \"Template\"\n  at: \"2026-01-01T00:00:00Z\"\n  body: \"documented example\"\n```\n\n",
    );
    let err =
        parse_issue("issues/NASK-ab12.md", &rendered).expect_err("misplaced comments heading");
    assert!(
        err.to_string().contains("## Comments") && err.to_string().contains("## History"),
        "{err}"
    );
}

#[test]
fn archive_line_carries_comments_and_legacy_lines_parse() {
    let mut issue = make_issue();
    issue
        .add_comment("Archived thought", "Alice", "2026-08-06T18:17:53Z", None)
        .expect("add");
    let line = serde_json::to_string(&issue).unwrap();
    assert!(line.contains("\"comments\":["), "{line}");
    assert!(line.contains("\"id\":\"c1\""), "{line}");
    let back: Issue = serde_json::from_str(&line).unwrap();
    assert_eq!(back.comments, issue.comments);

    // An archive line without the comments key parses with an empty list
    // (existing lines stay readable, no schema bump).
    let legacy: Issue = serde_json::from_str(
        r#"{"id":"NASK-zzzz","title":"Archived Twin","type":"task","status":"closed","priority":"PriorityUnassigned","labels":[],"parent":null,"created_at":"2026-08-01T00:00:00Z","updated_at":"2026-08-01T00:00:00Z","content_hash":"","body":"","history":[]}"#,
    )
    .unwrap();
    assert_eq!(legacy.comments, [] as [nask_core::comment::DocComment; 0]);
}

// ---------------------------------------------------------------------------
// ids and hashes
// ---------------------------------------------------------------------------

#[test]
fn generate_id_is_stable_and_prefixed() {
    let id1 = generate_id("NASK", "seed-a", 6);
    let id2 = generate_id("NASK", "seed-a", 6);
    assert_eq!(id1, id2);
    assert_ne!(generate_id("NASK", "seed-b", 6), id1);

    let (prefix, suffix) = id1.split_once('-').expect("id must contain a dash");
    assert!(prefix.chars().all(|c| c.is_ascii_uppercase()));
    assert_eq!(suffix.len(), 6);
    assert!(
        suffix
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    );
    assert_eq!(suffix, suffix.to_ascii_lowercase());
}

#[test]
fn generate_id_prefix_is_passed_through() {
    assert!(generate_id("KB", "anything", 6).starts_with("KB-"));
}

#[test]
fn now_rfc3339_is_parseable_utc() {
    let s = now_rfc3339();
    assert!(s.ends_with('Z'));
    chrono::DateTime::parse_from_rfc3339(&s).expect("must be valid RFC3339");
}

// ---------------------------------------------------------------------------
// lifecycle
// ---------------------------------------------------------------------------

#[test]
fn set_status_appends_history_and_bumps_updated_at() {
    let mut issue = make_issue();
    issue
        .set_status(IssueStatus::InProgress, "2026-08-01T12:00:00Z")
        .expect("open -> in_progress is valid");
    assert_eq!(issue.status, IssueStatus::InProgress);
    assert_eq!(issue.updated_at, "2026-08-01T12:00:00Z");
    assert_eq!(
        issue.history,
        vec!["2026-08-01T12:00:00Z status: open -> in_progress".to_string()]
    );
}

#[test]
fn set_status_allows_any_open_state_transition() {
    // The raw setter is intentionally permissive between open states;
    // the FSM enforcement lives in set_status_checked / close_checked.
    let mut issue = make_issue();
    issue
        .set_status(IssueStatus::Blocked, "t1")
        .expect("any open-state transition is allowed");
    issue
        .set_status(IssueStatus::Deferred, "t2")
        .expect("any open-state transition is allowed");
    issue
        .set_status(IssueStatus::Open, "t3")
        .expect("any open-state transition is allowed");
    // A same-status transition is a no-op: no history entry, no bump.
    issue
        .set_status(IssueStatus::Open, "t4")
        .expect("no-op is allowed");
    assert_eq!(issue.history.len(), 3);
}

#[test]
fn set_status_same_status_is_noop() {
    let mut issue = make_issue();
    issue
        .set_status(IssueStatus::Open, "2026-08-02T00:00:00Z")
        .expect("same-status must be allowed");
    assert_eq!(issue.status, IssueStatus::Open);
    assert_eq!(
        issue.updated_at, "2026-08-01T10:00:00Z",
        "a same-status set must not bump updated_at"
    );
    assert!(
        issue.history.is_empty(),
        "a same-status set must not append a history entry: {:?}",
        issue.history
    );
}

#[test]
fn closed_issues_can_only_be_reopened() {
    let mut issue = make_issue();
    issue
        .close("resolved upstream", "t1", false)
        .expect("close");
    assert_eq!(issue.status, IssueStatus::Closed);
    assert_eq!(
        issue.history.last().unwrap(),
        "t1 closed: resolved upstream"
    );

    assert!(matches!(
        issue.close("again", "t2", false),
        Err(IssueError::InvalidStatusTransition(_))
    ));
    assert!(matches!(
        issue.set_status(IssueStatus::Open, "t3"),
        Err(IssueError::InvalidStatusTransition(_))
    ));
    assert!(matches!(
        issue.set_status(IssueStatus::InProgress, "t4"),
        Err(IssueError::InvalidStatusTransition(_))
    ));

    issue.reopen("t5").expect("reopen");
    assert_eq!(issue.status, IssueStatus::Open);
    assert_eq!(issue.history.last().unwrap(), "t5 status: closed -> open");
    assert_eq!(issue.updated_at, "t5");
}

#[test]
fn reopen_requires_closed() {
    let mut issue = make_issue();
    assert!(matches!(
        issue.reopen("t1"),
        Err(IssueError::InvalidStatusTransition(_))
    ));
}

#[test]
fn close_rejects_empty_reason() {
    let mut issue = make_issue();
    for bad in ["", "   ", "\t\n"] {
        assert!(
            matches!(issue.close(bad, "t1", false), Err(IssueError::EmptyReason)),
            "close with {bad:?} must fail"
        );
        assert_eq!(issue.status, IssueStatus::Open, "issue must stay open");
        assert!(issue.history.is_empty(), "no history entry on failure");
    }
    issue
        .close("fixed in review", "t1", false)
        .expect("valid reason");
    assert_eq!(issue.status, IssueStatus::Closed);
    assert_eq!(issue.history.last().unwrap(), "t1 closed: fixed in review");
}

#[test]
fn close_rejects_line_break_reasons_before_state_changes() {
    let machine = nask_core::workflow::default_fsm();
    let mut failures = Vec::new();

    for (kind, reason) in [
        ("LF", "first line\nsecond line"),
        ("CR", "first line\rsecond line"),
        ("CRLF", "first line\r\nsecond line"),
    ] {
        let mut issue = make_issue();
        let initial_status = issue.status;
        let initial_updated_at = issue.updated_at.clone();
        let initial_history = issue.history.clone();
        let close_error = issue
            .close(reason, "t1", false)
            .err()
            .map(|error| error.to_string());
        if !close_error
            .as_deref()
            .is_some_and(|message| message.contains("single line"))
        {
            failures.push(format!("{kind}: close error was {close_error:?}"));
        }
        if issue.status != initial_status
            || issue.updated_at != initial_updated_at
            || issue.history != initial_history
        {
            failures.push(format!("{kind}: close changed the issue"));
        }

        let mut checked = make_issue();
        let initial_status = checked.status;
        let initial_updated_at = checked.updated_at.clone();
        let initial_history = checked.history.clone();
        let checked_error = checked
            .close_checked(reason, "t2", &machine, false)
            .err()
            .map(|error| error.to_string());
        if !checked_error
            .as_deref()
            .is_some_and(|message| message.contains("single line"))
        {
            failures.push(format!("{kind}: checked close error was {checked_error:?}"));
        }
        if checked.status != initial_status
            || checked.updated_at != initial_updated_at
            || checked.history != initial_history
        {
            failures.push(format!("{kind}: checked close changed the issue"));
        }
    }

    assert!(
        failures.is_empty(),
        "line-break close reasons must be rejected without mutation: {failures:#?}"
    );
}

#[test]
fn close_accepts_single_line_reason_verbatim() {
    let mut issue = make_issue();
    issue
        .close("resolved upstream", "t1", false)
        .expect("single-line reason is valid");

    assert_eq!(issue.status, IssueStatus::Closed);
    assert_eq!(
        issue.history.last().unwrap(),
        "t1 closed: resolved upstream"
    );
}

// ---------------------------------------------------------------------------
// subtask close guard-rail
// ---------------------------------------------------------------------------

/// An issue whose body carries a `## Subtasks` section with 3 items, 2
/// unchecked.
fn issue_with_unchecked_subtasks() -> Issue {
    let mut issue = make_issue();
    issue.body = "\
## Subtasks

- [ ] Fix the bug
- [x] Ship it
- [ ] Write docs
"
    .to_string();
    issue
}

#[test]
fn close_rejects_unchecked_subtasks_without_force() {
    let mut issue = issue_with_unchecked_subtasks();
    let err = issue.close("Done", "t1", false);
    assert!(
        matches!(err, Err(IssueError::UncheckedSubtasks(2))),
        "got {err:?}"
    );
    assert_eq!(issue.status, IssueStatus::Open, "issue must stay open");
    assert!(
        issue.history.is_empty(),
        "no history entry on blocked close"
    );
}

#[test]
fn close_force_bypasses_unchecked_subtask_guard() {
    let mut issue = issue_with_unchecked_subtasks();
    issue
        .close("Done anyway", "t1", true)
        .expect("--force closes");
    assert_eq!(issue.status, IssueStatus::Closed);
    assert_eq!(issue.history.last().unwrap(), "t1 closed: Done anyway");
}

#[test]
fn close_allows_issues_without_subtasks() {
    // No `## Subtasks` section: the guard does not fire.
    let mut issue = make_issue();
    issue.close("Done", "t1", false).expect("close");
    assert_eq!(issue.status, IssueStatus::Closed);
}

#[test]
fn close_allows_fully_checked_subtasks() {
    let mut issue = issue_with_unchecked_subtasks();
    issue.body = "## Subtasks\n\n- [x] a\n- [x] b\n".to_string();
    issue.close("Done", "t1", false).expect("close");
    assert_eq!(issue.status, IssueStatus::Closed);
}

#[test]
fn close_checked_rejects_unchecked_subtasks_with_fsm() {
    use nask_core::workflow::default_fsm;
    let machine = default_fsm();
    // integrate is the gated close exit under the full FSM.
    let mut issue = issue_with_unchecked_subtasks();
    issue.status = IssueStatus::Integrate;
    let err = issue.close_checked("Done", "t1", &machine, false);
    assert!(
        matches!(err, Err(IssueError::UncheckedSubtasks(2))),
        "got {err:?}"
    );
    // With --force the same path closes cleanly.
    issue
        .close_checked("Done", "t1", &machine, true)
        .expect("--force closes");
    assert_eq!(issue.status, IssueStatus::Closed);
}

#[test]
fn mutations_round_trip_after_change() {
    let mut issue = make_issue();
    issue
        .set_status(IssueStatus::InProgress, "2026-08-01T12:00:00Z")
        .unwrap();
    // Full round-trip after mutation: render -> parse reproduces the issue.
    let rendered = render_issue(&issue);
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).unwrap();
    assert_eq!(parsed, issue);
    // The emitted frontmatter carries no content_hash/word_count.
    assert!(!rendered.contains("content_hash"), "{rendered}");
    assert!(!rendered.contains("word_count"), "{rendered}");
}

#[test]
fn set_priority_records_change() {
    let mut issue = make_issue();
    issue.set_priority(Priority::High, "t2");
    issue.set_priority(Priority::Low, "t3");
    assert_eq!(issue.priority, Priority::Low);
    assert_eq!(
        issue.history,
        vec![
            "t2 priority: PriorityUnassigned -> High".to_string(),
            "t3 priority: High -> Low".to_string(),
        ]
    );
}

#[test]
fn priority_parses_the_named_set_only() {
    for value in Priority::ALL {
        assert_eq!(value.as_str().parse::<Priority>().unwrap(), value);
    }
    // Numeric spellings, a severity value, and a wrong-case name are all
    // loud rejects.
    for bogus in ["0", "4", "P1", "Critical", "high", ""] {
        let err = bogus.parse::<Priority>().unwrap_err();
        assert!(
            err.to_string()
                .contains("High, Medium, Low, PriorityUnassigned"),
            "{bogus}: {err}"
        );
    }
}

#[test]
fn add_and_remove_labels_record_history_and_dedup() {
    let mut issue = make_issue();
    issue.add_label("ops", "t1").expect("add");
    issue
        .add_label("bug", "t2")
        .expect("add duplicate is a no-op");
    assert_eq!(
        issue.labels,
        vec!["bug".to_string(), "ui".to_string(), "ops".to_string()]
    );
    assert_eq!(issue.history, vec!["t1 label: +ops".to_string()]);

    issue.remove_label("ui", "t3").expect("remove");
    // Removing a missing label is a loud error naming the label — never
    // a silent no-op.
    let error = issue.remove_label("nope", "t4").expect_err("missing label");
    assert!(error.to_string().contains("nope"), "{error}");
    assert!(error.to_string().contains("bug"), "{error}");
    assert_eq!(issue.labels, vec!["bug".to_string(), "ops".to_string()]);
    assert_eq!(
        issue.history,
        vec!["t1 label: +ops".to_string(), "t3 label: -ui".to_string()]
    );
}

// ---------------------------------------------------------------------------
// parse errors
// ---------------------------------------------------------------------------

#[test]
fn parse_rejects_missing_frontmatter() {
    let err = parse_issue("issues/x.md", "just text").unwrap_err();
    assert!(matches!(err, IssueError::Parse(_)));
}

#[test]
fn parse_rejects_missing_required_fields() {
    let text = "---\nid: NASK-aa00\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n\n## Description\n\nBody.\n";
    let err = parse_issue("issues/NASK-aa00.md", text).unwrap_err();
    assert!(matches!(err, IssueError::MissingField("title")));

    let text = "---\ntitle: No id\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n\n## Description\n\nBody.\n";
    let err = parse_issue("issues/NASK-aa00.md", text).unwrap_err();
    assert!(matches!(err, IssueError::MissingField("id")));
}

#[test]
fn parse_rejects_invalid_status() {
    let text = "---\nid: NASK-aa00\ntitle: T\ntype: task\nstatus: bananas\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n\n## Description\n\nBody.\n";
    let err = parse_issue("issues/NASK-aa00.md", text).unwrap_err();
    assert!(matches!(err, IssueError::Parse(_)));
}

#[test]
fn parse_rejects_numeric_priority() {
    // A numeric priority is not a named value: an integer priority is a
    // loud parse error (the archive migration rewrites stored numerics).
    for value in ["0", "4", "9"] {
        let text = format!(
            "---\nid: NASK-aa00\ntitle: T\ntype: task\nstatus: open\npriority: {value}\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n\n## Description\n\nBody.\n"
        );
        let err = parse_issue("issues/NASK-aa00.md", &text).unwrap_err();
        assert!(matches!(err, IssueError::Parse(_)), "{value}: {err:?}");
        assert!(err.to_string().contains("priority"), "{value}: {err}");
    }
}

#[test]
fn parse_tolerates_missing_description_section_and_canonicalizes() {
    // A prose body without the `## Description` heading is a tolerant
    // read; the next render canonicalizes it under the heading.
    let text = "---\nid: NASK-aa00\ntitle: T\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n\nJust a body, no sections.\n";
    let parsed = parse_issue("issues/NASK-aa00.md", text).expect("tolerant read");
    assert_eq!(parsed.body, "Just a body, no sections.");
    let rendered = render_issue(&parsed);
    assert!(
        rendered.contains("## Description\n\nJust a body, no sections."),
        "the next render canonicalizes: {rendered}"
    );
}

#[test]
fn parse_rejects_out_of_set_priority() {
    // A string outside the named set (a severity value, a `P<n>` alias,
    // a wrong-case name) is a loud parse error.
    for value in ["high", "Critical", "P1"] {
        let text = format!(
            "---\nid: NASK-aa00\ntitle: T\nstatus: open\npriority: {value}\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n\n## Description\n\nBody.\n"
        );
        let err = parse_issue("issues/NASK-aa00.md", &text).unwrap_err();
        assert!(matches!(err, IssueError::Parse(_)), "{value}: {err:?}");
    }
}

#[test]
fn absent_priority_parses_as_unassigned() {
    // Absence and the explicit sentinel are one state.
    let text = "---\nid: NASK-aa00\ntitle: T\ntype: task\nstatus: open\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n\n## Description\n\nBody.\n";
    let issue = parse_issue("issues/NASK-aa00.md", text).expect("absent priority");
    assert_eq!(issue.priority, Priority::PriorityUnassigned);
}

#[test]
fn priority_set_round_trips_through_render_and_parse() {
    let mut issue = make_issue();
    for value in Priority::ALL {
        issue.priority = value;
        let rendered = render_issue(&issue);
        // The canonical writer emits the quoted string scalar.
        assert!(
            rendered.contains(&format!("priority: \"{value}\"\n")),
            "{value}: {rendered}"
        );
        let parsed = parse_issue("issues/NASK-ab12.md", &rendered).expect("render must parse");
        assert_eq!(parsed.priority, value);
    }
}

// ---------------------------------------------------------------------------
// file-level helpers (create/list/read on disk)
// ---------------------------------------------------------------------------

use nask_core::vault::Vault;
use std::fs;

fn temp_vault(name: &str) -> Vault {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-issue-file-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "NASK").unwrap()
}

#[test]
fn create_issue_writes_file_and_round_trips() {
    let vault = temp_vault("create");
    let issue = nask_core::issue::create_issue(&vault, "Fix the bug", Some("Body text"))
        .expect("create should succeed");
    assert!(issue.id.starts_with("NASK-"));
    assert_eq!(issue.status, IssueStatus::Open);
    assert_eq!(issue.body, "Body text");

    // Issues land in the per-status subdirectory with slug-based filename.
    let path = vault
        .issues_dir()
        .join("open")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    assert!(path.is_file());
    assert!(
        !vault.issues_dir().join(format!("{}.md", issue.id)).exists(),
        "flat layout file must not exist"
    );

    let read_back = nask_core::issue::read_issue(&vault, &issue.id).expect("read should work");
    assert_eq!(read_back.id, issue.id);
    assert_eq!(read_back.title, "Fix the bug");
    assert_eq!(read_back.body, "Body text");
    fs::remove_dir_all(&vault.root).ok();
}

/// The derived issue slug is guarded too — the ID prefix already keeps
/// the filename legal, and the guard keeps the slug itself safe for
/// every consumer of a derived stem.
#[test]
fn create_issue_guards_reserved_device_name_titles() {
    let vault = temp_vault("device-name");
    let issue =
        nask_core::issue::create_issue(&vault, "CON", Some("body")).expect("create should succeed");
    assert_eq!(issue.slug, "con-file");
    let path = vault
        .issues_dir()
        .join("open")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    assert!(
        path.is_file(),
        "guarded filename expected: {}",
        path.display()
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_uses_vault_prefix() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-issue-prefix-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let vault = Vault::init(&dir, "KB").unwrap();
    let issue = nask_core::issue::create_issue(&vault, "Prefixed", None).unwrap();
    assert!(issue.id.starts_with("KB-"), "unexpected id {}", issue.id);
    assert!(
        vault
            .issues_dir()
            .join("open")
            .join(format!("{}-{}.md", issue.id, issue.slug))
            .is_file()
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn create_issue_accepts_unicode_titles_with_id_filename() {
    // A title in a non-ASCII script (Persian letters ARE alphanumeric)
    // must create fine — the slug sanitizes to nothing, so the filename
    // falls back to `<id>.md`, mirroring the doc side.
    let vault = temp_vault("unicode-title");
    let issue =
        nask_core::issue::create_issue(&vault, "مسئله فارسی", Some("بدنه")).expect("create");
    assert_eq!(issue.title, "مسئله فارسی");
    assert_eq!(issue.slug, "", "no ASCII slug derivable");
    let path = vault
        .issues_dir()
        .join("open")
        .join(format!("{}.md", issue.id));
    assert!(
        path.is_file(),
        "id-based filename expected: {}",
        path.display()
    );
    let read_back = nask_core::issue::read_issue(&vault, &issue.id).expect("read back");
    assert_eq!(read_back.title, "مسئله فارسی");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_explicit_slug_collision_is_loud() {
    // An explicit --slug must be honored verbatim — a collision is a
    // loud error, never a silent -2 suffix (only title-derived slugs
    // disambiguate for burst creates).
    let vault = temp_vault("slug-collision");
    let first = nask_core::issue::create_issue_full(
        &vault,
        "First",
        None,
        "task",
        None,
        Some("fixed-slug"),
        None,
    )
    .expect("first create");
    let err = nask_core::issue::create_issue_full(
        &vault,
        "Second",
        None,
        "task",
        None,
        Some("fixed-slug"),
        None,
    )
    .expect_err("collision must error loudly");
    assert!(
        err.to_string().contains("already used"),
        "collision error must name the collision: {err}"
    );
    assert!(
        err.to_string().contains(&first.id),
        "collision error must name the existing issue: {err}"
    );
    // No -2 suffixed file may exist.
    let open = vault.issues_dir().join("open");
    let files: Vec<String> = fs::read_dir(&open)
        .unwrap()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name != ".gitkeep")
        .collect();
    assert_eq!(files.len(), 1, "no silent suffix file: {files:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_explicit_whitespace_slug_errors_loudly() {
    // An explicit `--slug` that is whitespace-only (or empty) sanitizes
    // to nothing — it must error loudly like `--slug "###"`, never
    // silently fall back to the title-derived slug.
    let vault = temp_vault("slug-whitespace");
    for bad in ["", "   "] {
        let err = nask_core::issue::create_issue_full(
            &vault,
            "Real title",
            None,
            "task",
            None,
            Some(bad),
            None,
        )
        .expect_err("explicit slug that sanitizes to nothing must error");
        assert!(
            err.to_string().contains("slug is empty after sanitization"),
            "{bad:?}: {err}"
        );
    }
    // No issue file may exist — no silent title-derived create.
    let files: Vec<String> = match fs::read_dir(vault.issues_dir().join("open")) {
        Ok(entries) => entries
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name != ".gitkeep")
            .collect(),
        Err(_) => Vec::new(),
    };
    assert_eq!(files.len(), 0, "no silent fallback create: {files:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_title_derived_slug_still_disambiguates() {
    // Title-derived slug collisions keep the burst -2 suffix (two same-
    // titled creates in a row) — only EXPLICIT slugs are strict.
    let vault = temp_vault("slug-burst");
    nask_core::issue::create_issue(&vault, "Same Title", None).expect("first");
    let second = nask_core::issue::create_issue(&vault, "Same Title", None).expect("second");
    assert!(
        second.slug.ends_with("-2"),
        "burst create must suffix the derived slug: {}",
        second.slug
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// id width: every id is 6 chars (no width detection)
// ---------------------------------------------------------------------------

#[test]
fn create_issue_fresh_vault_uses_six_char_ids() {
    let vault = temp_vault("id-width-6");
    let issue = nask_core::issue::create_issue(&vault, "Fresh vault", None).unwrap();
    let suffix = issue.id.split_once('-').expect("id must contain a dash").1;
    assert_eq!(suffix.len(), 6, "unexpected id {}", issue.id);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_always_uses_six_char_ids_in_a_mixed_width_vault() {
    // Existing 4-char ids never narrow the generated width: every id is
    // 6 chars, no detection.
    let vault = temp_vault("id-width-mixed");
    nask_core::issue::write_issue(&vault, &fixture_issue("NASK-ab12", IssueStatus::Open)).unwrap();
    let issue = nask_core::issue::create_issue(&vault, "New in mixed vault", None).unwrap();
    let suffix = issue.id.split_once('-').expect("id must contain a dash").1;
    assert_eq!(suffix.len(), 6, "unexpected id {}", issue.id);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_same_title_never_clobbers() {
    let vault = temp_vault("no-clobber");
    let mut seen = std::collections::HashSet::new();
    for _ in 0..5 {
        let issue = nask_core::issue::create_issue(&vault, "Same Title", None).unwrap();
        assert!(
            seen.insert(issue.id.clone()),
            "duplicate id {} — an issue was clobbered",
            issue.id
        );
        // The file must exist and round-trip (no silent clobber).
        let read_back = nask_core::issue::read_issue(&vault, &issue.id).expect("readable");
        assert_eq!(read_back.id, issue.id);
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_same_title_burst_forty_all_succeed_with_distinct_ids() {
    // Same-second burst: 40 rapid same-title creates must all succeed
    // with distinct ids — each create mixes fresh per-call entropy into
    // its seed, so the retry pool is never exhausted by a shared
    // second-resolution seed.
    let vault = temp_vault("burst-40");
    let mut seen = std::collections::HashSet::new();
    for _ in 0..40 {
        let issue = nask_core::issue::create_issue(&vault, "Burst", None)
            .expect("same-title burst create must not exhaust the retry pool");
        assert!(
            seen.insert(issue.id.clone()),
            "duplicate id {} — same-second burst must get per-create entropy",
            issue.id
        );
        // No clobber: the file must exist and round-trip.
        let read_back = nask_core::issue::read_issue(&vault, &issue.id).expect("readable");
        assert_eq!(read_back.id, issue.id);
    }
    assert_eq!(seen.len(), 40);
    fs::remove_dir_all(&vault.root).ok();
}

/// The create path allocates a title-derived slug by scanning the status
/// directory and then writing. Each caller here discovers its own vault
/// handle and the barrier releases them together — the shape of a burst of
/// one-operation CLI processes — and the scan-then-write window must still
/// be one critical section: every create succeeds, every id is distinct,
/// and no two files share a slug suffix.
#[test]
fn concurrent_same_title_creates_never_collide_on_a_slug() {
    use std::collections::HashMap;
    use std::sync::{Arc, Barrier};
    use std::thread;

    const CALLERS: usize = 32;
    let root = nask_core::test_support::scratch_path(format!(
        "nask-issue-slug-race-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").unwrap();

    let start = Arc::new(Barrier::new(CALLERS));
    let mut callers = Vec::with_capacity(CALLERS);
    for _ in 0..CALLERS {
        let root = root.clone();
        let start = Arc::clone(&start);
        callers.push(thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            start.wait();
            create_issue(&vault, "Pooled", None).map(|issue| issue.id)
        }));
    }
    let results: Vec<Result<String, IssueError>> = callers
        .into_iter()
        .map(|caller| caller.join().expect("caller thread"))
        .collect();

    let mut ids: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for result in results {
        match result {
            Ok(id) => ids.push(id),
            Err(error) => failures.push(error.to_string()),
        }
    }
    assert!(
        failures.is_empty(),
        "a concurrent same-title create must not fail: {failures:?}"
    );
    let mut distinct = ids.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), CALLERS, "ids must be distinct: {ids:?}");

    // `<PREFIX>-<6 base36>-<slug>.md`: the slug suffix is unique per vault.
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut collisions: Vec<String> = Vec::new();
    for entry in fs::read_dir(root.join("issues").join("open")).expect("open dir") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        let slug = stem
            .splitn(3, '-')
            .nth(2)
            .expect("id-slug stem")
            .to_string();
        if let Some(previous) = seen.insert(slug.clone(), name.clone()) {
            collisions.push(format!("{slug}: {name} collides with {previous}"));
        }
    }
    assert!(
        collisions.is_empty(),
        "concurrent creates shared a slug: {collisions:?}"
    );
    assert_eq!(seen.len(), CALLERS, "one file per caller: {seen:?}");
    fs::remove_dir_all(&root).ok();
}

/// The retitle path allocates a title-derived slug by scanning the status
/// directory and then writing. Each caller here discovers its own vault
/// handle and the barrier releases them together — the shape of a burst
/// of one-operation CLI processes retitling different issues to one
/// title — and the scan-then-write window must still be one critical
/// section: every retitle succeeds and no two files share a slug suffix.
#[test]
fn concurrent_same_title_retitles_never_collide_on_a_slug() {
    use std::collections::HashMap;
    use std::sync::{Arc, Barrier};
    use std::thread;

    const CALLERS: usize = 32;
    let now = "2026-10-15T20:00:00Z";
    let root = nask_core::test_support::scratch_path(format!(
        "nask-issue-retitle-race-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").unwrap();

    // Seed one issue per caller, single-threaded, with distinct titles.
    let vault = Vault::discover(&root).expect("discover vault");
    let ids: Vec<String> = (0..CALLERS)
        .map(|index| {
            create_issue(&vault, &format!("Distinct {index}"), None)
                .expect("seed create")
                .id
        })
        .collect();
    drop(vault);

    let start = Arc::new(Barrier::new(CALLERS));
    let mut callers = Vec::with_capacity(CALLERS);
    for id in ids {
        let root = root.clone();
        let start = Arc::clone(&start);
        callers.push(thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            let mut issue = read_issue(&vault, &id).expect("read issue");
            let token = issue.version();
            start.wait();
            // The core entry owns the scan-and-write critical section.
            retitle_issue_checked(&vault, &mut issue, "Pooled", now, &token)?;
            Ok::<String, IssueError>(id)
        }));
    }
    let results: Vec<Result<String, IssueError>> = callers
        .into_iter()
        .map(|caller| caller.join().expect("caller thread"))
        .collect();

    let failures: Vec<String> = results
        .into_iter()
        .filter_map(|result| result.err().map(|error| error.to_string()))
        .collect();
    assert!(
        failures.is_empty(),
        "a concurrent same-title retitle must not fail: {failures:?}"
    );

    // `<PREFIX>-<6 base36>-<slug>.md`: no two files in one status
    // directory may share a slug suffix.
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut collisions: Vec<String> = Vec::new();
    for entry in fs::read_dir(root.join("issues").join("open")).expect("open dir") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        let slug = stem
            .splitn(3, '-')
            .nth(2)
            .expect("id-slug stem")
            .to_string();
        if let Some(previous) = seen.insert(slug.clone(), name.clone()) {
            collisions.push(format!("{slug}: {name} collides with {previous}"));
        }
    }
    assert!(
        collisions.is_empty(),
        "concurrent retitles shared a slug: {collisions:?}"
    );
    assert_eq!(seen.len(), CALLERS, "one file per caller: {seen:?}");
    fs::remove_dir_all(&root).ok();
}

/// A title-derived create and a retitle allocate slugs in the same status
/// directory, so both must take the same path-keyed lock: with half the
/// callers creating and half retitling to one title, every call succeeds
/// and no two files share a slug suffix.
#[test]
fn concurrent_same_title_retitle_and_create_share_one_lock() {
    use std::collections::HashMap;
    use std::sync::{Arc, Barrier};
    use std::thread;

    const CREATORS: usize = 16;
    const RETITLERS: usize = 16;
    const CALLERS: usize = CREATORS + RETITLERS;
    let now = "2026-10-15T20:00:00Z";
    let root = nask_core::test_support::scratch_path(format!(
        "nask-issue-retitle-create-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").unwrap();

    // Seed one issue per retitler, single-threaded, with distinct titles.
    let vault = Vault::discover(&root).expect("discover vault");
    let retitle_ids: Vec<String> = (0..RETITLERS)
        .map(|index| {
            create_issue(&vault, &format!("Seed {index}"), None)
                .expect("seed create")
                .id
        })
        .collect();
    drop(vault);

    let start = Arc::new(Barrier::new(CALLERS));
    let mut callers = Vec::with_capacity(CALLERS);
    for slot in 0..CALLERS {
        let root = root.clone();
        let start = Arc::clone(&start);
        let id = retitle_ids.get(slot).cloned();
        callers.push(thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            if let Some(id) = id {
                let mut issue = read_issue(&vault, &id).expect("read issue");
                let token = issue.version();
                start.wait();
                retitle_issue_checked(&vault, &mut issue, "Pooled", now, &token)?;
            } else {
                start.wait();
                create_issue(&vault, "Pooled", None)?;
            }
            Ok::<(), IssueError>(())
        }));
    }
    let results: Vec<Result<(), IssueError>> = callers
        .into_iter()
        .map(|caller| caller.join().expect("caller thread"))
        .collect();

    let failures: Vec<String> = results
        .into_iter()
        .filter_map(|result| result.err().map(|error| error.to_string()))
        .collect();
    assert!(
        failures.is_empty(),
        "a concurrent create/retitle burst must not fail: {failures:?}"
    );

    // `<PREFIX>-<6 base36>-<slug>.md`: no two files in one status
    // directory may share a slug suffix.
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut collisions: Vec<String> = Vec::new();
    for entry in fs::read_dir(root.join("issues").join("open")).expect("open dir") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        let slug = stem
            .splitn(3, '-')
            .nth(2)
            .expect("id-slug stem")
            .to_string();
        if let Some(previous) = seen.insert(slug.clone(), name.clone()) {
            collisions.push(format!("{slug}: {name} collides with {previous}"));
        }
    }
    assert!(
        collisions.is_empty(),
        "concurrent creates and retitles shared a slug: {collisions:?}"
    );
    assert_eq!(seen.len(), CALLERS, "one file per caller: {seen:?}");
    fs::remove_dir_all(&root).ok();
}

/// A retitle whose call also moves the issue's status allocates the slug
/// in the destination status directory. The critical section keys on that
/// post-transition directory, so concurrent moves that converge on one
/// directory cannot share a slug suffix.
#[test]
fn concurrent_retitle_with_status_move_scans_the_target_directory() {
    use std::collections::HashMap;
    use std::sync::{Arc, Barrier};
    use std::thread;

    const CALLERS: usize = 16;
    let now = "2026-10-15T20:00:00Z";
    let root = nask_core::test_support::scratch_path(format!(
        "nask-issue-retitle-move-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").unwrap();

    // Seed: half the issues in `open`, half already in `in_progress` —
    // different source directories, one destination (`blocked` is a legal
    // transition target from both in the default machine).
    let vault = Vault::discover(&root).expect("discover vault");
    let machine = vault.status_machine().expect("status machine");
    let mut ids = Vec::with_capacity(CALLERS);
    for index in 0..CALLERS {
        let mut issue =
            create_issue(&vault, &format!("Moving {index}"), None).expect("seed create");
        if index % 2 == 1 {
            let token = issue.version();
            let _warning = nask_core::close_guard::set_status(
                &vault,
                &mut issue,
                IssueStatus::InProgress,
                now,
                &machine,
                false,
            )
            .expect("seed transition");
            write_issue_checked(&vault, &issue, &token).expect("seed write");
        }
        ids.push(issue.id);
    }
    drop(vault);

    let start = Arc::new(Barrier::new(CALLERS));
    let mut callers = Vec::with_capacity(CALLERS);
    for id in ids {
        let root = root.clone();
        let start = Arc::clone(&start);
        callers.push(thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            let machine = vault.status_machine().expect("status machine");
            let mut issue = read_issue(&vault, &id).expect("read issue");
            let token = issue.version();
            start.wait();
            let _warning = nask_core::close_guard::set_status(
                &vault,
                &mut issue,
                IssueStatus::Blocked,
                now,
                &machine,
                false,
            )?;
            retitle_issue_checked(&vault, &mut issue, "Pooled", now, &token)?;
            Ok::<(), IssueError>(())
        }));
    }
    let results: Vec<Result<(), IssueError>> = callers
        .into_iter()
        .map(|caller| caller.join().expect("caller thread"))
        .collect();

    let failures: Vec<String> = results
        .into_iter()
        .filter_map(|result| result.err().map(|error| error.to_string()))
        .collect();
    assert!(
        failures.is_empty(),
        "a concurrent retitle-with-move must not fail: {failures:?}"
    );

    // Every issue landed in the destination directory with a distinct
    // slug suffix.
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut collisions: Vec<String> = Vec::new();
    for entry in fs::read_dir(root.join("issues").join("blocked")).expect("blocked dir") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        let slug = stem
            .splitn(3, '-')
            .nth(2)
            .expect("id-slug stem")
            .to_string();
        if let Some(previous) = seen.insert(slug.clone(), name.clone()) {
            collisions.push(format!("{slug}: {name} collides with {previous}"));
        }
    }
    assert!(
        collisions.is_empty(),
        "concurrent moving retitles shared a slug: {collisions:?}"
    );
    assert_eq!(seen.len(), CALLERS, "one file per caller: {seen:?}");
    fs::remove_dir_all(&root).ok();
}

/// A status move into a directory that already holds the issue's slug
/// suffix disambiguates it under the destination-status-directory lock:
/// an issue that moved away and moves back into a suffix the directory
/// allocated meanwhile lands a distinct suffix.
#[test]
fn a_status_move_into_a_taken_slug_directory_keeps_suffixes_unique() {
    use std::collections::HashMap;

    let vault = temp_vault("move-into-taken-slug");
    let now = "2026-10-15T20:00:00Z";
    let machine = vault.status_machine().expect("status machine");

    // C holds `pooled` in `open`, then moves away.
    let mut c = create_issue(&vault, "Pooled", None).expect("create C");
    let token = c.version();
    let _warning = nask_core::close_guard::set_status(
        &vault,
        &mut c,
        IssueStatus::InProgress,
        now,
        &machine,
        false,
    )
    .expect("C moves to in_progress");
    write_issue_placed_checked(&vault, &mut c, &token).expect("C's first move writes");

    // D takes `pooled` in `open` while C is away.
    let mut d = create_issue(&vault, "Other", None).expect("create D");
    let token = d.version();
    retitle_issue_checked(&vault, &mut d, "Pooled", now, &token).expect("D retitles to `Pooled`");

    // C moves back into `open`.
    let mut c = read_issue(&vault, &c.id).expect("re-read C");
    let token = c.version();
    let _warning =
        nask_core::close_guard::set_status(&vault, &mut c, IssueStatus::Open, now, &machine, false)
            .expect("C moves back to open");
    write_issue_placed_checked(&vault, &mut c, &token).expect("C's move-back writes");

    let mut seen: HashMap<String, String> = HashMap::new();
    let mut collisions: Vec<String> = Vec::new();
    for entry in fs::read_dir(vault.issues_dir().join("open")).expect("open dir") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        let slug = stem
            .splitn(3, '-')
            .nth(2)
            .expect("id-slug stem")
            .to_string();
        if let Some(previous) = seen.insert(slug.clone(), name.clone()) {
            collisions.push(format!("{slug}: {name} collides with {previous}"));
        }
    }
    assert!(
        collisions.is_empty(),
        "a status move must not leave a shared slug suffix: {collisions:?}"
    );
    assert_eq!(seen.len(), 2, "both issues landed in open: {seen:?}");
    fs::remove_dir_all(&vault.root).ok();
}

/// Moves into one status directory share the create path's allocation
/// key — the destination status directory's flock — so concurrent
/// movers and creators settling one directory land distinct suffixes.
#[expect(
    clippy::too_many_lines,
    reason = "the seed, release, and verification phases read as one sequence; splitting would scatter the fixtures and assertions"
)]
#[test]
fn concurrent_status_moves_into_one_directory_keep_suffixes_unique() {
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Barrier};
    use std::thread;

    const CREATORS: usize = 13;
    const MOVERS: usize = 3;
    const CALLERS: usize = CREATORS + MOVERS;
    let now = "2026-10-15T20:00:00Z";
    let root = nask_core::test_support::scratch_path(format!(
        "nask-issue-move-race-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").unwrap();

    // Seed: three issues each holding `pooled`, one per source directory
    // (the create in `open` vacates before the next seed).
    let vault = Vault::discover(&root).expect("discover vault");
    let machine = vault.status_machine().expect("status machine");
    let mut mover_ids = Vec::with_capacity(MOVERS);
    for status in [
        IssueStatus::InProgress,
        IssueStatus::Blocked,
        IssueStatus::Deferred,
    ] {
        let mut issue = create_issue(&vault, "Pooled", None).expect("seed create");
        let token = issue.version();
        let _warning =
            nask_core::close_guard::set_status(&vault, &mut issue, status, now, &machine, false)
                .expect("seed move");
        write_issue_placed_checked(&vault, &mut issue, &token).expect("seed write");
        mover_ids.push(issue.id);
    }
    drop(vault);

    let start = Arc::new(Barrier::new(CALLERS));
    let mut callers = Vec::with_capacity(CALLERS);
    for slot in 0..CALLERS {
        let root = root.clone();
        let start = Arc::clone(&start);
        let id = mover_ids.get(slot).cloned();
        callers.push(thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            if let Some(id) = id {
                let machine = vault.status_machine().expect("status machine");
                let mut issue = read_issue(&vault, &id).expect("read issue");
                let token = issue.version();
                start.wait();
                let _warning = nask_core::close_guard::set_status(
                    &vault,
                    &mut issue,
                    IssueStatus::Open,
                    now,
                    &machine,
                    false,
                )?;
                write_issue_placed_checked(&vault, &mut issue, &token)?;
                Ok::<String, IssueError>(id)
            } else {
                start.wait();
                let created = create_issue(&vault, "Pooled", None)?;
                Ok::<String, IssueError>(created.id)
            }
        }));
    }
    let results: Vec<Result<String, IssueError>> = callers
        .into_iter()
        .map(|caller| caller.join().expect("caller thread"))
        .collect();

    let mut failures: Vec<String> = Vec::new();
    let mut landed_ids: Vec<String> = Vec::new();
    for result in results {
        match result {
            Ok(id) => landed_ids.push(id),
            Err(error) => failures.push(error.to_string()),
        }
    }
    assert!(
        failures.is_empty(),
        "a concurrent move burst must not fail: {failures:?}"
    );
    assert_eq!(landed_ids.len(), CALLERS, "one landing per caller");

    let mut by_id: HashMap<String, String> = HashMap::new();
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut collisions: Vec<String> = Vec::new();
    for entry in fs::read_dir(root.join("issues").join("open")).expect("open dir") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        let mut parts = stem.splitn(3, '-');
        let prefix = parts.next().expect("id prefix");
        let serial = parts.next().expect("id serial");
        let slug = parts.next().expect("id-slug stem").to_string();
        by_id.insert(format!("{prefix}-{serial}"), slug.clone());
        if let Some(previous) = seen.insert(slug.clone(), name.clone()) {
            collisions.push(format!("{slug}: {name} collides with {previous}"));
        }
    }
    assert!(
        collisions.is_empty(),
        "concurrent moves shared a slug: {collisions:?}"
    );
    assert_eq!(seen.len(), CALLERS, "one file per caller: {seen:?}");

    // The movers' resolved suffixes are pairwise distinct from each
    // other and from the creators' — both allocation paths share one
    // key — and every caller's id still resolves to exactly one file.
    assert_eq!(by_id.len(), CALLERS, "one file per caller: {by_id:?}");
    let mut unique_suffixes: HashSet<&String> = HashSet::new();
    for id in &landed_ids {
        let suffix = by_id
            .get(id)
            .unwrap_or_else(|| panic!("caller {id} landed nowhere: {by_id:?}"));
        assert!(
            unique_suffixes.insert(suffix),
            "suffix {suffix:?} shared across callers: {by_id:?}"
        );
    }
    assert_eq!(
        unique_suffixes.len(),
        CALLERS,
        "distinct suffixes per caller: {by_id:?}"
    );
    fs::remove_dir_all(&root).ok();
}

/// A disambiguating move lands on the `-N` filename — from which the
/// resolved slug parses back — and records no History entry: the slug
/// is a filename artefact, exactly as on retitle.
#[test]
fn a_disambiguating_move_changes_the_slug_and_records_no_history_entry() {
    let vault = temp_vault("move-slug-no-history");
    let now = "2026-10-15T20:00:00Z";
    let machine = vault.status_machine().expect("status machine");

    let mut c = create_issue(&vault, "Pooled", None).expect("create C");
    let token = c.version();
    let _warning = nask_core::close_guard::set_status(
        &vault,
        &mut c,
        IssueStatus::InProgress,
        now,
        &machine,
        false,
    )
    .expect("C moves to in_progress");
    write_issue_placed_checked(&vault, &mut c, &token).expect("C's first move writes");

    let mut d = create_issue(&vault, "Other", None).expect("create D");
    let token = d.version();
    retitle_issue_checked(&vault, &mut d, "Pooled", now, &token).expect("D retitles to `Pooled`");

    let mut c = read_issue(&vault, &c.id).expect("re-read C");
    let history_before = c.history.len();
    let token = c.version();
    let _warning =
        nask_core::close_guard::set_status(&vault, &mut c, IssueStatus::Open, now, &machine, false)
            .expect("C moves back to open");
    let written = write_issue_placed_checked(&vault, &mut c, &token).expect("C's move-back writes");

    let expected = vault
        .issues_dir()
        .join("open")
        .join(format!("{}-pooled-2.md", c.id));
    assert_eq!(written, expected, "the move resolves the taken suffix");
    let c = read_issue(&vault, &c.id).expect("re-read C after the move");
    assert_eq!(
        c.slug, "pooled-2",
        "the resolved slug parses back from the filename"
    );
    assert!(
        c.history
            .iter()
            .any(|entry| entry.contains("status: in_progress -> open")),
        "the status entry is recorded: {:?}",
        c.history
    );
    assert_eq!(
        c.history.len(),
        history_before + 1,
        "the move adds exactly the status entry: {:?}",
        c.history
    );
    assert!(
        c.history.iter().all(|entry| !entry.contains("slug")),
        "a slug change records no History entry: {:?}",
        c.history
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The disambiguation bound covers the first suffix plus `-2` … `-101`:
/// a move into a directory holding every candidate refuses loudly and
/// writes nothing — the issue stays in its source directory.
#[test]
fn an_exhausted_destination_slug_bound_refuses_loudly_and_writes_nothing() {
    let vault = temp_vault("move-slug-exhausted");
    let now = "2026-10-15T20:00:00Z";
    let machine = vault.status_machine().expect("status machine");

    let mut mover = create_issue(&vault, "Pooled", None).expect("create mover");
    let token = mover.version();
    let _warning = nask_core::close_guard::set_status(
        &vault,
        &mut mover,
        IssueStatus::InProgress,
        now,
        &machine,
        false,
    )
    .expect("mover leaves open");
    write_issue_placed_checked(&vault, &mut mover, &token).expect("mover's first move writes");

    // `open` fills with `pooled` plus pooled-2 … pooled-101 — every
    // candidate the move back would try.
    for _ in 0..101 {
        create_issue(&vault, "Pooled", None).expect("destination filler");
    }

    let mut mover = read_issue(&vault, &mover.id).expect("re-read mover");
    let token = mover.version();
    let _warning = nask_core::close_guard::set_status(
        &vault,
        &mut mover,
        IssueStatus::Open,
        now,
        &machine,
        false,
    )
    .expect("mover targets open");
    let error = write_issue_placed_checked(&vault, &mut mover, &token)
        .expect_err("the exhausted bound refuses");
    let debug = format!("{error:?}");
    let message = error.to_string();
    assert!(
        matches!(error, IssueError::Parse(_)),
        "loud Parse expected: {debug}"
    );
    assert!(
        message.contains("already used"),
        "the refusal names the collision: {message}"
    );

    let source = vault
        .issues_dir()
        .join("in_progress")
        .join(format!("{}-pooled.md", mover.id));
    assert!(
        source.exists(),
        "the refused move leaves the source file: {source:?}"
    );
    let destination_files: Vec<String> = fs::read_dir(vault.issues_dir().join("open"))
        .expect("open dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with(&format!("{}-", mover.id)))
        .collect();
    assert!(
        destination_files.is_empty(),
        "no destination file for the refused move: {destination_files:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_rejects_empty_title() {
    let vault = temp_vault("empty-title");
    let err = nask_core::issue::create_issue(&vault, "   ", None).unwrap_err();
    assert!(matches!(err, IssueError::Parse(_)));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// birth-state priority/labels on create
// ---------------------------------------------------------------------------

#[test]
fn create_issue_full_with_fields_sets_birth_priority_and_labels() {
    // Priority and labels are settable at birth through the typed
    // params — the issue is BORN with the values in its frontmatter,
    // history stays empty (no synthetic update entries), and the
    // create-returned version token is the token of the persisted bytes.
    let vault = temp_vault("birth-state");
    let issue = nask_core::issue::create_issue_full_with_fields(
        &vault,
        "Flaky suite",
        Some("body"),
        "task",
        None,
        None,
        None,
        Some(Priority::Low),
        &["ci".to_string(), "flaky".to_string()],
        &[],
    )
    .unwrap();
    assert_eq!(issue.priority, Priority::Low);
    assert_eq!(issue.labels, vec!["ci".to_string(), "flaky".to_string()]);
    assert!(
        issue.history.is_empty(),
        "birth-state params must not write history entries: {:?}",
        issue.history
    );

    let path = find_issue_path(&vault, &issue.id).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("priority: \"Low\""), "{text}");
    assert!(text.contains("flaky"), "{text}");
    assert!(
        !text.contains("priority: \"PriorityUnassigned\" -> \"Low\""),
        "{text}"
    );
    assert!(!text.contains("label: +"), "{text}");

    // Version-from-birth: the create-returned token matches the
    // persisted bytes.
    let read_back = read_issue(&vault, &issue.id).unwrap();
    assert_eq!(issue.version(), read_back.version());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_birth_labels_trim_and_dedupe() {
    // Birth labels are trimmed and duplicates collapse (add_label's
    // no-op-on-existing semantics mirrored at birth); empty labels are
    // covered by the loud-rejection test below.
    let vault = temp_vault("birth-labels");
    let issue = nask_core::issue::create_issue_full_with_fields(
        &vault,
        "Trim and dedupe",
        None,
        "task",
        None,
        None,
        None,
        None,
        &["  ci  ".to_string(), "ci".to_string(), "flaky".to_string()],
        &[],
    )
    .unwrap();
    assert_eq!(issue.labels, vec!["ci".to_string(), "flaky".to_string()]);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_birth_priority_defaults_to_unassigned() {
    // A create without a priority writes the explicit sentinel: the
    // stored corpus stays uniform (absence and the sentinel are one
    // state, and the writer always emits its value).
    let vault = temp_vault("birth-priority");
    let issue = nask_core::issue::create_issue_full_with_fields(
        &vault,
        "No priority",
        None,
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[],
    )
    .unwrap();
    assert_eq!(issue.priority, Priority::PriorityUnassigned);
    let path = find_issue_path(&vault, &issue.id).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("priority: \"PriorityUnassigned\""), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_birth_label_empty_is_loud() {
    let vault = temp_vault("birth-label-empty");
    let err = nask_core::issue::create_issue_full_with_fields(
        &vault,
        "Empty label",
        None,
        "task",
        None,
        None,
        None,
        None,
        &["ok".to_string(), String::new()],
        &[],
    )
    .unwrap_err();
    assert!(matches!(err, IssueError::Parse(_)), "{err:?}");
    assert!(err.to_string().contains("label"), "{err}");
    let written = issue_files(&vault);
    assert!(
        written.is_empty(),
        "a failed create must write nothing: {written:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The issue files under the vault's open status dir, `.gitkeep` excluded
/// — the "a failed create must write nothing" probe. A create that fails
/// before the layout skeleton is ensured leaves no directory at all,
/// which also counts as nothing written.
fn issue_files(vault: &nask_core::vault::Vault) -> Vec<String> {
    let Ok(entries) = fs::read_dir(vault.issues_dir().join("open")) else {
        return Vec::new();
    };
    entries
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name != ".gitkeep")
        .collect()
}

#[test]
fn list_issues_sorts_by_path_and_includes_all() {
    let vault = temp_vault("list");
    nask_core::issue::create_issue(&vault, "First", None).unwrap();
    nask_core::issue::create_issue(&vault, "Second", None).unwrap();
    let issues = nask_core::issue::list_issues(&vault).expect("list should work");
    assert_eq!(issues.len(), 2);
    // Sorted by path: ids are hash-derived, so this is deterministic order.
    assert!(issues.windows(2).all(|w| w[0].id <= w[1].id));
    fs::remove_dir_all(&vault.root).ok();
}

/// The declared severity enum field — declared without `priority`.
fn declared_enums() -> std::collections::BTreeMap<String, nask_core::schema::EnumField> {
    declared_enum_map(&[(
        "severity",
        &[
            "Blocker",
            "Critical",
            "Major",
            "Minor",
            "SeverityUnassigned",
        ],
    )])
}

/// The declared severity + priority enum fields — the standard shape,
/// resolved through the config parser (the same seam the vault's
/// `issue_fields:` block feeds).
fn declared_enums_with_priority() -> std::collections::BTreeMap<String, nask_core::schema::EnumField>
{
    let config = nask_core::schema::SchemaConfig::load_from_config(
        "issue_fields:\n  severity:\n    kind: optional\n    enum_values: [Blocker, Critical, Major, Minor, SeverityUnassigned]\n  priority:\n    kind: optional\n    enum_values: [High, Medium, Low, PriorityUnassigned]\n",
    )
    .expect("the standard declaration must parse");
    nask_core::schema::declared_enum_fields(&config.issue_fields)
}

/// Resolve declared enum fields from `(name, values)` pairs, through the
/// same seam a nask.yaml `issue_fields:` block feeds.
fn declared_enum_map(
    fields: &[(&str, &[&str])],
) -> std::collections::BTreeMap<String, nask_core::schema::EnumField> {
    use nask_core::schema::{FieldKind, FieldSpec};
    let specs = fields
        .iter()
        .map(|(name, values)| {
            (
                (*name).to_string(),
                FieldSpec {
                    kind: FieldKind::Optional,
                    field_type: None,
                    enum_values: Some(values.iter().map(|value| (*value).to_string()).collect()),
                },
            )
        })
        .collect();
    nask_core::schema::declared_enum_fields(&specs)
}

/// Set a declared enum field on a fixture issue (declared fields ride the
/// `extra` passthrough).
fn set_declared(issue: &mut Issue, field: &str, value: &str) {
    issue.extra.insert(
        serde_yaml::Value::String(field.to_string()),
        serde_yaml::Value::String(value.to_string()),
    );
}

#[test]
fn sort_issues_orders_by_the_shared_columns() {
    // Single-source seam: one `sort_issues` serves the CLI `issue list`
    // and the MCP `issue_list` tool. Same columns, same tie-breaks, same
    // error.
    let declared = declared_enums();
    let mut issues = vec![
        fixture_issue("AAA-000001", IssueStatus::Open),
        fixture_issue("BBB-000002", IssueStatus::Closed),
        fixture_issue("CCC-000003", IssueStatus::Open),
    ];
    issues[0].priority = Priority::Medium;
    issues[1].priority = Priority::High;
    issues[2].priority = Priority::Medium;

    // priority column: highest first, id ascending on ties.
    let mut by_priority = issues.clone();
    nask_core::issue::sort_issues(&mut by_priority, "priority", false, &declared).unwrap();
    let ids: Vec<&str> = by_priority.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["BBB-000002", "AAA-000001", "CCC-000003"]);

    // id ascending.
    let mut by_id = issues.clone();
    nask_core::issue::sort_issues(&mut by_id, "id", false, &declared).unwrap();
    let ids: Vec<&str> = by_id.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["AAA-000001", "BBB-000002", "CCC-000003"]);

    // status groups by status string, id on ties.
    let mut by_status = issues.clone();
    nask_core::issue::sort_issues(&mut by_status, "status", false, &declared).unwrap();
    let ids: Vec<&str> = by_status.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["BBB-000002", "AAA-000001", "CCC-000003"]);

    // created / updated: ascending timestamps.
    let mut by_created = issues.clone();
    by_created[0].created_at = "2026-08-03T00:00:00Z".into();
    by_created[1].created_at = "2026-08-01T00:00:00Z".into();
    by_created[2].created_at = "2026-08-02T00:00:00Z".into();
    nask_core::issue::sort_issues(&mut by_created, "created", false, &declared).unwrap();
    let ids: Vec<&str> = by_created.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["BBB-000002", "CCC-000003", "AAA-000001"]);

    let mut by_updated = issues.clone();
    by_updated[0].updated_at = "2026-08-03T00:00:00Z".into();
    by_updated[1].updated_at = "2026-08-01T00:00:00Z".into();
    by_updated[2].updated_at = "2026-08-02T00:00:00Z".into();
    nask_core::issue::sort_issues(&mut by_updated, "updated", false, &declared).unwrap();
    let ids: Vec<&str> = by_updated.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["BBB-000002", "CCC-000003", "AAA-000001"]);

    // reverse flips whatever the column produced.
    let mut reversed = issues.clone();
    nask_core::issue::sort_issues(&mut reversed, "id", true, &declared).unwrap();
    let ids: Vec<&str> = reversed.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["CCC-000003", "BBB-000002", "AAA-000001"]);

    // Unknown column: loud error naming the valid set.
    let mut untouched = issues.clone();
    let before: Vec<String> = untouched.iter().map(|i| i.id.clone()).collect();
    let err = nask_core::issue::sort_issues(&mut untouched, "bogus", false, &declared).unwrap_err();
    assert!(
        err.to_string().contains(
            "unknown sort column \"bogus\" (expected id, severity, priority, status, created, updated)"
        ),
        "{err}"
    );
    let after: Vec<String> = untouched.iter().map(|i| i.id.clone()).collect();
    assert_eq!(before, after, "a failed sort must not reorder");
}

#[test]
fn sort_issues_orders_by_a_declared_enum_field() {
    // A declared enum field sorts by its rank (declaration order, first =
    // highest): Blocker > Critical > Major > Minor > SeverityUnassigned.
    let declared = declared_enums();
    let mut issues = vec![
        fixture_issue("AAA-000001", IssueStatus::Open),
        fixture_issue("BBB-000002", IssueStatus::Open),
        fixture_issue("CCC-000003", IssueStatus::Open),
    ];
    set_declared(&mut issues[0], "severity", "Minor");
    set_declared(&mut issues[1], "severity", "Blocker");
    set_declared(&mut issues[2], "severity", "Major");

    nask_core::issue::sort_issues(&mut issues, "severity", false, &declared).unwrap();
    let ids: Vec<&str> = issues.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["BBB-000002", "CCC-000003", "AAA-000001"]);
}

#[test]
fn severity_sort_tiebreaks_on_priority_then_id() {
    // The default sort: severity descending, tiebreak priority
    // descending, then id.
    let declared = declared_enums();
    let mut issues = vec![
        fixture_issue("AAA-000001", IssueStatus::Open),
        fixture_issue("BBB-000002", IssueStatus::Open),
        fixture_issue("CCC-000003", IssueStatus::Open),
    ];
    for issue in &mut issues {
        set_declared(issue, "severity", "Major");
    }
    issues[0].priority = Priority::Low;
    issues[1].priority = Priority::High;
    issues[2].priority = Priority::High;

    nask_core::issue::sort_issues(&mut issues, "severity", false, &declared).unwrap();
    let ids: Vec<&str> = issues.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["BBB-000002", "CCC-000003", "AAA-000001"]);
}

#[test]
fn severity_sort_puts_absent_and_unknown_values_last() {
    // An absent value and an out-of-set value are both unassigned — the
    // lowest rank, so they sort after every graded value.
    let declared = declared_enums();
    let mut issues = vec![
        fixture_issue("AAA-000001", IssueStatus::Open),
        fixture_issue("BBB-000002", IssueStatus::Open),
        fixture_issue("CCC-000003", IssueStatus::Open),
    ];
    set_declared(&mut issues[0], "severity", "Minor");
    set_declared(&mut issues[1], "severity", "NotAGrade");
    // issues[2] carries no severity at all.

    nask_core::issue::sort_issues(&mut issues, "severity", false, &declared).unwrap();
    let ids: Vec<&str> = issues.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["AAA-000001", "BBB-000002", "CCC-000003"]);
}

#[test]
fn undeclared_severity_sort_falls_back_to_the_priority_tiebreak() {
    // A vault that has not declared `severity` yet: every issue is
    // unassigned, so the default sort reduces to the priority tiebreak —
    // the pre-declaration ordering is preserved.
    let declared = std::collections::BTreeMap::new();
    let mut issues = vec![
        fixture_issue("AAA-000001", IssueStatus::Open),
        fixture_issue("BBB-000002", IssueStatus::Open),
    ];
    issues[0].priority = Priority::PriorityUnassigned;
    issues[1].priority = Priority::High;

    nask_core::issue::sort_issues(&mut issues, "severity", false, &declared).unwrap();
    let ids: Vec<&str> = issues.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["BBB-000002", "AAA-000001"]);
}

#[test]
fn declared_priority_sort_reads_the_core_value() {
    // The declared `priority` rank reads the core field (never the
    // `extra` passthrough — a stale hand-written key cannot shadow the
    // typed value).
    let declared = declared_enums_with_priority();
    let mut issues = vec![
        fixture_issue("AAA-000001", IssueStatus::Open),
        fixture_issue("BBB-000002", IssueStatus::Open),
    ];
    issues[0].priority = Priority::High;
    issues[1].priority = Priority::Low;
    set_declared(&mut issues[0], "priority", "PriorityUnassigned");
    set_declared(&mut issues[1], "priority", "High");

    nask_core::issue::sort_issues(&mut issues, "priority", false, &declared).unwrap();
    let ids: Vec<&str> = issues.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["AAA-000001", "BBB-000002"]);
}

#[test]
fn read_issue_not_found_errors() {
    let vault = temp_vault("missing");
    let err = nask_core::issue::read_issue(&vault, "NASK-nope").unwrap_err();
    assert!(matches!(err, IssueError::NotFound(_)));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// per-status subdirectory layout
// ---------------------------------------------------------------------------

/// A minimal hand-rendered issue fixture at a chosen status.
fn fixture_issue(id: &str, status: IssueStatus) -> Issue {
    let mut issue = make_issue();
    issue.id = id.to_string();
    issue.status = status;
    issue
}

#[test]
fn create_issue_scaffolds_only_the_simple_reachable_set() {
    // A keyless vault runs the simple machine, so the first create
    // materialises ONLY its reachable dirs — never the full 10-name FSM
    // set.
    let vault = temp_vault("skeleton-simple");
    nask_core::issue::create_issue(&vault, "Layout", None).unwrap();
    assert_eq!(
        issue_status_dirs(&vault),
        ["blocked", "closed", "deferred", "in_progress", "open"],
        "the simple machine's reachable set only"
    );
    for dir in ["blocked", "closed", "deferred", "in_progress", "open"] {
        assert!(
            vault.issues_dir().join(dir).join(".gitkeep").is_file(),
            "missing .gitkeep in {dir} (git tracking of empty dirs)"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_scaffolds_the_fsm_reachable_set() {
    // The explicit FSM holds every review-chain status: its first create
    // materialises all ten.
    let config = format!(
        "version: \"1\"\nprefix: NASK\n{}",
        nask_core::workflow::fsm_status_config_text()
    );
    let vault = temp_vault_with_config("skeleton-fsm", &config);
    nask_core::issue::create_issue(&vault, "Layout", None).unwrap();
    assert_eq!(
        issue_status_dirs(&vault),
        [
            "blocked",
            "closed",
            "deferred",
            "fix",
            "in_progress",
            "integrate",
            "needs_changes",
            "open",
            "re_review",
            "review",
        ],
        "the full FSM's reachable set"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_scaffolds_all_statuses_when_fsm_is_disabled() {
    // Free-form transitions can hold any status, so the reachable set is
    // the full status vocabulary (`status_fsm: false`).
    let vault = temp_vault_with_config(
        "skeleton-free-form",
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\n",
    );
    nask_core::issue::create_issue(&vault, "Layout", None).unwrap();
    assert_eq!(
        issue_status_dirs(&vault).len(),
        10,
        "free-form scaffolds every status dir: {:?}",
        issue_status_dirs(&vault)
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn ensure_issue_layout_never_prunes_existing_dirs() {
    // Materialisation is additive: an extra status dir is never pruned,
    // and a second run is idempotent.
    let vault = temp_vault("skeleton-no-prune");
    fs::create_dir_all(vault.issues_dir().join("review")).unwrap();
    nask_core::issue::ensure_issue_layout(&vault).unwrap();
    assert!(
        vault.issues_dir().join("review").is_dir(),
        "an existing status dir must never be pruned"
    );
    nask_core::issue::ensure_issue_layout(&vault).unwrap();
    assert_eq!(
        issue_status_dirs(&vault),
        [
            "blocked",
            "closed",
            "deferred",
            "in_progress",
            "open",
            "review"
        ],
        "idempotent, additive scaffolding"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The status-dir names under `issues/` (directories only, `.archive`
/// excluded), sorted.
fn issue_status_dirs(vault: &nask_core::vault::Vault) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(vault.issues_dir())
        .map(|entries| {
            entries
                .filter_map(std::result::Result::ok)
                .filter(|entry| entry.path().is_dir())
                .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
                .filter(|name| name != ".archive")
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn write_issue_moves_file_between_status_subdirs() {
    let vault = temp_vault("move");
    let issue = nask_core::issue::create_issue(&vault, "Move me", None).unwrap();
    let mut moved = issue.clone();
    moved
        .set_status(IssueStatus::InProgress, "2026-08-02T00:00:00Z")
        .unwrap();

    let target = nask_core::issue::write_issue(&vault, &moved).unwrap();
    assert_eq!(
        target,
        vault
            .issues_dir()
            .join("in_progress")
            .join(format!("{}-{}.md", issue.id, issue.slug))
    );
    assert!(target.is_file(), "issue must land in in_progress/");
    assert!(
        !vault
            .issues_dir()
            .join("open")
            .join(format!("{}-{}.md", issue.id, issue.slug))
            .exists(),
        "stale copy in open/ must be removed"
    );
    // Close moves to closed/, reopen back to open/.
    let mut closed = moved.clone();
    closed.close("Done", "2026-08-02T00:00:01Z", false).unwrap();
    let target = nask_core::issue::write_issue(&vault, &closed).unwrap();
    assert!(
        target.starts_with(vault.issues_dir().join("closed")),
        "closed issue must live in closed/, got {target:?}"
    );
    let mut reopened = closed.clone();
    reopened.reopen("2026-08-02T00:00:02Z").unwrap();
    let target = nask_core::issue::write_issue(&vault, &reopened).unwrap();
    assert!(
        target.starts_with(vault.issues_dir().join("open")),
        "reopened issue must live in open/, got {target:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn read_issue_resolves_ids_across_status_subdirs() {
    let vault = temp_vault("read-across");
    let dir = vault.issues_dir().join("review");
    fs::create_dir_all(&dir).unwrap();
    let issue = fixture_issue("NASK-r3v1", IssueStatus::Review);
    fs::write(dir.join("NASK-r3v1.md"), render_issue(&issue)).unwrap();

    let found = nask_core::issue::read_issue(&vault, "NASK-r3v1").unwrap();
    assert_eq!(found.id, "NASK-r3v1");
    assert_eq!(found.status, IssueStatus::Review);
    // The file-stem form (id + `.md`) resolves too.
    assert_eq!(
        nask_core::issue::read_issue(&vault, "NASK-r3v1.md")
            .unwrap()
            .id,
        "NASK-r3v1"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn find_issue_path_errors_not_found() {
    let vault = temp_vault("find-missing");
    let err = nask_core::issue::find_issue_path(&vault, "NASK-nope").unwrap_err();
    assert!(matches!(err, IssueError::NotFound(_)));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn list_issues_includes_all_status_subdirs() {
    let vault = temp_vault("list-subdirs");
    nask_core::issue::create_issue(&vault, "One", None).unwrap();
    let two = nask_core::issue::create_issue(&vault, "Two", None).unwrap();
    let mut blocked = two;
    blocked
        .set_status(IssueStatus::Blocked, "2026-08-02T00:00:00Z")
        .unwrap();
    nask_core::issue::write_issue(&vault, &blocked).unwrap();

    let issues = nask_core::issue::list_issues(&vault).unwrap();
    assert_eq!(issues.len(), 2);
    let statuses: Vec<IssueStatus> = issues.iter().map(|i| i.status).collect();
    assert!(statuses.contains(&IssueStatus::Open));
    assert!(statuses.contains(&IssueStatus::Blocked));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_issue_moves_to_trash_and_hides_from_list() {
    let vault = temp_vault("trash");
    let issue = nask_core::issue::create_issue(&vault, "Trash me", None).unwrap();
    let target = nask_core::issue::delete_issue(&vault, &issue.id).unwrap();
    // Trash compacts: the record lands in the JSONL append log and the
    // markdown file is gone.
    assert!(
        target.ends_with("trash.jsonl"),
        "target: {}",
        target.display()
    );
    assert!(target.is_file());
    assert!(
        !vault
            .issues_dir()
            .join("open")
            .join(format!("{}.md", issue.id))
            .exists()
    );
    assert!(
        nask_core::issue::list_issues(&vault).unwrap().is_empty(),
        "trashed issues must not be listed"
    );
    // Deleting an unknown id errors.
    let err = nask_core::issue::delete_issue(&vault, "NASK-nope").unwrap_err();
    assert!(matches!(err, IssueError::NotFound(_)));
    fs::remove_dir_all(&vault.root).ok();
}

/// A register key whose stem is a live issue id: the id leg owns the bare
/// spelling, so `delete_issue <id>` trashes the issue, while the file
/// spellings (bare-with-suffix and `./`) name the register entry and are
/// refused by name. The registered file is byte-identical throughout.
#[test]
fn a_register_key_with_an_issue_id_stem_refuses_the_file_spellings() {
    let vault = temp_vault("register-collision");
    let issue = nask_core::issue::create_issue(&vault, "Collision", None).unwrap();
    let key = format!("{}.md", issue.id);
    let registered = vault.root.join(&key);
    let before = "# Managed readme\n";
    fs::write(&registered, before).unwrap();
    // A second entry whose stem is no issue id: the raw-key fallback's
    // subject.
    let stranger_key = "notes.md";
    fs::write(vault.root.join(stranger_key), "# Notes\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  {key}: raw\n  {stranger_key}: raw\n"),
    )
    .unwrap();

    for spelling in [key.clone(), format!("./{key}")] {
        let error = nask_core::issue::delete_issue(&vault, &spelling).unwrap_err();
        assert!(
            matches!(error, IssueError::Registered { .. }),
            "`{spelling}` names the register file: {error}"
        );
    }
    let target = nask_core::issue::delete_issue(&vault, &issue.id).unwrap();
    assert!(
        target.ends_with("trash.jsonl"),
        "the issue is the target: {}",
        target.display()
    );
    assert!(
        nask_core::archive::read_trashed(&vault, &issue.id)
            .unwrap()
            .is_some(),
        "the issue landed in the trash archive"
    );
    assert_eq!(
        fs::read_to_string(&registered).unwrap(),
        before,
        "the register entry is byte-identical"
    );

    // Nothing in the issue family places this reference and the spelling
    // names a register entry: the raw-key fallback still refuses by name.
    let error = nask_core::issue::delete_issue(&vault, &format!("./{stranger_key}")).unwrap_err();
    assert!(
        matches!(error, IssueError::Registered { .. }),
        "the raw-key fallback names the register: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn restore_issue_rehydrates_the_trashed_issue_and_prunes_the_log() {
    // Delete → trash; restore brings the full record back (round-trip
    // preserves content) and removes the trash record.
    let vault = temp_vault("issue-restore");
    let mut issue = nask_core::issue::create_issue(
        &vault,
        "Restore me",
        Some("body text\n\n## Notes\n\nkept as-is"),
    )
    .unwrap();
    issue.add_label("urgent", "2026-08-04T10:00:00Z").unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();
    nask_core::issue::delete_issue(&vault, &issue.id).unwrap();
    assert!(
        nask_core::archive::read_trashed(&vault, &issue.id)
            .unwrap()
            .is_some(),
        "record is in trash before restore"
    );

    let path = nask_core::issue::restore_issue(&vault, &issue.id).unwrap();
    assert!(path.is_file(), "restored file exists: {}", path.display());

    let restored = nask_core::issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(restored.id, issue.id);
    assert_eq!(restored.title, "Restore me");
    assert_eq!(restored.body, "body text\n\n## Notes\n\nkept as-is");
    assert_eq!(restored.priority, issue.priority);
    assert!(
        restored.labels.contains(&"urgent".to_string()),
        "{:?}",
        restored.labels
    );
    // The trash record is pruned on restore.
    assert!(
        nask_core::archive::read_trashed(&vault, &issue.id)
            .unwrap()
            .is_none(),
        "trash record removed after restore"
    );
    // The issue is listable again.
    let ids: Vec<String> = nask_core::issue::list_issues(&vault)
        .unwrap()
        .iter()
        .map(|i| i.id.clone())
        .collect();
    assert!(
        ids.contains(&issue.id),
        "restored issue is listable: {ids:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn restore_issue_refuses_a_surviving_live_file_and_unknown_ids() {
    let vault = temp_vault("issue-restore-conflicts");
    // Not trashed at all → NotFound.
    let live = nask_core::issue::create_issue(&vault, "Still live", None).unwrap();
    assert!(matches!(
        nask_core::issue::restore_issue(&vault, &live.id),
        Err(IssueError::NotFound(_))
    ));
    // Completely unknown id → NotFound.
    assert!(matches!(
        nask_core::issue::restore_issue(&vault, "NASK-nope"),
        Err(IssueError::NotFound(_))
    ));
    // A trashed issue whose canonical file now exists again (e.g. a
    // manual re-creation) is rejected loudly rather than clobbered.
    let trashed = nask_core::issue::create_issue(&vault, "Trash twice", None).unwrap();
    let slug = trashed.slug.clone();
    nask_core::issue::delete_issue(&vault, &trashed.id).unwrap();
    let canonical = vault
        .issues_dir()
        .join("open")
        .join(format!("{}-{}.md", trashed.id, slug));
    fs::write(&canonical, "---\nid: NASK\n---\n").unwrap();
    assert!(matches!(
        nask_core::issue::restore_issue(&vault, &trashed.id),
        Err(IssueError::Exists(..))
    ));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// version-checked deletes: the archived branch validates the token
// against the HYDRATED archive record, so the current token must delete
// and a token that binds to no current state must trash nothing.
// ---------------------------------------------------------------------------

/// Line count of an archive log (0 when the log does not exist yet).
fn archive_line_count(vault: &Vault, file: &str) -> usize {
    match fs::read_to_string(vault.issues_dir().join(".archive").join(file)) {
        Ok(text) => text.lines().count(),
        Err(_) => 0,
    }
}

/// Create an issue, close it, and write it: the canonical close flow
/// (`read` → `close` → `write_issue`, compaction inside `write_issue`)
/// that leaves the issue archived with no markdown file.
fn create_close_and_write(vault: &Vault, title: &str) -> nask_core::issue::Issue {
    let mut issue = nask_core::issue::create_issue(vault, title, None).unwrap();
    issue
        .close("obsolete", "2026-08-04T10:00:00Z", false)
        .expect("close should succeed");
    nask_core::issue::write_issue(vault, &issue).unwrap();
    issue
}

#[test]
fn delete_issue_checked_live_current_token_trashes() {
    let vault = temp_vault("d5-live-ok");
    let issue = nask_core::issue::create_issue(&vault, "Live delete", None).unwrap();
    let token = nask_core::issue::read_issue(&vault, &issue.id)
        .unwrap()
        .version();
    let target = nask_core::issue::delete_issue_checked(&vault, &issue.id, &token).unwrap();
    assert!(
        target.ends_with("trash.jsonl"),
        "target: {}",
        target.display()
    );
    assert!(find_issue_path(&vault, &issue.id).is_err(), "file removed");
    assert_eq!(archive_line_count(&vault, "trash.jsonl"), 1);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_issue_checked_live_stale_token_deletes_nothing() {
    let vault = temp_vault("d5-live-stale");
    let issue = nask_core::issue::create_issue(&vault, "Live stale", None).unwrap();
    let err = nask_core::issue::delete_issue_checked(&vault, &issue.id, "deadbeef").unwrap_err();
    assert!(matches!(
        err,
        IssueError::Precondition(nask_core::mutation::PreconditionError::Failed { .. })
    ));
    assert!(
        find_issue_path(&vault, &issue.id).is_ok(),
        "a stale token must not delete the live file"
    );
    assert_eq!(archive_line_count(&vault, "trash.jsonl"), 0);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_issue_checked_empty_token_is_precondition_required() {
    let vault = temp_vault("d5-empty");
    let issue = nask_core::issue::create_issue(&vault, "Empty token", None).unwrap();
    let err = nask_core::issue::delete_issue_checked(&vault, &issue.id, "").unwrap_err();
    assert!(matches!(
        err,
        IssueError::Precondition(nask_core::mutation::PreconditionError::Required { .. })
    ));
    assert!(
        find_issue_path(&vault, &issue.id).is_ok(),
        "an empty token must not delete anything"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_issue_checked_accepts_the_raw_bytes_token_of_a_hand_edited_file() {
    // The unified numbered read (`nask read`) serves the RAW on-disk bytes
    // token; the delete path must accept it on the live file exactly as
    // the checked writers do, or the token its own recovery message
    // prescribes ("re-read the target and retry") can never delete a
    // hand-edited file.
    let vault = temp_vault("d5-live-raw-token");
    let issue = nask_core::issue::create_issue(&vault, "Hand edit delete", None).unwrap();
    let raw_token = hand_edit_issue_to_raw_form(&vault, &issue.id);

    let target = nask_core::issue::delete_issue_checked(&vault, &issue.id, &raw_token).unwrap();
    assert!(
        target.ends_with("trash.jsonl"),
        "target: {}",
        target.display()
    );
    assert!(
        find_issue_path(&vault, &issue.id).is_err(),
        "the hand-edited file is removed by the delete"
    );
    assert_eq!(archive_line_count(&vault, "trash.jsonl"), 1);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_issue_checked_accepts_the_canonical_token_of_a_hand_edited_file() {
    // The other half of the dual contract: the canonical render token
    // (`issue show` / the porcelain reads) still deletes the same file.
    let vault = temp_vault("d5-live-raw-canonical");
    let issue = nask_core::issue::create_issue(&vault, "Hand edit delete", None).unwrap();
    hand_edit_issue_to_raw_form(&vault, &issue.id);
    let canonical_token = nask_core::issue::read_issue(&vault, &issue.id)
        .unwrap()
        .version();

    nask_core::issue::delete_issue_checked(&vault, &issue.id, &canonical_token).unwrap();
    assert!(
        find_issue_path(&vault, &issue.id).is_err(),
        "the hand-edited file is removed by the delete"
    );
    assert_eq!(archive_line_count(&vault, "trash.jsonl"), 1);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_issue_checked_hand_edited_stale_token_deletes_nothing() {
    // Widening acceptance must not weaken refusal: a token matching
    // neither the canonical render nor the raw bytes stays loud.
    let vault = temp_vault("d5-live-raw-stale");
    let issue = nask_core::issue::create_issue(&vault, "Hand edit delete", None).unwrap();
    hand_edit_issue_to_raw_form(&vault, &issue.id);
    let err = nask_core::issue::delete_issue_checked(&vault, &issue.id, "deadbeef").unwrap_err();
    assert!(matches!(
        err,
        IssueError::Precondition(nask_core::mutation::PreconditionError::Failed { .. })
    ));
    assert!(
        find_issue_path(&vault, &issue.id).is_ok(),
        "a stale token must not delete the hand-edited file"
    );
    assert_eq!(archive_line_count(&vault, "trash.jsonl"), 0);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_issue_checked_archived_hydrated_token_trashes() {
    let vault = temp_vault("d5-archived-ok");
    let closed = create_close_and_write(&vault, "Archive delete");
    assert!(
        find_issue_path(&vault, &closed.id).is_err(),
        "closed issue is archived: no markdown file"
    );

    // The token from a prior READ resolves through the hydrated record.
    // The read path and the delete path's read_closed_archived must
    // derive the SAME token — a derivation mismatch would make every
    // archived delete either always-fail-loud or accept a token that
    // binds to nothing (the risk this test pins).
    let hydrated = nask_core::archive::read_closed_archived(&vault, &closed.id)
        .expect("archive read")
        .expect("archived record present");
    let from_read = nask_core::issue::read_issue(&vault, &closed.id)
        .unwrap()
        .version();
    assert_eq!(
        from_read,
        hydrated.version(),
        "read path and hydrated delete path derive the same token"
    );

    let target = nask_core::issue::delete_issue_checked(&vault, &closed.id, &from_read).unwrap();
    assert!(
        target.ends_with("trash.jsonl"),
        "target: {}",
        target.display()
    );
    assert_eq!(
        archive_line_count(&vault, "trash.jsonl"),
        1,
        "one trash line"
    );
    assert_eq!(
        archive_line_count(&vault, "closed.jsonl"),
        1,
        "append-only logs keep the closed line: the trash record supersedes it by last-line-wins"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_issue_checked_archived_stale_token_trashes_nothing() {
    let vault = temp_vault("d5-archived-stale");
    let closed = create_close_and_write(&vault, "Archive stale");

    let err = nask_core::issue::delete_issue_checked(&vault, &closed.id, "deadbeef").unwrap_err();
    assert!(matches!(
        err,
        IssueError::Precondition(nask_core::mutation::PreconditionError::Failed { .. })
    ));
    assert!(
        !vault
            .issues_dir()
            .join(".archive")
            .join("trash.jsonl")
            .exists(),
        "a stale token must trash nothing"
    );
    assert_eq!(
        archive_line_count(&vault, "closed.jsonl"),
        1,
        "the archived record survives the rejected delete"
    );

    // The pre-close token (the live file's token) also binds to nothing
    // once the record is archived: compaction rewrites the record, so
    // the token must come from the hydrated state, not a stale read.
    // Derived here from an older state of the same issue (open, pre-close
    // fields) — a token that bound once but binds to nothing now.
    let mut stale_source = make_issue();
    stale_source.id = closed.id.clone();
    stale_source.status = IssueStatus::Open;
    let stale_live = stale_source.version();
    let err = nask_core::issue::delete_issue_checked(&vault, &closed.id, &stale_live).unwrap_err();
    assert!(
        matches!(
            err,
            IssueError::Precondition(nask_core::mutation::PreconditionError::Failed { .. })
        ),
        "the pre-close token does not bind: {err}"
    );
    assert_eq!(archive_line_count(&vault, "trash.jsonl"), 0);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_issue_checked_archived_empty_token_is_precondition_required() {
    let vault = temp_vault("d5-archived-empty");
    let closed = create_close_and_write(&vault, "Archive empty");
    let err = nask_core::issue::delete_issue_checked(&vault, &closed.id, "").unwrap_err();
    assert!(matches!(
        err,
        IssueError::Precondition(nask_core::mutation::PreconditionError::Required { .. })
    ));
    assert_eq!(archive_line_count(&vault, "trash.jsonl"), 0);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn layout_findings_detect_loose_files_and_fix_moves_them() {
    let vault = temp_vault("loose-file");
    let issue = nask_core::issue::create_issue(&vault, "Loose file", None).unwrap();
    let filename = format!("{}-{}.md", issue.id, issue.slug);
    // Simulate a loose file: it sits directly in issues/, outside any
    // status subdirectory.
    fs::rename(
        vault.issues_dir().join("open").join(&filename),
        vault.issues_dir().join(&filename),
    )
    .unwrap();

    let findings = nask_core::issue::layout_findings(&vault).unwrap();
    assert_eq!(findings.len(), 1, "findings: {findings:?}");
    assert!(
        matches!(findings[0].kind, LayoutFindingKind::FlatLayout),
        "expected flat-layout finding: {:?}",
        findings[0].kind
    );
    assert_eq!(findings[0].id, issue.id);
    assert_eq!(findings[0].status, "open");

    let moved = nask_core::issue::fix_layout(&vault).unwrap().moved;
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].1, vault.issues_dir().join("open").join(&filename));
    assert!(vault.issues_dir().join("open").join(&filename).is_file());
    assert_eq!(
        nask_core::issue::layout_findings(&vault).unwrap(),
        [] as [nask_core::issue::LayoutFinding; 0]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn layout_findings_detect_dir_status_mismatch_and_fix_repairs() {
    let vault = temp_vault("mismatch");
    // An issue with frontmatter status `open` hand-placed in closed/.
    let dir = vault.issues_dir().join("closed");
    fs::create_dir_all(&dir).unwrap();
    let issue = fixture_issue("NASK-m1sm", IssueStatus::Open);
    fs::write(dir.join("NASK-m1sm.md"), render_issue(&issue)).unwrap();

    let findings = nask_core::issue::layout_findings(&vault).unwrap();
    assert_eq!(findings.len(), 1, "findings: {findings:?}");
    assert!(
        matches!(findings[0].kind, LayoutFindingKind::DirStatusMismatch),
        "expected mismatch finding: {:?}",
        findings[0].kind
    );

    nask_core::issue::fix_layout(&vault).unwrap();
    assert!(
        vault
            .issues_dir()
            .join("open")
            .join("NASK-m1sm.md")
            .is_file()
    );
    assert!(!dir.join("NASK-m1sm.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

/// A legacy short-ID issue filename that already carries a title slug
/// repairs to the SAME stem — the ID extraction stops at the slug dash
/// instead of taking the full stem as the id (which would double-slug
/// the target).
#[test]
fn layout_fix_keeps_legacy_short_id_slug_stem() {
    let vault = temp_vault("legacy-short-id");
    let mut issue = fixture_issue("NASK-abcd", IssueStatus::Open);
    issue.title = "Research UX probe".to_string();
    let stem = "NASK-abcd-research-ux-probe";
    fs::create_dir_all(vault.issues_dir()).unwrap();
    let loose = vault.issues_dir().join(format!("{stem}.md"));
    fs::write(&loose, render_issue(&issue)).unwrap();

    let findings = nask_core::issue::layout_findings(&vault).unwrap();
    assert_eq!(findings.len(), 1, "findings: {findings:?}");
    assert_eq!(
        findings[0].id, "NASK-abcd",
        "the id stops at the slug dash, not the full stem"
    );

    let moved = nask_core::issue::fix_layout(&vault).unwrap().moved;
    let target = vault.issues_dir().join("open").join(format!("{stem}.md"));
    assert_eq!(moved, vec![(loose, target.clone())]);
    assert!(target.is_file(), "the original stem is kept");
    assert!(
        !vault
            .issues_dir()
            .join("open")
            .join(format!("{stem}-research-ux-probe.md"))
            .exists(),
        "the slug must not be appended twice"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The 6-char fast path still extracts the ID and repairs to the
/// slug-bearing canonical stem.
#[test]
fn layout_fix_keeps_six_char_id_slug_stem() {
    let vault = temp_vault("six-char-id");
    let mut issue = fixture_issue("NASK-ab12cd", IssueStatus::Open);
    issue.title = "Research UX probe".to_string();
    let stem = "NASK-ab12cd-research-ux-probe";
    fs::create_dir_all(vault.issues_dir()).unwrap();
    let loose = vault.issues_dir().join(format!("{stem}.md"));
    fs::write(&loose, render_issue(&issue)).unwrap();

    let findings = nask_core::issue::layout_findings(&vault).unwrap();
    assert_eq!(findings[0].id, "NASK-ab12cd");
    let moved = nask_core::issue::fix_layout(&vault).unwrap().moved;
    assert_eq!(
        moved[0].1,
        vault.issues_dir().join("open").join(format!("{stem}.md"))
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn layout_findings_are_clean_for_correct_layout() {
    let vault = temp_vault("clean-layout");
    let issue = nask_core::issue::create_issue(&vault, "Clean", None).unwrap();
    let mut moved = issue;
    moved
        .set_status(IssueStatus::InProgress, "2026-08-02T00:00:00Z")
        .unwrap();
    nask_core::issue::write_issue(&vault, &moved).unwrap();
    assert_eq!(
        nask_core::issue::layout_findings(&vault).unwrap(),
        [] as [nask_core::issue::LayoutFinding; 0]
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// doctor slug migration: legacy <ID>.md stems → <ID>-<slug>.md (parsed-id
// comparison, quoting-insensitive)
// ---------------------------------------------------------------------------

/// nask's own writer emits QUOTED frontmatter ids (`id: "TEST-abc123"`)
/// while legacy files may carry unquoted ids. The migration must compare
/// the PARSED id value, not raw frontmatter bytes — otherwise the tool
/// cannot migrate the very files it wrote.
#[test]
fn slug_migration_handles_quoted_and_unquoted_legacy_ids() {
    let vault = temp_vault("slug-migration-quoting");
    let open = vault.issues_dir().join("open");
    fs::create_dir_all(&open).unwrap();

    // The unquoted legacy shape.
    let unquoted = open.join("NASK-a1b2c3.md");
    fs::write(
        &unquoted,
        "---\nid: NASK-a1b2c3\ntitle: First probe\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nbody\n",
    )
    .unwrap();
    // The tool-written quoted shape (canonical frontmatter quotes every
    // scalar string).
    let quoted = open.join("NASK-d4e5f6.md");
    fs::write(
        &quoted,
        "---\nid: \"NASK-d4e5f6\"\ntitle: \"Second probe\"\ntype: \"task\"\nstatus: \"open\"\npriority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\nupdated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody\n",
    )
    .unwrap();
    // Control: an already-slugged stem stays untouched.
    let migrated = open.join("NASK-g7h8i9-already-slugged.md");
    fs::write(
        &migrated,
        "---\nid: \"NASK-g7h8i9\"\ntitle: \"Third probe\"\ntype: \"task\"\nstatus: \"open\"\npriority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\nupdated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody\n",
    )
    .unwrap();

    let renamed = nask_core::issue::fix_slug_migration(&vault).expect("migration runs");
    let targets: Vec<std::path::PathBuf> = renamed.moved.iter().map(|(_, to)| to.clone()).collect();
    assert!(
        targets.contains(&open.join("NASK-a1b2c3-first-probe.md")),
        "the unquoted legacy stem migrates: {targets:?}"
    );
    assert!(
        targets.contains(&open.join("NASK-d4e5f6-second-probe.md")),
        "the quoted tool-written stem migrates: {targets:?}"
    );
    assert!(open.join("NASK-a1b2c3-first-probe.md").is_file());
    assert!(open.join("NASK-d4e5f6-second-probe.md").is_file());
    assert!(!unquoted.exists() && !quoted.exists());
    assert!(
        migrated.is_file(),
        "an already-slugged stem is never renamed"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// issue types + hierarchy
// ---------------------------------------------------------------------------

use nask_core::workflow::TypeMachine;

/// A temp vault whose `nask.yaml` carries the given config text instead of
/// the init default.
fn temp_vault_with_config(name: &str, config: &str) -> Vault {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-issue-type-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::write(dir.join(".nask/nask.yaml"), config).unwrap();
    vault
}

#[test]
fn parse_issue_missing_type_is_a_loud_error() {
    // The `type` field is mandatory: an issue written without it (or with
    // an empty value) fails parse with a message naming the file and the
    // field — no silent default, no doctor repair.
    let no_type = "---\nid: NASK-zz99\ntitle: 'A: colon title'\nstatus: in_progress\npriority: PriorityUnassigned\nlabels:\n  - bug\n  - ui\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T11:00:00Z\n---\n\n## Description\n\nBody **here**.\n";
    let err = parse_issue("issues/NASK-zz99.md", no_type).unwrap_err();
    assert!(
        err.to_string().contains("issues/NASK-zz99.md"),
        "error must name the file: {err}"
    );
    assert!(
        err.to_string().contains("missing mandatory field: type"),
        "error must name the field: {err}"
    );

    let empty_type = "---\nid: NASK-zz99\ntitle: 'A: colon title'\ntype: \nstatus: in_progress\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T11:00:00Z\n---\n\n## Description\n\nBody **here**.\n";
    let err = parse_issue("issues/NASK-zz99.md", empty_type).unwrap_err();
    assert!(
        err.to_string().contains("missing mandatory field: type"),
        "empty type is equally loud: {err}"
    );
}

#[test]
fn parse_issue_without_parent_defaults() {
    let issue = parse_issue("issues/NASK-zz99.md", FIXTURE).expect("fixture must parse");
    assert_eq!(issue.parent, None);
}

#[test]
fn render_round_trips_type_and_parent() {
    let mut issue = make_issue();
    issue.r#type = "bug".to_string();
    issue.parent = Some("NASK-ep1c".to_string());
    let rendered = render_issue(&issue);
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).unwrap();
    assert_eq!(parsed.r#type, "bug");
    assert_eq!(parsed.parent.as_deref(), Some("NASK-ep1c"));
    assert_eq!(parsed.title, issue.title);
    assert_eq!(parsed.status, issue.status);
    assert_eq!(parsed.body, issue.body);
    // The fields land in the frontmatter.
    assert!(rendered.contains("type: \"bug\""), "{rendered}");
    assert!(rendered.contains("parent: \"NASK-ep1c\""), "{rendered}");
}

#[test]
fn render_always_writes_type_and_omits_parent_when_absent() {
    let mut issue = make_issue();
    issue.parent = None;
    let rendered = render_issue(&issue);
    assert!(rendered.contains("type: \"task\""), "{rendered}");
    assert!(!rendered.contains("parent:"), "{rendered}");
    // Fixed-point: render(parse(render(x))) == render(x).
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).unwrap();
    assert_eq!(render_issue(&parsed), rendered);
}

#[test]
fn create_issue_typed_with_unknown_type_errors_listing_valid() {
    let vault = temp_vault("unknown-type");
    let error = nask_core::issue::create_issue_typed(&vault, "T", None, "bogus", None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("bogus"), "{error}");
    for valid in ["bug", "feature", "sub-issue", "task"] {
        assert!(error.contains(valid), "error must list {valid}: {error}");
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_typed_uses_the_type_initial_status() {
    let vault = temp_vault_with_config(
        "initial",
        "version: \"1\"\nstatus_fsm: true\nstatus_sequence: open,in_progress,closed\nstatus_exit_rules: 'in_progress:closed'\ntypes:\n  bug:\n    initial: in_progress\n    sequence: open,in_progress,closed\n",
    );
    let issue = nask_core::issue::create_issue_typed(&vault, "T", None, "bug", None).unwrap();
    assert_eq!(issue.status, IssueStatus::InProgress);
    assert_eq!(issue.r#type, "bug");
    assert!(
        vault
            .issues_dir()
            .join("in_progress")
            .join(format!("{}-{}.md", issue.id, issue.slug))
            .is_file(),
        "issue must land in issues/in_progress/"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_issue_typed_links_parent_and_rejects_invalid_parents() {
    let vault = temp_vault("parent");
    let parent = nask_core::issue::create_issue(&vault, "Parent", None).unwrap();
    let child =
        nask_core::issue::create_issue_typed(&vault, "Child", None, "task", Some(&parent.id))
            .unwrap();
    assert_eq!(child.parent.as_deref(), Some(parent.id.as_str()));
    let read_back = nask_core::issue::read_issue(&vault, &child.id).unwrap();
    assert_eq!(read_back.parent.as_deref(), Some(parent.id.as_str()));

    // A missing parent id errors.
    let error = nask_core::issue::create_issue_typed(&vault, "X", None, "task", Some("NASK-nope"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("parent issue not found"), "{error}");

    // A leaf-type issue cannot be a parent (leaf-only rule); leaf types
    // themselves require a parent, so the leaf is created under `parent`.
    let leaf =
        nask_core::issue::create_issue_typed(&vault, "Leaf", None, "sub-issue", Some(&parent.id))
            .unwrap();
    let error = nask_core::issue::create_issue_typed(&vault, "X", None, "task", Some(&leaf.id))
        .unwrap_err()
        .to_string();
    assert!(error.contains("leaf type"), "{error}");
    assert!(error.contains("sub-issue"), "{error}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn set_parent_checked_reparents_clears_and_records_history() {
    let vault = temp_vault("reparent");
    let epic = nask_core::issue::create_issue_typed(&vault, "Epic", None, "epic", None).unwrap();
    let child = nask_core::issue::create_issue(&vault, "Child", None).unwrap();
    let mut issue = read_issue(&vault, &child.id).unwrap();

    // Reparent task -> epic: the edge moves and history records it.
    nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&epic.id),
        "2026-09-12T10:00:00Z",
    )
    .unwrap();
    assert_eq!(issue.parent.as_deref(), Some(epic.id.as_str()));
    assert_eq!(
        issue.history,
        vec![format!(
            "2026-09-12T10:00:00Z parent: none -> {} (reparent)",
            epic.id
        )]
    );
    assert_eq!(issue.updated_at, "2026-09-12T10:00:00Z");
    assert_eq!(
        issue.status,
        IssueStatus::Open,
        "reparent must not touch status"
    );

    // The disk round-trip carries the edge.
    write_issue(&vault, &issue).unwrap();
    let read_back = read_issue(&vault, &child.id).unwrap();
    assert_eq!(read_back.parent.as_deref(), Some(epic.id.as_str()));

    // Re-setting the same parent is a no-op: no history entry.
    nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&epic.id),
        "2026-09-12T10:01:00Z",
    )
    .unwrap();
    assert_eq!(issue.history.len(), 1, "no-op must not record");

    // The empty spelling (the CLI `--parent ""`) clears the edge.
    nask_core::issue::set_parent_checked(&vault, &mut issue, Some("  "), "2026-09-12T10:02:00Z")
        .unwrap();
    assert_eq!(issue.parent, None);
    assert_eq!(
        issue.history[1],
        format!(
            "2026-09-12T10:02:00Z parent: {} -> none (reparent)",
            epic.id
        )
    );
    write_issue(&vault, &issue).unwrap();
    let cleared = read_issue(&vault, &child.id).unwrap();
    assert_eq!(cleared.parent, None, "cleared edge must not round-trip");

    // Clearing an already-parentless issue is also a no-op.
    nask_core::issue::set_parent_checked(&vault, &mut issue, None, "2026-09-12T10:03:00Z").unwrap();
    assert_eq!(issue.history.len(), 2, "clear no-op must not record");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn set_parent_checked_rejects_clearing_a_leaf_parent() {
    // A leaf-type issue is child-only and REQUIRES a parent (create-side
    // symmetry), so `--parent ""` is rejected on it; reparenting away
    // stays legal (the new parent is what the parent-side checks govern).
    let vault = temp_vault("reparent-leaf-clear");
    let a = nask_core::issue::create_issue(&vault, "A", None).unwrap();
    let b = nask_core::issue::create_issue(&vault, "B", None).unwrap();
    let leaf = nask_core::issue::create_issue_typed(&vault, "Leaf", None, "sub-issue", Some(&a.id))
        .unwrap();
    let mut issue = read_issue(&vault, &leaf.id).unwrap();

    // The clear is rejected; the error names the type and the remedy.
    let error =
        nask_core::issue::set_parent_checked(&vault, &mut issue, Some(""), "2026-09-12T11:00:00Z")
            .unwrap_err()
            .to_string();
    assert!(error.contains("cannot clear"), "{error}");
    assert!(error.contains("sub-issue"), "{error}");
    assert!(error.contains("--parent <ID>"), "{error}");
    assert!(
        error.contains("require a parent"),
        "the remedy must state the leaf invariant: {error}"
    );

    // The rejection left the edge and history untouched.
    assert_eq!(issue.parent.as_deref(), Some(a.id.as_str()));
    assert!(issue.history.is_empty(), "{:?}", issue.history);

    // Reparenting AWAY from the leaf is legal: the parent-side checks
    // govern the NEW parent.
    nask_core::issue::set_parent_checked(&vault, &mut issue, Some(&b.id), "2026-09-12T11:00:01Z")
        .unwrap();
    assert_eq!(issue.parent.as_deref(), Some(b.id.as_str()));

    // The guard is categorical: even an already-parentless leaf (a
    // pre-existing invalid state) rejects the clear and names the fix
    // instead of silently no-opping.
    issue.parent = None;
    let error =
        nask_core::issue::set_parent_checked(&vault, &mut issue, None, "2026-09-12T11:00:02Z")
            .unwrap_err()
            .to_string();
    assert!(error.contains("cannot clear"), "{error}");

    // A non-leaf clear stays legal (and stays an idempotent no-op when
    // the edge is already absent).
    let task = nask_core::issue::create_issue(&vault, "Task child", None).unwrap();
    let mut task_issue = read_issue(&vault, &task.id).unwrap();
    nask_core::issue::set_parent_checked(&vault, &mut task_issue, Some(&a.id), "t1").unwrap();
    nask_core::issue::set_parent_checked(&vault, &mut task_issue, Some(""), "t2").unwrap();
    assert_eq!(task_issue.parent, None);
    nask_core::issue::set_parent_checked(&vault, &mut task_issue, None, "t3").unwrap();
    assert_eq!(task_issue.history.len(), 2, "clear no-op must not record");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn set_parent_checked_rejects_self_missing_leaf_and_cycle() {
    let vault = temp_vault("reparent-rejects");
    let a = nask_core::issue::create_issue(&vault, "A", None).unwrap();
    let b = nask_core::issue::create_issue_typed(&vault, "B", None, "task", Some(&a.id)).unwrap();
    let leaf = nask_core::issue::create_issue_typed(&vault, "Leaf", None, "sub-issue", Some(&a.id))
        .unwrap();
    let mut issue = read_issue(&vault, &a.id).unwrap();

    // Self-parent is rejected.
    let error = nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&a.id),
        "2026-09-12T10:00:00Z",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("own parent"), "{error}");

    // A missing parent id errors.
    let error = nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some("NASK-nope"),
        "2026-09-12T10:00:00Z",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("parent issue not found"), "{error}");

    // A leaf-type issue cannot be a parent; the error names the
    // parent-capable types.
    let error = nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&leaf.id),
        "2026-09-12T10:00:00Z",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("leaf type"), "{error}");
    assert!(error.contains("sub-issue"), "{error}");
    assert!(
        error.contains("task"),
        "parent-capable types must be named: {error}"
    );

    // B is already a child of A: a parent edge to B would close the
    // cycle A -> B -> A.
    let error = nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&b.id),
        "2026-09-12T10:00:00Z",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("cycle"), "{error}");
    assert!(error.contains(&a.id), "{error}");
    assert!(error.contains(&b.id), "{error}");

    // Every rejection left the issue untouched.
    assert_eq!(issue.parent, None);
    assert!(issue.history.is_empty(), "{:?}", issue.history);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn set_parent_checked_canonicalizes_alias_forms() {
    // The caller's id resolves to the canonical live-issue id BEFORE
    // every check and before the persisted edge, so alias forms
    // (`<id>.md`, a vault path, the stem) cannot bypass the
    // self-parent/cycle guards or store hierarchy-invisible edges.
    let vault = temp_vault("reparent-canonical");
    let epic = nask_core::issue::create_issue_typed(&vault, "Epic", None, "epic", None).unwrap();
    let a = nask_core::issue::create_issue(&vault, "A", None).unwrap();
    let b = nask_core::issue::create_issue_typed(&vault, "B", None, "task", Some(&a.id)).unwrap();
    let mut issue = read_issue(&vault, &a.id).unwrap();

    // Self-parent via an alias is rejected (canonical self compare).
    let error = nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&format!("{}.md", a.id)),
        "2026-09-12T12:00:00Z",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("own parent"), "{error}");

    // Self-parent via the vault-path form is rejected too.
    let path_form = vault
        .issues_dir()
        .join("open")
        .join(format!("{}-{}.md", a.id, a.slug));
    let error = nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&path_form.display().to_string()),
        "2026-09-12T12:00:00Z",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("own parent"), "{error}");

    // The alias resolves to the canonical id for the persisted edge: a
    // `.md`-suffixed parent never lands in the frontmatter.
    nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&format!("{}.md", epic.id)),
        "2026-09-12T12:00:01Z",
    )
    .unwrap();
    assert_eq!(issue.parent.as_deref(), Some(epic.id.as_str()));
    write_issue(&vault, &issue).unwrap();
    let read_back = read_issue(&vault, &a.id).unwrap();
    assert_eq!(read_back.parent.as_deref(), Some(epic.id.as_str()));
    let file = fs::read_to_string(find_issue_path(&vault, &a.id).unwrap()).unwrap();
    assert!(
        file.contains(&format!("parent: \"{}\"\n", epic.id)),
        "the canonical edge must persist: {file}"
    );
    assert!(
        !file.contains(&format!("parent: \"{}.md\"", epic.id)),
        "{file}"
    );

    // The same alias twice is a canonical no-op (no spurious history).
    let history_len = issue.history.len();
    nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&format!("{}.md", epic.id)),
        "2026-09-12T12:00:02Z",
    )
    .unwrap();
    assert_eq!(
        issue.history.len(),
        history_len,
        "alias no-op must not record"
    );

    // A cycle through an ALIAS already stored on the walked chain is
    // detected: B's stored link is the `.md` form; A -> B would close
    // A -> B -> A and the named path uses canonical ids.
    let mut b_issue = read_issue(&vault, &b.id).unwrap();
    b_issue.parent = Some(format!("{}.md", a.id));
    write_issue(&vault, &b_issue).unwrap();
    let error = nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&b.id),
        "2026-09-12T12:00:03Z",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("cycle"), "{error}");
    assert!(error.contains(&a.id) && error.contains(&b.id), "{error}");
    assert!(
        !error.contains(".md"),
        "the cycle path must name canonical ids: {error}"
    );

    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn set_parent_checked_rejects_a_trashed_parent_and_allows_closed_archived() {
    // A soft-deleted (trash-only) issue must not resolve as a parent; a
    // CLOSED-archived parent stays valid (archived closed records are
    // effective hierarchy nodes). The create seam aligns.
    let vault = temp_vault("reparent-trash");
    let machine = vault.type_machine().unwrap();
    let trashable = nask_core::issue::create_issue(&vault, "Trashable", None).unwrap();
    let closed = nask_core::issue::create_issue(&vault, "Closed", None).unwrap();
    let child = nask_core::issue::create_issue(&vault, "Child", None).unwrap();

    // Close one issue (it compacts to the closed archive).
    let mut closed_issue = read_issue(&vault, &closed.id).unwrap();
    closed_issue
        .set_status(IssueStatus::InProgress, "2026-09-12T12:00:00Z")
        .unwrap();
    closed_issue
        .close_checked(
            "done",
            "2026-09-12T12:00:00Z",
            machine.machine_for("task").unwrap().status_machine(),
            false,
        )
        .unwrap();
    write_issue(&vault, &closed_issue).unwrap();

    // Delete the other (soft delete -> trash archive).
    let version = read_issue(&vault, &trashable.id).unwrap().version();
    nask_core::issue::delete_issue_checked(&vault, &trashable.id, &version).unwrap();

    // Update seam: a trash-only parent is a distinct loud rejection.
    let mut issue = read_issue(&vault, &child.id).unwrap();
    let error = nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&trashable.id),
        "2026-09-12T12:00:01Z",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("trashed"), "{error}");
    assert!(
        !error.contains("parent issue not found"),
        "trash must be distinct from missing: {error}"
    );
    assert_eq!(issue.parent, None, "a rejected parent must not mutate");

    // A closed-archived parent resolves and persists canonically.
    nask_core::issue::set_parent_checked(
        &vault,
        &mut issue,
        Some(&format!("{}.md", closed.id)),
        "2026-09-12T12:00:02Z",
    )
    .unwrap();
    assert_eq!(issue.parent.as_deref(), Some(closed.id.as_str()));

    // Create seam aligns: same trash rejection, closed parent accepted.
    let error = nask_core::issue::create_issue_typed(
        &vault,
        "Trashed child",
        None,
        "task",
        Some(&trashable.id),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("trashed"), "{error}");
    let created = nask_core::issue::create_issue_typed(
        &vault,
        "Closed child",
        None,
        "task",
        Some(&format!("{}.md", closed.id)),
    )
    .unwrap();
    assert_eq!(created.parent.as_deref(), Some(closed.id.as_str()));

    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn set_parent_checked_surfaces_underlying_read_failures() {
    // Only a NotFound read maps to the hierarchy "parent issue not
    // found" message; a parse failure on the parent's file surfaces as
    // itself instead of collapsing to not-found.
    let vault = temp_vault("reparent-parse");
    let child = nask_core::issue::create_issue(&vault, "Child", None).unwrap();
    let bad = "NASK-badpa1";
    fs::write(
        vault.issues_dir().join("open").join(format!("{bad}.md")),
        "---\nid: [unclosed\ntitle: Broken\n---\n\n## Description\n",
    )
    .unwrap();

    let mut issue = read_issue(&vault, &child.id).unwrap();
    let error =
        nask_core::issue::set_parent_checked(&vault, &mut issue, Some(bad), "2026-09-12T12:00:00Z")
            .unwrap_err()
            .to_string();
    assert!(
        !error.contains("parent issue not found"),
        "a parse failure must not collapse to not-found: {error}"
    );
    assert!(error.contains("parse error"), "{error}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn set_type_checked_rejects_unreachable_status_with_allowed_targets() {
    let machine = TypeMachine::load_from_config(
        "status_fsm: true\nstatus_sequence: open,in_progress,closed\nstatus_exit_rules: 'in_progress:closed'\ntypes:\n  task: {}\n  epic:\n    initial: in_progress\n    sequence: in_progress,review,closed\n",
    )
    .unwrap();
    let mut issue = make_issue(); // status: open, type: task
    let error = issue
        .set_type_checked("epic", "2026-08-02T00:00:00Z", &machine, 0)
        .unwrap_err()
        .to_string();
    assert!(error.contains("type change rejected"), "{error}");
    assert!(error.contains("'open'"), "{error}");
    assert!(error.contains("initial: in_progress"), "{error}");
    assert!(error.contains("allowed targets"), "{error}");
    // The failed change must not mutate the issue.
    assert_eq!(issue.r#type, "task");
    assert_eq!(issue.history, [] as [std::string::String; 0]);
}

#[test]
fn set_type_checked_unknown_type_lists_valid() {
    let machine = TypeMachine::default();
    let mut issue = make_issue();
    let error = issue
        .set_type_checked("bogus", "t1", &machine, 0)
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown issue type: bogus"), "{error}");
    assert!(error.contains("task"), "{error}");
}

#[test]
fn set_type_checked_records_history_and_noops_same_type() {
    let machine = TypeMachine::default();
    let mut issue = make_issue(); // type: task, status: open
    issue
        .set_type_checked("bug", "2026-08-02T00:00:00Z", &machine, 0)
        .unwrap();
    assert_eq!(issue.r#type, "bug");
    assert_eq!(
        issue.history,
        vec!["2026-08-02T00:00:00Z type: task -> bug"]
    );
    assert_eq!(issue.updated_at, "2026-08-02T00:00:00Z");

    // Same-type set is a no-op.
    issue
        .set_type_checked("bug", "2026-08-02T00:00:01Z", &machine, 0)
        .unwrap();
    assert_eq!(issue.history.len(), 1, "no-op must not record");
}

#[test]
fn set_type_checked_rejects_leaf_target_with_children() {
    let machine = TypeMachine::default(); // GitHub preset: sub-issue is leaf.
    let mut issue = make_issue(); // status: open, type: task

    // Changing a parent (2 children) to a leaf type must be rejected even
    // though the status is reachable.
    let error = issue
        .set_type_checked("sub-issue", "2026-08-02T00:00:00Z", &machine, 2)
        .unwrap_err()
        .to_string();
    assert!(error.contains("cannot change type to sub-issue"), "{error}");
    assert!(error.contains("2 child(ren)"), "{error}");
    // The failed change must not mutate the issue.
    assert_eq!(issue.r#type, "task");
    assert_eq!(issue.history, [] as [std::string::String; 0]);

    // Without children the same change succeeds.
    issue
        .set_type_checked("sub-issue", "2026-08-02T00:00:01Z", &machine, 0)
        .unwrap();
    assert_eq!(issue.r#type, "sub-issue");
    assert_eq!(
        issue.history,
        vec!["2026-08-02T00:00:01Z type: task -> sub-issue"]
    );
}

#[test]
fn create_issue_typed_rejects_leaf_type_without_parent() {
    let vault = temp_vault("leaf-parent-required");
    let parent = nask_core::issue::create_issue(&vault, "Parent", None).unwrap();

    // A leaf type without a parent is rejected with a clean error naming
    // the type and the --parent flag.
    let error = nask_core::issue::create_issue_typed(&vault, "Orphan", None, "sub-issue", None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("sub-issue requires a parent"), "{error}");
    assert!(error.contains("--parent"), "{error}");
    assert!(
        nask_core::issue::find_issue_path(&vault, "Orphan").is_err(),
        "the rejected create must not leave a file behind"
    );

    // With a parent the same create succeeds.
    let leaf =
        nask_core::issue::create_issue_typed(&vault, "Leaf", None, "sub-issue", Some(&parent.id))
            .unwrap();
    assert_eq!(leaf.r#type, "sub-issue");
    assert_eq!(leaf.parent.as_deref(), Some(parent.id.as_str()));

    // Non-leaf types remain creatable without a parent.
    let task = nask_core::issue::create_issue_typed(&vault, "T", None, "task", None).unwrap();
    assert_eq!(task.r#type, "task");
    assert_eq!(task.parent, None);

    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Round-trip: hand-added frontmatter keys are captured into `extra` at
// parse, re-emitted after the known keys at render, and ride the JSONL
// archive record via serde flatten.
// ---------------------------------------------------------------------------

/// A frontmatter fixture with two hand-added keys (a string and a number)
/// plus a reserved key that must NOT be captured.
const EXTRA_FIXTURE: &str = "---\nid: NASK-zz98\ntitle: 'Extra keys'\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\nmy_custom_field: keep-me\nsprint: 12\ncontent_hash: sha256:stale\n---\n\n## Description\n\nBody.\n\n## History\n";

#[test]
fn hand_added_frontmatter_keys_are_captured_and_round_trip() {
    // Parse captures the hand-added keys (in encounter order) and the
    // render re-emits them after the known keys; a second round-trip is
    // a fixed point.
    let issue = parse_issue("issues/NASK-zz98.md", EXTRA_FIXTURE).expect("parse");
    let extra = &issue.extra;
    assert_eq!(
        extra.len(),
        2,
        "only the two hand-added keys are captured: {extra:?}"
    );
    assert_eq!(
        extra.get(serde_yaml::Value::String("my_custom_field".into())),
        Some(&serde_yaml::Value::String("keep-me".into())),
        "string extra key captured"
    );
    assert_eq!(
        extra.get(serde_yaml::Value::String("sprint".into())),
        Some(&serde_yaml::Value::Number(12.into())),
        "number extra key captured"
    );

    let rendered = render_issue(&issue);
    let (frontmatter, _) = rendered
        .split_once("---\n")
        .and_then(|(_, rest)| rest.split_once("\n---"))
        .expect("frontmatter");
    let updated_at_at = frontmatter.find("updated_at:").expect("updated_at");
    let custom_at = frontmatter.find("my_custom_field:").expect("custom key");
    assert!(
        custom_at > updated_at_at,
        "extra keys must render AFTER the known keys: {frontmatter}"
    );
    let sprint_at = frontmatter.find("sprint:").expect("sprint");
    assert!(
        sprint_at > custom_at,
        "extra keys keep their relative insertion order: {frontmatter}"
    );
    assert!(
        !frontmatter.contains("content_hash"),
        "reserved keys must not be captured/re-emitted: {frontmatter}"
    );

    // Parse the rendered form: still two extra keys, same values, and the
    // render is a fixed point.
    let reparsed = parse_issue("issues/NASK-zz98.md", &rendered).expect("reparse");
    assert_eq!(reparsed.extra, issue.extra);
    assert_eq!(
        render_issue(&reparsed),
        rendered,
        "render must be a fixed point"
    );
}

#[test]
fn hand_added_field_survives_issue_update() {
    // (a) create → hand-edit frontmatter → issue update status → the
    // hand-added field must still be present (the data-loss repro).
    let vault = temp_vault("extra-survives-update");
    let issue = create_issue(&vault, "Lossy fix", None).expect("create");
    let path = find_issue_path(&vault, &issue.id).expect("path");
    let text = fs::read_to_string(&path).expect("read");
    let with_extra = text.replacen("---\n", "---\nmy_custom_field: keep-me\n", 1);
    fs::write(&path, with_extra).expect("write");

    let mut live = read_issue(&vault, &issue.id).expect("read live");
    live.set_status(IssueStatus::InProgress, "2026-08-05T00:00:00Z")
        .expect("status");
    write_issue(&vault, &live).expect("write");

    let after = fs::read_to_string(find_issue_path(&vault, &issue.id).expect("moved path"))
        .expect("read after");
    assert!(
        after.contains("my_custom_field: \"keep-me\""),
        "hand-added field must survive the update: {after}"
    );
    let reparsed = parse_issue(
        &find_issue_path(&vault, &issue.id)
            .unwrap()
            .display()
            .to_string(),
        &after,
    )
    .expect("reparse");
    assert_eq!(
        reparsed
            .extra
            .get(serde_yaml::Value::String("my_custom_field".into())),
        Some(&serde_yaml::Value::String("keep-me".into()))
    );
    assert_eq!(reparsed.status, IssueStatus::InProgress);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn hand_added_keys_ride_the_archive_and_restore_on_reopen() {
    // (b) the JSONL record carries the extra keys (serde flatten) and a
    // reopen from the archive restores them into the markdown render.
    let vault = temp_vault("extra-archive");
    let issue = create_issue(&vault, "Archive extra", None).expect("create");
    let path = find_issue_path(&vault, &issue.id).expect("path");
    let text = fs::read_to_string(&path).expect("read");
    let with_extra = text.replacen("---\n", "---\ntriage_marker: needs-review\n", 1);
    fs::write(&path, with_extra).expect("write");

    // Close through the canonical path: the file is compacted into
    // closed.jsonl.
    let mut live = read_issue(&vault, &issue.id).expect("read live");
    live.close("done", "2026-08-05T00:00:00Z", false)
        .expect("close");
    write_issue(&vault, &live).expect("write");
    assert!(
        find_issue_path(&vault, &issue.id).is_err(),
        "closed issue must be archived away"
    );

    let archive =
        fs::read_to_string(vault.issues_dir().join(".archive/closed.jsonl")).expect("archive");
    assert!(
        archive.contains("triage_marker") && archive.contains("needs-review"),
        "archive record must carry the hand-added key: {archive}"
    );
    // The canonical-line hash covers the extra keys (the kind
    // discriminator included): the stored marker matches the hash of the
    // canonical snapshot line of the parsed record, so the record stays
    // self-verifying.
    let canonical_line = archive.trim();
    let parsed_line = nask_core::archive::parse_archive_line("closed.jsonl", 1, canonical_line)
        .expect("line parses");
    let json: serde_json::Value = serde_json::from_str(canonical_line).expect("valid JSON");
    assert_eq!(
        json["content_hash"].as_str().expect("marker"),
        nask_core::archive::content_hash(&nask_core::archive::canonical_snapshot_line(
            &parsed_line
        )),
        "marker must hash the canonical line including the extra keys"
    );

    // Reopen: the record parses back with the key and the markdown
    // render restores it.
    let from_archive = read_issue(&vault, &issue.id).expect("archived read");
    assert_eq!(
        from_archive
            .extra
            .get(serde_yaml::Value::String("triage_marker".into())),
        Some(&serde_yaml::Value::String("needs-review".into()))
    );
    let rendered = render_issue(&from_archive);
    assert!(
        rendered.contains("triage_marker: \"needs-review\""),
        "reopen render must restore the key: {rendered}"
    );
    // Materialize (hybrid hydration) writes it back to markdown too.
    let materialized =
        nask_core::issue::materialize_issue(&vault, &from_archive).expect("materialize");
    let file = fs::read_to_string(&materialized).expect("read materialized");
    assert!(file.contains("triage_marker: \"needs-review\""), "{file}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn reserved_keys_are_never_captured_or_duplicated() {
    // (c) reserved keys (`status`, `subtasks`, `history`, `content_hash`,
    // ...) are tool-owned: excluded from `extra`, so the render and the
    // archive line can never carry them twice.
    let text = "---\nid: NASK-zz97\ntitle: Reserved probe\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\nsubtasks:\n  - text: x\n    done: false\nhistory:\n  - at: t\n    action: y\nmy_field: ok\n---\n\n## Description\n\nBody.\n\n## History\n";
    let issue = parse_issue("issues/NASK-zz97.md", text).expect("parse");
    assert_eq!(
        issue.extra.len(),
        1,
        "only my_field captured: {:?}",
        issue.extra
    );
    assert_eq!(
        issue
            .extra
            .get(serde_yaml::Value::String("my_field".into())),
        Some(&serde_yaml::Value::String("ok".into()))
    );

    let rendered = render_issue(&issue);
    let (frontmatter, _) = rendered
        .split_once("---\n")
        .and_then(|(_, rest)| rest.split_once("\n---"))
        .expect("frontmatter");
    assert_eq!(
        frontmatter.matches("status: \"open\"").count(),
        1,
        "status must appear exactly once: {frontmatter}"
    );
    assert!(
        !frontmatter.contains("subtasks:") && !frontmatter.contains("history:"),
        "frontmatter subtasks/history are not parseable into their body-section semantics: {frontmatter}"
    );
    assert_eq!(frontmatter.matches("my_field: \"ok\"").count(), 1);

    // The JSONL serialization cannot duplicate keys either: `status` is
    // emitted once.
    let json = serde_json::to_string(&issue).expect("json");
    assert_eq!(json.matches("\"status\":").count(), 1, "{json}");
}

#[test]
fn issue_without_extra_keys_stays_byte_stable() {
    // An issue with no hand-added keys renders exactly as before the
    // passthrough existed (empty extra is omitted).
    let issue = make_issue();
    let rendered = render_issue(&issue);
    let parsed = parse_issue("issues/NASK-ab12.md", &rendered).expect("parse");
    assert!(parsed.extra.is_empty());
    assert_eq!(render_issue(&parsed), rendered);
    let json = serde_json::to_string(&issue).expect("json");
    let back: Issue = serde_json::from_str(&json).expect("back");
    assert!(back.extra.is_empty());
}

// ---------------------------------------------------------------------------
// `## Description` dedup: a `--body-file` body that already starts with
// the canonical heading must render a single heading (lint-clean by
// construction).
// ---------------------------------------------------------------------------

#[test]
fn create_with_description_heading_body_does_not_duplicate() {
    let vault = temp_vault("body-dedup");
    let with_heading = create_issue_full(
        &vault,
        "Dedup body",
        Some("## Description\n\nSome work here.\n"),
        "task",
        None,
        None,
        None,
    )
    .expect("create");
    // create_issue_full returns the re-parsed on-disk issue: the body is
    // the content under the single canonical heading.
    assert_eq!(with_heading.body, "Some work here.");
    let rendered = render_issue(&with_heading);
    assert_eq!(
        rendered.matches("## Description").count(),
        1,
        "single heading by construction: {rendered}"
    );

    // A body WITHOUT the heading keeps the plain-body path byte-for-byte.
    let plain = create_issue_full(
        &vault,
        "Plain body",
        Some("Plain body text.\n"),
        "task",
        None,
        None,
        None,
    )
    .expect("create");
    assert_eq!(plain.body, "Plain body text.");
    let rendered = render_issue(&plain);
    assert!(rendered.starts_with("---\n"));
    assert!(
        rendered.contains("## Description\n\nPlain body text."),
        "{rendered}"
    );
    assert_eq!(rendered.matches("## Description").count(), 1);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_with_heading_plus_blank_lines_still_dedups() {
    // Leading blank lines before the heading and trailing blank lines
    // after it are normalized away; the rest of the body is untouched.
    let vault = temp_vault("body-dedup-blanks");
    let issue = create_issue_full(
        &vault,
        "Dedup blanks",
        Some("\n\n## Description  \n\n\nKeep me.\n"),
        "task",
        None,
        None,
        None,
    )
    .expect("create");
    assert_eq!(issue.body, "Keep me.");
    let rendered = render_issue(&issue);
    assert_eq!(rendered.matches("## Description").count(), 1, "{rendered}");
    assert!(
        rendered.contains("## Description\n\nKeep me."),
        "{rendered}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_with_description_word_not_heading_is_untouched() {
    // A body starting with `## DescriptionX` (or a stray `# Description`)
    // is NOT the canonical heading — it must pass through unchanged.
    let vault = temp_vault("body-dedup-word");
    let issue = create_issue_full(
        &vault,
        "Not a heading",
        Some("## DescriptionX and more\n"),
        "task",
        None,
        None,
        None,
    )
    .expect("create");
    assert_eq!(issue.body, "## DescriptionX and more");
    let rendered = render_issue(&issue);
    assert!(rendered.contains("## DescriptionX and more"), "{rendered}");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// write_issue_checked / validate_issue_version seam
//
// Every mutating tool — `issue update`, `issue comment add`, `issue
// subtask set`, `issue related add/remove`, `issue supersedes
// add/remove`, plus the doc related/supersedes wrappers — can validate
// the caller's version against the just-read snapshot before any byte on
// disk is touched, and the inner write binds to the same file the outer
// read inspected under the target lock. The token is the SHA-256 of the
// rendered issue markdown, exposed on `Issue::version()` for parity with
// `Doc::version()`.
// ---------------------------------------------------------------------------

#[test]
fn write_issue_checked_rejects_missing_version() {
    // A missing caller token must fail before any write.
    let vault = temp_vault("checked-issue-missing-version");
    let mut issue = create_issue(&vault, "Version me", Some("body")).expect("create");
    let path = find_issue_path(&vault, &issue.id).expect("path");
    let before = fs::read_to_string(&path).unwrap();

    issue.body = "tampered body".to_string();
    let result = write_issue_checked(&vault, &issue, "");
    let message = result.expect_err("missing version must fail").to_string();
    assert!(
        message.contains("version"),
        "missing-version error must mention version: {message}"
    );
    assert!(
        message.contains("required") || message.contains("missing"),
        "missing-version error must be loud: {message}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_issue_checked_rejects_stale_version_before_write() {
    // A stale caller token fails before any byte on disk is touched.
    let vault = temp_vault("checked-issue-stale-version");
    let issue = create_issue(&vault, "Stale me", Some("body")).expect("create");
    let path = find_issue_path(&vault, &issue.id).expect("path");
    let pre = read_issue(&vault, &issue.id).unwrap();
    let pre_version = pre.version();

    // External mutation: the pre-read version does not match on disk.
    let external = fs::read_to_string(&path)
        .unwrap()
        .replace("body", "external edit");
    fs::write(&path, &external).unwrap();
    let current = read_issue(&vault, &issue.id).unwrap();
    assert_ne!(current.version(), pre_version);

    let mut mutated = current;
    mutated.body = "fresh edit".to_string();
    let stale =
        write_issue_checked(&vault, &mutated, &pre_version).expect_err("stale token must fail");
    let message = stale.to_string();
    assert!(message.contains("stale"), "{message}");
    assert!(message.contains("re-read"), "{message}");
    assert_eq!(fs::read_to_string(&path).unwrap(), external);
    assert!(!external.contains("fresh edit"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_issue_checked_advances_version_on_fresh_token() {
    // A fresh token writes, bumps the version, and persists.
    let vault = temp_vault("checked-issue-fresh-token");
    let issue = create_issue(&vault, "Fresh me", Some("body")).expect("create");
    let path = find_issue_path(&vault, &issue.id).expect("path");
    let current = read_issue(&vault, &issue.id).unwrap();
    let current_version = current.version();

    let mut mutated = current;
    mutated.body = "next body".to_string();
    let written_path =
        write_issue_checked(&vault, &mutated, &current_version).expect("fresh token must write");
    assert_eq!(written_path, path);
    let after = read_issue(&vault, &issue.id).unwrap();
    assert_ne!(after.version(), current_version);
    let on_disk = fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains("next body"), "{on_disk}");
    assert_eq!(
        after.version(),
        nask_core::edit_batch::version_for(&on_disk),
        "version on the re-read issue must match the on-disk hash"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_issue_checked_no_op_returns_unchanged_version() {
    // Writing an unchanged issue (the body is byte-identical to the
    // current rendered markdown) is a no-op — version advances only when
    // bytes actually change, and no-op mutators return the unchanged
    // current version. write_issue_checked returns the path; we re-read
    // to confirm the on-disk version is unchanged.
    let vault = temp_vault("checked-issue-noop");
    let issue = create_issue(&vault, "Noop me", Some("body")).expect("create");
    let current = read_issue(&vault, &issue.id).unwrap();
    let current_version = current.version();
    let written_path =
        write_issue_checked(&vault, &current, &current_version).expect("noop write must succeed");
    assert_eq!(written_path, find_issue_path(&vault, &issue.id).unwrap());
    let after = read_issue(&vault, &issue.id).unwrap();
    assert_eq!(
        after.version(),
        current_version,
        "no-op write must keep the version: {} vs {}",
        after.version(),
        current_version
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn validate_issue_version_accepts_current_token() {
    let vault = temp_vault("checked-issue-validate-current");
    let issue = create_issue(&vault, "Validate current", Some("body")).expect("create");
    let current = read_issue(&vault, &issue.id).unwrap();
    validate_issue_version(&current, &current.version()).expect("current version must validate");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn validate_issue_version_rejects_wrong_token() {
    let vault = temp_vault("checked-issue-validate-wrong");
    let issue = create_issue(&vault, "Validate wrong", Some("body")).expect("create");
    let current = read_issue(&vault, &issue.id).unwrap();
    let stale = validate_issue_version(&current, "sha256:0000").expect_err("wrong token must fail");
    let message = stale.to_string();
    assert!(message.contains("stale"), "{message}");
    assert!(message.contains("re-read"), "{message}");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The dual version seam: `nask read` (the unified numbered read) emits
// the RAW on-disk bytes token; `Issue::version()` emits the CANONICAL
// re-render. A hand-written/foreign-formatted file has different bytes
// than its canonical render, so the two tokens disagree. The checked
// writer accepts either token; a raw-bytes match on a non-canonical file
// canonicalizes on write, and a concurrent change still fails stale on
// both.
// ---------------------------------------------------------------------------

/// Hand-edit a created issue's file to a byte form that parses to the
/// same issue but differs from the canonical render (a plain `type: task`
/// against the canonical `type: "task"`). Returns the raw token.
fn hand_edit_issue_to_raw_form(vault: &nask_core::vault::Vault, id: &str) -> String {
    let path = find_issue_path(vault, id).expect("path");
    let canonical = fs::read_to_string(&path).unwrap();
    let raw = canonical.replace("type: \"task\"", "type: task");
    assert_ne!(raw, canonical, "the hand edit must change the bytes");
    fs::write(&path, &raw).unwrap();
    let parsed = read_issue(vault, id).unwrap();
    assert_ne!(
        nask_core::edit_batch::version_for(&raw),
        parsed.version(),
        "raw and canonical tokens must differ for the hand-edited file"
    );
    nask_core::edit_batch::version_for(&raw)
}

#[test]
fn write_issue_checked_accepts_the_raw_bytes_token_of_a_hand_edited_file() {
    // The unified read's token (raw bytes) must be accepted: this is the
    // token users actually hold after `nask read` / `issue read`.
    let vault = temp_vault("checked-issue-raw-token");
    let issue = create_issue(&vault, "Hand edit me", Some("body")).expect("create");
    let raw_token = hand_edit_issue_to_raw_form(&vault, &issue.id);

    let mut mutated = read_issue(&vault, &issue.id).unwrap();
    mutated.body = "next body".to_string();
    let written = write_issue_checked(&vault, &mutated, &raw_token)
        .expect("the raw-bytes token of the current file must be accepted");
    let on_disk = fs::read_to_string(&written).unwrap();
    // The write canonicalizes: persisted bytes equal the canonical render.
    let reparsed = read_issue(&vault, &issue.id).unwrap();
    assert_eq!(
        on_disk,
        render_issue(&reparsed),
        "the write must persist the canonical render"
    );
    assert!(on_disk.contains("next body"), "{on_disk}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_issue_checked_accepts_the_canonical_token_of_a_hand_edited_file() {
    // The `Issue::version()` token (canonical render) must also be
    // accepted — a raw-bytes-only inner re-check would reject it after
    // the outer check had passed.
    let vault = temp_vault("checked-issue-canonical-token");
    let issue = create_issue(&vault, "Hand edit me", Some("body")).expect("create");
    let _raw_token = hand_edit_issue_to_raw_form(&vault, &issue.id);
    let canonical_token = read_issue(&vault, &issue.id).unwrap().version();

    let mut mutated = read_issue(&vault, &issue.id).unwrap();
    mutated.body = "next body".to_string();
    write_issue_checked(&vault, &mutated, &canonical_token)
        .expect("the canonical token of the current content must be accepted");
    let on_disk = fs::read_to_string(find_issue_path(&vault, &issue.id).unwrap()).unwrap();
    assert!(on_disk.contains("next body"), "{on_disk}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_issue_checked_still_rejects_a_concurrent_change_against_a_raw_token() {
    // The raw token is a compare-and-swap against the exact bytes read; a
    // later external change invalidates it (no lost update).
    let vault = temp_vault("checked-issue-raw-stale");
    let issue = create_issue(&vault, "Hand edit me", Some("body")).expect("create");
    let raw_token = hand_edit_issue_to_raw_form(&vault, &issue.id);
    // A concurrent writer lands after the caller's read.
    let path = find_issue_path(&vault, &issue.id).unwrap();
    let concurrent = fs::read_to_string(&path)
        .unwrap()
        .replace("body", "concurrent");
    fs::write(&path, &concurrent).unwrap();

    let mut mutated = read_issue(&vault, &issue.id).unwrap();
    mutated.body = "fresh edit".to_string();
    let error = write_issue_checked(&vault, &mutated, &raw_token)
        .expect_err("a superseded raw token must fail stale");
    let message = error.to_string();
    assert!(message.contains("stale"), "{message}");
    assert_eq!(fs::read_to_string(&path).unwrap(), concurrent);
    assert!(!concurrent.contains("fresh edit"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn normalize_labels_trims_rejects_empty_and_dedupes_preserving_order() {
    // One label rule for both write paths (birth-state create and
    // issue_update) — a shared, pure helper.
    let normalized = nask_core::issue::normalize_labels(&[
        "  ci  ".to_string(),
        "ci".to_string(),
        " flaky ".to_string(),
        "ops".to_string(),
    ]);
    assert_eq!(
        normalized.unwrap(),
        vec!["ci".to_string(), "flaky".to_string(), "ops".to_string()],
        "trim + dedupe, first-seen order preserved"
    );

    for empty in [String::new(), "   ".to_string()] {
        let error = nask_core::issue::normalize_labels(&[empty])
            .expect_err("empty label is a loud rejection");
        assert!(
            error.to_string().contains("label must not be empty"),
            "{error}"
        );
    }
}

// ---------------------------------------------------------------------------
// line-break label values: the label paths build a History entry
// (`label: +<value>` / `label: -<value>`) from the caller's text, so a
// raw break would render an entry the issue cannot parse. The
// shared line-safety guard refuses the value before any mutation, on
// every label path (normalize_labels, add_label, remove_label,
// create-time birth labels).
// ---------------------------------------------------------------------------

#[test]
fn normalize_labels_rejects_line_break_values() {
    for bad in ["first\nsecond", "first\rsecond", "first\r\nsecond"] {
        let err = nask_core::issue::normalize_labels(&[bad.to_string()])
            .expect_err("a line-break label is refused");
        assert!(
            matches!(err, IssueError::LineBreak(_)),
            "the shared line-safety guard reports a line break: {err:?}"
        );
        assert!(
            err.to_string().contains("single line"),
            "the refusal names the single-line contract: {err}"
        );
    }
}

#[test]
fn add_label_rejects_line_break_labels_without_mutation() {
    let mut issue = parse_issue("NASK-zz99", FIXTURE).unwrap();
    let labels_before = issue.labels.clone();
    let history_before = issue.history.clone();
    let updated_before = issue.updated_at.clone();
    for bad in ["first\nsecond", "first\rsecond", "first\r\nsecond"] {
        let err = issue.add_label(bad, "2026-08-01T12:00:00Z").unwrap_err();
        assert!(
            matches!(err, IssueError::LineBreak(_)),
            "the shared line-safety guard reports a line break: {err:?}"
        );
    }
    assert_eq!(issue.labels, labels_before, "no label mutation on refusal");
    assert_eq!(issue.history, history_before, "no history entry on refusal");
    assert_eq!(issue.updated_at, updated_before, "no timestamp bump");
}

#[test]
fn remove_label_rejects_line_break_labels_without_mutation() {
    // A hand-written frontmatter can carry an escaped-newline label
    // (`- "a\nb"`), and removing it rendered `label: -a` plus a stray
    // line — the write landed before the parse error surfaced.
    let text = "---\nid: NASK-zz84\ntitle: Escaped label\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"a\\nb\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n";
    let mut issue = parse_issue("issues/NASK-zz84.md", text).expect("the escaped label parses");
    assert_eq!(
        issue.labels,
        vec!["a\nb".to_string()],
        "the carried label holds the break"
    );
    let labels_before = issue.labels.clone();
    let history_before = issue.history.clone();
    let updated_before = issue.updated_at.clone();
    let err = issue
        .remove_label("a\nb", "2026-08-01T12:00:00Z")
        .unwrap_err();
    assert!(
        matches!(err, IssueError::LineBreak(_)),
        "the shared line-safety guard reports a line break: {err:?}"
    );
    assert_eq!(issue.labels, labels_before, "no label mutation on refusal");
    assert_eq!(issue.history, history_before, "no history entry on refusal");
    assert_eq!(issue.updated_at, updated_before, "no timestamp bump");
}

#[test]
fn create_issue_rejects_line_break_labels_without_writing() {
    let vault = temp_vault("create-line-break-label");
    let open_dir = vault.issues_dir().join("open");
    let count = |dir: &std::path::Path| fs::read_dir(dir).map_or(0, Iterator::count);
    let before = count(&open_dir);
    let err = nask_core::issue::create_issue_full_with_fields(
        &vault,
        "Bad labels",
        None,
        "task",
        None,
        None,
        None,
        None,
        &["first\nsecond".to_string()],
        &[],
    )
    .expect_err("a line-break birth label is refused");
    assert!(
        matches!(err, IssueError::LineBreak(_)),
        "the shared line-safety guard reports a line break: {err:?}"
    );
    assert_eq!(count(&open_dir), before, "no issue file is written");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_with_misplaced_comments_heading_writes_zero_bytes() {
    // A body carrying an unfenced `## Comments` heading renders an issue
    // the parser refuses ("'## Comments' must follow '## History'"). The
    // create path must refuse BEFORE any byte lands (the writer's
    // pre-write gate, mirrored) — never write the unreadable file and
    // report afterwards.
    let vault = temp_vault("create-refused-render");
    let issues_before = nask_core::index::markdown_files(&vault, &vault.issues_dir()).unwrap();
    let err = nask_core::issue::create_issue_full(
        &vault,
        "Misplaced comments",
        Some("Prose.\n\n## Comments\n\nProse is not a threaded section.\n"),
        "task",
        None,
        None,
        None,
    )
    .expect_err("a body that renders unparseably is refused");
    let message = err.to_string();
    assert!(
        message.contains("refusing to write"),
        "the refusal is loud: {message}"
    );
    assert!(
        message.contains("'## Comments' must follow '## History'"),
        "the refusal names the parse reason: {message}"
    );
    assert_eq!(
        nask_core::index::markdown_files(&vault, &vault.issues_dir()).unwrap(),
        issues_before,
        "zero bytes: a refused create leaves the issues tree unchanged"
    );

    // Positive control: the same call with a clean body still creates and
    // round-trips.
    let ok = nask_core::issue::create_issue_full(
        &vault,
        "Ordinary issue",
        Some("Plain body."),
        "task",
        None,
        None,
        None,
    )
    .expect("an ordinary create still succeeds");
    assert_eq!(
        read_issue(&vault, &ok.id)
            .expect("the created issue reads back")
            .body,
        "Plain body."
    );
    assert_eq!(
        nask_core::index::markdown_files(&vault, &vault.issues_dir())
            .unwrap()
            .len(),
        1,
        "the control create lands exactly one issue file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_lossy_frontmatter_render_is_refused_with_zero_bytes() {
    // A `--field` value whose canonical render is lossy but still parses
    // — a nested non-scalar key restructures the entry silently — must
    // be refused before any byte lands: parseability alone is not the
    // create contract, the constructed mapping IS the source, so the
    // render must re-parse to it exactly.
    let vault = temp_vault("create-refused-lossy-render");
    let issues_before = nask_core::index::markdown_files(&vault, &vault.issues_dir()).unwrap();
    let mut complex = serde_yaml::Mapping::new();
    complex.insert(
        serde_yaml::Value::Sequence(vec![
            serde_yaml::Value::String("c".to_string()),
            serde_yaml::Value::String("d".to_string()),
        ]),
        serde_yaml::Value::String("w".to_string()),
    );
    let lossy = serde_yaml::Value::Sequence(vec![serde_yaml::Value::Mapping(complex)]);
    let err = nask_core::issue::create_issue_full_with_fields(
        &vault,
        "Lossy nested",
        None,
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[("y".to_string(), lossy)],
    )
    .expect_err("a parseable-but-lossy render is refused");
    assert_eq!(
        nask_core::index::markdown_files(&vault, &vault.issues_dir()).unwrap(),
        issues_before,
        "zero bytes: a refused create leaves the issues tree unchanged"
    );
    let message = err.to_string();
    assert!(
        message.contains("refusing to write"),
        "the refusal is loud: {message}"
    );
    assert!(
        message.contains("the canonical render is lossy"),
        "the refusal names the lossy gate: {message}"
    );
    assert!(
        matches!(err, IssueError::Parse(_)),
        "the refusal rides the parse error surface: {err:?}"
    );

    // Positive control: an ordinary create still succeeds.
    let ok = nask_core::issue::create_issue_full(
        &vault,
        "Ordinary issue",
        Some("Plain body."),
        "task",
        None,
        None,
        None,
    )
    .expect("an ordinary create still succeeds");
    assert!(
        nask_core::issue::find_issue_path(&vault, &ok.id)
            .unwrap()
            .is_file()
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Byte stability: every issue write ends with exactly one final newline
// (no trailing whitespace, no trailing blank lines).
// ---------------------------------------------------------------------------

/// Assert the file ends with exactly one newline: no trailing blank lines,
/// no trailing whitespace.
fn assert_issue_single_trailing_newline(path: &std::path::Path, context: &str) {
    let text = fs::read_to_string(path).unwrap();
    assert!(
        text.ends_with('\n'),
        "{context}: file must end with a newline, got {:?}",
        text.chars().rev().take(12).collect::<String>()
    );
    let trimmed = text.trim_end();
    assert_eq!(
        text.len(),
        trimmed.len() + 1,
        "{context}: file must end with exactly one newline, got tail {:?}",
        text.chars().rev().take(16).collect::<String>()
    );
}

/// Resolve an issue's on-disk path by its id prefix (status subdir layout).
fn issue_file(vault: &Vault, id: &str) -> std::path::PathBuf {
    let mut hits = nask_core::index::markdown_files(vault, &vault.issues_dir())
        .unwrap()
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(|name| name.starts_with(id))
        })
        .collect::<Vec<_>>();
    assert_eq!(hits.len(), 1, "expected exactly one file for {id}");
    hits.remove(0)
}

#[test]
fn issue_create_body_with_trailing_blanks_ends_with_exactly_one_newline() {
    let vault = temp_vault("format-issue-create");
    let issue = create_issue(&vault, "Dirty body tail", Some("body one\n\n   \n"))
        .expect("create should succeed");
    let path = issue_file(&vault, &issue.id);
    assert_issue_single_trailing_newline(&path, "issue create with dirty body");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_comment_and_status_writes_end_with_exactly_one_newline() {
    let vault = temp_vault("format-issue-writes");
    let mut issue =
        create_issue(&vault, "Comment tail", Some("body")).expect("create should succeed");
    let path = issue_file(&vault, &issue.id);
    issue
        .add_comment("first comment", "tester", "2026-09-01T00:00:00Z", None)
        .expect("comment should succeed");
    write_issue(&vault, &issue).expect("write should succeed");
    assert_issue_single_trailing_newline(&path, "comment write");

    issue
        .set_status(IssueStatus::InProgress, "2026-09-01T00:00:01Z")
        .expect("status should succeed");
    write_issue(&vault, &issue).expect("write should succeed");
    let path = issue_file(&vault, &issue.id);
    assert_issue_single_trailing_newline(&path, "status write");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// History renders tight and same-second duplicate entries normalize on
// parse.
// ---------------------------------------------------------------------------

#[test]
fn issue_history_renders_tight_with_blank_line_below_heading() {
    let issue = render_issue(&parse_issue("fixture", FIXTURE).unwrap());
    let start = issue.find("## History").expect("History present");
    let history = &issue[start..];
    assert!(
        !history.contains("\n\n\n"),
        "no blank-line runs inside History: {issue}"
    );
    let lines = history.lines().collect::<Vec<_>>();
    let entry_count = lines.iter().filter(|l| l.starts_with("- ")).count();
    assert_eq!(entry_count, 1, "fixture has one entry: {history}");
    let mut previous_blank = false;
    for line in &lines[1..] {
        let blank = line.trim().is_empty();
        if previous_blank {
            assert!(
                line.starts_with("- ") || line.starts_with("## ") || line.starts_with("</details>"),
                "a blank line may only precede the list, a heading, or the fold \
                 terminator: {history}"
            );
        }
        previous_blank = blank;
    }
}

#[test]
fn issue_parse_dedupes_identical_consecutive_history_entries() {
    // Two writes in the same second can append identical
    // `<ts> <action>` lines. The reader normalizes: identical
    // consecutive entries collapse to one.
    let with_dupes = FIXTURE.replace(
        "- 2026-08-01T11:00:00Z status: open -> in_progress\n",
        "- 2026-08-01T11:00:00Z status: open -> in_progress\n- 2026-08-01T11:00:00Z status: open -> in_progress\n",
    );
    let parsed = parse_issue("fixture", &with_dupes).unwrap();
    assert_eq!(
        parsed.history.len(),
        1,
        "identical consecutive entries dedupe: {:?}",
        parsed.history
    );
    // Distinct actions sharing a second stay distinct.
    let with_two = FIXTURE.replace(
        "- 2026-08-01T11:00:00Z status: open -> in_progress\n",
        "- 2026-08-01T11:00:00Z status: open -> in_progress\n- 2026-08-01T11:00:00Z priority: PriorityUnassigned -> 3\n",
    );
    let parsed = parse_issue("fixture", &with_two).unwrap();
    assert_eq!(parsed.history.len(), 2, "distinct events stay: {parsed:?}");
}

// ---------------------------------------------------------------------------
// The Description pipeline — a body replaces template content without
// leaving an empty container heading, and an EMPTY body renders no
// Description heading at all (write canonical, read both).
// ---------------------------------------------------------------------------

#[test]
fn issue_create_with_empty_body_renders_no_description_heading() {
    let vault = temp_vault("issue-empty");
    let issue = create_issue(&vault, "No body", None).expect("create");
    let path = issue_file(&vault, &issue.id);
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("## Description"),
        "an empty body must not persist the empty container heading: {text}"
    );
    assert!(text.contains("## History"), "{text}");
    assert!(
        !text.contains("\n\n\n"),
        "no blank-line runs in the canonical empty shape: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_create_with_body_description_contains_body_exactly() {
    // The body sits INSIDE the Description section — no empty container
    // heading above it.
    let vault = temp_vault("issue-body");
    let issue = create_issue(&vault, "With body", Some("supplied body line")).expect("create");
    let path = issue_file(&vault, &issue.id);
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("## Description\n\nsupplied body line\n"),
        "the body must sit directly inside the section: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_parse_tolerates_missing_description_section() {
    // Write canonical (no heading when empty), read both. Bare
    // `## History` (no entries — the empty-issue shape) with no
    // Description heading.
    let parsed = parse_issue(
        "fixture",
        "---\nid: NASK-zz99\ntitle: T\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T11:00:00Z\n---\n\n## History\n",
    )
    .expect("a headingless issue parses");
    assert_eq!(parsed.body, "");
    assert_eq!(parsed.history.len(), 0);
    // The re-render is the canonical empty shape (byte-stable round trip).
    let rendered = render_issue(&parsed);
    assert_eq!(
        rendered,
        "---\nid: \"NASK-zz99\"\ntitle: \"T\"\ntype: \"task\"\nstatus: \"open\"\npriority: \"PriorityUnassigned\"\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\nupdated_at: \"2026-08-01T11:00:00Z\"\n---\n\n## History\n",
        "the canonical empty shape round-trips byte-identically: {rendered}"
    );
    // A hand-written file with prose but no Description heading is read
    // tolerantly; the next render canonicalizes it under the heading.
    let prose = parse_issue(
        "fixture",
        "---\nid: NASK-zz99\ntitle: T\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T11:00:00Z\n---\n\nJust a body, no sections.\n\n## History\n\n- 2026-08-01T11:00:00Z created\n",
    )
    .expect("a prose body without the heading is a tolerant read");
    assert_eq!(prose.body, "Just a body, no sections.");
    assert!(
        render_issue(&prose).contains("## Description\n\nJust a body, no sections."),
        "the re-render canonicalizes the prose under the heading"
    );
}

#[test]
fn issue_body_round_trip_is_byte_stable_for_both_shapes() {
    let vault = temp_vault("issue-roundtrip");
    let issue = create_issue(&vault, "Roundtrip", None).expect("create");
    let path = issue_file(&vault, &issue.id);
    let before = fs::read_to_string(&path).unwrap();
    let read_back = read_issue(&vault, &issue.id).expect("read");
    write_issue(&vault, &read_back).expect("rewrite");
    let after = fs::read_to_string(&path).unwrap();
    assert_eq!(before, after, "a no-op write must stay byte-identical");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Template-rendered issues keep the heading (their bodies are never
// empty) — the omission applies only to genuinely empty bodies.
// ---------------------------------------------------------------------------

#[test]
fn issue_template_render_keeps_the_description_heading() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-template-heading-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let vault = Vault::init(&dir, "NASK").unwrap();
    let source = nask_core::template::resolve_issue_template(&vault, "task").unwrap();
    let ctx = nask_core::template::ctx_for("Templated", "", "2026-09-01T00:00:00Z");
    let body = nask_core::template::render_issue_template(&source, &ctx).unwrap();
    let issue = create_issue(&vault, "Templated", Some(&body)).expect("template create");
    let path = issue_file(&vault, &issue.id);
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("## Description"),
        "a template body is non-empty — the heading stays: {text}"
    );
    assert!(
        text.contains(&format!(
            "## Description\n\n{}",
            nask_core::template::render_issue_template(&source, &ctx)
                .unwrap()
                .trim_start()
        )),
        "the template body sits inside the Description section unchanged"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// `repair_after_editor_edit` — the `issue edit` post-editor repair runs
// under the per-issue lock and the shared atomic writer, bumping
// `updated_at` and stripping the obsolete derived keys while preserving
// the user's edits.
// ---------------------------------------------------------------------------

#[test]
fn repair_after_editor_edit_bumps_strips_and_preserves_edits() {
    let vault = temp_vault("repair-after-edit");
    let issue = nask_core::issue::create_issue(&vault, "Repair me", Some("original body"))
        .expect("create should succeed");
    let path = find_issue_path(&vault, &issue.id).expect("path should resolve");

    // Simulate the editor: the user appended a line to the body and a
    // stale `content_hash` key snuck into the frontmatter from an older
    // tool (inserted right after the opening fence).
    let edited = fs::read_to_string(&path)
        .unwrap()
        .replace("original body", "original body\nedited by hand");
    let edited = edited.replacen("---", "---\ncontent_hash: sha256:stale\nword_count: 99", 1);
    // Backdate `updated_at` so the bump is observable across the
    // same-second window the create and the repair land in.
    let edited =
        nask_core::parse::set_frontmatter_key(&edited, "updated_at", "2020-01-01T00:00:00Z")
            .unwrap();
    fs::write(&path, &edited).unwrap();

    nask_core::issue::repair_after_editor_edit(&vault, &issue.id, &path)
        .expect("repair should succeed");

    let repaired = fs::read_to_string(&path).unwrap();
    assert!(
        repaired.contains("edited by hand"),
        "the user's edit is preserved: {repaired}"
    );
    assert!(
        !repaired.contains("content_hash"),
        "the stale derived key is stripped: {repaired}"
    );
    let reparsed = parse_issue(&path.display().to_string(), &repaired).unwrap();
    // RFC 3339 Zulu stamps compare chronologically as strings; the file
    // was backdated to 2020 before the repair, so any current timestamp
    // proves the bump ran.
    assert!(
        reparsed.updated_at.as_str() > "2020-01-01T00:00:00Z",
        "updated_at is bumped from the backdated value: {}",
        reparsed.updated_at
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn repair_after_editor_edit_pairs_the_bump_with_the_appended_history_entry() {
    let vault = temp_vault("repair-pairing");
    let issue = nask_core::issue::create_issue(&vault, "Pair me", Some("original body"))
        .expect("create should succeed");
    let path = find_issue_path(&vault, &issue.id).expect("path should resolve");

    // Simulate the editor: the user appended a line to the body. A
    // pre-repair History entry and the backdated `updated_at` make both
    // the repair's append and its bump observable.
    let edited = fs::read_to_string(&path)
        .unwrap()
        .replace("original body", "original body\nedited by hand");
    let edited = edited.replace(
        "## History\n",
        "## History\n\n- 2020-01-01T00:00:01Z created\n",
    );
    let edited =
        nask_core::parse::set_frontmatter_key(&edited, "updated_at", "2020-01-01T00:00:00Z")
            .unwrap();
    fs::write(&path, &edited).unwrap();

    nask_core::issue::repair_after_editor_edit(&vault, &issue.id, &path)
        .expect("repair should succeed");

    let repaired = fs::read_to_string(&path).unwrap();
    let reparsed = parse_issue(&path.display().to_string(), &repaired).unwrap();
    // The bump is observable (the file was backdated before the repair).
    assert!(
        reparsed.updated_at.as_str() > "2020-01-01T00:00:00Z",
        "updated_at is bumped from the backdated value: {}",
        reparsed.updated_at
    );
    // The appended `## History` entry carries the SAME stamp as the
    // bump, so the managed pair (`updated_at` == the last entry) is
    // exact after the repair.
    let last = reparsed
        .history
        .last()
        .expect("the repair appends a History entry");
    let stamp = last.split_once(' ').map(|(at, _)| at).expect("entry stamp");
    assert_eq!(
        reparsed.updated_at, stamp,
        "the bump and the appended entry carry ONE shared stamp: {repaired}"
    );
    assert!(
        last.ends_with(" updated"),
        "the appended entry records the refresh: {last}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The managed-tail boundary is fence-aware — a heading quoted inside a
// fenced block is content, not a boundary. A raw boundary scan
// disagreeing with the fence-aware heading scan would truncate the
// description at the fenced line and drop every later section.
// ---------------------------------------------------------------------------

/// A description that fences a `## History` example and then carries a
/// later section: the boundary must not move into the fence.
const FENCED_HISTORY_BODY: &str = "### Evidence\n\n```text\n$ nask issue show TST-other\n## History\n\n- 2026-09-23T00:00:00Z created\n```\n\n### This section must survive\n\nSentinel text that must not be lost.";

#[test]
fn fenced_history_quote_in_description_survives_the_next_write() {
    let vault = temp_vault("fenced-history");
    let created = create_issue(&vault, "Fenced history", Some(FENCED_HISTORY_BODY))
        .expect("create should succeed");
    // The create round-trip re-parses the written file, so a misplaced
    // boundary is already visible in the returned issue.
    assert!(
        created
            .body
            .contains("Sentinel text that must not be lost."),
        "create re-parse keeps every later section: {}",
        created.body
    );
    let path = find_issue_path(&vault, &created.id).expect("issue path");
    let on_disk = fs::read_to_string(&path).unwrap();
    assert!(
        on_disk.contains("Sentinel text that must not be lost."),
        "the written file keeps the full body: {on_disk}"
    );

    // The next write re-parses the file; a boundary landing at the
    // fenced heading would drop every later section from the render.
    let mut reread =
        parse_issue(&path.display().to_string(), &on_disk).expect("reparse should succeed");
    reread
        .add_comment("probe", "tester", "2026-09-23T00:00:01Z", None)
        .expect("comment should succeed");
    write_issue(&vault, &reread).expect("write should succeed");

    let after = fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("### This section must survive"),
        "the later section survives the write: {after}"
    );
    assert!(
        after.contains("Sentinel text that must not be lost."),
        "the sentinel survives the write: {after}"
    );
    let fence_close = after
        .find("```\n\n### This section must survive")
        .expect("the example fence stays closed");
    let tail = after.rfind("## History").expect("the managed tail renders");
    assert!(
        tail > fence_close,
        "the managed tail renders after the body, not inside the fence: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The description's START is fence-aware too. A `## Description` line
// quoted inside a fenced block is content, not the body boundary. A raw
// line-equality scan would land `desc_start` inside the fence, dropping
// every line before it so the next render emitted the surviving tail of
// the example as the body.
// ---------------------------------------------------------------------------

/// Write a hand-written issue file (the tracker reads plain Markdown, so a
/// human-authored shape is a first-class input) and return its path.
fn write_handwritten_issue(vault: &Vault, id: &str, slug: &str, rest: &str) -> std::path::PathBuf {
    let path = vault
        .issues_dir()
        .join("open")
        .join(format!("{id}-{slug}.md"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = format!(
        "---\nid: \"{id}\"\ntitle: 'Fenced description'\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n{rest}\n"
    );
    fs::write(&path, text).unwrap();
    path
}

/// A hand-written description whose fenced `## Description` example sits below
/// prose that must survive and above the rest of the body. No real heading
/// precedes the example, so a raw line scan starts the body inside the fence.
const FENCED_DESCRIPTION_NO_HEADING: &str = "Intro prose that must survive.\n\n```text\n## Description\n```\n\nMore prose with the sentinel marker.";

#[test]
fn fenced_description_quote_above_the_body_survives_the_next_write() {
    let vault = temp_vault("fenced-description");
    let path = write_handwritten_issue(
        &vault,
        "NASK-zz99",
        "fenced-description",
        FENCED_DESCRIPTION_NO_HEADING,
    );
    let text = fs::read_to_string(&path).unwrap();

    // The quoted heading is content, so the body starts at the document start
    // and the prose above the example is part of it.
    let mut issue = parse_issue(&path.display().to_string(), &text).expect("parse should succeed");
    assert!(
        issue.body.contains("Intro prose that must survive."),
        "the parse keeps the prose above the fenced heading: {}",
        issue.body
    );

    // The next write re-parses the file; a boundary inside the fence drops the
    // prose before it from the render.
    issue
        .add_comment("probe", "tester", "2026-09-23T00:00:01Z", None)
        .expect("comment should succeed");
    write_issue(&vault, &issue).expect("write should succeed");

    let after = fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("Intro prose that must survive."),
        "the prose above the fenced example survives the write: {after}"
    );
    assert!(
        after.contains("More prose with the sentinel marker."),
        "the prose after the fenced example survives the write: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn fenced_description_quote_above_the_real_heading_leaves_the_body_clean() {
    // With a real heading present, the real heading is the container: the
    // fenced example's quoted `## Description` line and the prose above the
    // real heading are body content, so the body is the whole region — a
    // superset of the description below the heading.
    let vault = temp_vault("fenced-description-heading");
    let rest = "Preamble prose outside the description.\n\n```text\n## Description\n```\n\n## Description\n\nMore prose with the sentinel marker.";
    let path = write_handwritten_issue(&vault, "NASK-zz98", "fenced-heading", rest);
    let text = fs::read_to_string(&path).unwrap();

    let issue = parse_issue(&path.display().to_string(), &text).expect("parse should succeed");
    assert_eq!(
        issue.body,
        "Preamble prose outside the description.\n\n```text\n## Description\n```\n\nMore prose with the sentinel marker.",
        "the real heading wins, and the prose above it is preserved rather than dropped"
    );
    assert!(
        issue.body.contains("More prose with the sentinel marker."),
        "the former assertion's value is still present in the body: {}",
        issue.body
    );
    assert!(
        !issue.body.starts_with("```"),
        "the body does not begin inside the fence: {}",
        issue.body
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_level_three_description_subheading_stays_body_content() {
    // The container is exactly level 2 — the level the render emits and the
    // create-time normalizer matches. A deeper heading is body content, so
    // recognising it as the container would drop the prose above it.
    let vault = temp_vault("level-three-description");
    let rest = "Intro prose that must survive.\n\n### Description\n\nDetails below the subheading.";
    let path = write_handwritten_issue(&vault, "NASK-zz97", "level-three", rest);
    let text = fs::read_to_string(&path).unwrap();

    let mut issue = parse_issue(&path.display().to_string(), &text).expect("parse should succeed");
    assert!(
        issue.body.contains("Intro prose that must survive."),
        "a deeper subheading is content, so the body starts above it: {}",
        issue.body
    );

    issue
        .add_comment("probe", "tester", "2026-09-23T00:00:01Z", None)
        .expect("comment should succeed");
    write_issue(&vault, &issue).expect("write should succeed");

    let after = fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("Intro prose that must survive."),
        "the prose above the subheading survives the write: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_lowercase_description_heading_is_the_container() {
    // The boundary lookup folds case, sharing the create-time normalizer's
    // case policy: a hand-written `## description` is the container, so the
    // heading is not body content and the render emits ONE canonical
    // `## Description` heading (never a duplicate).
    let vault = temp_vault("lowercase-description");
    let rest = "Intro prose that must survive.\n\n## description\n\nBody below the container.";
    let path = write_handwritten_issue(&vault, "NASK-zz96", "lowercase-description", rest);
    let text = fs::read_to_string(&path).unwrap();

    let mut issue = parse_issue(&path.display().to_string(), &text).expect("parse should succeed");
    assert!(
        issue.body.contains("Body below the container."),
        "the container content is the body: {}",
        issue.body
    );
    assert!(
        !issue.body.contains("## description"),
        "the container heading is not body content: {}",
        issue.body
    );

    issue
        .add_comment("probe", "tester", "2026-09-23T00:00:01Z", None)
        .expect("comment should succeed");
    write_issue(&vault, &issue).expect("write should succeed");

    let after = fs::read_to_string(&path).unwrap();
    let headings =
        after.matches("## Description").count() + after.matches("## description").count();
    assert_eq!(
        headings, 1,
        "exactly one description heading after the write: {after}"
    );
    assert!(
        after.contains("Intro prose that must survive.")
            && after.contains("Body below the container."),
        "both regions survive the write: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The preamble — any content between the frontmatter and the
// `## Description` heading — is body content, not a boundary. A description
// region starting *after* the heading leaves the region above it outside the
// model, and the next render would drop it in silence. The preamble folds into
// the body and renders under the heading: a deliberate reposition (write
// canonical, read both), pinned by the round-trip below.
// ---------------------------------------------------------------------------

#[test]
fn description_preamble_survives_the_next_write_under_the_heading() {
    let vault = temp_vault("preamble");
    let rest =
        "Preamble prose above the heading that must survive.\n\n## Description\n\nReal body text.";
    let path = write_handwritten_issue(&vault, "NASK-zz96", "preamble", rest);
    let text = fs::read_to_string(&path).unwrap();

    let mut issue = parse_issue(&path.display().to_string(), &text).expect("parse should succeed");
    assert!(
        issue
            .body
            .contains("Preamble prose above the heading that must survive."),
        "the parse folds the preamble into the body: {}",
        issue.body
    );
    assert!(
        issue.body.contains("Real body text."),
        "the description body below the heading is unchanged: {}",
        issue.body
    );

    issue
        .add_comment("probe", "tester", "2026-09-24T00:00:01Z", None)
        .expect("comment should succeed");
    write_issue(&vault, &issue).expect("write should succeed");

    let after = fs::read_to_string(&path).unwrap();
    assert!(
        after.contains(
            "## Description\n\nPreamble prose above the heading that must survive.\n\nReal body text."
        ),
        "the preamble renders under `## Description`, ahead of the body: {after}"
    );

    // Canonical after the first write: re-reading and re-writing is
    // byte-identical — the preamble is not duplicated or reordered.
    let reread = parse_issue(&path.display().to_string(), &after).expect("reparse should succeed");
    write_issue(&vault, &reread).expect("rewrite should succeed");
    let stable = fs::read_to_string(&path).unwrap();
    assert_eq!(
        stable, after,
        "the canonical shape round-trips byte-stably: {stable}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn bare_history_section_with_prose_is_refused_loudly() {
    // The History section keeps only `- ` entries; prose under a bare
    // `## History` would vanish on the next write. The folded tail marks
    // itself with a do-not-edit summary; the bare heading carries nothing,
    // so the shape is refused instead of dropped.
    let text = "---\nid: NASK-zz95\ntitle: Bare history\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\nProse that a bullet-only section would drop.\n";
    let err = parse_issue("issues/NASK-zz95.md", text).unwrap_err();
    assert!(
        matches!(err, IssueError::Parse(_)) && err.to_string().contains("## History"),
        "the bare History prose is refused, naming the section: {err}"
    );
}

#[test]
fn bare_history_with_only_entries_still_parses() {
    // The refusal is scoped to content the section cannot carry: a bare
    // `## History` of `- ` entries (with blank lines) still reads.
    let text = "---\nid: NASK-zz94\ntitle: Bullets only\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n## History\n\n- 2026-09-23T00:00:00Z created\n";
    let issue = parse_issue("issues/NASK-zz94.md", text).expect("a bullet-only History parses");
    assert_eq!(issue.history, vec!["2026-09-23T00:00:00Z created"]);
}

#[test]
fn folded_history_wrapper_does_not_trip_the_entry_check() {
    // The folded tail's own `<details>`/`<summary>`/`</details>` lines are
    // the block's wrapper, not History content — only the entries between
    // them are checked.
    let text = "---\nid: NASK-zz93\ntitle: Folded\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n</details>\n";
    let issue = parse_issue("issues/NASK-zz93.md", text).expect("a folded History parses");
    assert_eq!(issue.history, vec!["2026-09-23T00:00:00Z created"]);
}

// ---------------------------------------------------------------------------
// A managed-tail boundary ABOVE `## Description`: the description region is
// every byte before the tail, so a `## History` heading above the container
// must not collapse it to empty. The region below the tail is read as the
// description and repositioned — never dropped (the same "write canonical,
// read both" contract the preamble follows).
// ---------------------------------------------------------------------------

#[test]
fn description_below_the_managed_tail_survives_the_next_write() {
    let vault = temp_vault("tail-above-description");
    let rest = "Preamble above the tail.\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n## Description\n\nReal description text that must not be lost.";
    let path = write_handwritten_issue(&vault, "NASK-zz92", "tail-above-description", rest);
    let text = fs::read_to_string(&path).unwrap();

    let mut issue = parse_issue(&path.display().to_string(), &text).expect("parse should succeed");
    assert!(
        issue
            .body
            .contains("Real description text that must not be lost."),
        "the description below the tail is read: {}",
        issue.body
    );
    assert!(
        issue.body.contains("Preamble above the tail."),
        "the preamble above the tail is read: {}",
        issue.body
    );
    assert_eq!(issue.history, vec!["2026-09-23T00:00:00Z created"]);

    issue
        .add_comment("probe", "tester", "2026-09-24T00:00:01Z", None)
        .expect("comment should succeed");
    write_issue(&vault, &issue).expect("write should succeed");

    let after = fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("Real description text that must not be lost."),
        "the description survives the write: {after}"
    );
    assert!(
        after.contains("Preamble above the tail."),
        "the preamble survives the write: {after}"
    );
    assert_eq!(
        after.matches("## History").count(),
        1,
        "the tail renders once, not inside the description: {after}"
    );
    assert!(
        after.contains(
            "## Description\n\nPreamble above the tail.\n\nReal description text that must not be lost."
        ),
        "the repositioned content renders under `## Description` in canonical order: {after}"
    );

    let reread = parse_issue(&path.display().to_string(), &after).expect("reparse should succeed");
    write_issue(&vault, &reread).expect("rewrite should succeed");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        after,
        "the canonical shape round-trips byte-stably"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// A folded `## Related` / `## Subtasks` block is body content, never the
// managed tail. The tail is the sections the fold logic owns — `## History`
// and `## Comments` — so a fold the issue render never emits must not become
// the description boundary: excluded from the description region it has no
// slot, and the next write dropped it in silence.
// ---------------------------------------------------------------------------

#[test]
fn a_folded_related_block_in_an_issue_survives_the_next_write() {
    let vault = temp_vault("folded-related-issue-body");
    let rest = "## Description\n\nBody.\n\n<details>\n<summary>Related (1 entry) — tool-managed; use nask related tools, do not edit manually</summary>\n\n## Related\n\n- [[NASK-zz90]]\n\n</details>";
    let path = write_handwritten_issue(&vault, "NASK-zz83", "folded-related", rest);
    let text = fs::read_to_string(&path).unwrap();

    let mut issue = parse_issue(&path.display().to_string(), &text).expect("parse should succeed");
    assert!(
        issue.body.contains("[[NASK-zz90]]"),
        "the folded Related block stays inside the description region: {}",
        issue.body
    );

    issue
        .add_comment("probe", "tester", "2026-09-24T00:00:01Z", None)
        .expect("comment should succeed");
    write_issue(&vault, &issue).expect("write should succeed");

    let after = fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("## Related") && after.contains("[[NASK-zz90]]"),
        "the hand-written folded Related block survives the write: {after}"
    );
    assert_eq!(
        after.matches("## Related").count(),
        1,
        "the block is carried once, never duplicated: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_folded_subtasks_block_in_an_issue_survives_the_next_write() {
    let vault = temp_vault("folded-subtasks-issue-body");
    let rest = "## Description\n\nBody.\n\n<details>\n<summary>Subtasks (1 entry) — tool-managed; use nask subtask tools, do not edit manually</summary>\n\n## Subtasks\n\n- [ ] a checklist item that must not be lost\n\n</details>";
    let path = write_handwritten_issue(&vault, "NASK-zz82", "folded-subtasks", rest);
    let text = fs::read_to_string(&path).unwrap();

    let mut issue = parse_issue(&path.display().to_string(), &text).expect("parse should succeed");
    assert!(
        issue
            .body
            .contains("a checklist item that must not be lost"),
        "the folded Subtasks block stays inside the description region: {}",
        issue.body
    );
    assert_eq!(
        issue.subtasks.len(),
        1,
        "the checklist reads from the preserved block: {:?}",
        issue.subtasks
    );

    issue
        .add_comment("probe", "tester", "2026-09-24T00:00:01Z", None)
        .expect("comment should succeed");
    write_issue(&vault, &issue).expect("write should succeed");

    let after = fs::read_to_string(&path).unwrap();
    assert!(
        after.contains("## Subtasks")
            && after.contains("- [ ] a checklist item that must not be lost"),
        "the hand-written folded Subtasks block survives the write: {after}"
    );
    assert_eq!(
        after.matches("## Subtasks").count(),
        1,
        "the block is carried once, never duplicated: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn folded_history_and_comments_still_form_the_managed_tail() {
    // The boundary narrowing is scoped to Related/Subtasks: a folded
    // History/Comments tail is still the tail — excluded from the
    // description region and read back as the managed sections.
    let text = "---\nid: NASK-zz81\ntitle: Folded tail\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n</details>\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"tester\"\n  at: \"2026-09-23T00:00:00Z\"\n  body: \"hi\"\n```\n\n</details>\n";
    let issue = parse_issue("issues/NASK-zz81.md", text).expect("a folded tail parses");
    assert_eq!(
        issue.body, "Body.",
        "the folded tail is not part of the description"
    );
    assert_eq!(issue.history, vec!["2026-09-23T00:00:00Z created"]);
    assert_eq!(issue.comments.len(), 1, "the folded Comments read");
    let rendered = render_issue(&issue);
    assert_eq!(
        rendered.matches("## History").count(),
        1,
        "the tail renders once: {rendered}"
    );
    let reread = parse_issue("issues/NASK-zz81.md", &rendered).expect("the render reparses");
    assert_eq!(reread.history, issue.history);
    assert_eq!(reread.comments.len(), 1);
}

#[test]
fn a_folded_related_block_after_the_tail_is_refused_loudly() {
    // A fold below the tail cannot be carried either: the render emits the
    // description first and the tail last, so the block has no slot after
    // it. The write refuses loudly — never the silent drop the boundary
    // narrowing removed for the shapes the description can carry.
    let text = "---\nid: NASK-zz80\ntitle: Folded related after the tail\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n<details>\n<summary>Related (1 entry) — tool-managed; use nask related tools, do not edit manually</summary>\n\n## Related\n\n- [[NASK-zz90]]\n\n</details>\n";
    let err = parse_issue("issues/NASK-zz80.md", text).expect_err(
        "a folded Related block below the tail has no render slot and must \
         be refused, not dropped",
    );
    let message = err.to_string();
    assert!(
        matches!(err, IssueError::Parse(_)) && message.contains("## History"),
        "the refusal is a loud parse error naming the tail seam: {message}"
    );
}

// ---------------------------------------------------------------------------
// A section after `## History`: the tail's bullet-only refusal covers the
// whole region after the tail boundary, so a trailing `## Related` is
// refused. Content after the managed tail has no slot in the render (the
// tail is last), so the write refuses loudly rather than dropping it.
// ---------------------------------------------------------------------------

#[test]
fn a_section_after_the_history_is_refused_loudly() {
    let text = "---\nid: NASK-zz91\ntitle: Related after history\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n## Related\n\n- [[NASK-zz90]]\n";
    let err = parse_issue("issues/NASK-zz91.md", text).unwrap_err();
    assert!(
        matches!(err, IssueError::Parse(_)),
        "a trailing section is a loud parse error: {err}"
    );
    let message = err.to_string();
    assert!(
        message.contains("## History") && message.contains("## Related"),
        "the message names the tail and the offending section: {message}"
    );
}

// ---------------------------------------------------------------------------
// A bare `## History` above a folded `## Comments` block: the description
// boundary is the FIRST of the two tail boundaries, so the bare History is
// read as the tail and the section renders once — never twice, and never
// inside the description.
// ---------------------------------------------------------------------------

#[test]
fn a_bare_history_above_a_folded_comments_block_renders_once() {
    let text = "---\nid: NASK-zz90\ntitle: Bare history above folded comments\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n## History\n\n- 2026-09-24T10:00:00Z created\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"tester\"\n  at: \"2026-09-24T10:00:00Z\"\n  body: \"hi\"\n```\n\n</details>\n";
    let issue = parse_issue("issues/NASK-zz90.md", text).expect("parse should succeed");
    assert_eq!(issue.history, vec!["2026-09-24T10:00:00Z created"]);
    assert_eq!(
        issue.comments.len(),
        1,
        "the folded Comments block still reads"
    );
    assert_eq!(issue.body, "Body.");
    let rendered = render_issue(&issue);
    assert_eq!(
        rendered.matches("## History").count(),
        1,
        "the History section renders once, not twice: {rendered}"
    );
    assert_eq!(
        rendered.matches("2026-09-24T10:00:00Z created").count(),
        1,
        "the bullet is not duplicated: {rendered}"
    );
}

// ---------------------------------------------------------------------------
// Prose after a folded `## Comments` block. The Comments heading's section
// range runs to the next same-or-higher heading — or EOF — while the reader
// stops at the section's thread block (the canonical element sequence, or the
// legacy fenced YAML list), so a trailing note would sit inside the region the
// tail check measures and outside the model: the write would be accepted and
// the next canonical render would omit the note. The section admits only its
// thread block (blank lines and the folded wrapper may surround it); anything
// else is a loud parse error, never a silent drop.
// ---------------------------------------------------------------------------

#[test]
fn prose_after_a_folded_comments_block_is_refused_loudly() {
    let text = "---\nid: NASK-zz89\ntitle: Prose after folded comments\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n</details>\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"tester\"\n  at: \"2026-09-23T00:00:00Z\"\n  body: \"hi\"\n```\n\n</details>\n\nProse after the folded comments block.\n";
    let err = parse_issue("issues/NASK-zz89.md", text).expect_err(
        "prose after a folded `## Comments` block must be refused: it has no \
         render slot, and the next write would drop it",
    );
    assert!(
        matches!(err, IssueError::Parse(_)),
        "the refusal is a loud parse error: {err}"
    );
    let message = err.to_string();
    assert!(
        message.contains("## Comments"),
        "the message names the section: {message}"
    );
}

#[test]
fn a_folded_comments_tail_without_stray_content_still_parses() {
    // The refusal is scoped to unmodelled content: a folded tail with the
    // same legacy v1 content (no trailing note) still parses, and its
    // canonical render is a fixed point.
    let text = "---\nid: NASK-zz88\ntitle: Folded comments tail\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n</details>\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"tester\"\n  at: \"2026-09-23T00:00:00Z\"\n  body: \"hi\"\n```\n\n</details>\n";
    let issue = parse_issue("issues/NASK-zz88.md", text).expect("a folded Comments tail parses");
    assert_eq!(issue.comments.len(), 1, "the comments read: {issue:?}");
    let rendered = render_issue(&issue);
    let reparsed =
        parse_issue("issues/NASK-zz88.md", &rendered).expect("the canonical render reparses");
    assert_eq!(
        render_issue(&reparsed),
        rendered,
        "the canonical shape is a render fixed point"
    );
}

// ---------------------------------------------------------------------------
// The section check must skip only the managed fold's own wrapper lines,
// never every wrapper-shaped line: a stray `<summary>` / `<details>` /
// `</details>` line in `## Comments` would be accepted and the next
// canonical write would drop it in silence. Only the folded block's
// structural wrapper lines are allowed; strays are refused loudly.
// ---------------------------------------------------------------------------

/// The folded tail used across the wrapper tests: both managed sections
/// wrapped, one legacy v1 comment.
const FOLDED_COMMENTS_TAIL: &str = "---\nid: NASK-zz87\ntitle: Folded comments tail\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n</details>\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"tester\"\n  at: \"2026-09-23T00:00:00Z\"\n  body: \"hi\"\n```\n\n</details>\n";

#[test]
fn a_stray_summary_after_a_folded_comments_block_is_refused_loudly() {
    let text = format!("{FOLDED_COMMENTS_TAIL}\n<summary>keep me around</summary>\n");
    let err = parse_issue("issues/NASK-zz87.md", &text).expect_err(
        "a stray `<summary>` in `## Comments` must be refused: it has no render \
         slot, and the next write would drop it",
    );
    let message = err.to_string();
    assert!(
        matches!(err, IssueError::Parse(_)) && message.contains("stray wrapper line"),
        "the refusal names the stray wrapper line: {message}"
    );
    assert!(
        message.contains("## Comments"),
        "the message names the section: {message}"
    );
}

#[test]
fn a_stray_details_pair_after_a_folded_comments_block_is_refused_loudly() {
    let text =
        format!("{FOLDED_COMMENTS_TAIL}\n<details>\n<summary>stray pair</summary>\n</details>\n");
    let err = parse_issue("issues/NASK-zz87.md", &text).expect_err(
        "a stray `<details>` pair in `## Comments` must be refused: it has no \
         render slot, and the next write would drop it",
    );
    let message = err.to_string();
    assert!(
        matches!(err, IssueError::Parse(_)) && message.contains("stray wrapper line"),
        "the refusal names the stray wrapper line: {message}"
    );
}

#[test]
fn a_stray_summary_under_a_bare_history_is_refused_loudly() {
    // The same allowance's History-seam twin: a bare `## History` carries
    // no fold, so no wrapper-shaped line is structural there.
    let text = "---\nid: NASK-zz86\ntitle: Bare history stray\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n<summary>history stray</summary>\n";
    let err = parse_issue("issues/NASK-zz86.md", text).expect_err(
        "a stray `<summary>` under a bare `## History` must be refused: it has \
         no render slot, and the next write would drop it",
    );
    let message = err.to_string();
    assert!(
        matches!(err, IssueError::Parse(_)) && message.contains("stray wrapper line"),
        "the refusal names the stray wrapper line: {message}"
    );
    assert!(
        message.contains("## History"),
        "the message names the section: {message}"
    );
}

#[test]
fn a_malformed_comment_block_keeps_the_readers_diagnostic() {
    // With stray content and unparseable YAML in the same section, the
    // section check must not pre-empt the reader's `Malformed` message.
    // The reader's diagnostic is the more specific one and wins.
    let text = "---\nid: NASK-zz85\ntitle: Malformed comment block\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n## Comments\n\nA note before the fence.\n\n```yaml\nnot a comment list\n```\n";
    let err = parse_issue("issues/NASK-zz85.md", text).expect_err("the malformed block is refused");
    let message = err.to_string();
    assert!(
        message.contains("malformed comments section"),
        "the reader's diagnostic wins: {message}"
    );
}

// ---------------------------------------------------------------------------
// A `yaml`-tagged fence inside a canonical (v2) comment body is ordinary
// body content: the reader consumes the element sequence, so the section
// check must skip its retired legacy-block scan. The scan still judges a
// section carrying the retired fenced block — strays around it are refused
// exactly as before. The doc path accepts these bodies; the issue path
// must agree (one grammar, both kinds).
// ---------------------------------------------------------------------------

/// A canonical issue whose single comment body carries a `yaml` fence.
const V2_YAML_FENCE_ISSUE: &str = "---\nid: NASK-zz84\ntitle: V2 yaml fence body\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n## Comments\n\n### comment-c1\n\ntester <tester@example.com>, 2026-09-23T00:00:00Z\n\n```yaml\nkey: value\n```\n";

#[test]
fn a_yaml_fence_inside_a_v2_comment_body_parses_and_round_trips() {
    let issue = parse_issue("issues/NASK-zz84.md", V2_YAML_FENCE_ISSUE)
        .expect("a yaml fence inside a v2 comment body is ordinary body content");
    assert_eq!(issue.comments.len(), 1);
    assert_eq!(issue.comments[0].body, "```yaml\nkey: value\n```");
    let rendered = render_issue(&issue);
    let reparsed =
        parse_issue("issues/NASK-zz84.md", &rendered).expect("the canonical render reparses");
    assert_eq!(
        render_issue(&reparsed),
        rendered,
        "the canonical shape is a render fixed point"
    );
    assert_eq!(
        reparsed.comments[0].body, "```yaml\nkey: value\n```",
        "the fence survives verbatim"
    );
}

#[test]
fn a_comment_body_carrying_a_yaml_fence_lands_on_the_write_path() {
    // The issue path's end-to-end twin of the doc path's accepted fence
    // body: the add accepts the body, and the write's render gate must not
    // refuse the tool's own canonical output.
    let vault = temp_vault("yaml-fence-comment");
    let created = create_issue(&vault, "Yaml fence comment", Some("Body.")).expect("create");
    let mut issue = read_issue(&vault, &created.id).expect("read");
    issue
        .add_comment(
            "```yaml\nkey: value\n```",
            "tester",
            "2026-09-23T00:00:00Z",
            None,
        )
        .expect("the add accepts a fence body");
    write_issue(&vault, &issue).expect("the write must land");

    let reread = read_issue(&vault, &issue.id).expect("the tool's own output re-reads");
    assert_eq!(reread.comments.len(), 1);
    assert_eq!(reread.comments[0].body, "```yaml\nkey: value\n```");
    let stable = fs::read_to_string(find_issue_path(&vault, &issue.id).unwrap()).unwrap();
    write_issue(&vault, &reread).expect("a later write keeps working");
    assert_eq!(
        fs::read_to_string(find_issue_path(&vault, &issue.id).unwrap()).unwrap(),
        stable,
        "the canonical shape round-trips byte-stably"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_legacy_yaml_block_surrounded_by_strays_is_still_refused_loudly() {
    // The retired fenced-block shape keeps its scan: content the reader
    // does not consume has no render slot, so the parse must still refuse
    // it rather than skip the check for every section carrying a fence.
    let prefix = "---\nid: NASK-zz83\ntitle: Legacy yaml strays\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels:\n- \"bug\"\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n---\n\n## Description\n\nBody.\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n";
    let block = "## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"tester\"\n  at: \"2026-09-23T00:00:00Z\"\n  body: \"hi\"\n```\n";
    let cases = [
        (
            "prose before the fence",
            block.replace(
                "## Comments\n\n",
                "## Comments\n\nA note before the fence.\n\n",
            ),
        ),
        (
            "prose after the block",
            format!("{block}\nProse after the block.\n"),
        ),
        ("second fence", format!("{block}\n```\nsecond fence\n```\n")),
    ];
    for (name, section) in cases {
        let err = parse_issue("issues/NASK-zz83.md", &format!("{prefix}{section}"))
            .expect_err("stray legacy content is refused");
        assert!(
            matches!(err, IssueError::Parse(_)),
            "{name}: the refusal is a loud parse error: {err:?}"
        );
        let message = err.to_string();
        assert!(
            message.contains("accepts only its comment elements")
                && message.contains("legacy yaml block"),
            "{name}: the refusal names the rule: {message}"
        );
    }
}

// ---------------------------------------------------------------------------
// Tail completeness: every line of the managed tail must be read by a
// region of the model — the History slice, the comments span, a managed
// fold's own wrapper, or blank separation. A comment body line that the
// heading model reads as a level-2 managed-titled heading ends the
// `## Comments` section there, and a region between the two sections is
// read by nothing: both have no render slot, so the next write would drop
// them in silence. Loud parse errors instead.
// ---------------------------------------------------------------------------

/// The canonical folded tail around a hand-written comment thread, with
/// `body` substituted into the first comment.
fn folded_thread_fixture(body: &str) -> String {
    format!(
        "## Description\n\nBody.\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n</details>\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n### comment-c1\n\ntester <t@example.com>, 2026-09-23T00:00:00Z\n\n{body}\n\n</details>"
    )
}

#[test]
fn a_managed_heading_line_in_a_comment_body_is_refused_loudly() {
    // The four managed titles all end the section when they appear at
    // level 2 inside a body; the lines behind them are read by no region,
    // so the parse must refuse rather than truncate silently.
    for title in ["History", "Comments", "Related", "Subtasks"] {
        let vault = temp_vault(&format!("managed-body-heading-{}", title.to_lowercase()));
        let body = format!("before\n\n## {title}\n\nafter");
        let rest = folded_thread_fixture(&body);
        let path = write_handwritten_issue(
            &vault,
            "NASK-mh01",
            &format!("managed-body-heading-{}", title.to_lowercase()),
            &rest,
        );
        let before = fs::read(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let err = read_issue(&vault, "NASK-mh01").expect_err(
            "a managed-section heading inside a comment body must be refused, never \
             silently truncate the thread",
        );
        let message = err.to_string();
        assert!(
            matches!(err, IssueError::Parse(_))
                && message.contains(&format!("## {title}"))
                && message.contains("comment body"),
            "{title}: the refusal names the body-carried heading: {message}"
        );
        // And the same bytes parse as an invalid document through the
        // direct seam, leaving the file untouched.
        let direct = parse_issue(&path.display().to_string(), &text)
            .expect_err("the direct seam refuses too");
        assert!(matches!(direct, IssueError::Parse(_)), "{title}: {direct}");
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "{title}: zero bytes written"
        );
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[test]
fn content_between_history_and_comments_is_refused_loudly() {
    // A stray section between the two managed sections is read by neither
    // region of the tail; the next render would drop it. Loud refusal.
    let vault = temp_vault("tail-interior-orphan");
    let rest = "## Description\n\nBody.\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n## Orphan\n\nprose no region reads\n\n## Comments\n\n### comment-c1\n\ntester <t@example.com>, 2026-09-23T00:00:00Z\n\nhi\n";
    let path = write_handwritten_issue(&vault, "NASK-oi01", "tail-interior-orphan", rest);
    let before = fs::read(&path).unwrap();
    let err = read_issue(&vault, "NASK-oi01").expect_err(
        "content inside the managed tail that neither section consumes must be \
         refused, never dropped by the next write",
    );
    let message = err.to_string();
    assert!(
        matches!(err, IssueError::Parse(_)) && message.contains("## Orphan"),
        "the refusal names the orphaned section: {message}"
    );
    assert_eq!(fs::read(&path).unwrap(), before, "zero bytes written");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_folded_thread_with_a_heading_body_round_trips_byte_stably() {
    // The acceptance shape: a level-2 heading line in a comment body is
    // legal content (an arbitrary title never terminates the section), a
    // reply after it stays attached, the render is a fixed point, and the
    // next write keeps working.
    let vault = temp_vault("folded-heading-body");
    let rest = "## Description\n\nBody.\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n</details>\n\n<details>\n<summary>Comments (2 entries) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n### comment-c1\n\ntester <t@example.com>, 2026-09-23T00:00:00Z\n\nintro\n\n## Routing: (a)\n\noutro\n\n#### comment-c1-r1\n\ntester <t@example.com>, 2026-09-23T00:00:01Z\n\nanswer\n\n</details>";
    let path = write_handwritten_issue(&vault, "NASK-hb01", "folded-heading-body", rest);
    let text = fs::read_to_string(&path).unwrap();

    let issue = parse_issue(&path.display().to_string(), &text).expect("the shape parses");
    assert_eq!(issue.comments.len(), 1, "{issue:?}");
    assert_eq!(
        issue.comments[0].body, "intro\n\n## Routing: (a)\n\noutro",
        "the heading line is body content: {issue:?}"
    );
    assert_eq!(issue.comments[0].replies.len(), 1, "{issue:?}");
    // The canonical render (the hand-written fixture's frontmatter
    // canonicalizes once) is a fixed point.
    let rendered = render_issue(&issue);
    let reparsed =
        parse_issue(&path.display().to_string(), &rendered).expect("the render reparses");
    assert_eq!(
        render_issue(&reparsed),
        rendered,
        "a canonical folded thread is a render fixed point"
    );

    // The next write lands and the thread survives intact.
    let mut next = read_issue(&vault, "NASK-hb01").expect("read");
    next.add_comment("later", "tester", "2026-09-23T00:00:02Z", None)
        .expect("add");
    write_issue(&vault, &next).expect("write must land");
    let reread = read_issue(&vault, "NASK-hb01").expect("re-read");
    assert_eq!(reread.comments.len(), 2);
    assert_eq!(
        reread.comments[0].body, "intro\n\n## Routing: (a)\n\noutro",
        "the heading body survives the write: {reread:?}"
    );
    assert_eq!(reread.comments[0].replies.len(), 1);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The write pipeline's fixed point: a tool-written file (no preamble,
// canonical managed tail) is byte-identical through parse → render, and a
// write of the re-parsed issue leaves the file untouched.
// ---------------------------------------------------------------------------

#[test]
fn a_canonical_issue_round_trips_byte_stably() {
    let vault = temp_vault("canonical-byte-stable");
    let created =
        create_issue(&vault, "Byte stable", Some("Body text.")).expect("create should succeed");
    let path = find_issue_path(&vault, &created.id).expect("issue path");
    let bytes = fs::read_to_string(&path).unwrap();

    let parsed = parse_issue(&path.display().to_string(), &bytes).expect("parse should succeed");
    assert_eq!(
        render_issue(&parsed),
        bytes,
        "a canonical file is a render fixed point"
    );
    write_issue(&vault, &parsed).expect("write should succeed");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        bytes,
        "writing the re-parsed issue is a no-op"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The title-update write path: History safety + atomicity. The fixture's
// `title:` is a double-quoted scalar with `\n` escapes, so the parsed value
// carries real breaks; a retitle must either persist a valid single-line
// `title: … -> …` entry, or refuse with zero bytes written — never land
// unparseable bytes.
// ---------------------------------------------------------------------------

const MULTILINE_TITLE_FIXTURE: &str = "---\nid: \"NASK-ml01\"\ntitle: \"[A]\\n[B]\\n[C]\"\ntype: \"task\"\nstatus: \"open\"\npriority: \"PriorityUnassigned\"\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\nupdated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nBody.\n\n## History\n\n- 2026-08-01T10:00:00Z created\n";

#[test]
fn title_update_on_a_multiline_title_is_history_safe_and_atomic() {
    let vault = temp_vault("title-multiline-safe");
    let path = vault.issues_dir().join("open").join("NASK-ml01.md");
    fs::create_dir_all(path.parent().expect("fixture path has a parent")).unwrap();
    fs::write(&path, MULTILINE_TITLE_FIXTURE).unwrap();
    let before = nask_core::edit_batch::version_for(&fs::read_to_string(&path).unwrap());

    let mut issue = read_issue(&vault, "NASK-ml01").expect("the fixture parses");
    assert_eq!(
        issue.title, "[A]\n[B]\n[C]",
        "the parsed title carries the breaks"
    );
    let token = issue.version();
    match retitle_issue_checked(
        &vault,
        &mut issue,
        "Single Line Title",
        "2026-08-01T12:00:00Z",
        &token,
    ) {
        Ok(_) => {
            // Success path: the persisted file stays readable and the new
            // entry is one physical `- ` line with the breaks escaped.
            let after = read_issue(&vault, "NASK-ml01").expect(
                "a successful write must stay readable — the defect wrote unparseable bytes \
                 and reported applied:false afterwards",
            );
            let entry = after.history.last().expect("the retitle recorded an entry");
            assert_eq!(
                entry, "2026-08-01T12:00:00Z title: [A]\\n[B]\\n[C] -> Single Line Title",
                "the entry escapes the old title's breaks"
            );
            assert!(!entry.contains('\n'), "one physical line: {entry:?}");
            let persisted = find_issue_path(&vault, "NASK-ml01").expect("the persisted path");
            let text = fs::read_to_string(&persisted).unwrap();
            assert!(
                text.lines().any(|line| line
                    == "- 2026-08-01T12:00:00Z title: [A]\\n[B]\\n[C] -> Single Line Title"),
                "the entry is a single `- ` line in the file:\n{text}"
            );
        }
        Err(error) => {
            // Failure path: zero bytes — byte-identical file.
            assert_eq!(
                nask_core::edit_batch::version_for(&fs::read_to_string(&path).unwrap()),
                before,
                "a refusal must leave the file byte-identical: {error}"
            );
        }
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_render_the_parser_refuses_never_lands_bytes() {
    // Atomicity probe: a rendered History entry carrying a raw break must
    // be refused BEFORE any byte is written, so `applied: false` means
    // zero bytes on disk.
    let vault = temp_vault("refused-render-atomic");
    let mut issue = create_issue(&vault, "Atomic probe", Some("Body.")).expect("create");
    let path = find_issue_path(&vault, &issue.id).expect("issue path");
    let before = nask_core::edit_batch::version_for(&fs::read_to_string(&path).unwrap());
    let token = issue.version();
    // Forced failure injection: a producer bug lands a break inside the
    // rendered entry.
    issue
        .history
        .push("2026-08-01T12:00:00Z title: [A]\n[B] -> C".to_string());

    let error = write_issue_checked(&vault, &issue, &token)
        .expect_err("a render the parser refuses must be refused before the write");
    assert!(matches!(error, IssueError::Parse(_)), "{error:?}");
    assert_eq!(
        nask_core::edit_batch::version_for(&fs::read_to_string(&path).unwrap()),
        before,
        "a refusal must write zero bytes"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// A BARE Comments section — the steady state for hazard bodies (a literal
// `</details>` line, an unpaired fence, or an unbalanced details block in a
// verbatim body keeps the render-time wrapper scan from folding) — still
// carries legal level-1/2 heading lines in its bodies. The managed tail end
// must come from the shared v2 span (`comment::comments_span` on the logical
// body), not the heading-tree range a body heading line truncates; otherwise
// the tool's own write refuses its own next write with zero bytes.
// ---------------------------------------------------------------------------

#[test]
fn a_bare_comments_section_with_a_heading_body_accepts_the_next_write() {
    let vault = temp_vault("bare-two-write");
    let issue = create_issue(&vault, "Bare two-write", Some("Body.")).expect("create");
    let path = find_issue_path(&vault, &issue.id).expect("issue path");

    // Write 1 — the hazard body; the section stays bare.
    let mut first = read_issue(&vault, &issue.id).expect("read");
    first
        .add_comment(
            "before\n\n</details>\n\nafter",
            "tester",
            "2026-10-11T00:00:00Z",
            None,
        )
        .expect("add c1");
    write_issue(&vault, &first).expect("write 1");
    let after_first = fs::read_to_string(&path).unwrap();
    assert!(
        !after_first.contains("<summary>Comments"),
        "the section stays bare — no wrapper the scanner cannot close: {after_first}"
    );

    // Write 2 — a body carrying a legal level-2 heading line.
    let mut second = read_issue(&vault, &issue.id).expect("the tool's own output re-reads");
    second
        .add_comment(
            "## Routing: (a)\n\nprose",
            "tester",
            "2026-10-11T00:00:01Z",
            None,
        )
        .expect("add c2");
    write_issue(&vault, &second).expect("write 2 must land");

    // Bodies read back verbatim, the section stays bare, and the next
    // write keeps working with a byte-stable canonical render.
    let reread = read_issue(&vault, &issue.id).expect("re-read");
    assert_eq!(reread.comments.len(), 2);
    assert_eq!(reread.comments[0].body, "before\n\n</details>\n\nafter");
    assert_eq!(reread.comments[1].body, "## Routing: (a)\n\nprose");
    let stable = fs::read_to_string(&path).unwrap();
    assert!(
        !stable.contains("<summary>Comments"),
        "still bare after the second write: {stable}"
    );
    write_issue(&vault, &reread).expect("write 3 keeps working");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        stable,
        "the canonical shape round-trips byte-stably"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_v1_folded_file_with_hazard_bodies_converts_on_the_canonical_write() {
    // A v1 folded Comments block whose
    // decoded bodies carry a literal `</details>` and a level-2 heading
    // line. The decode yields a bare v2 section, and the conversion write
    // must land rather than refusing on the truncated tree range.
    let vault = temp_vault("v1-conversion");
    let rest = "## Description\n\nBody.\n\n<details>\n<summary>History (1 entry) — auto-generated; use nask history tools, do not edit manually</summary>\n\n## History\n\n- 2026-09-23T00:00:00Z created\n\n</details>\n\n<details>\n<summary>Comments (1 entry) — auto-generated; use nask comment tools, do not edit manually</summary>\n\n## Comments\n\n```yaml\n- id: \"c1\"\n  author: \"tester <tester@example.com>\"\n  at: \"2026-09-23T00:00:00Z\"\n  body: \"before\\n\\n</details>\\n\\nafter\\n\\n## Routing: (a) + one exception\\n\\nprose\"\n```\n\n</details>\n";
    let path = write_handwritten_issue(&vault, "NASK-zz88", "v1-hazard-bodies", rest);
    let text = fs::read_to_string(&path).unwrap();

    let mut issue = parse_issue(&path.display().to_string(), &text).expect("the v1 shape parses");
    assert_eq!(issue.comments.len(), 1);
    assert_eq!(
        issue.comments[0].body,
        "before\n\n</details>\n\nafter\n\n## Routing: (a) + one exception\n\nprose",
        "the legacy yaml body decodes with real newlines"
    );

    // The conversion write must land and normalise the section to v2.
    issue
        .add_comment("second", "tester", "2026-10-11T00:00:02Z", None)
        .expect("add");
    write_issue(&vault, &issue).expect("the conversion write must land");

    let converted = fs::read_to_string(&path).unwrap();
    assert!(
        converted.contains("### comment-c1"),
        "converted to the v2 element form: {converted}"
    );
    let reread = read_issue(&vault, &issue.id).expect("re-read");
    assert_eq!(reread.comments.len(), 2);
    assert_eq!(
        reread.comments[0].body,
        "before\n\n</details>\n\nafter\n\n## Routing: (a) + one exception\n\nprose"
    );
    assert_eq!(reread.comments[1].body, "second");

    // The converted file keeps accepting writes.
    let mut next = reread;
    next.add_comment("third", "tester", "2026-10-11T00:00:03Z", None)
        .expect("add");
    write_issue(&vault, &next).expect("a later write keeps working");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// retired archive keys fail BEFORE any issue write
// ---------------------------------------------------------------------------

/// With a retired archive key set, every compacting write must fail
/// before it touches the tree: the markdown stays byte-identical, no
/// status move happens, and no archive record is written.
#[test]
fn retired_archive_key_fails_issue_writes_before_any_byte() {
    let vault = temp_vault("retired-preflight");
    let issue = create_issue(&vault, "Preflight", Some("body")).unwrap();
    let path = find_issue_path(&vault, &issue.id).unwrap();
    let before = fs::read_to_string(&path).unwrap();
    // A retired key makes every archive-config load fatal. Appending the
    // block is safe: `Vault::init`'s minimal config has no `archive:` key.
    let config_path = vault.root.join(".nask").join("nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}archive:\n  hard_limit: 1000\n"),
    )
    .unwrap();

    // 1. A plain update (priority) is refused and changes no byte.
    let mut updated = read_issue(&vault, &issue.id).unwrap();
    let token = updated.version();
    updated.priority = Priority::High;
    let err = write_issue_checked(&vault, &updated, &token)
        .expect_err("a retired archive key must refuse a compacting update");
    assert!(
        err.to_string().contains("archive.hard_limit is retired"),
        "the error carries the retirement route: {err}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a refused update must leave the markdown byte-identical"
    );

    // 2. A close is refused before the move: the live file stays put and
    //    no archive record appears.
    let mut closing = read_issue(&vault, &issue.id).unwrap();
    let token = closing.version();
    closing
        .close("done", "2026-08-04T12:00:00Z", false)
        .unwrap();
    let err = write_issue_checked(&vault, &closing, &token)
        .expect_err("a retired archive key must refuse a close");
    assert!(
        err.to_string().contains("archive.hard_limit is retired"),
        "{err}"
    );
    assert!(
        path.is_file(),
        "a refused close must not move the file: {path:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a refused close must leave the open markdown byte-identical"
    );
    let archived = vault
        .issues_dir()
        .join("closed")
        .join(format!("{}-{}.md", issue.id, issue.slug));
    assert!(!archived.exists(), "no closed markdown may be written");
    let log = nask_core::archive::closed_archive_path(&vault);
    assert!(
        !log.exists() || fs::read_to_string(&log).unwrap().trim().is_empty(),
        "a refused close must write no archive record"
    );

    // 3. A comment on the live issue is refused and changes no byte.
    let mut commenting = read_issue(&vault, &issue.id).unwrap();
    let token = commenting.version();
    commenting
        .add_comment("hello", "tester", "2026-08-04T12:30:00Z", None)
        .unwrap();
    let err = write_issue_checked(&vault, &commenting, &token)
        .expect_err("a retired archive key must refuse a comment write");
    assert!(
        err.to_string().contains("archive.hard_limit is retired"),
        "{err}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "a refused comment must leave the markdown byte-identical"
    );

    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The doctor repairs refuse an occupied destination, compare the complete
// re-derived path, and converge to a fixpoint
// ---------------------------------------------------------------------------

/// The minimum a legacy id-only issue file carries: enough frontmatter for
/// `slug_migration_candidates` (id, title, status) plus a body.
fn legacy_stem_text(id: &str, title: &str) -> String {
    format!(
        "---\nid: \"{id}\"\ntitle: \"{title}\"\ntype: \"task\"\nstatus: \"open\"\n\
         priority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\n\
         updated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody {title}\n"
    )
}

/// The repair area under test in the occupancy matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RepairArea {
    Layout,
    Slugs,
}

impl RepairArea {
    const ALL: [Self; 2] = [Self::Layout, Self::Slugs];

    const fn label(self) -> &'static str {
        match self {
            Self::Layout => "layout",
            Self::Slugs => "slugs",
        }
    }

    fn run(self, vault: &Vault) -> Result<nask_core::issue::RepairOutcome, IssueError> {
        match self {
            Self::Layout => nask_core::issue::fix_layout(vault),
            Self::Slugs => nask_core::issue::fix_slug_migration(vault),
        }
    }
}

/// Set one file's mtime to a fixed base plus `offset_secs` (negative
/// offsets go before the epoch-less base).
fn set_mtime(path: &std::path::Path, offset_secs: i64) {
    use std::time::{Duration, SystemTime};
    let base = SystemTime::UNIX_EPOCH + Duration::from_hours(500_000);
    let stamp = if offset_secs >= 0 {
        base + Duration::from_secs(offset_secs.unsigned_abs())
    } else {
        base - Duration::from_secs(offset_secs.unsigned_abs())
    };
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_times(fs::FileTimes::new().set_accessed(stamp).set_modified(stamp))
        .unwrap();
}

/// Copy `from`'s mtime onto `to` — the "equal timestamp" cell of the
/// matrix (the refusal must not depend on it).
fn copy_mtime(from: &std::path::Path, to: &std::path::Path) {
    let mtime = fs::metadata(from).unwrap().modified().unwrap();
    let file = fs::OpenOptions::new().write(true).open(to).unwrap();
    file.set_times(fs::FileTimes::new().set_modified(mtime))
        .unwrap();
}

/// One occupancy case: build a vault holding the repair's source and an
/// occupant at its canonical destination of the named `kind`, plus the
/// occupant's bytes for the regular-file kinds.
fn occupancy_case(area: RepairArea, kind: &str) -> (Vault, std::path::PathBuf, std::path::PathBuf) {
    let vault = temp_vault(&format!("occupancy-{}-{kind}", area.label()));
    let (source, destination, other_bytes) = match area {
        RepairArea::Layout => {
            // Misplaced: frontmatter `open`, hand-placed in `closed/`, so
            // the canonical destination is `issues/open/<ID>.md`.
            let closed = vault.issues_dir().join("closed");
            fs::create_dir_all(&closed).unwrap();
            let source = closed.join("NASK-ca5e01.md");
            fs::write(
                &source,
                render_issue(&fixture_issue("NASK-ca5e01", IssueStatus::Open)),
            )
            .unwrap();
            let mut other = fixture_issue("NASK-ca5e01", IssueStatus::Open);
            other.title = "The occupant".to_string();
            (
                source,
                vault.issues_dir().join("open").join("NASK-ca5e01.md"),
                render_issue(&other).into_bytes(),
            )
        }
        RepairArea::Slugs => {
            // Legacy id-only stem: `slug_migration_candidates` targets
            // `issues/open/<ID>-first-probe.md`.
            let open = vault.issues_dir().join("open");
            fs::create_dir_all(&open).unwrap();
            let source = open.join("NASK-a1b2c3.md");
            fs::write(&source, legacy_stem_text("NASK-a1b2c3", "First probe")).unwrap();
            (
                source,
                open.join("NASK-a1b2c3-first-probe.md"),
                legacy_stem_text("NASK-a1b2c3", "The occupant").into_bytes(),
            )
        }
    };
    fs::create_dir_all(destination.parent().unwrap()).unwrap();
    match kind {
        "dangling_symlink" => {
            std::os::unix::fs::symlink("no-such-target", &destination).unwrap();
        }
        "directory" => {
            fs::create_dir(&destination).unwrap();
        }
        "hardlink" => {
            fs::hard_link(&source, &destination).unwrap();
        }
        "identical_bytes_equal_mtime" => {
            fs::copy(&source, &destination).unwrap();
            copy_mtime(&source, &destination);
        }
        "different_bytes_newer_mtime" => {
            fs::write(&destination, &other_bytes).unwrap();
            set_mtime(&destination, 3_600);
        }
        "different_bytes_older_mtime" => {
            fs::write(&destination, &other_bytes).unwrap();
            set_mtime(&destination, -3_600);
        }
        "different_bytes_equal_mtime" => {
            fs::write(&destination, &other_bytes).unwrap();
            copy_mtime(&source, &destination);
        }
        other => panic!("unknown occupancy kind {other:?}"),
    }
    (vault, source, destination)
}

/// D11 — the occupancy matrix: every occupant kind refuses, path-exact,
/// with no mtime and no byte rule. A dangling symlink counts as occupied
/// (`symlink_metadata`), where `Path::exists()` would report it absent.
#[test]
fn d11_occupancy_matrix_refuses_every_occupant_kind() {
    for area in RepairArea::ALL {
        for kind in [
            "dangling_symlink",
            "directory",
            "hardlink",
            "identical_bytes_equal_mtime",
            "different_bytes_newer_mtime",
            "different_bytes_older_mtime",
            "different_bytes_equal_mtime",
        ] {
            let (vault, source, destination) = occupancy_case(area, kind);
            let source_bytes = fs::read(&source).unwrap();
            let occupant_bytes = if matches!(kind, "dangling_symlink" | "directory") {
                None
            } else if matches!(kind, "hardlink" | "identical_bytes_equal_mtime") {
                Some(source_bytes.clone())
            } else {
                Some(fs::read(&destination).unwrap())
            };
            let occupant_type = fs::symlink_metadata(&destination).unwrap().file_type();

            let outcome = area.run(&vault).unwrap_or_else(|error| {
                panic!("{} / {kind}: the repair runs: {error}", area.label())
            });
            assert!(
                outcome.moved.is_empty(),
                "{} / {kind}: an occupied destination moves nothing, got {:?}",
                area.label(),
                outcome.moved
            );
            assert_eq!(
                outcome.refused,
                vec![(source.clone(), destination.clone())],
                "{} / {kind}: the refusal names the source and the destination",
                area.label()
            );
            assert_eq!(
                fs::read(&source).unwrap(),
                source_bytes,
                "{} / {kind}: the source survives byte-identical",
                area.label()
            );
            let after_type = fs::symlink_metadata(&destination).unwrap().file_type();
            assert_eq!(
                after_type,
                occupant_type,
                "{} / {kind}: the occupant keeps its file type",
                area.label()
            );
            if let Some(expected) = occupant_bytes {
                assert_eq!(
                    fs::read(&destination).unwrap(),
                    expected,
                    "{} / {kind}: the occupant's bytes are untouched",
                    area.label()
                );
            }
            // A second run is identical: the refusal is idempotent, never a
            // partial repair.
            let again = area.run(&vault).unwrap();
            assert_eq!(
                again,
                outcome,
                "{} / {kind}: a second refusal is identical",
                area.label()
            );
            fs::remove_dir_all(&vault.root).ok();
        }
    }
}

/// D10 — a destination whose slug changes after planning while the
/// directory does not (a title change inside one status directory): the
/// guard defers the stale plan and the next pass lands the fresh
/// destination.
#[test]
fn d10_slug_migration_defers_when_the_title_changes_after_planning() {
    let vault = temp_vault("d10-slug");
    let open = vault.issues_dir().join("open");
    fs::create_dir_all(&open).unwrap();
    let source = open.join("NASK-a1b2c3.md");
    fs::write(&source, legacy_stem_text("NASK-a1b2c3", "First probe")).unwrap();

    let stale = open.join("NASK-a1b2c3-first-probe.md");
    let fresh = open.join("NASK-a1b2c3-second-probe.md");
    let passes = std::cell::Cell::new(0usize);
    let rewrites = std::cell::Cell::new(0usize);
    let outcome = nask_core::issue::fix_slug_migration_with_hooks_for_test(
        &vault,
        &nask_core::issue::RepairHooks {
            after_plan: &|_pass| {
                passes.set(passes.get() + 1);
                if rewrites.get() == 0 {
                    rewrites.set(1);
                    // The title lands AFTER the plan derived the destination:
                    // the planned `<ID>-first-probe.md` is now stale while the
                    // directory is unchanged.
                    fs::write(&source, legacy_stem_text("NASK-a1b2c3", "Second probe")).unwrap();
                }
            },
            after_pass: &|_pass| {},
        },
    )
    .unwrap();

    assert_eq!(
        outcome.moved,
        vec![(source.clone(), fresh.clone())],
        "the deferral lands the fresh destination on the next pass"
    );
    assert_eq!(outcome.refused, vec![]);
    assert!(
        !stale.exists(),
        "the stale planned destination is never written"
    );
    assert!(fresh.is_file());
    assert!(!source.exists());
    assert!(
        passes.get() >= 2,
        "the stale plan costs one deferral pass: {}",
        passes.get()
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D10 (layout variant) — a status change after planning moves the
/// destination's directory: the guard re-derives the whole path under the
/// holds and defers the stale one.
#[test]
fn d10_layout_defers_when_the_status_changes_after_planning() {
    let vault = temp_vault("d10-layout");
    fs::create_dir_all(vault.issues_dir()).unwrap();
    let source = vault.issues_dir().join("NASK-5a7a01.md");
    fs::write(
        &source,
        render_issue(&fixture_issue("NASK-5a7a01", IssueStatus::Blocked)),
    )
    .unwrap();
    let stale = vault.issues_dir().join("blocked").join("NASK-5a7a01.md");
    let fresh = vault.issues_dir().join("open").join("NASK-5a7a01.md");

    let rewrites = std::cell::Cell::new(0usize);
    let passes = std::cell::Cell::new(0usize);
    let outcome = nask_core::issue::fix_layout_with_hooks_for_test(
        &vault,
        &nask_core::issue::RepairHooks {
            after_plan: &|_pass| {
                passes.set(passes.get() + 1);
                if rewrites.get() == 0 {
                    rewrites.set(1);
                    // The writer moves the issue to `open` between the plan
                    // and the rename.
                    fs::write(
                        &source,
                        render_issue(&fixture_issue("NASK-5a7a01", IssueStatus::Open)),
                    )
                    .unwrap();
                }
            },
            after_pass: &|_pass| {},
        },
    )
    .unwrap();

    assert_eq!(outcome.moved, vec![(source, fresh.clone())]);
    assert!(
        !stale.exists(),
        "the stale status destination is never written"
    );
    assert!(fresh.is_file());
    assert!(passes.get() >= 2, "one deferral pass: {}", passes.get());
    fs::remove_dir_all(&vault.root).ok();
}

/// A source that vanishes between the plan and the move defers silently
/// (it is not an error, and nothing is created in its place).
#[test]
fn layout_fix_defers_a_source_that_vanished_after_planning() {
    let vault = temp_vault("vanish");
    fs::create_dir_all(vault.issues_dir()).unwrap();
    let source = vault.issues_dir().join("NASK-9a11e1.md");
    fs::write(
        &source,
        render_issue(&fixture_issue("NASK-9a11e1", IssueStatus::Open)),
    )
    .unwrap();
    let removed = std::cell::Cell::new(false);
    let outcome = nask_core::issue::fix_layout_with_hooks_for_test(
        &vault,
        &nask_core::issue::RepairHooks {
            after_plan: &|_pass| {
                if !removed.get() {
                    removed.set(true);
                    fs::remove_file(&source).unwrap();
                }
            },
            after_pass: &|_pass| {},
        },
    )
    .unwrap();
    assert_eq!(outcome.moved, vec![]);
    assert_eq!(outcome.refused, vec![]);
    assert!(
        !vault
            .issues_dir()
            .join("open")
            .join("NASK-9a11e1.md")
            .exists()
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// D12 — the `a → b, b → c` chain converges to `c` in either traversal
/// order: the scan-order-independent fixpoint, not a single pass.
#[test]
fn d12_layout_chain_converges_in_either_scan_order() {
    // Order 1: the pair whose destination is still occupied is scanned
    // first (`issues/blocked` sorts before `issues/closed`), so the chain
    // only lands on the second pass.
    let vault = temp_vault("d12-chain-opposing");
    let blocked = vault.issues_dir().join("blocked");
    let closed = vault.issues_dir().join("closed");
    let deferred = vault.issues_dir().join("deferred");
    for dir in [&blocked, &closed, &deferred] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(
        blocked.join("NASK-cha1n1.md"),
        render_issue(&fixture_issue("NASK-cha1n1", IssueStatus::Closed)),
    )
    .unwrap();
    fs::write(
        closed.join("NASK-cha1n1.md"),
        render_issue(&fixture_issue("NASK-cha1n1", IssueStatus::Deferred)),
    )
    .unwrap();
    let outcome = nask_core::issue::fix_layout(&vault).unwrap();
    assert_eq!(outcome.refused, vec![], "the chain is not a refusal");
    assert_eq!(outcome.moved.len(), 2, "both links of the chain move");
    assert!(
        !blocked.join("NASK-cha1n1.md").exists(),
        "the misplaced head of the chain left its directory"
    );
    assert!(
        closed.join("NASK-cha1n1.md").is_file(),
        "the head landed at b once b was freed"
    );
    assert!(
        deferred.join("NASK-cha1n1.md").is_file(),
        "the tail landed at c"
    );
    assert_eq!(nask_core::issue::layout_findings(&vault).unwrap(), []);
    fs::remove_dir_all(&vault.root).ok();

    // Order 2: the pair whose destination is free is scanned first
    // (`issues/closed` sorts before `issues/deferred`), so the chain
    // lands in one pass — the same final state.
    let vault = temp_vault("d12-chain-aligned");
    let blocked = vault.issues_dir().join("blocked");
    let closed = vault.issues_dir().join("closed");
    let deferred = vault.issues_dir().join("deferred");
    for dir in [&blocked, &closed, &deferred] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(
        closed.join("NASK-cha1n2.md"),
        render_issue(&fixture_issue("NASK-cha1n2", IssueStatus::Blocked)),
    )
    .unwrap();
    fs::write(
        deferred.join("NASK-cha1n2.md"),
        render_issue(&fixture_issue("NASK-cha1n2", IssueStatus::Closed)),
    )
    .unwrap();
    let outcome = nask_core::issue::fix_layout(&vault).unwrap();
    assert_eq!(outcome.refused, vec![]);
    assert_eq!(outcome.moved.len(), 2);
    assert!(
        !deferred.join("NASK-cha1n2.md").exists(),
        "the misplaced tail of the chain left its directory"
    );
    assert!(
        closed.join("NASK-cha1n2.md").is_file(),
        "the tail landed at b"
    );
    assert!(
        blocked.join("NASK-cha1n2.md").is_file(),
        "the head landed at c"
    );
    assert_eq!(nask_core::issue::layout_findings(&vault).unwrap(), []);
    fs::remove_dir_all(&vault.root).ok();
}

/// D12 — the symmetric `a ↔ b` case never converges: both destinations
/// stay occupied and both residuals are refusals, not a chosen winner.
#[test]
fn d12_layout_symmetric_duplicates_never_converge() {
    let vault = temp_vault("d12-symmetric");
    let blocked = vault.issues_dir().join("blocked");
    let closed = vault.issues_dir().join("closed");
    fs::create_dir_all(&blocked).unwrap();
    fs::create_dir_all(&closed).unwrap();
    fs::write(
        blocked.join("NASK-5ymm01.md"),
        render_issue(&fixture_issue("NASK-5ymm01", IssueStatus::Closed)),
    )
    .unwrap();
    fs::write(
        closed.join("NASK-5ymm01.md"),
        render_issue(&fixture_issue("NASK-5ymm01", IssueStatus::Blocked)),
    )
    .unwrap();
    let outcome = nask_core::issue::fix_layout(&vault).unwrap();
    assert_eq!(outcome.moved, vec![]);
    assert_eq!(outcome.refused.len(), 2, "both directions stay refused");
    assert!(blocked.join("NASK-5ymm01.md").is_file());
    assert!(closed.join("NASK-5ymm01.md").is_file());
    assert_eq!(nask_core::issue::layout_findings(&vault).unwrap().len(), 2);
    fs::remove_dir_all(&vault.root).ok();
}

/// D13 — repeated deferral with no progress: a pass that moves nothing
/// ends the loop normally; a finding re-created after every pass exceeds
/// the bound and is a loud error, never a silent loop.
#[test]
fn d13_layout_bound_exhaustion_is_an_error() {
    let vault = temp_vault("d13-bound");
    let blocked = vault.issues_dir().join("blocked");
    let closed = vault.issues_dir().join("closed");
    fs::create_dir_all(&blocked).unwrap();
    fs::create_dir_all(&closed).unwrap();
    let misplaced = closed.join("NASK-b0und1.md");
    fs::write(
        &misplaced,
        render_issue(&fixture_issue("NASK-b0und1", IssueStatus::Blocked)),
    )
    .unwrap();

    // Re-create the finding after every pass: the misplaced set never
    // shrinks, which is exactly what the bound exists to catch.
    let error = nask_core::issue::fix_layout_with_hooks_for_test(
        &vault,
        &nask_core::issue::RepairHooks {
            after_plan: &|_pass| {},
            after_pass: &|_pass| {
                let landed = blocked.join("NASK-b0und1.md");
                if landed.is_file() {
                    fs::rename(&landed, &misplaced).unwrap();
                }
            },
        },
    )
    .expect_err("a re-created finding must exhaust the bound");
    assert!(
        matches!(error, IssueError::RepairNotConverging { .. }),
        "the bound is an observable repair error: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A vault whose finding set cannot shrink for an I/O reason is not a
/// bound problem: an unreadable source is skipped by the planner, so the
/// loop ends normally.
#[test]
fn d13_a_clean_vault_needs_no_pass() {
    let vault = temp_vault("d13-clean");
    let outcome = nask_core::issue::fix_layout(&vault).unwrap();
    assert_eq!(outcome.moved, vec![]);
    assert_eq!(outcome.refused, vec![]);
    fs::remove_dir_all(&vault.root).ok();
}

/// D14 — a genuine I/O failure after an earlier successful repair: the
/// repair aborts loudly and the earlier move stays landed.
#[test]
fn d14_layout_io_failure_after_a_successful_move_keeps_the_first_landed() {
    use std::os::unix::fs::PermissionsExt as _;
    let vault = temp_vault("d14-io");
    fs::create_dir_all(vault.issues_dir()).unwrap();
    let first = vault.issues_dir().join("NASK-i0f1a1.md");
    let second = vault.issues_dir().join("NASK-i0f1a2.md");
    fs::write(
        &first,
        render_issue(&fixture_issue("NASK-i0f1a1", IssueStatus::Open)),
    )
    .unwrap();
    fs::write(
        &second,
        render_issue(&fixture_issue("NASK-i0f1a2", IssueStatus::Deferred)),
    )
    .unwrap();
    let read_only = vault.issues_dir().join("deferred");
    fs::create_dir_all(&read_only).unwrap();
    let mut permissions = fs::metadata(&read_only).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&read_only, permissions).unwrap();

    let error =
        nask_core::issue::fix_layout(&vault).expect_err("the rename into a read-only dir fails");
    assert!(
        matches!(error, IssueError::Io(_)),
        "a genuine I/O failure: {error}"
    );
    assert!(
        vault
            .issues_dir()
            .join("open")
            .join("NASK-i0f1a1.md")
            .is_file(),
        "the earlier successful move stays landed"
    );
    assert!(
        second.is_file(),
        "the failed move leaves its source in place"
    );

    let mut permissions = fs::metadata(&read_only).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&read_only, permissions).unwrap();
    fs::remove_dir_all(&vault.root).ok();
}

/// D15 — a concurrent in-place `issue:<id>` write during the repair
/// loses no content, and a second run converges (the residual
/// interleaving's idempotence).
#[test]
fn d15_slug_migration_converges_after_a_concurrent_issue_write() {
    let vault = temp_vault("d15-writer");
    let open = vault.issues_dir().join("open");
    fs::create_dir_all(&open).unwrap();
    let source = open.join("NASK-a1b2c3.md");
    fs::write(&source, legacy_stem_text("NASK-a1b2c3", "First probe")).unwrap();
    let alpha = open.join("NASK-a1b2c3-first-probe.md");

    // The in-place `issue:<id>` writer lands after the repair's first pass
    // and retitles the file without renaming it: the landed stem keeps its
    // slug while the title moves on (the accepted interleaving).
    let writes = std::cell::Cell::new(0usize);
    let outcome = nask_core::issue::fix_slug_migration_with_hooks_for_test(
        &vault,
        &nask_core::issue::RepairHooks {
            after_plan: &|_pass| {},
            after_pass: &|_pass| {
                if writes.get() == 0 {
                    writes.set(1);
                    let mut issue = nask_core::issue::read_issue(&vault, "NASK-a1b2c3")
                        .expect("the landed issue reads back");
                    issue.title = "Second probe".to_string();
                    nask_core::issue::write_issue(&vault, &issue)
                        .expect("the in-place writer lands");
                }
            },
        },
    )
    .unwrap();
    assert_eq!(outcome.moved, vec![(source, alpha.clone())]);
    assert_eq!(outcome.refused, vec![]);
    assert!(
        alpha.is_file(),
        "the writer writes in place at the landed stem"
    );

    // No content loss: the writer's title survives and the body is intact.
    let landed = nask_core::issue::read_issue(&vault, "NASK-a1b2c3").unwrap();
    assert_eq!(landed.title, "Second probe");
    assert!(landed.body.contains("body First probe"));

    // A second run converges: nothing to move, nothing refused.
    let again = nask_core::issue::fix_slug_migration(&vault).unwrap();
    assert_eq!(again.moved, vec![]);
    assert_eq!(again.refused, vec![]);
    fs::remove_dir_all(&vault.root).ok();
}
