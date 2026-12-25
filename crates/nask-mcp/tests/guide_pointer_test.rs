// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Guide pointer gates (MCP surface): every registry page is listed by
//! `resources/list`, every `nask://` token on the live tool surface
//! resolves, and the `read` tool's wire vocabulary (views and
//! parameters) is documented in the wiki tree.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use nask_core::guide;

/// The repository root (`crates/nask-mcp` → `../..`).
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

/// The concatenated wiki corpus.
fn wiki_corpus() -> String {
    fn walk(dir: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).expect("wiki directory reads") {
            let path = entry.expect("wiki entry").path();
            if path.is_dir() {
                walk(&path, out);
                continue;
            }
            if path.extension().is_some_and(|extension| extension == "md") {
                out.push(fs::read_to_string(&path).expect("wiki file reads"));
            }
        }
    }
    let root = repo_root().join("wiki");
    let mut texts = Vec::new();
    walk(&root, &mut texts);
    texts.join("\n")
}

/// A deterministic vault for the listing.
fn fixture_vault(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-mcp-guide-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

#[test]
fn resource_listing_carries_every_registry_page() {
    let dir = fixture_vault("listing");
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("fixture vault");
    let listing = nask_mcp::resource_listing(&vault).expect("the listing renders");
    let records: Vec<serde_json::Value> = listing
        .iter()
        .map(|resource| serde_json::to_value(resource).expect("the record serializes"))
        .collect();
    for page in guide::PAGES {
        let record = records
            .iter()
            .find(|record| record["uri"] == page.uri)
            .unwrap_or_else(|| panic!("resources/list omits {}", page.uri));
        assert_eq!(
            record["name"], page.title,
            "{} must list its registry title",
            page.uri
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn live_tool_surface_pointers_resolve() {
    let tools = nask_mcp::NaskServer::tool_router().list_all();
    assert!(
        tools.len() >= 21,
        "expected the live tool registry, found {}",
        tools.len()
    );
    let mut checked = 0usize;
    for tool in &tools {
        let record = serde_json::to_string(&serde_json::to_value(tool).expect("tool serializes"))
            .expect("record serializes");
        for token in guide::nask_tokens(&record) {
            checked += 1;
            assert!(
                guide::resolves_nask_token(&token),
                "tool {} advertises the unresolvable {token}",
                tool.name
            );
        }
    }
    assert!(
        checked > 0,
        "expected nask:// pointers on the live tool surface"
    );
}

#[test]
fn template_pointers_are_side_scoped() {
    for token in [
        "nask://template/docs/{name}",
        "nask://template/issues/{name}",
    ] {
        assert!(
            guide::resolves_nask_token(token),
            "the MCP surface template pointer must resolve: {token}"
        );
    }
    for token in ["nask://template/adr", "nask://template/{name}"] {
        assert!(
            !guide::resolves_nask_token(token),
            "retired unqualified template token must not resolve: {token}"
        );
    }
}

#[test]
fn read_tool_wire_vocabulary_is_documented_in_the_wiki() {
    let tools = nask_mcp::NaskServer::tool_router().list_all();
    let read = tools
        .iter()
        .find(|tool| tool.name == "read")
        .expect("the read tool is registered");
    let record = serde_json::to_value(read).expect("tool serializes");
    let schema = &record["inputSchema"];
    let props = schema["properties"]
        .as_object()
        .expect("the read schema declares properties");
    let corpus = wiki_corpus();
    for name in props.keys() {
        if name == "view" {
            continue;
        }
        // The parameter name must appear backticked in the wiki — bare
        // (`section`) or in the assignment form the read-contract text
        // uses for the opt-in flags (`map_free: true`,
        // `full_payload: true`). Either documents the wire name; a
        // parameter absent from the wiki still fails.
        let documented =
            corpus.contains(&format!("`{name}`")) || corpus.contains(&format!("`{name}:"));
        assert!(
            documented,
            "the wiki tree must document the read parameter `{name}`"
        );
    }
    let reference = props["view"]["$ref"]
        .as_str()
        .expect("the view property is a $ref")
        .trim_start_matches("#/$defs/");
    let mut names = Vec::new();
    collect_enum_names(&schema["$defs"][reference], &mut names);
    assert!(
        names.len() >= 11,
        "expected the full ReadView wire set, got {names:?}"
    );
    for name in names {
        assert!(
            corpus.contains(&format!("`{name}`")),
            "the wiki tree must document the read view `{name}`"
        );
    }
}

/// Collect every string constant in the schema tree (`enum` array
/// members and `const` values).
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
fn issue_template_examples_in_mcp_descriptors_name_registered_templates() {
    let tools = nask_mcp::NaskServer::tool_router().list_all();
    let doc_builtin: BTreeSet<String> = nask_core::template::builtin_doc_template_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    let issue_builtin: BTreeSet<String> = nask_core::template::builtin_issue_template_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    let expected_list: Vec<String> = nask_core::template::builtin_issue_template_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut listed_descriptors = 0usize;
    let mut example_uris = 0usize;
    for tool in &tools {
        let record = serde_json::to_string(&serde_json::to_value(tool).expect("tool serializes"))
            .expect("record serializes");
        let mut rest = record.as_str();
        while let Some(position) = rest.find("Built-in templates: ") {
            let after = &rest[position + "Built-in templates: ".len()..];
            let end = after
                .find([';', ')'])
                .unwrap_or_else(|| panic!("{}'s built-in template list is terminated", tool.name));
            let listed: Vec<String> = after[..end]
                .split(',')
                .map(|name| name.trim().to_string())
                .collect();
            assert_eq!(
                listed, expected_list,
                "{} must name exactly the built-in issue templates in registry order",
                tool.name
            );
            listed_descriptors += 1;
            rest = &after[end..];
        }
        for (side, builtin) in [("docs", &doc_builtin), ("issues", &issue_builtin)] {
            let marker = format!("nask://template/{side}/");
            let mut rest = record.as_str();
            while let Some(position) = rest.find(&marker) {
                let after = &rest[position + marker.len()..];
                let end = after
                    .find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')))
                    .unwrap_or(after.len());
                let name = &after[..end];
                if !name.is_empty() && builtin.contains(name) {
                    example_uris += 1;
                } else if !name.is_empty() && !name.starts_with('{') {
                    panic!(
                        "{} advertises template example {marker}{name}, which is not a built-in {side} template",
                        tool.name
                    );
                }
                if end == 0 {
                    rest = after.get(1..).unwrap_or("");
                } else {
                    rest = &after[end..];
                }
            }
        }
    }
    assert!(
        listed_descriptors > 0,
        "a live MCP tool descriptor carries the built-in issue template list"
    );
    assert!(
        example_uris > 0,
        "a live MCP tool descriptor carries a concrete side-scoped template example"
    );
}

#[test]
fn read_tool_description_view_list_equals_readview_all() {
    let tools = nask_mcp::NaskServer::tool_router().list_all();
    let read = tools
        .iter()
        .find(|tool| tool.name == "read")
        .expect("the read tool is registered");
    let description = read.description.as_deref().unwrap_or_default();
    let start = description
        .find("by view (")
        .map(|position| position + "by view (".len())
        .expect("the read description enumerates the views");
    let end = description[start..]
        .find(')')
        .map(|position| start + position)
        .expect("the view list is parenthesised");
    let listed: Vec<String> = description[start..end]
        .split(',')
        .map(|view| view.trim().to_string())
        .collect();
    let expected: Vec<String> = nask_core::unified::ReadView::ALL
        .iter()
        .map(|view| view.wire_name().to_string())
        .collect();
    assert_eq!(
        listed.len(),
        expected.len(),
        "the read description lists each view once: {listed:?}"
    );
    assert_eq!(
        listed.iter().cloned().collect::<BTreeSet<_>>(),
        expected.iter().cloned().collect::<BTreeSet<_>>(),
        "the read tool description's view list must equal ReadView::ALL"
    );
}

#[test]
fn search_description_field_filters_are_registered_query_dsl_spellings() {
    let tools = nask_mcp::NaskServer::tool_router().list_all();
    let search = tools
        .iter()
        .find(|tool| tool.name == "search")
        .expect("the search tool is registered");
    let description = search.description.as_deref().unwrap_or_default();
    let start = description
        .find("field filters (")
        .map(|position| position + "field filters (".len())
        .expect("the search description carries the field-filter examples");
    let end = description[start..]
        .find(')')
        .map(|position| start + position)
        .expect("the field-filter list is parenthesised");
    let spellings: Vec<String> = description[start..end]
        .split(',')
        .map(|item| {
            item.trim()
                .strip_suffix(':')
                .expect("a field-filter example is name:")
                .to_string()
        })
        .collect();
    assert!(
        !spellings.is_empty(),
        "the search description names at least one field filter"
    );
    let mut registered: BTreeSet<String> = BTreeSet::new();
    for &(name, aliases) in nask_core::query::DSL_FIELD_ALIASES {
        registered.insert(name.to_string());
        for &alias in aliases {
            registered.insert(alias.to_string());
        }
    }
    for predicate in &nask_core::oslc::StatePredicate::ALL {
        registered.insert(predicate.wire_name().to_string());
    }
    for spelling in &spellings {
        assert!(
            registered.contains(spelling),
            "the search description names `{spelling}:`, which is not a registered query-DSL spelling"
        );
    }
}
