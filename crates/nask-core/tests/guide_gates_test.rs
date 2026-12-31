// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Guide vocabulary and liveness gates.
//!
//! Three claims, all over the wiki tree and the served bodies:
//!
//! - **Bijection**: every registry page has a wiki source file and every
//!   wiki markdown file is a registry page.
//! - **Liveness**: every file-relative link resolves to a served page,
//!   every `nask://` token resolves, and page-reference conversions to
//!   file-relative links are counted (a zero-conversion state fails).
//! - **Vocabulary**: every code-owned vocabulary — config keys,
//!   conformance rules, section toggles, lint modes, doc types, template
//!   names, query-DSL names, and the read views — appears on the page
//!   that documents it.
//! - **Registry bindings**: authored claims are compared with the
//!   code-owned registries by set or value equality — status machines,
//!   issue types, doc types, templates, config defaults, environment
//!   variables, query-DSL spellings, read views, element ops, lint rule
//!   ids, the page map, and runtime navigation declarations — over
//!   parsed structures rather than token presence. Free-text descriptions
//!   remain ungated.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use nask_core::config;
use nask_core::doctor::DoctorArea;
use nask_core::guide::{self, PageSource, RuntimeBytes};
use nask_core::resources;
use nask_core::unified::ReadView;
use nask_core::workflow::StatusMachine;

/// The repository root (`crates/nask-core` → `../..`).
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

/// The eleven prompt templates by prompt name, as embedded.
const PROMPT_TEMPLATES: [(&str, &str); 11] = [
    ("vault_guide", resources::PROMPT_VAULT_GUIDE),
    ("new_adr", resources::PROMPT_NEW_ADR),
    ("triage_issue", resources::PROMPT_TRIAGE_ISSUE),
    ("create_issue", resources::PROMPT_CREATE_ISSUE),
    ("file_finding", resources::PROMPT_FILE_FINDING),
    ("plan_work", resources::PROMPT_PLAN_WORK),
    ("review_issue", resources::PROMPT_REVIEW_ISSUE),
    ("link_records", resources::PROMPT_LINK_RECORDS),
    ("repair_vault", resources::PROMPT_REPAIR_VAULT),
    ("search_vault", resources::PROMPT_SEARCH_VAULT),
    ("import_docs", resources::PROMPT_IMPORT_DOCS),
];

/// All wiki-tree markdown files as `(wiki-relative path, content)`,
/// sorted by path.
fn wiki_files() -> Vec<(String, String)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in fs::read_dir(dir).expect("wiki directory reads") {
            let path = entry.expect("wiki entry").path();
            if path.is_dir() {
                walk(root, &path, out);
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "md") {
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .expect("wiki paths are under the root")
                .to_string_lossy()
                .replace('\\', "/");
            let text = fs::read_to_string(&path).expect("wiki file reads");
            out.push((relative, text));
        }
    }
    let root = repo_root().join("wiki");
    let mut files = Vec::new();
    walk(&root, &root, &mut files);
    files.sort();
    files
}

/// The concatenated wiki corpus.
fn wiki_corpus() -> String {
    wiki_files()
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// One page's source text, from the wiki tree.
fn wiki_page(wiki_path: &str) -> String {
    fs::read_to_string(repo_root().join("wiki").join(wiki_path))
        .unwrap_or_else(|error| panic!("wiki/{wiki_path}: {error}"))
}

/// The served bytes of one registry page: the embedded resource body for
/// authored pages, and the registry-link form of the mirror render for
/// runtime-rendered pages.
fn served_body(page: &guide::Page) -> String {
    match &page.source {
        PageSource::Authored { body, .. } => (*body).to_string(),
        PageSource::Runtime { bytes } => {
            guide::render_resource_page(page.wiki_path, &bytes.render())
                .unwrap_or_else(|error| panic!("{}: {error}", page.uri))
        }
    }
}

/// `text` with every markdown link target replaced by a fixed token, so
/// two copies of one page compare by prose alone. The wiki source carries
/// file-relative targets and the served page carries `nask://` URIs; the
/// freshness gate pins the target rewriting, and this pins the prose.
fn prose_with_placeholders_for_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("](") {
        let (before, after) = rest.split_at(open + 2);
        out.push_str(before);
        let Some(close) = after.find(')') else {
            rest = after;
            break;
        };
        out.push_str("<link>");
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// The repository-relative file content.
fn repo_file(relative: &str) -> String {
    let path = repo_root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The lines between `heading` and the next heading of the same or a
/// higher level. The heading line must match exactly.
fn section_text<'a>(markdown: &'a str, heading: &str) -> &'a str {
    let mut offset = 0usize;
    let mut body_start = None;
    for line in markdown.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == heading {
            body_start = Some(offset + line.len());
            break;
        }
        offset += line.len();
    }
    let body_start = body_start.unwrap_or_else(|| panic!("heading {heading:?} not found"));
    let rest = &markdown[body_start..];
    let level = heading.chars().take_while(|ch| *ch == '#').count();
    let mut inner = 0usize;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(after) = trimmed.strip_prefix('#') {
            let next_level = 1 + after.chars().take_while(|ch| *ch == '#').count();
            if next_level <= level {
                return &rest[..inner];
            }
        }
        inner += line.len();
    }
    rest
}

/// The body of the first fenced `yaml` block in `markdown`.
fn fenced_yaml_blocks(markdown: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current = String::new();
    let mut inside = false;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if inside {
            if trimmed == "```" {
                blocks.push(std::mem::take(&mut current));
                inside = false;
            } else {
                current.push_str(line);
                current.push('\n');
            }
        } else if trimmed == "```yaml" {
            inside = true;
            current.clear();
        }
    }
    blocks
}

/// Split one GFM table row into trimmed cells.
fn split_table_row(line: &str) -> Vec<String> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

/// The data rows of the first GFM table in `section` (header and
/// separator rows dropped).
fn markdown_table_rows(section: &str) -> Vec<Vec<String>> {
    let lines: Vec<&str> = section
        .lines()
        .filter(|line| line.trim_start().starts_with('|'))
        .collect();
    if lines.len() < 2 {
        return Vec::new();
    }
    lines[2..]
        .iter()
        .map(|line| split_table_row(line))
        .collect()
}

/// Every backticked token in `text`, in order of appearance.
fn backticked(text: &str) -> Vec<String> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

/// A markdown link cell `[label](target)` split into its label and target.
fn markdown_link(cell: &str) -> Option<(&str, &str)> {
    let rest = cell.strip_prefix('[')?;
    let (label, rest) = rest.split_once("](")?;
    let target = rest.strip_suffix(')')?;
    Some((label, target))
}

/// Strip balanced parenthetical groups from prose, preserving the text
/// outside them.
fn strip_parentheticals(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            other if depth == 0 => out.push(other),
            _ => {}
        }
    }
    out
}

/// Every `<prefix><token>` token in `text`: characters after the prefix
/// continue while they are uppercase letters, digits, or `extra`.
fn prefix_tokens(text: &str, prefix: &str, extra: &[char]) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    let mut rest = text;
    while let Some(position) = rest.find(prefix) {
        let tail = &rest[position..];
        let end = tail
            .char_indices()
            .skip(prefix.len())
            .find(|(_, ch)| !(ch.is_ascii_uppercase() || ch.is_ascii_digit() || extra.contains(ch)))
            .map_or(tail.len(), |(index, _)| index);
        tokens.insert(tail[..end].to_string());
        rest = &tail[end..];
    }
    tokens
}

/// Every `NASK_*` environment-variable name in `text`.
fn env_names(text: &str) -> BTreeSet<String> {
    prefix_tokens(text, "NASK_", &['_'])
}

/// The per-op bullet name: a line beginning ``- `name` —`` whose name is
/// a `snake_case` op tag.
fn bullet_op_name(line: &str) -> Option<String> {
    let rest = line.strip_prefix("- `")?;
    let (name, _) = rest.split_once("` — ")?;
    name.chars()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
        .then(|| name.to_string())
}

/// The `config::REGISTRY` entry for `key`.
fn registry_entry(key: &str) -> &'static config::ConfigEntry {
    config::REGISTRY
        .iter()
        .find(|entry| entry.key == key)
        .unwrap_or_else(|| panic!("missing registry key {key}"))
}

/// The on/off toggle sets a registry default phrase states.
fn toggle_default_sets(default: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut on = BTreeSet::new();
    let mut off = BTreeSet::new();
    for clause in default.split(';') {
        let (names, state) = clause
            .trim()
            .rsplit_once(' ')
            .unwrap_or_else(|| panic!("toggle default clause has no state word: {clause:?}"));
        let target = match state {
            "on" => &mut on,
            "off" => &mut off,
            other => panic!("unexpected toggle default state {other:?}"),
        };
        for name in names.split('/') {
            target.insert(name.to_string());
        }
    }
    (on, off)
}

/// The `op` const values of a serialised `ElementOp` schema tree.
fn collect_op_consts(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(tag) = map
                .get("op")
                .and_then(|op| op.get("const"))
                .and_then(serde_json::Value::as_str)
            {
                out.push(tag.to_string());
            }
            for child in map.values() {
                collect_op_consts(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_op_consts(item, out);
            }
        }
        _ => {}
    }
}

