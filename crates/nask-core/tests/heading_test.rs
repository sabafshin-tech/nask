// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! TOC + numbered-heading tests: GFM anchors, the auto
//! `## Table of Contents` section, and decimal heading renumbering.
//! Pure functions in `nask_core::heading` plus the config-gated write
//! path in `doc.rs` and the strict-lint interplay.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::doc;
use nask_core::heading;
use nask_core::issue;
use nask_core::lint::{BlockParserMode, LintInput, MarkdownRules, lint_context, lint_file};
use nask_core::vault::Vault;

fn temp_vault(name: &str) -> std::path::PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-heading-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The number of `- <ts> ...` entries in the `## History` section.
fn history_entry_count(text: &str) -> usize {
    text.split("## History").nth(1).map_or(0, |section| {
        section.lines().filter(|l| l.starts_with("- ")).count()
    })
}

fn init_vault(name: &str) -> Vault {
    Vault::init(&temp_vault(name), "TEST").expect("init")
}

fn write_nask_yaml(vault: &Vault, extra: &str) {
    let text = format!(
        "version: \"1\"\nprefix: {}\nstatus_fsm: false\n{extra}",
        vault.prefix
    );
    fs::write(vault.root.join(".nask").join("nask.yaml"), text).unwrap();
}

// ---------------------------------------------------------------------------
// gfm_anchor
// ---------------------------------------------------------------------------

#[test]
fn gfm_anchor_basics() {
    assert_eq!(heading::gfm_anchor("My Heading"), "my-heading");
    assert_eq!(heading::gfm_anchor("Option 1: First"), "option-1-first");
    assert_eq!(heading::gfm_anchor("Foo & Bar (2026)"), "foo--bar-2026");
    assert_eq!(heading::gfm_anchor("It's #1!"), "its-1");
    assert_eq!(
        heading::gfm_anchor("Already-hyphenated_ok"),
        "already-hyphenated_ok"
    );
}

// ---------------------------------------------------------------------------
// toc_entries / render_toc
// ---------------------------------------------------------------------------

#[test]
fn toc_entries_skip_h1_and_the_toc_heading_itself() {
    let body = "# Title\n\n## Table of Contents\n\n- stale\n\n## Alpha\n\n### Sub\n\n## Beta\n";
    let entries = heading::toc_entries(body);
    let titles: Vec<&str> = entries.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["Alpha", "Sub", "Beta"]);
    assert_eq!(entries[0].level, 2);
    assert_eq!(entries[1].level, 3);
    assert_eq!(entries[1].anchor, "sub");
    assert_eq!(entries[2].anchor, "beta");
}

#[test]
fn toc_entries_omit_headings_inside_the_comments_span() {
    // The v2 comments span is a tool-owned thread: its element headings
    // and any heading lines inside comment bodies are not document
    // structure, so the TOC must not index them. The managed `##
    // Comments` heading itself stays a structural heading.
    let body = "## Summary\n\none\n\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-08-01T00:00:00Z\n\nintro\n\n## Body heading one\n\noutro\n\n#### comment-c1-r1\n\nB <b@example.com>, 2026-08-01T00:00:01Z\n\nreply\n";
    let entries = heading::toc_entries(body);
    let titles: Vec<&str> = entries.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["Summary", "Comments"], "{entries:?}");
    let rendered = heading::render_toc(body);
    assert_eq!(
        rendered, "## Table of Contents\n\n- [Summary](#summary)\n- [Comments](#comments)\n",
        "{rendered:?}"
    );
}

#[test]
fn toc_entries_dedupe_anchors() {
    let body = "# T\n\n## Notes\n\na\n\n## Notes\n\nb\n";
    let entries = heading::toc_entries(body);
    assert_eq!(entries[0].anchor, "notes");
    assert_eq!(entries[1].anchor, "notes-1");
}

#[test]
fn renumber_headings_leaves_the_comments_span_untouched() {
    // The comments span is a tool-owned thread, not outline structure: its
    // element headings and body headings must not be renumbered (numbering
    // them would corrupt the element sequence), and they must not advance
    // the outline counters seen by the sections around them.
    let body = "# T\n\n## Alpha\n\nalpha\n\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-08-01T00:00:00Z\n\nintro\n\n## Body heading one\n\noutro\n";
    let out = heading::renumber_headings(body);
    assert!(
        out.contains("### comment-c1"),
        "the element heading keeps its canonical text: {out}"
    );
    assert!(
        out.contains("\n## Body heading one\n"),
        "the body heading stays verbatim: {out}"
    );
    assert!(out.contains("## 1. Alpha"), "{out}");
    // Idempotent on the span content too.
    assert_eq!(heading::renumber_headings(&out), out, "{out}");
}

#[test]
fn render_toc_produces_nested_link_list() {
    let body = "# Title\n\n## Alpha\n\n### Sub\n\n## Beta\n";
    let rendered = heading::render_toc(body);
    let expected = "## Table of Contents\n\n- [Alpha](#alpha)\n  - [Sub](#sub)\n- [Beta](#beta)\n";
    assert_eq!(rendered, expected);
}

