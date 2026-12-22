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
//!   that documents it (no narrative-coverage claim: the gate checks
//!   tokens, not prose).
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::{Path, PathBuf};

use nask_core::config;
use nask_core::guide::{self, PageSource, RuntimeBytes};
use nask_core::resources;
use nask_core::unified::ReadView;

/// The repository root (`crates/nask-core` → `../..`).
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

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
        ("prompts/vault-guide.md", resources::PROMPT_VAULT_GUIDE),
        ("prompts/new_adr.md", resources::PROMPT_NEW_ADR),
        ("prompts/triage_issue.md", resources::PROMPT_TRIAGE_ISSUE),
    ] {
        let findings = guide::nask_liveness_findings(text);
        assert!(
            findings.is_empty(),
            "{name} carries unresolved nask:// tokens: {findings:?}"
        );
    }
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

/// The registry families: the first segment of every `REGISTRY` key.
fn registry_roots() -> Vec<&'static str> {
    config::REGISTRY
        .iter()
        .map(|entry| entry.key.split('.').next().unwrap_or(entry.key))
        .collect()
}

/// Every dotted token whose first segment is a live `REGISTRY` family must
/// match a `REGISTRY` entry.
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
        if !config::REGISTRY
            .iter()
            .any(|entry| key_matches(entry.key, &token))
        {
            unknown.push(token);
        }
    }
    assert!(
        unknown.is_empty(),
        "the wiki tree carries config-key-shaped tokens missing from REGISTRY \
         (stale names drift): {unknown:?}"
    );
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
    assert_eq!(
        nask_core::lint::NATIVE_RULE_IDS.len(),
        31,
        "the native rule id set is pinned"
    );
    let body = served_body(page);
    for id in nask_core::lint::NATIVE_RULE_IDS {
        assert!(
            body.contains(&format!("`{id}`")),
            "the lint reference must name the native rule `{id}`:\n{body}"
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
/// capability — so the behaviour stays readable without reading the server
/// source.
#[test]
fn the_agents_page_documents_listing_metadata_and_completions() {
    let page = guide::page_by_uri("nask://guide/agents").expect("guide/agents is registered");
    let body = served_body(page);
    for fragment in ["title", "text/markdown", "completions", "100-value maximum"] {
        assert!(
            body.contains(fragment),
            "the agents page must carry {fragment:?}:\n{body}"
        );
    }
}