#[test]
fn the_served_editing_page_carries_the_authored_prose_verbatim() {
    let wiki = wiki_page("guide/editing.md");
    let page = guide::PAGES
        .iter()
        .find(|page| page.wiki_path == "guide/editing.md")
        .expect("the editing page is registered");
    let served = served_body(page);
    assert_eq!(
        prose_with_placeholders_for_links(&wiki),
        prose_with_placeholders_for_links(&served),
        "the served page is the authored prose: only its link targets differ"
    );
}

#[test]
fn the_move_contract_states_the_managed_spans_and_the_retarget_refusal_truthfully() {
    // The claims the surfaces must carry: a reference inside either
    // managed span is never rewritten, the report names the file only when
    // the move would have invalidated it, and a dead destination the move
    // would make live refuses the move before its first write. The
    // overbroad predecessor ("survives the move even when it names the old
    // stem") is gone.
    let contract = "A reference inside a managed `## History` or `## Comments` span is never \
                    rewritten. If the move would have changed it — a rename, or a path-spelled \
                    reference in a category move — it is left as written and the report names \
                    the file. A reference the move leaves valid is not reported.";
    let retarget = "The moving document's own body is proved the same way: a markdown \
                    destination that resolves to nothing before the move but would resolve to a \
                    file after it stops the move before its first write.";
    let flattened = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let contract = flattened(contract);
    let retarget = flattened(retarget);
    for (label, text) in [
        ("the wiki source", wiki_page("guide/editing.md")),
        (
            "the served page",
            served_body(
                guide::PAGES
                    .iter()
                    .find(|page| page.wiki_path == "guide/editing.md")
                    .expect("the editing page is registered"),
            ),
        ),
    ] {
        let prose = flattened(&text);
        assert!(
            prose.contains(&contract),
            "{label} must carry the move contract verbatim"
        );
        assert!(
            prose.contains(&retarget),
            "{label} must carry the retarget refusal verbatim"
        );
        assert!(
            !prose.contains("A reference inside a managed `## Comments` span is never rewritten."),
            "{label} must not state Comments-only protection"
        );
        assert!(
            !prose.contains("survives the move even when it names the old stem"),
            "{label} must not carry the withdrawn claim"
        );
        assert!(
            !prose.contains("every inbound wikilink and markdown link in the vault"),
            "{label} must not claim a universal rewrite"
        );
    }
}

#[test]
fn registry_pages_and_wiki_files_are_a_bijection() {
    let files = wiki_files();
    let paths: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
    for page in guide::PAGES {
        assert!(
            paths.contains(&page.wiki_path),
            "registry page {} has no wiki source at wiki/{}",
            page.uri,
            page.wiki_path
        );
    }
    for path in paths {
        assert!(
            guide::page_by_wiki_path(path).is_some(),
            "wiki/{path} matches no registry page — add it to the registry or remove it"
        );
    }
}

#[test]
fn wiki_links_resolve_and_the_migration_conversion_is_counted() {
    let mut conversions = 0usize;
    for (path, source) in wiki_files() {
        let findings = guide::link_liveness_findings(&path, &source);
        assert!(
            findings.is_empty(),
            "wiki/{path} carries unresolved links:\n{}",
            findings.join("\n")
        );
        for target in guide::link_targets(&source) {
            if let Ok(Some(_)) = guide::resolve_link(&path, &target) {
                conversions += 1;
            }
        }
    }
    // The served pages' prose carries page references as file-relative
    // links; the count is the acceptance measure, and a zero-conversion
    // state fails.
    assert!(
        conversions > 0,
        "zero page-reference conversions in the wiki tree — the migration must \
         carry file-relative links for the pages it references"
    );
}

#[test]
fn wiki_nask_tokens_resolve() {
    for (path, source) in wiki_files() {
        let findings = guide::nask_liveness_findings(&source);
        assert!(
            findings.is_empty(),
            "wiki/{path} carries unresolved nask:// tokens: {findings:?}"
        );
    }
}