#[test]
fn render_toc_empty_without_level_two_headings() {
    let body = "# Title\n\njust prose\n";
    assert_eq!(heading::render_toc(body), "## Table of Contents\n");
}

// ---------------------------------------------------------------------------
// insert_toc
// ---------------------------------------------------------------------------

#[test]
fn insert_toc_inserts_before_first_level_two_heading() {
    let body = "# Title\n\nintro paragraph\n\n## Alpha\n\ncontent\n";
    let out = heading::insert_toc(body).expect("some");
    assert_eq!(
        out,
        "# Title\n\nintro paragraph\n\n## Table of Contents\n\n- [Alpha](#alpha)\n\n## Alpha\n\ncontent\n"
    );
}

#[test]
fn insert_toc_replaces_existing_section_in_place() {
    let body = "# Title\n\nintro\n\n## Table of Contents\n\n- [Old](#old)\n\n## Alpha\n\n### Sub\n\ncontent\n";
    let out = heading::insert_toc(body).expect("some");
    let expected = "# Title\n\nintro\n\n## Table of Contents\n\n- [Alpha](#alpha)\n  - [Sub](#sub)\n\n## Alpha\n\n### Sub\n\ncontent\n";
    assert_eq!(out, expected);
}

#[test]
fn insert_toc_is_a_noop_without_level_two_headings() {
    let body = "# Title\n\njust prose\n";
    assert!(heading::insert_toc(body).is_none());
    // No-op byte stability: the body passes through untouched.
    assert_eq!(heading::insert_toc(body), None);
}

#[test]
fn insert_toc_twice_is_byte_stable() {
    let body = "# Title\n\nintro\n\n## Alpha\n\ncontent\n";
    let once = heading::insert_toc(body).expect("some");
    let twice = heading::insert_toc(&once).expect("some");
    assert_eq!(once, twice);
}

// ---------------------------------------------------------------------------
// renumber_headings
// ---------------------------------------------------------------------------

#[test]
fn renumber_basic_hierarchy() {
    let body = "# T\n\n## A\n\n### A1\n\n### A2\n\n## B\n";
    assert_eq!(
        heading::renumber_headings(body),
        "# T\n\n## 1. A\n\n### 1.1. A1\n\n### 1.2. A2\n\n## 2. B\n"
    );
}

#[test]
fn renumber_is_idempotent_when_already_correct() {
    let body = "# T\n\n## 1. A\n\n### 1.1. A1\n\n### 1.2. A2\n\n## 2. B\n";
    assert_eq!(heading::renumber_headings(body), body);
}

#[test]
fn renumber_replaces_existing_numbers() {
    let body = "# T\n\n## 2. A\n\n### 3.1. B\n\n## 9. C\n";
    assert_eq!(
        heading::renumber_headings(body),
        "# T\n\n## 1. A\n\n### 1.1. B\n\n## 2. C\n"
    );
}

#[test]
fn renumber_keeps_h1_and_code_fences_untouched() {
    let body = "# Title\n\n```md\n## fake\n```\n\n## A\n";
    assert_eq!(
        heading::renumber_headings(body),
        "# Title\n\n```md\n## fake\n```\n\n## 1. A\n"
    );
}

#[test]
fn renumber_handles_level_skips() {
    // A level-4 heading after a level-2 heading: skipped levels count as
    // zero (deterministic and idempotent).
    let body = "# T\n\n## A\n\n#### Deep\n\n## B\n";
    assert_eq!(
        heading::renumber_headings(body),
        "# T\n\n## 1. A\n\n#### 1.0.1. Deep\n\n## 2. B\n"
    );
    let numbered = heading::renumber_headings(body);
    assert_eq!(heading::renumber_headings(&numbered), numbered);
}

#[test]
fn renumber_handles_inline_markup() {
    // Inline markup keeps its place after the inserted number. (A tight
    // `##A` is not an ATX heading in CommonMark — a paragraph — so
    // renumbering leaves it alone by construction.)
    let body = "# T\n\n## **Bold**\n\n## A\n";
    assert_eq!(
        heading::renumber_headings(body),
        "# T\n\n## 1. **Bold**\n\n## 2. A\n"
    );
}

// ---------------------------------------------------------------------------
// Write path (config-gated) + lint interplay
// ---------------------------------------------------------------------------

