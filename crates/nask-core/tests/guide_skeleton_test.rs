// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Guide skeleton gates: the approved manpage
//! shape, pinned per page against the registry.
//!
//! The skeleton's test-gated rows are the title (rule 1: `# <title>`
//! equals the registry title — the stem relation itself is
//! registry-declared data, see [`nask_core::guide`]'s module docs), the
//! tail (rule 4: `## See also`, last, two to five cross-references on
//! authored pages), and absence (no frontmatter, no footer, no bare
//! authoring-wrapper tag at the page tail). The lead
//! and section-menu rows are checked editorially; the editorial bans
//! belong to the wiki hygiene scans
//! (`crates/nask-api/tests/guides_hygiene_test.rs`).
//!
//! Rule 4's stated treatments: the index page (`wiki/guide/README.md`)
//! is exempt from the 2–5 reference count at its 1:1 size but keeps the
//! section last, and a runtime-rendered page is renderer-owned — the
//! wiki mirror equals the rendered bytes (the freshness gate's
//! bytes-equality check), so it carries no authored `## See also` tail.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::PathBuf;

use nask_core::guide::{self, PageSource};

/// The repository root (`crates/nask-core` → `../..`).
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

/// The checked-in wiki source (or mirror) of one registry page.
fn wiki_text(page: &guide::Page) -> String {
    fs::read_to_string(repo_root().join("wiki").join(page.wiki_path))
        .unwrap_or_else(|error| panic!("wiki/{}: {error}", page.wiki_path))
}

/// Rule 1 + rule 2: the title line equals the registry title and a prose
/// lead follows before the first section.
#[test]
fn every_page_opens_with_the_registry_title_and_a_lead() {
    for page in guide::PAGES {
        let text = wiki_text(page);
        let mut lines = text.lines();
        let title = lines.next().expect("the page has a first line");
        assert_eq!(
            title,
            format!("# {}", page.title),
            "wiki/{}: the title line must equal the registry title",
            page.wiki_path
        );
        let lead = lines
            .by_ref()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_else(|| panic!("wiki/{}: the page has no lead", page.wiki_path));
        let ordered = lead
            .split_once(". ")
            .is_some_and(|(head, _)| head.chars().all(|ch| ch.is_ascii_digit()));
        assert!(
            !lead.starts_with('#')
                && !lead.starts_with("- ")
                && !lead.starts_with("* ")
                && !ordered,
            "wiki/{}: the lead must be prose, found {lead:?}",
            page.wiki_path
        );
        let section = lines.find(|line| line.starts_with("## "));
        assert!(
            section.is_some(),
            "wiki/{}: the page has no section menu",
            page.wiki_path
        );
    }
}

/// Rule 4 on authored pages: the last section is `## See also`, with two
/// to five cross-references — except the index page, which is exempt
/// from the count at its 1:1 size.
#[test]
fn authored_pages_end_with_a_ruled_see_also_tail() {
    for page in guide::PAGES {
        let PageSource::Authored { .. } = &page.source else {
            continue;
        };
        let text = wiki_text(page);
        let lines: Vec<&str> = text.lines().collect();
        let tail = lines
            .iter()
            .rfind(|line| line.starts_with("## "))
            .unwrap_or_else(|| panic!("wiki/{}: the page has no section", page.wiki_path));
        assert_eq!(
            *tail, "## See also",
            "wiki/{}: the last section must be `## See also`",
            page.wiki_path
        );
        let head = lines
            .iter()
            .rposition(|line| *line == *tail)
            .expect("the tail line is in the page");
        let references = lines[head + 1..]
            .iter()
            .filter(|line| line.starts_with("- ") || line.starts_with("1. "))
            .count();
        if page.index {
            assert!(
                references >= 2,
                "wiki/{}: the index page must still carry cross-references, found {references}",
                page.wiki_path
            );
        } else {
            assert!(
                (2..=5).contains(&references),
                "wiki/{}: `## See also` carries {references} references, the required range is 2–5",
                page.wiki_path
            );
        }
    }
}

/// Rule 4 on runtime-rendered pages: the tail is renderer-owned. Their
/// wiki file is the renderer's mirror (pinned byte-identical by the
/// freshness gate), so an authored `## See also` there would be a hand
/// edit fighting the renderer.
#[test]
fn runtime_pages_are_renderer_owned() {
    for page in guide::PAGES {
        let PageSource::Runtime { .. } = &page.source else {
            continue;
        };
        let text = wiki_text(page);
        assert!(
            !text.contains("## See also"),
            "wiki/{}: a runtime-rendered page carries no authored See-also tail",
            page.wiki_path
        );
    }
}

/// Rule 5, the absence rows that are cheaply checkable: no frontmatter
/// and no footer (the page ends with its last section's content).
#[test]
fn no_page_carries_frontmatter_or_a_footer() {
    for page in guide::PAGES {
        let text = wiki_text(page);
        assert!(
            !text.starts_with("---\n"),
            "wiki/{}: the wiki tree is outside the vault corpus — no frontmatter",
            page.wiki_path
        );
        assert!(
            !text.trim_end().ends_with("---"),
            "wiki/{}: the page carries a footer",
            page.wiki_path
        );
    }
}

/// True for a bare authoring-wrapper tag: a whole trimmed line that is an
/// opening `<name>` or closing `</name>` tag whose name ends in `_text` —
/// the wrapper family a stray `</file_text>` line belongs to.
fn is_bare_wrapper_tag(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed
        .strip_prefix("</")
        .or_else(|| trimmed.strip_prefix('<'))
        .and_then(|rest| rest.strip_suffix('>'))
        .is_some_and(|name| {
            name.len() > "_text".len()
                && name.ends_with("_text")
                && name.chars().all(|ch| ch.is_ascii_lowercase() || ch == '_')
        })
}

/// Rule 5's wrapper-tail absence: no page ends with a bare
/// authoring-wrapper tag line — the stray `</file_text>` shape a
/// chat-tool wrapper family leaves behind.
#[test]
fn no_page_ends_with_a_bare_wrapper_tag() {
    for page in guide::PAGES {
        let text = wiki_text(page);
        let last = text
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_else(|| panic!("wiki/{}: the page has no lines", page.wiki_path));
        assert!(
            !is_bare_wrapper_tag(last),
            "wiki/{}: the page ends with a bare authoring-wrapper tag {last:?}",
            page.wiki_path
        );
    }
}

/// The wrapper-tail predicate control: both tag forms read as wrapper
/// tags, and benign shapes — cross-reference list items, placeholders,
/// non-wrapper names — stay clean.
#[test]
fn the_wrapper_tail_predicate_matches_its_shapes() {
    for shape in ["</file_text>", "<file_text>", "  </file_text>  "] {
        assert!(
            is_bare_wrapper_tag(shape),
            "{shape:?} must read as a bare wrapper tag"
        );
    }
    for benign in [
        "- [Search and listing](search.md) — the index staleness surface.",
        "<title>",
        "</name>",
        "The `file_text` variable.",
    ] {
        assert!(
            !is_bare_wrapper_tag(benign),
            "{benign:?} must not read as a bare wrapper tag"
        );
    }
}