#[test]
fn served_bodies_and_shipped_prose_resolve_their_nask_tokens() {
    for page in guide::PAGES {
        let findings = guide::nask_liveness_findings(&served_body(page));
        assert!(
            findings.is_empty(),
            "{} serves unresolved nask:// tokens: {findings:?}",
            page.uri
        );
    }
    for (name, text) in [
        ("instructions.md", resources::INSTRUCTIONS),
        ("instructions-codex.md", resources::INSTRUCTIONS_CODEX_SAFE),
    ] {
        let findings = guide::nask_liveness_findings(text);
        assert!(
            findings.is_empty(),
            "{name} carries unresolved nask:// tokens: {findings:?}"
        );
    }
    for (name, text) in PROMPT_TEMPLATES {
        let findings = guide::nask_liveness_findings(text);
        assert!(
            findings.is_empty(),
            "prompt {name} carries unresolved nask:// tokens: {findings:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Prompt single-sourcing gates
// ---------------------------------------------------------------------------

/// One guarded prompt fact: the prompt template it binds, an optional
/// restated phrase that must stay absent from that template, and the
/// canonical `nask://` page the template must point at instead. A fact
/// with no forbidden phrase guards a pointer the template must carry.
struct GuardedFact {
    prompt_name: &'static str,
    prompt: &'static str,
    label: &'static str,
    forbidden: Option<&'static str>,
    canonical: &'static str,
}

/// The guarded route-1 facts: prose that restates a canonical page stays
/// deleted from the prompt template, and the template carries the
/// `nask://` pointer instead.
const GUARDED_PROMPT_FACTS: &[GuardedFact] = &[
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "vault identity",
        forbidden: Some("schema-enforced Markdown vault: docs/ holds typed"),
        canonical: "nask://guide/overview",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "status and close rule",
        forbidden: Some("simple default closes from in_progress"),
        canonical: "nask://guide/issues",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "status and close rule",
        forbidden: Some("park unfinished work"),
        canonical: "nask://guide/issues",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "workflow 1 machine semantics",
        forbidden: Some("deferred is the escape hatch"),
        canonical: "nask://guide/issues",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "workflow 1 machine semantics",
        forbidden: Some("free to exit anywhere"),
        canonical: "nask://guide/issues",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "workflow 1 machine semantics",
        forbidden: Some("not a universal escape"),
        canonical: "nask://guide/issues",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "workflow 2 template rules",
        forbidden: Some("preserve all fields and sections from the template skeleton"),
        canonical: "nask://guide/docs",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "workflow 2 doctor backfill",
        forbidden: Some("backfills missing sections"),
        canonical: "nask://guide/validation",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "workflow 2 wikilink form",
        forbidden: Some("wikilinks ([[PREFIX-xxxx]])"),
        canonical: "nask://guide/links",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "workflow 3 anchor semantics",
        forbidden: Some("loud resolution (candidates listed) is the recovery"),
        canonical: "nask://guide/editing",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "rejection envelope shape",
        forbidden: Some("\"applied\": false"),
        canonical: "nask://guide/editing",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "author chain",
        forbidden: Some("NASK_ACTOR env, then the vault author"),
        canonical: "nask://config/environment",
    },
    GuardedFact {
        prompt_name: "vault_guide",
        prompt: resources::PROMPT_VAULT_GUIDE,
        label: "resource inventory claim",
        forbidden: Some("the page index — every guide"),
        canonical: "nask://guide",
    },
    GuardedFact {
        prompt_name: "triage_issue",
        prompt: resources::PROMPT_TRIAGE_ISSUE,
        label: "priority and severity enumerations",
        forbidden: Some("PriorityUnassigned) and severity"),
        canonical: "nask://schema",
    },
    GuardedFact {
        prompt_name: "triage_issue",
        prompt: resources::PROMPT_TRIAGE_ISSUE,
        label: "priority and severity enumerations",
        forbidden: Some("Blocker, Critical, Major, Minor"),
        canonical: "nask://schema",
    },
    GuardedFact {
        prompt_name: "triage_issue",
        prompt: resources::PROMPT_TRIAGE_ISSUE,
        label: "status machine sentence",
        forbidden: Some("simple default statuses are"),
        canonical: "nask://guide/issues",
    },
    GuardedFact {
        prompt_name: "triage_issue",
        prompt: resources::PROMPT_TRIAGE_ISSUE,
        label: "status machine sentence",
        forbidden: Some("only in_progress may close"),
        canonical: "nask://guide/issues",
    },
    GuardedFact {
        prompt_name: "triage_issue",
        prompt: resources::PROMPT_TRIAGE_ISSUE,
        label: "status machine sentence",
        forbidden: Some("status_fsm: true"),
        canonical: "nask://guide/issues",
    },
    GuardedFact {
        prompt_name: "new_adr",
        prompt: resources::PROMPT_NEW_ADR,
        label: "ADR placement and numbering",
        forbidden: Some("ADR-NNNN-<kebab-case-title>.md"),
        canonical: "nask://guide/docs",
    },
    GuardedFact {
        prompt_name: "new_adr",
        prompt: resources::PROMPT_NEW_ADR,
        label: "ADR placement and numbering",
        forbidden: Some("with a sequential number"),
        canonical: "nask://guide/docs",
    },
    GuardedFact {
        prompt_name: "new_adr",
        prompt: resources::PROMPT_NEW_ADR,
        label: "issue-side ADR wikilink exemplar",
        forbidden: Some("ADR-NNNN-kebab-case-title"),
        canonical: "nask://guide/links",
    },
    GuardedFact {
        prompt_name: "new_adr",
        prompt: resources::PROMPT_NEW_ADR,
        label: "related-section link prose",
        forbidden: Some("validate both sides"),
        canonical: "nask://guide/links",
    },
    GuardedFact {
        prompt_name: "new_adr",
        prompt: resources::PROMPT_NEW_ADR,
        label: "related-section link prose",
        forbidden: Some("archive-aware, so they survive compaction"),
        canonical: "nask://guide/links",
    },
    GuardedFact {
        prompt_name: "new_adr",
        prompt: resources::PROMPT_NEW_ADR,
        label: "related-section link prose",
        forbidden: Some("the link tools accept a vault-root-relative"),
        canonical: "nask://reference/op",
    },
    GuardedFact {
        prompt_name: "create_issue",
        prompt: resources::PROMPT_CREATE_ISSUE,
        label: "bundled template list",
        forbidden: Some("task, bug, feature, sub-issue, or epic"),
        canonical: "nask://guide/issues",
    },
    GuardedFact {
        prompt_name: "create_issue",
        prompt: resources::PROMPT_CREATE_ISSUE,
        label: "bundled template list",
        forbidden: Some("chore, qa-review, or security-review"),
        canonical: "nask://guide/issues",
    },
    GuardedFact {
        prompt_name: "create_issue",
        prompt: resources::PROMPT_CREATE_ISSUE,
        label: "bundled template live names",
        forbidden: None,
        canonical: "nask://template/issues/{name}",
    },
    GuardedFact {
        prompt_name: "create_issue",
        prompt: resources::PROMPT_CREATE_ISSUE,
        label: "rejection envelope shape",
        forbidden: Some("applied:false"),
        canonical: "nask://guide/editing",
    },
    GuardedFact {
        prompt_name: "file_finding",
        prompt: resources::PROMPT_FILE_FINDING,
        label: "rejection envelope shape",
        forbidden: Some("applied:false"),
        canonical: "nask://guide/editing",
    },
    GuardedFact {
        prompt_name: "plan_work",
        prompt: resources::PROMPT_PLAN_WORK,
        label: "template subset list",
        forbidden: Some("task, bug, or feature"),
        canonical: "nask://guide/issues",
    },
    GuardedFact {
        prompt_name: "plan_work",
        prompt: resources::PROMPT_PLAN_WORK,
        label: "rejection envelope shape",
        forbidden: Some("applied:false"),
        canonical: "nask://guide/editing",
    },
    GuardedFact {
        prompt_name: "review_issue",
        prompt: resources::PROMPT_REVIEW_ISSUE,
        label: "severity enumeration",
        forbidden: Some("Blocker, Critical, Major, Minor"),
        canonical: "nask://schema",
    },
    GuardedFact {
        prompt_name: "review_issue",
        prompt: resources::PROMPT_REVIEW_ISSUE,
        label: "rejection envelope shape",
        forbidden: Some("applied:false"),
        canonical: "nask://guide/editing",
    },
    GuardedFact {
        prompt_name: "review_issue",
        prompt: resources::PROMPT_REVIEW_ISSUE,
        label: "template and section rules pointer",
        forbidden: None,
        canonical: "nask://guide/docs",
    },
    GuardedFact {
        prompt_name: "review_issue",
        prompt: resources::PROMPT_REVIEW_ISSUE,
        label: "link rules pointer",
        forbidden: None,
        canonical: "nask://guide/links",
    },
    GuardedFact {
        prompt_name: "link_records",
        prompt: resources::PROMPT_LINK_RECORDS,
        label: "hand-edit rationale",
        forbidden: Some("validate both sides and emit the canonical form"),
        canonical: "nask://guide/links",
    },
    GuardedFact {
        prompt_name: "repair_vault",
        prompt: resources::PROMPT_REPAIR_VAULT,
        label: "report-only clause",
        forbidden: Some("COLLISION and READONLY findings stay report-only"),
        canonical: "nask://guide/validation",
    },
    GuardedFact {
        prompt_name: "repair_vault",
        prompt: resources::PROMPT_REPAIR_VAULT,
        label: "rejection envelope shape",
        forbidden: Some("applied:false"),
        canonical: "nask://guide/editing",
    },
    GuardedFact {
        prompt_name: "search_vault",
        prompt: resources::PROMPT_SEARCH_VAULT,
        label: "result contract restatement",
        forbidden: Some("the default is 20"),
        canonical: "nask://guide/search",
    },
    GuardedFact {
        prompt_name: "search_vault",
        prompt: resources::PROMPT_SEARCH_VAULT,
        label: "result contract restatement",
        forbidden: Some("search has no offset"),
        canonical: "nask://guide/search",
    },
    GuardedFact {
        prompt_name: "search_vault",
        prompt: resources::PROMPT_SEARCH_VAULT,
        label: "unknown-value semantics",
        forbidden: Some("matches nothing rather than erroring"),
        canonical: "nask://reference/query-dsl",
    },
    GuardedFact {
        prompt_name: "search_vault",
        prompt: resources::PROMPT_SEARCH_VAULT,
        label: "unknown-value semantics",
        forbidden: Some("reject an unknown value with the valid list"),
        canonical: "nask://guide/search",
    },
    GuardedFact {
        prompt_name: "import_docs",
        prompt: resources::PROMPT_IMPORT_DOCS,
        label: "route semantics",
        forbidden: Some("leaves every byte untouched"),
        canonical: "nask://guide/docs",
    },
    GuardedFact {
        prompt_name: "import_docs",
        prompt: resources::PROMPT_IMPORT_DOCS,
        label: "route semantics",
        forbidden: Some("records the path in managed_paths"),
        canonical: "nask://guide/docs",
    },
    GuardedFact {
        prompt_name: "import_docs",
        prompt: resources::PROMPT_IMPORT_DOCS,
        label: "route semantics",
        forbidden: Some("adds the auto fields and preserves the body"),
        canonical: "nask://guide/docs",
    },
];

/// `text` with every run of whitespace collapsed to one space, so a
/// phrase matches a wrapped template line regardless of line breaks.
fn normalise_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Check one prompt template against the guarded facts that name it:
/// every forbidden restatement stays absent (whitespace-normalised) and
/// every canonical pointer stays present. Violations come back as
/// readable lines; an empty list means the prompt agrees with the canon.
fn guarded_fact_violations(prompt_name: &str, prompt: &str, facts: &[GuardedFact]) -> Vec<String> {
    let normalised = normalise_whitespace(prompt);
    facts
        .iter()
        .filter(|fact| fact.prompt_name == prompt_name)
        .flat_map(|fact| {
            let mut violations = Vec::new();
            if let Some(forbidden) = fact.forbidden
                && normalised.contains(&normalise_whitespace(forbidden))
            {
                violations.push(format!(
                    "{prompt_name} restates {} ({forbidden:?}); point at {} instead",
                    fact.label, fact.canonical
                ));
            }
            if !normalised.contains(fact.canonical) {
                violations.push(format!(
                    "{prompt_name} drops the canonical pointer {} for {}",
                    fact.canonical, fact.label
                ));
            }
            violations
        })
        .collect()
}

/// The doctor repair areas in catalogue order, joined for prose:
/// `a, b, and c`.
fn doctor_area_list() -> String {
    let names: Vec<&str> = DoctorArea::ALL
        .into_iter()
        .map(DoctorArea::wire_name)
        .collect();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{}, and {last}", rest.join(", ")),
        Some((last, _)) => (*last).to_string(),
        None => String::new(),
    }
}

#[test]
fn prompt_copies_do_not_restate_guarded_guide_facts() {
    for (name, prompt) in PROMPT_TEMPLATES {
        let violations = guarded_fact_violations(name, prompt, GUARDED_PROMPT_FACTS);
        assert!(
            violations.is_empty(),
            "prompt {name} diverges from its canonical nask:// source:\n{}",
            violations.join("\n")
        );
    }
    for fact in GUARDED_PROMPT_FACTS {
        let template = PROMPT_TEMPLATES
            .iter()
            .find(|(name, _)| *name == fact.prompt_name)
            .map(|(_, text)| *text);
        assert_eq!(
            template,
            Some(fact.prompt),
            "guarded fact {} names a prompt constant that is not the live template",
            fact.prompt_name
        );
    }
}

/// Negative control for the prompt guard: a reintroduced restatement
/// (even split across a line break) and a dropped canonical pointer are
/// both reported, so the guard cannot silently pass divergence.
#[test]
fn the_prompt_guard_reports_divergence() {
    const FIXTURE_FACTS: &[GuardedFact] = &[GuardedFact {
        prompt_name: "fixture_prompt",
        prompt: "fixture template",
        label: "fixture fact",
        forbidden: Some("restated phrase here"),
        canonical: "nask://guide/fixture",
    }];
    let divergent = "kept the restated\nphrase here without the pointer";
    let violations = guarded_fact_violations("fixture_prompt", divergent, FIXTURE_FACTS);
    assert!(
        violations
            .iter()
            .any(|violation| violation.contains("restated phrase here")),
        "reintroduced restatement is reported: {violations:?}"
    );
    assert!(
        violations
            .iter()
            .any(|violation| violation.contains("nask://guide/fixture")),
        "dropped canonical pointer is reported: {violations:?}"
    );
    let clean = "states the fact once and points at nask://guide/fixture";
    assert!(
        guarded_fact_violations("fixture_prompt", clean, FIXTURE_FACTS).is_empty(),
        "a prompt carrying the pointer and no restatement passes"
    );
}

/// The two retained verbatim fragments: the `new_adr` link-form exemplars
/// must match the served `nask://guide/links` page, and the `repair_vault`
/// area list must equal the `DoctorArea::ALL` wire names.
#[test]
fn prompt_verbatim_fragments_match_their_canonical_sources() {
    let links = guide::page_by_uri("nask://guide/links").expect("guide/links is registered");
    let links_body = served_body(links);
    for fragment in ["[label](./name.md)", "[label](../family/page.md)"] {
        assert!(
            links_body.contains(fragment),
            "nask://guide/links must carry the link-form exemplar {fragment:?}:\n{links_body}"
        );
        assert!(
            resources::PROMPT_NEW_ADR.contains(fragment),
            "new_adr must carry the link-form exemplar {fragment:?} verbatim"
        );
    }
    let areas = doctor_area_list();
    assert!(
        normalise_whitespace(resources::PROMPT_REPAIR_VAULT).contains(&areas),
        "repair_vault must carry the DoctorArea::ALL wire names {areas:?}"
    );
}

#[test]
fn template_resource_liveness_is_side_scoped_and_builtin_aware() {
    for token in [
        "nask://template/docs/{name}",
        "nask://template/issues/{name}",
        "nask://template/docs/adr",
        "nask://template/issues/epic",
        "nask://template/docs/meeting",
    ] {
        assert!(
            guide::resolves_nask_token(token),
            "side-scoped built-in or placeholder token must resolve: {token}"
        );
    }
    for token in [
        "nask://template/{name}",
        "nask://template/adr",
        "nask://template/",
        "nask://template/docs/",
        "nask://template/issues/",
        "nask://template/foo/adr",
        "nask://template/docs/bug-report",
        "nask://template/docs/task",
        "nask://template/issues/adr",
        "nask://template/docs/nope",
        "nask://template/docs/a:b",
    ] {
        assert!(
            !guide::resolves_nask_token(token),
            "non-side-scoped or unknown token must not resolve: {token}"
        );
    }
}

// ---------------------------------------------------------------------------
// Config-key drift
// ---------------------------------------------------------------------------

/// The file-extension suffixes that make a dotted token a file name, not
/// a config key.
const FILE_SUFFIXES: &[&str] = &[
    "md", "toml", "yaml", "yml", "jsonl", "json", "rs", "sh", "py", "txt",
];

/// Extract every dotted token (`a.b`, `a.b.c`, `a.<x>.b`) from `text`.
fn dotted_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        let starts_token =
            byte.is_ascii_lowercase() && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric());
        if !starts_token {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() {
            let byte = bytes[index];
            let continues = byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || byte == b'_'
                || (byte == b'.'
                    && bytes
                        .get(index + 1)
                        .is_some_and(|next| next.is_ascii_lowercase() || *next == b'<'));
            if continues {
                index += 1;
            } else if byte == b'<' {
                let Some(close) = text[index..].find('>') else {
                    break;
                };
                index += close + 1;
            } else {
                break;
            }
        }
        let token = &text[start..index];
        if token.contains('.') && !token.ends_with('.') {
            tokens.push(token.to_string());
        }
        index += 1;
    }
    tokens
}