#[test]
fn toc_and_numbering_are_off_by_default() {
    let vault = init_vault("toc-off");
    let d = doc::create_doc(
        &vault,
        "doc",
        "Plain",
        Some("# Plain\n\n## Alpha\n\n### Sub\n\ncontent\n"),
    )
    .expect("create");
    let text = fs::read_to_string(&d.path).expect("read");
    assert!(!text.contains("Table of Contents"), "{text}");
    assert!(!text.contains("## 1. Alpha"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_applies_toc_and_numbering_when_enabled() {
    let vault = init_vault("toc-on");
    write_nask_yaml(
        &vault,
        "doc_sections:\n  doc:\n    toc: true\n    numbering: true\n",
    );
    let d = doc::create_doc(
        &vault,
        "doc",
        "Numbered",
        Some("# Numbered\n\n## Alpha\n\n### Sub\n\ncontent\n"),
    )
    .expect("create");
    let text = fs::read_to_string(&d.path).expect("read");
    assert!(text.contains("## Table of Contents"), "{text}");
    assert!(text.contains("- [1. Alpha](#1-alpha)"), "{text}");
    assert!(text.contains("## 1. Alpha"), "{text}");
    assert!(text.contains("### 1.1. Sub"), "{text}");
    // The TOC heading itself must not appear inside the list.
    assert!(!text.contains("- [Table of Contents]"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn second_write_is_a_stable_noop() {
    // Renumber + TOC refresh on an already-correct doc: the body stays
    // byte-identical and no new history entry is appended.
    let vault = init_vault("toc-stable");
    write_nask_yaml(
        &vault,
        "doc_sections:\n  doc:\n    toc: true\n    numbering: true\n",
    );
    let d = doc::create_doc(
        &vault,
        "doc",
        "Stable",
        Some("# Stable\n\n## Alpha\n\ncontent\n"),
    )
    .expect("create");
    let id = d.field_str("id").expect("id");
    let first = fs::read_to_string(&d.path).expect("read");
    let history_entries_before = history_entry_count(&first);
    // A no-op edit through the canonical write path: the stored body is
    // already in the canonical shape (numbered + TOC'd), so the write
    // must not append a history entry.
    let stored = nask_core::parse::Document::parse(&first).expect("parse");
    let _ = doc::write_doc_body(&vault, &id, &stored.body).expect("write");
    let second = fs::read_to_string(&d.path).expect("read");
    let history_entries_after = history_entry_count(&second);
    assert_eq!(
        history_entries_before, history_entries_after,
        "no history spam"
    );
    // Heading numbering and TOC unchanged.
    assert_eq!(
        second.matches("## 1. Alpha").count(),
        first.matches("## 1. Alpha").count()
    );
    assert_eq!(
        second.matches("Table of Contents").count(),
        first.matches("Table of Contents").count()
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn toc_section_does_not_trip_strict_sections_lint() {
    // The auto TOC section is tool-managed: with `strict: true` and `toc:
    // true` for the type, lint must not flag `## Table of Contents` as
    // an extra section (or as a duplicate heading).
    let vault = init_vault("toc-strict");
    write_nask_yaml(
        &vault,
        "conformance:\n  strict: true\ndoc_sections:\n  doc:\n    toc: true\n",
    );
    let d = doc::create_doc(
        &vault,
        "doc",
        "StrictToc",
        Some("# StrictToc\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [[strict-toc]]\n"),
    )
    .expect("create");
    // The auto TOC is present (the doc has level-2 headings) and lists
    // the declared sections.
    let text = fs::read_to_string(&d.path).expect("read");
    assert!(text.contains("## Table of Contents"), "{text}");
    let schema = nask_core::schema::builtin_schema();
    let rules = MarkdownRules::default();
    let (graph, machine, layout, issues, trashed, links) = lint_context(&vault).expect("ctx");
    let input = LintInput {
        vault: &vault,
        placement: nask_core::config::PlacementTable::load(&vault),
        register: nask_core::target::RegisterSnapshot::load(&vault),
        schema: &schema,
        conformance: &vault.conformance_config(),
        doc_sections: &vault.doc_sections_config().expect("doc sections config"),
        rules: &rules,
        graph: &graph,
        machine: machine.as_ref(),
        layout: &layout,
        issues: &issues,
        trashed: &trashed,
        links: &links,
        blocks_mode: BlockParserMode::Heuristic,
    };
    let report = lint_file(&input, &d.path).expect("lint");
    for finding in &report.findings {
        assert_ne!(
            finding.rule, "SECTIONS",
            "TOC must not trip strict SECTIONS: {finding:?}"
        );
        assert_ne!(finding.rule, "MD024", "{finding:?}");
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_write_path_is_untouched_by_doc_numbering() {
    // Numbering is doc-side (issue auto sections would break section
    // matching); a closed issue still compacts cleanly with a normal
    // history.
    let vault = init_vault("issue-untouched");
    let issue = issue::create_issue(&vault, "No renumber", None).expect("create");
    let mut issue = issue;
    issue
        .close("done", "2026-08-09T00:00:00Z", false)
        .expect("close");
    issue::write_issue(&vault, &issue).expect("write");
    let archived = nask_core::archive::read_archived(&vault, &issue.id)
        .expect("read")
        .expect("archived");
    assert_eq!(archived.history.len(), 1, "{archived:?}");
    fs::remove_dir_all(&vault.root).ok();
}