/// True for the angle-bracket placeholder segment (`<type>`).
fn is_placeholder(segment: &str) -> bool {
    segment.starts_with('<') && segment.ends_with('>')
}

/// Whether `token` names `registry_key` (segment-wise, placeholders
/// interchangeable). The longer side's extra tail is accepted when it is
/// placeholders only, or when the shorter side ends in a placeholder — a
/// placeholder-final token names a block/family (`doc_types.<type>`,
/// `issue_fields.<name>`), not a full key.
fn key_matches(registry_key: &str, token: &str) -> bool {
    let key: Vec<&str> = registry_key.split('.').collect();
    let token: Vec<&str> = token.split('.').collect();
    let (short, long) = if key.len() <= token.len() {
        (&key, &token)
    } else {
        (&token, &key)
    };
    let agrees = short
        .iter()
        .zip(long.iter())
        .all(|(a, b)| a == b || is_placeholder(a) || is_placeholder(b));
    let tail_ok = long[short.len()..]
        .iter()
        .all(|segment| is_placeholder(segment))
        || short.last().is_some_and(|segment| is_placeholder(segment));
    agrees && tail_ok
}

/// Whether `token` names a retired `archive:` key: the exact key or a
/// nested child (`archive.retention.max_lines`). Retired keys are
/// documented with their route text but never become registry rows.
fn retired_archive_key_matches(token: &str) -> bool {
    nask_core::archive::RETIRED_ARCHIVE_KEYS
        .iter()
        .any(|retired| {
            let path = format!("archive.{}", retired.key);
            token == path
                || token
                    .strip_prefix(&path)
                    .is_some_and(|rest| rest.starts_with('.'))
        })
}

/// The registry families: the first segment of every `REGISTRY` key.
fn registry_roots() -> Vec<&'static str> {
    config::REGISTRY
        .iter()
        .map(|entry| entry.key.split('.').next().unwrap_or(entry.key))
        .collect()
}

/// Every dotted token whose first segment is a live `REGISTRY` family must
/// match a `REGISTRY` entry or a retired `archive:` key (with its nested
/// children).
///
/// The class is root-scoped by construction: a token whose first segment is
/// not a live family is not a config key — the wiki's prose carries `e.g`,
/// `user.name`, `yaml.schemas`, and file names drop out by suffix — so a
/// family leaving `REGISTRY` takes its tokens out of this class silently;
/// `wiki_config_families_are_live_registry_roots` catches that removal.
#[test]
fn wiki_config_key_tokens_of_live_families_exist_in_the_registry() {
    let roots: Vec<&str> = registry_roots();
    let corpus = wiki_corpus();
    let mut unknown = Vec::new();
    for token in dotted_tokens(&corpus) {
        let root = token.split('.').next().unwrap_or("");
        if !roots.contains(&root) {
            // Not a config key: prose dotted words and other non-key
            // tokens land here. A family removed from `REGISTRY` is
            // caught by the family pin below, never silently skipped.
            continue;
        }
        if token
            .split('.')
            .next_back()
            .is_some_and(|last| FILE_SUFFIXES.contains(&last))
        {
            continue;
        }
        let live = config::REGISTRY
            .iter()
            .any(|entry| key_matches(entry.key, &token));
        if !live && !retired_archive_key_matches(&token) {
            unknown.push(token);
        }
    }
    assert!(
        unknown.is_empty(),
        "the wiki tree carries config-key-shaped tokens missing from REGISTRY \
         (stale names drift): {unknown:?}"
    );
}

/// The retired-key admission is bounded to `RETIRED_ARCHIVE_KEYS` (the
/// exact key or a nested child); an unknown `archive.<nope>` still fails.
#[test]
fn retired_archive_keys_are_admitted_but_an_unknown_one_still_fails() {
    for token in [
        "archive.protected_statuses",
        "archive.hard_limit",
        "archive.retention",
        "archive.retention.max_lines",
        "archive.retention.max_age_days",
    ] {
        assert!(
            retired_archive_key_matches(token),
            "{token} names a retired archive key"
        );
    }
    for token in [
        "archive.nope",
        "archive.hard_limit_extra",
        "config.archive.hard_limit",
    ] {
        assert!(
            !retired_archive_key_matches(token),
            "{token} is not a retired archive key"
        );
        assert!(
            !config::REGISTRY
                .iter()
                .any(|entry| key_matches(entry.key, token)),
            "{token} is not a live registry key either"
        );
    }
}

/// The config families the wiki corpus references as dotted tokens.
///
/// Pinned so a family leaving `REGISTRY` cannot drift invisibly: the drift
/// gate above filters by live roots, which drops a removed family's tokens
/// from its checked class; this pin is the catch. The family check fails
/// and names the family until its wiki tokens are re-checked and the pin
/// updated deliberately.
const WIKI_CONFIG_FAMILIES: &[&str] = &[
    "archive",
    "conformance",
    "deps",
    "doc_sections",
    "doc_types",
    "git_links",
    "graph",
    "index",
    "issue_fields",
    "lint",
    "paths",
    "status_oslc_state",
    "tools",
    "types",
];

/// Pinned families absent from `live`.
fn missing_families<'a>(pinned: &[&'a str], live: &[&str]) -> Vec<&'a str> {
    pinned
        .iter()
        .copied()
        .filter(|family| !live.contains(family))
        .collect()
}

/// Family-level half of the config-key drift gate: the pinned families and
/// the live `REGISTRY` families the corpus references must agree in both
/// directions — a pinned family the corpus no longer references as a live
/// root (a removal or rename) fails, and a live family the corpus
/// references but the pin misses fails, so the pin cannot silently age.
#[test]
fn wiki_config_families_are_live_registry_roots() {
    let roots: Vec<&str> = registry_roots();
    let tokens = dotted_tokens(&wiki_corpus());
    let mut referenced: Vec<&str> = tokens
        .iter()
        .filter_map(|token| {
            let root = token.split('.').next()?;
            let suffix = token.split('.').next_back()?;
            (roots.contains(&root) && !FILE_SUFFIXES.contains(&suffix)).then_some(root)
        })
        .collect();
    referenced.sort_unstable();
    referenced.dedup();
    let missing = missing_families(WIKI_CONFIG_FAMILIES, &referenced);
    assert!(
        missing.is_empty(),
        "pinned wiki families are no longer live REGISTRY roots: {missing:?} \
         — a removed or renamed family: re-check the wiki tokens under each \
         name before updating the pin"
    );
    let unpinned: Vec<&str> = referenced
        .iter()
        .copied()
        .filter(|family| !WIKI_CONFIG_FAMILIES.contains(family))
        .collect();
    assert!(
        unpinned.is_empty(),
        "the corpus references live config families missing from the pin: \
         {unpinned:?} — add them so a later removal is caught"
    );
}

/// Negative control for the family check: a synthetic removed family is
/// reported, not skipped — the check cannot silently pass a vanished
/// family the way the root-filtered corpus scan does.
#[test]
fn the_family_check_reports_a_removed_family() {
    let roots: Vec<&str> = registry_roots();
    let missing = missing_families(&["archive", "removed_family_probe"], &roots);
    assert_eq!(missing, ["removed_family_probe"]);
}

// ---------------------------------------------------------------------------
// Per-domain vocabulary gates
// ---------------------------------------------------------------------------

#[test]
fn conformance_rules_appear_on_their_page() {
    let page = wiki_page("config/conformance.md");
    for entry in config::REGISTRY {
        let Some(rule) = entry.key.strip_prefix("conformance.") else {
            continue;
        };
        assert!(
            page.contains(&format!("conformance.{rule}")),
            "the conformance page must document `{}`",
            entry.key
        );
    }
}

#[test]
fn doc_sections_toggles_appear_on_their_page() {
    let page = wiki_page("config/conformance.md");
    for toggle in nask_core::doc_sections::TOGGLE_KEYS {
        assert!(
            page.contains(&format!("`{toggle}`")),
            "the conformance page must document the doc_sections toggle `{toggle}`"
        );
    }
}

#[test]
fn lint_block_modes_appear_on_their_page() {
    let entry = config::REGISTRY
        .iter()
        .find(|entry| entry.key == "lint.blocks")
        .expect("the lint.blocks registry entry");
    let values = entry.kind.values().expect("lint.blocks is an enum");
    let page = wiki_page("config/conformance.md");
    for value in values {
        assert!(
            page.contains(&format!("`{value}`")),
            "the conformance page must document the lint.blocks mode `{value}`"
        );
    }
}

#[test]
fn builtin_doc_types_appear_on_the_reference_page() {
    let page = wiki_page("reference/doc-types.md");
    let schema: serde_yaml::Value =
        serde_yaml::from_str(resources::DEFAULT_SCHEMA_YAML).expect("the default schema parses");
    let types = schema
        .get("doc_types")
        .and_then(serde_yaml::Value::as_mapping)
        .expect("the default schema declares doc_types");
    assert!(types.len() >= 40, "expected the full built-in catalog");
    for (name, _) in types {
        let name = name.as_str().expect("doc type names are strings");
        assert!(
            page.contains(&format!("`{name}`")),
            "the doc-type reference must document the built-in type `{name}`"
        );
    }
}

#[test]
fn builtin_template_names_appear_on_their_pages() {
    // The issue templates belong to the issues guide, not the vault-guide
    // index.
    let guide = wiki_page("guide/issues.md");
    for name in nask_core::template::builtin_issue_template_names() {
        assert!(
            guide.contains(&format!("`{name}`")),
            "the issues guide must name the bundled issue template `{name}`"
        );
    }
    let reference = wiki_page("reference/doc-types.md");
    for name in nask_core::template::builtin_doc_template_names() {
        assert!(
            reference.contains(&format!("`{name}`")),
            "the doc-type reference must name the bundled doc template `{name}`"
        );
    }
}

#[test]
fn query_dsl_fields_and_aliases_appear_on_their_page() {
    let page = wiki_page("reference/query-dsl.md");
    let mut names = 0usize;
    for (name, aliases) in nask_core::query::DSL_FIELD_ALIASES {
        for spelling in std::iter::once(name).chain(aliases.iter()) {
            names += 1;
            assert!(
                page.contains(&format!("`{spelling}`")),
                "the query-DSL reference must document the field spelling `{spelling}`"
            );
        }
    }
    assert!(names >= 20, "expected the full DSL vocabulary, got {names}");
}

#[test]
fn read_views_appear_in_the_wiki_tree() {
    let schema = serde_json::to_value(schemars::schema_for!(ReadView))
        .expect("the ReadView schema serializes");
    let mut names = Vec::new();
    collect_enum_names(&schema, &mut names);
    assert!(
        names.len() >= 11,
        "expected the full ReadView wire set, got {names:?}"
    );
    let corpus = wiki_corpus();
    for name in names {
        assert!(
            corpus.contains(&format!("`{name}`")),
            "the wiki tree must document the read view `{name}`"
        );
    }
}

/// Collect every string constant in the schema tree: `enum` array
/// members and `const` values (schemars emits one of the two for a unit
/// enum, depending on the version and the surrounding shape).
fn collect_enum_names(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(name) = map.get("const").and_then(serde_json::Value::as_str) {
                out.push(name.to_string());
            }
            if let Some(serde_json::Value::Array(items)) = map.get("enum") {
                for item in items {
                    if let Some(name) = item.as_str() {
                        out.push(name.to_string());
                    }
                }
            }
            for child in map.values() {
                collect_enum_names(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_enum_names(item, out);
            }
        }
        _ => {}
    }
}

#[test]
fn default_statuses_and_type_map_appear_in_the_wiki_tree() {
    let corpus = wiki_corpus();
    let simple = nask_core::workflow::default_simple();
    let statuses = simple.reachable_statuses();
    assert!(!statuses.is_empty(), "the default machine has statuses");
    for status in statuses {
        let name = status.to_string();
        assert!(
            corpus.contains(&format!("`{name}`")),
            "the wiki tree must document the default status `{name}`"
        );
    }
    let machine = nask_core::workflow::TypeMachine::load_from_config(
        nask_core::workflow::DEFAULT_CONFIG_YAML,
    )
    .expect("the default type map loads");
    let types = machine.valid_types();
    assert!(
        types.len() >= 5,
        "expected the default type map, got {types:?}"
    );
    for name in types {
        assert!(
            corpus.contains(&format!("`{name}`")),
            "the wiki tree must document the default issue type `{name}`"
        );
    }
}

/// The `guide/issues` page is a hybrid: the authored explanation
/// composes with the generated machine/type tables, rendered from the same
/// effective-workflow derivation the `vault_info` resource serves.
#[test]
fn guide_issues_serves_the_effective_machine_and_type_tables() {
    let page = guide::page_by_uri("nask://guide/issues").expect("guide/issues is registered");
    assert!(
        matches!(
            page.source,
            PageSource::Runtime {
                bytes: RuntimeBytes::Hybrid { .. }
            }
        ),
        "guide/issues ships as the hybrid runtime class"
    );
    let body = served_body(page);
    // The simple default's exit rules and close wall.
    assert!(
        body.contains("| `open` | `open`, `in_progress`, `blocked`, `deferred` |"),
        "{body}"
    );
    assert!(
        body.contains("| `in_progress` | `open`, `in_progress`, `blocked`, `deferred`, `closed` |"),
        "{body}"
    );
    assert!(body.contains("May close: `in_progress`"), "{body}");
    // The full FSM reference: its rule'd transitions and escape hatch.
    assert!(
        body.contains("| `review` | `fix`, `needs_changes`, `integrate`, `blocked`, `deferred` |"),
        "{body}"
    );
    assert!(body.contains("Escape hatch: `deferred`"), "{body}");
    // The default issue type map with its hierarchy flags.
    assert!(
        body.contains("| `sub-issue` | `open` | yes | no |"),
        "{body}"
    );
    assert!(body.contains("| `epic` | `open` | no | yes |"), "{body}");
    // The live-data and tuning pointers (inline code — the form that
    // survives both renders on a hybrid page).
    assert!(body.contains("vault_info"), "{body}");
    assert!(body.contains("nask://config/workflows"), "{body}");
    assert!(body.contains("nask://config/issue-types"), "{body}");
    // The page is served from the registry URI like any other page.
    assert_eq!(page.uri, "nask://guide/issues");
}

/// The `reference/lint` hybrid: the authored policy half composes with
/// the generated rumdl catalogue; the native rule ids are exact (the
/// constant drives the vocabulary gate), the catalogue comes from the
/// pinned library, and the provenance version is build-derived — never
/// hand-typed — and NUL sentinels from validation-only schema tables never
/// render.
#[test]
fn reference_lint_serves_the_catalogue_and_exact_native_rule_ids() {
    let page = guide::page_by_uri("nask://reference/lint").expect("reference/lint is registered");
    assert!(
        matches!(
            page.source,
            PageSource::Runtime {
                bytes: RuntimeBytes::Hybrid { .. }
            }
        ),
        "reference/lint ships as the hybrid runtime class"
    );
    let body = served_body(page);
    for id in nask_core::lint::NATIVE_RULE_IDS {
        assert!(
            body.contains(&format!("`{id}`")),
            "the lint reference must name the native rule `{id}`:\n{body}"
        );
    }
    // The authored fragment's tables are set-equal to the code-owned
    // rule registries; the count derives from the sets.
    let fragment = repo_file("crates/nask-core/resources/guides/fragments/reference-lint.md");
    let disabled_rows = markdown_table_rows(section_text(&fragment, "## The default rule set"));
    let disabled: BTreeSet<String> = disabled_rows
        .iter()
        .map(|row| {
            backticked(&row[0])
                .into_iter()
                .next()
                .expect("a disabled-rule cell is backticked")
        })
        .collect();
    let expected_disabled: BTreeSet<String> = nask_core::lint::NASK_DEFAULT_DISABLE
        .iter()
        .map(|id| (*id).to_string())
        .collect();
    assert_eq!(
        disabled, expected_disabled,
        "the lint reference's disabled-rules table must equal NASK_DEFAULT_DISABLE"
    );

    let native_rows = markdown_table_rows(section_text(&fragment, "## Native rules"));
    let native: BTreeSet<String> = native_rows
        .iter()
        .map(|row| {
            backticked(&row[0])
                .into_iter()
                .next()
                .expect("a native-rule cell is backticked")
        })
        .collect();
    let mut expected_native: BTreeSet<String> = nask_core::lint::NATIVE_RULE_IDS
        .iter()
        .map(|id| (*id).to_string())
        .collect();
    expected_native.insert("SECTIONS".to_string());
    expected_native.insert("FRONTMATTER".to_string());
    assert_eq!(
        native, expected_native,
        "the lint reference's native-rules table must equal NATIVE_RULE_IDS plus the conformance pair"
    );

    let managed: BTreeSet<String> = prefix_tokens(&fragment, "MANAGED-", &['-']);
    let expected_managed: BTreeSet<String> = config::MANAGED_RULE_IDS
        .iter()
        .map(|id| (*id).to_string())
        .collect();
    assert_eq!(
        managed, expected_managed,
        "the lint reference's managed-path paragraph must name exactly config::MANAGED_RULE_IDS"
    );

    let optin_rows = markdown_table_rows(section_text(&fragment, "## Curated opt-ins"));
    assert!(!optin_rows.is_empty(), "the curated opt-ins table exists");
    for row in optin_rows {
        let rule = backticked(&row[0])
            .into_iter()
            .next()
            .expect("an opt-in rule cell is backticked");
        let catalogue_row = format!("[{rule}](https://rumdl.dev/{}/)", rule.to_lowercase());
        assert!(
            body.contains(&catalogue_row),
            "the generated rumdl catalogue must carry the opt-in rule {rule}"
        );
    }
    // The generated catalogue comes from the pinned rumdl library.
    assert!(
        body.contains("| [MD013](https://rumdl.dev/md013/)"),
        "{body}"
    );
    assert!(body.contains("MD094"), "{body}");
    // The provenance version is build-derived.
    assert!(
        body.contains(nask_core::lint::RUMDL_VERSION),
        "the catalogue stamps its provenance version:\n{body}"
    );
    // Validation-only schema sentinels must never reach the output.
    assert!(!body.contains('\u{0}'), "NUL sentinels must never render");
}

/// The served agents page documents the two discovery surfaces — the
/// listing entries' title/MIME/annotation metadata and the completions
/// capability for resource and prompt references — so the behaviour stays
/// readable without reading the server source.
#[test]
fn the_agents_page_documents_listing_metadata_and_completions() {
    let page = guide::page_by_uri("nask://guide/agents").expect("guide/agents is registered");
    let body = served_body(page);
    for fragment in [
        "title",
        "text/markdown",
        "completions",
        "completes its `name` variable",
        "ref/prompt",
        "completes a known argument from its source",
        "file_finding.severity",
        "link_records.relation",
        "search_vault.scope",
        "repair_vault.area",
        "import_docs.path",
        "An unknown prompt name, an unknown argument name, or an argument with no source completes to empty rather than erroring",
        "100-value maximum",
    ] {
        assert!(
            body.contains(fragment),
            "the agents page must carry {fragment:?}:\n{body}"
        );
    }
}

// ---------------------------------------------------------------------------
// Registry-binding gates
// ---------------------------------------------------------------------------

#[test]
fn fsm_literal_block_in_workflows_page_matches_the_status_machines() {
    let page = wiki_page("config/workflows.md");
    let blocks = fenced_yaml_blocks(&page);
    assert_eq!(
        blocks.len(),
        1,
        "the workflows page carries one status-machine YAML block"
    );
    let machine =
        StatusMachine::load_from_config(&blocks[0]).expect("the workflows YAML block loads");
    let fsm = nask_core::workflow::default_fsm();
    assert_eq!(machine.fsm, fsm.fsm, "the block selects the enforcing FSM");
    assert_eq!(
        machine.custom, fsm.custom,
        "the block's status_custom must equal default_fsm"
    );
    assert_eq!(
        machine.sequence, fsm.sequence,
        "the block's status_sequence must equal default_fsm"
    );
    assert_eq!(
        machine.exit_rules, fsm.exit_rules,
        "the block's per-status exit-rule targets must equal default_fsm"
    );

    let modes = section_text(&page, "## Three modes");
    let rows = markdown_table_rows(modes);
    let simple_row = rows
        .iter()
        .find(|row| row[0].starts_with("`simple`"))
        .expect("the simple-mode row");
    assert_eq!(simple_row.len(), 3, "the mode table has three columns");
    let behaviour = &simple_row[2];
    let simple = nask_core::workflow::default_simple();
    let stated_sequence: Vec<String> = backticked(
        behaviour
            .split_once(" forward path")
            .expect("the simple row names its forward path")
            .0,
    );
    let expected_sequence: Vec<String> = simple.sequence.iter().map(ToString::to_string).collect();
    assert_eq!(
        stated_sequence, expected_sequence,
        "the simple-machine forward path must equal default_simple's sequence"
    );
    let stated_custom: Vec<String> = backticked(
        behaviour
            .split_once(" plus ")
            .expect("the simple row names its escape hatches")
            .1
            .split_once(" escape hatches")
            .expect("the simple row names its escape hatches")
            .0,
    );
    let expected_custom: Vec<String> = simple.custom.iter().map(ToString::to_string).collect();
    assert_eq!(
        stated_custom, expected_custom,
        "the simple-machine escape hatches must equal default_simple's custom statuses"
    );
    let stated_close: Vec<String> = backticked(
        behaviour
            .split_once("close from ")
            .expect("the simple row names the close source")
            .1,
    );
    let expected_close: Vec<String> = simple
        .close_sources()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        stated_close, expected_close,
        "the simple-machine close source must equal default_simple's close sources"
    );
}

#[test]
fn default_issue_type_map_in_authored_pages_matches_the_effective_workflow() {
    let workflow = nask_core::workflow::EffectiveWorkflow::built_in_simple();
    let default_names: BTreeSet<String> = workflow
        .issue_types
        .iter()
        .map(|issue_type| issue_type.name.clone())
        .collect();
    assert!(
        !default_names.is_empty(),
        "the default type map is non-empty"
    );

    let fragment = repo_file("crates/nask-core/resources/guides/fragments/guide-issues.md");
    let fragment = fragment.split_whitespace().collect::<Vec<_>>().join(" ");
    let (_, tail) = fragment
        .split_once("the built-in default map is ")
        .expect("the issues guide states the default type map");
    let sentence = tail.split_once('.').map_or(tail, |(head, _)| head);
    let stated: BTreeSet<String> = backticked(sentence).into_iter().collect();
    assert_eq!(
        stated, default_names,
        "the issues guide's default type-map sentence must name exactly the effective workflow's types"
    );

    let default_map_claim = |anchor: &str| -> BTreeSet<String> {
        let after = fragment
            .split_once(anchor)
            .unwrap_or_else(|| panic!("the issues guide lacks {anchor:?}"))
            .1;
        let before = after
            .split_once(" in the default map)")
            .unwrap_or_else(|| panic!("no default-map claim after {anchor:?}"))
            .0;
        let tail = before.rsplit_once('(').map_or(before, |(_, tail)| tail);
        backticked(tail).into_iter().collect()
    };
    let leaf_types: BTreeSet<String> = workflow
        .issue_types
        .iter()
        .filter(|issue_type| issue_type.leaf)
        .map(|issue_type| issue_type.name.clone())
        .collect();
    assert_eq!(
        default_map_claim("`leaf: true` type is child-only"),
        leaf_types,
        "the issues guide's leaf-type claim must name exactly the effective workflow's leaf types"
    );
    let rollup_types: BTreeSet<String> = workflow
        .issue_types
        .iter()
        .filter(|issue_type| issue_type.done_when_children_done)
        .map(|issue_type| issue_type.name.clone())
        .collect();
    assert_eq!(
        default_map_claim("`done_when_children_done: true` type rolls"),
        rollup_types,
        "the issues guide's roll-up claim must name exactly the effective workflow's roll-up types"
    );

    let page = wiki_page("config/issue-types.md");
    let types_section = section_text(&page, "## `types:` — per-type machines");
    let blocks = fenced_yaml_blocks(types_section);
    assert_eq!(
        blocks.len(),
        1,
        "the types section carries one YAML example"
    );
    let example: serde_yaml::Value =
        serde_yaml::from_str(&blocks[0]).expect("the types YAML example parses");
    let mapping = example
        .get("types")
        .and_then(serde_yaml::Value::as_mapping)
        .expect("the types example declares a types mapping");
    assert!(!mapping.is_empty(), "the types example is non-empty");
    let derived: BTreeMap<&str, &nask_core::workflow::EffectiveIssueType> = workflow
        .issue_types
        .iter()
        .map(|issue_type| (issue_type.name.as_str(), issue_type))
        .collect();
    for (key, value) in mapping {
        let name = key.as_str().expect("type names are strings");
        let expected = derived.get(name).unwrap_or_else(|| {
            panic!(
                "wiki/config/issue-types.md example names `{name}`, which is not in the default type map"
            )
        });
        let entry = value.as_mapping().expect("a type entry is a mapping");
        for (field, raw) in entry {
            let field = field.as_str().expect("type keys are strings");
            match field {
                "leaf" => assert_eq!(
                    raw.as_bool(),
                    Some(expected.leaf),
                    "types.{name}.leaf example must equal the effective workflow flag"
                ),
                "initial" => assert_eq!(
                    raw.as_str(),
                    Some(expected.initial.as_str()),
                    "types.{name}.initial example must equal the effective workflow status"
                ),
                other => panic!("the types example carries an unexpected field {other:?}"),
            }
        }
    }
}

#[test]
fn builtin_doc_type_and_template_name_sets_match_across_registries_and_pages() {
    let schema: serde_yaml::Value =
        serde_yaml::from_str(resources::DEFAULT_SCHEMA_YAML).expect("the default schema parses");
    let manifest_types: BTreeSet<String> = schema
        .get("doc_types")
        .and_then(serde_yaml::Value::as_mapping)
        .expect("the default schema declares doc_types")
        .keys()
        .map(|key| {
            key.as_str()
                .expect("doc type names are strings")
                .to_string()
        })
        .collect();
    let template_names_vec = nask_core::template::builtin_doc_template_names();
    let template_names: BTreeSet<String> = template_names_vec
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    assert_eq!(
        template_names.len(),
        template_names_vec.len(),
        "built-in doc template names are unique"
    );
    assert_eq!(
        manifest_types, template_names,
        "default.yaml doc_types and BUILTIN_TEMPLATES must name the same set"
    );

    let page = wiki_page("reference/doc-types.md");
    let built_in = section_text(&page, "## Built-in types");
    let mut documented = BTreeSet::new();
    for group in built_in.split("\n### ").skip(1) {
        let (_, body) = group.split_once('\n').unwrap_or(("", group));
        let paragraph = body.split("\n\n").next().unwrap_or(body);
        let stripped = strip_parentheticals(paragraph);
        let listed = stripped.split(" — ").next().unwrap_or(&stripped);
        documented.extend(backticked(listed));
    }
    assert_eq!(
        documented, manifest_types,
        "wiki/reference/doc-types.md must list exactly the manifest's built-in doc types"
    );
}

#[test]
fn builtin_issue_template_names_match_the_authored_pages() {
    let expected_vec = nask_core::template::builtin_issue_template_names();
    let expected: BTreeSet<String> = expected_vec
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    assert_eq!(
        expected.len(),
        expected_vec.len(),
        "built-in issue template names are unique"
    );
    let fragment = repo_file("crates/nask-core/resources/guides/fragments/guide-issues.md");
    let templates_page = wiki_page("config/templates.md");
    for (label, text) in [
        ("wiki/guide/issues.md authored fragment", fragment.as_str()),
        ("wiki/config/templates.md", templates_page.as_str()),
    ] {
        let (_, tail) = text
            .split_once("The bundled issue templates are ")
            .unwrap_or_else(|| panic!("{label} states the bundled issue templates"));
        let sentence = tail.split_once('.').map_or(tail, |(head, _)| head);
        let stated: BTreeSet<String> = backticked(sentence).into_iter().collect();
        assert_eq!(
            stated, expected,
            "{label} must name exactly the built-in issue templates"
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the curated default assertions read as one checklist across the config pages"
)]
fn authored_config_pages_state_the_registry_defaults() {
    // Only defaults the authored pages actually state are compared;
    // absence is editorial, and free-text effect descriptions are not
    // gated.
    let conformance = wiki_page("config/conformance.md");
    for heading in ["### Severity rules", "### Non-severity keys"] {
        let rows = markdown_table_rows(section_text(&conformance, heading));
        assert!(!rows.is_empty(), "{heading} carries a defaults table");
        for row in rows {
            let key = backticked(&row[0])
                .into_iter()
                .next()
                .unwrap_or_else(|| panic!("{heading}: key cell is backticked: {row:?}"));
            let stated = row[1].trim().trim_matches('`');
            let expected = registry_entry(&key).default.unwrap_or("—");
            assert_eq!(
                stated, expected,
                "wiki/config/conformance.md states the default of {key}"
            );
        }
    }

    let toggle_rows = markdown_table_rows(section_text(
        &conformance,
        "## `doc_sections:` — auto sections",
    ));
    assert!(!toggle_rows.is_empty(), "the doc_sections table exists");
    let mut stated_on = BTreeSet::new();
    let mut stated_off = BTreeSet::new();
    for row in toggle_rows {
        let toggle = backticked(&row[0])
            .into_iter()
            .next()
            .expect("a doc_sections toggle name");
        match row[1].trim() {
            "on" => {
                stated_on.insert(toggle);
            }
            "off" => {
                stated_off.insert(toggle);
            }
            other => panic!("unexpected doc_sections default word {other:?}"),
        }
    }
    let registry_toggles = registry_entry("doc_sections.default.<toggle>")
        .default
        .expect("doc_sections.default.<toggle> states its default");
    let (expected_on, expected_off) = toggle_default_sets(registry_toggles);
    assert_eq!(
        stated_on, expected_on,
        "wiki/config/conformance.md's doc_sections on toggles must equal the registry default"
    );
    assert_eq!(
        stated_off, expected_off,
        "wiki/config/conformance.md's doc_sections off toggles must equal the registry default"
    );

    let block_rows = markdown_table_rows(section_text(&conformance, "## `lint.blocks`"));
    let marked: Vec<&Vec<String>> = block_rows
        .iter()
        .filter(|row| row[0].contains("(default)"))
        .collect();
    assert_eq!(
        marked.len(),
        1,
        "exactly one lint.blocks value carries the default marker"
    );
    let stated_block = backticked(&marked[0][0])
        .into_iter()
        .next()
        .expect("the default lint.blocks value is backticked");
    assert_eq!(
        stated_block,
        registry_entry("lint.blocks")
            .default
            .expect("lint.blocks default"),
        "wiki/config/conformance.md states the default lint.blocks value"
    );

    let issue_types = wiki_page("config/issue-types.md");
    let type_rows = markdown_table_rows(section_text(
        &issue_types,
        "## `types:` — per-type machines",
    ));
    assert!(!type_rows.is_empty(), "the types defaults table exists");
    for row in type_rows {
        let key = backticked(&row[0]).into_iter().next().expect("a types key");
        let stated = row[1].trim().trim_matches('`');
        let expected = registry_entry(&key).default.unwrap_or("—");
        assert_eq!(
            stated, expected,
            "wiki/config/issue-types.md states the default of {key}"
        );
    }

    let gating = wiki_page("config/gating.md");
    let (_, tail) = gating
        .split_once("Default preset: `")
        .expect("the gating page states the default preset");
    let (stated_preset, _) = tail
        .split_once('`')
        .expect("the stated preset is backticked");
    assert_eq!(
        stated_preset,
        registry_entry("tools.preset")
            .default
            .expect("tools.preset default"),
        "wiki/config/gating.md states the default tools.preset"
    );

    let paths = wiki_page("config/paths.md");
    let (_, tail) = paths
        .split_once("By default docs live at `")
        .expect("the paths page states the default docs root");
    let (stated_docs, tail) = tail
        .split_once("` and issues at `")
        .expect("the paths page states the default issues root");
    let (stated_issues, _) = tail
        .split_once('`')
        .expect("the stated issues root is backticked");
    assert_eq!(
        stated_docs,
        registry_entry("paths.docs")
            .default
            .expect("paths.docs default"),
        "wiki/config/paths.md states the default paths.docs"
    );
    assert_eq!(
        stated_issues,
        registry_entry("paths.issues")
            .default
            .expect("paths.issues default"),
        "wiki/config/paths.md states the default paths.issues"
    );

    let workflows = wiki_page("config/workflows.md");
    let (_, tail) = workflows
        .split_once("`archive.archive_statuses` defaults to `")
        .expect("the workflows page states the archive status default");
    let (stated_archive, _) = tail
        .split_once('`')
        .expect("the stated archive status list is backticked");
    assert_eq!(
        stated_archive,
        registry_entry("archive.archive_statuses")
            .default
            .expect("archive.archive_statuses default"),
        "wiki/config/workflows.md states the default archive.archive_statuses"
    );
}

#[test]
fn environment_page_lists_exactly_the_env_shadow_set() {
    let expected: BTreeSet<String> = config::ENV_SHADOWS
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    let page = wiki_page("config/environment.md");
    let rows = markdown_table_rows(section_text(&page, "## The variables nask reads"));
    assert!(!rows.is_empty(), "the environment variable table exists");
    let listed: Vec<String> = rows
        .iter()
        .map(|row| {
            backticked(&row[0])
                .into_iter()
                .next()
                .expect("a variable cell is backticked")
        })
        .collect();
    assert_eq!(
        listed.len(),
        expected.len(),
        "the environment table lists each variable once"
    );
    assert_eq!(
        listed.iter().cloned().collect::<BTreeSet<_>>(),
        expected,
        "wiki/config/environment.md must list exactly config::ENV_SHADOWS"
    );

    // Other carriers may name a subset only; every named variable must
    // still be a member of the code-owned set.
    let carriers = [
        ("wiki/config/overview.md", wiki_page("config/overview.md")),
        ("wiki/config/paths.md", wiki_page("config/paths.md")),
        ("wiki/guide/mcp.md", wiki_page("guide/mcp.md")),
        (
            "resources/prompts/vault-guide.md",
            resources::PROMPT_VAULT_GUIDE.to_string(),
        ),
        (
            "resources/misc/init-config-full.tmpl",
            resources::INIT_CONFIG_FULL.to_string(),
        ),
    ];
    for (label, text) in carriers {
        for name in env_names(&text) {
            assert!(
                expected.contains(&name),
                "{label} names {name}, which is not in config::ENV_SHADOWS"
            );
        }
    }
}

#[test]
fn query_dsl_reference_set_equals_aliases_and_state_predicates() {
    let page = wiki_page("reference/query-dsl.md");
    let rows = markdown_table_rows(section_text(&page, "## Fields"));
    assert!(!rows.is_empty(), "the query-DSL fields table exists");
    let mut actual = BTreeSet::new();
    for row in &rows {
        actual.extend(backticked(&row[0]));
        actual.extend(backticked(&row[1]));
    }
    let mut expected = BTreeSet::new();
    for &(name, aliases) in nask_core::query::DSL_FIELD_ALIASES {
        expected.insert(name.to_string());
        for &alias in aliases {
            expected.insert(alias.to_string());
        }
    }
    for predicate in nask_core::oslc::StatePredicate::ALL {
        expected.insert(predicate.wire_name().to_string());
    }
    assert_eq!(
        actual, expected,
        "wiki/reference/query-dsl.md's field and alias table must equal DSL_FIELD_ALIASES plus StatePredicate::ALL"
    );
    let predicate_row = rows
        .iter()
        .find(|row| {
            nask_core::oslc::StatePredicate::ALL
                .iter()
                .all(|predicate| row[0].contains(&format!("`{}`", predicate.wire_name())))
        })
        .expect("the query-DSL reference carries one state-predicate row");
    assert!(
        predicate_row[3].contains("reserved"),
        "the state-predicate row notes the reserved names: {:?}",
        predicate_row[3]
    );
}

#[test]
fn read_reference_table_lists_exactly_readview_all() {
    let page = wiki_page("reference/read.md");
    let rows = markdown_table_rows(section_text(&page, "## Views"));
    let listed: Vec<String> = rows
        .iter()
        .map(|row| {
            backticked(&row[0])
                .into_iter()
                .next()
                .expect("a view cell is backticked")
        })
        .collect();
    let expected: Vec<String> = ReadView::ALL
        .iter()
        .map(|view| view.wire_name().to_string())
        .collect();
    assert_eq!(
        listed.len(),
        expected.len(),
        "the read reference lists each view once"
    );
    assert_eq!(
        listed.iter().cloned().collect::<BTreeSet<_>>(),
        expected.iter().cloned().collect::<BTreeSet<_>>(),
        "wiki/reference/read.md's view table must equal ReadView::ALL"
    );
}

#[test]
fn element_op_reference_lists_exactly_the_serialised_op_tags() {
    let schema = serde_json::to_value(schemars::schema_for!(nask_core::element_ops::ElementOp))
        .expect("the ElementOp schema serializes");
    let mut tags = Vec::new();
    collect_op_consts(&schema, &mut tags);
    let schema_tags: BTreeSet<String> = tags.into_iter().collect();
    assert!(!schema_tags.is_empty(), "the schema emits op const tags");

    let page = wiki_page("reference/op.md");
    let listed: BTreeSet<String> = page.lines().filter_map(bullet_op_name).collect();
    let mut element_tags = listed;
    assert!(
        element_tags.remove("search_replace"),
        "the prose fast-follow op is documented on the reference page"
    );
    assert_eq!(
        element_tags, schema_tags,
        "wiki/reference/op.md's per-op bullets must equal the serialised ElementOp const tags"
    );
    let prose_ops: BTreeSet<String> = section_text(&page, "## Prose replacement (docs AND issues)")
        .lines()
        .filter_map(bullet_op_name)
        .collect();
    assert_eq!(
        prose_ops,
        BTreeSet::from(["search_replace".to_string()]),
        "the prose-replacement section documents the single non-ElementOp fast-follow op"
    );
}

#[test]
fn guide_page_map_matches_the_page_registry() {
    let page = wiki_page("guide/README.md");
    let rows = markdown_table_rows(section_text(&page, "## Page map"));
    assert_eq!(
        rows.len(),
        guide::PAGES.len(),
        "the page map carries one row per registry page"
    );
    let mut seen = BTreeSet::new();
    for row in &rows {
        assert_eq!(
            row.len(),
            4,
            "a page-map row has Page | Served URI | Covers | Audience: {row:?}"
        );
        let uri = backticked(&row[1])
            .into_iter()
            .next()
            .expect("a served URI cell is backticked");
        let registry_page = guide::page_by_uri(&uri)
            .unwrap_or_else(|| panic!("the page map names unknown URI {uri}"));
        assert!(
            seen.insert(uri.clone()),
            "the page map repeats the URI {uri}"
        );
        assert!(
            !row[2].trim().is_empty(),
            "the page map's Covers cell is non-empty for {uri}"
        );
        let audience_word = match registry_page.audience {
            guide::PageAudience::Both => "both",
            guide::PageAudience::HumanFirst => "human",
            guide::PageAudience::AgentFirst => "agent",
        };
        assert_eq!(
            row[3].trim(),
            audience_word,
            "the page map's audience word for {uri} must equal the registry audience"
        );
        match markdown_link(&row[0]) {
            Some((label, target)) => {
                assert_eq!(
                    label, registry_page.title,
                    "the page map's link text for {uri} must equal the registry title"
                );
                let resolved = guide::resolve_link("guide/README.md", target)
                    .unwrap_or_else(|error| panic!("the page map's link for {uri}: {error}"))
                    .unwrap_or_else(|| {
                        panic!("the page map's link for {uri} must be a relative page link")
                    });
                assert_eq!(
                    resolved, registry_page.uri,
                    "the page map's link target for {uri} must name its wiki_path"
                );
            }
            None => assert!(
                registry_page.index,
                "only the index page row omits a page link: {row:?}"
            ),
        }
    }
    assert_eq!(
        seen.len(),
        guide::PAGES.len(),
        "the page map covers every registry page"
    );
}

#[test]
fn runtime_navigation_declarations_target_served_pages() {
    let mut runtime_pages = 0usize;
    for page in guide::PAGES {
        let PageSource::Runtime { bytes } = &page.source else {
            continue;
        };
        runtime_pages += 1;
        let see_also = match bytes {
            RuntimeBytes::Generated { see_also, .. } | RuntimeBytes::Hybrid { see_also, .. } => {
                *see_also
            }
        };
        for entry in see_also {
            let target = guide::resolve_link(page.wiki_path, entry.target)
                .unwrap_or_else(|error| {
                    panic!(
                        "{}: See-also target {:?} does not resolve: {error}",
                        page.uri, entry.target
                    )
                })
                .unwrap_or_else(|| {
                    panic!(
                        "{}: See-also target {:?} is not a relative page link",
                        page.uri, entry.target
                    )
                });
            let target_page = guide::page_by_uri(&target).unwrap_or_else(|| {
                panic!(
                    "{}: See-also target resolves to the unserved URI {target}",
                    page.uri
                )
            });
            assert_eq!(
                entry.label, target_page.title,
                "{}: the See-also label must equal the target page's registry title",
                page.uri
            );
        }
    }
    assert!(
        runtime_pages > 0,
        "the registry keeps at least one runtime-rendered page"
    );
}

#[test]
fn readme_documentation_links_resolve_to_wiki_pages() {
    let readme = repo_file("README.md");
    let documentation = section_text(&readme, "## Documentation");
    let targets = guide::link_targets(documentation);
    assert!(
        !targets.is_empty(),
        "the README Documentation section carries links"
    );
    for target in targets {
        if target.starts_with('#')
            || target.starts_with("http://")
            || target.starts_with("https://")
            || target.starts_with("mailto:")
        {
            continue;
        }
        let path = target.split('#').next().unwrap_or(&target);
        let full = repo_root().join(path);
        assert!(
            full.exists(),
            "README Documentation link target must exist: {target}"
        );
        if let Some(wiki_path) = path.strip_prefix("wiki/")
            && Path::new(wiki_path)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            assert!(
                guide::page_by_wiki_path(wiki_path).is_some(),
                "README Documentation target {target} must name a registry page"
            );
        }
    }
}
