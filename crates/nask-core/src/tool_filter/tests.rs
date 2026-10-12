// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Unit tests for `crate::tool_filter`, sibling-file co-located:
//! `#[cfg(test)] mod tests;` in `tool_filter.rs` points here,
//! so the source body carries no test code (privacy via `use super::*`).
#![allow(clippy::expect_used, clippy::unwrap_used)] // tests unwrap freely

use super::*;

fn test_annotations() -> Vec<ToolAnnotation> {
    vec![
        ToolAnnotation {
            name: "ping".into(),
            destructive: false,
        },
        ToolAnnotation {
            name: "vault_info".into(),
            destructive: false,
        },
        ToolAnnotation {
            name: "validate".into(),
            destructive: false,
        },
        ToolAnnotation {
            name: "read".into(),
            destructive: false,
        },
        ToolAnnotation {
            name: "edit".into(),
            destructive: true,
        },
        ToolAnnotation {
            name: "doc_read".into(),
            destructive: false,
        },
        ToolAnnotation {
            name: "doc_create".into(),
            destructive: true,
        },
        ToolAnnotation {
            name: "doc_delete".into(),
            destructive: true,
        },
        ToolAnnotation {
            name: "doc_line_insert".into(),
            destructive: true,
        },
        ToolAnnotation {
            name: "doc_line_replace".into(),
            destructive: true,
        },
        ToolAnnotation {
            name: "doc_line_remove".into(),
            destructive: true,
        },
        ToolAnnotation {
            name: "issue_create".into(),
            destructive: true,
        },
        ToolAnnotation {
            name: "issue_update".into(),
            destructive: true,
        },
        ToolAnnotation {
            name: "search".into(),
            destructive: false,
        },
        ToolAnnotation {
            name: "list".into(),
            destructive: false,
        },
    ]
}

// ------------------------------------------------------------------
// RED tests — written first
// ------------------------------------------------------------------

#[test]
fn default_all_enabled() {
    let filter = ToolFilter::new(ToolGatingConfig::default(), &test_annotations()).unwrap();
    for ann in &test_annotations() {
        assert!(
            filter.is_enabled(&ann.name, None),
            "tool {} should be enabled by default",
            ann.name
        );
    }
    assert!(filter.is_empty());
}

#[test]
fn preset_safe_denies_destructive() {
    let config = ToolGatingConfig {
        preset: Some(ToolPreset::Safe),
        ..Default::default()
    };
    let filter = ToolFilter::new(config, &test_annotations()).unwrap();

    // Non-destructive tools still enabled.
    assert!(filter.is_enabled("ping", None));
    assert!(filter.is_enabled("vault_info", None));
    assert!(filter.is_enabled("validate", None));
    assert!(filter.is_enabled("read", None));
    assert!(filter.is_enabled("read", None));
    assert!(filter.is_enabled("list", None));
    assert!(filter.is_enabled("search", None));

    // Destructive tools disabled.
    assert!(!filter.is_enabled("edit", None));
    assert!(!filter.is_enabled("doc_create", None));
    assert!(!filter.is_enabled("doc_delete", None));
    assert!(!filter.is_enabled("issue_create", None));
    assert!(!filter.is_enabled("issue_update", None));
    // The legacy doc_line wrappers are destructive edits → disabled
    // under safe gating).
    for legacy in ["doc_line_insert", "doc_line_replace", "doc_line_remove"] {
        assert!(
            !filter.is_enabled(legacy, None),
            "legacy {legacy} disabled under safe"
        );
    }
}

#[test]
fn preset_safe_reads_kebab_safe_and_rejects_read_only() {
    // The destructive-deny preset is `safe`; `read-only` is a loud
    // config error, never a silent alias — the preset still permits
    // safe tracker writes, so the old name would misstate the contract.
    let parsed: ToolPreset = serde_yaml::from_str("safe").expect("safe parses");
    assert_eq!(parsed, ToolPreset::Safe);
    assert_eq!(
        serde_yaml::to_string(&ToolPreset::Safe).unwrap().trim(),
        "safe",
        "serialization emits the new kebab name"
    );
    assert!(
        serde_yaml::from_str::<ToolPreset>("read-only").is_err(),
        "the retired preset name is rejected, not aliased"
    );
}

#[test]
fn preset_all_write_enables_all() {
    let config = ToolGatingConfig {
        preset: Some(ToolPreset::AllWrite),
        ..Default::default()
    };
    let filter = ToolFilter::new(config, &test_annotations()).unwrap();

    for ann in &test_annotations() {
        assert!(
            filter.is_enabled(&ann.name, None),
            "tool {} should be enabled in all-write",
            ann.name
        );
    }
}

#[test]
fn explicit_deny_overrides_preset() {
    let config = ToolGatingConfig {
        preset: Some(ToolPreset::All),
        deny: Some(vec!["doc_delete".into(), "issue_create".into()]),
        ..Default::default()
    };
    let filter = ToolFilter::new(config, &test_annotations()).unwrap();

    assert!(filter.is_enabled("doc_create", None)); // not denied
    assert!(!filter.is_enabled("doc_delete", None)); // denied
    assert!(!filter.is_enabled("issue_create", None)); // denied
    assert!(filter.is_enabled("issue_update", None)); // not denied
}

#[test]
fn explicit_enable_overrides_deny() {
    let config = ToolGatingConfig {
        preset: Some(ToolPreset::Safe),
        deny: Some(vec!["doc_create".into()]),
        enable: Some(vec!["doc_create".into()]),
        ..Default::default()
    };
    let filter = ToolFilter::new(config, &test_annotations()).unwrap();

    // doc_create is destructive BUT in enable list → enabled.
    assert!(filter.is_enabled("doc_create", None));
    // doc_delete is destructive, not in enable → disabled.
    assert!(!filter.is_enabled("doc_delete", None));
}

#[test]
fn unknown_tool_in_deny_is_error() {
    let config = ToolGatingConfig {
        deny: Some(vec!["nonexistent_tool".into()]),
        ..Default::default()
    };
    let err = ToolFilter::new(config, &test_annotations()).unwrap_err();
    assert!(matches!(err, ToolFilterError::UnknownTool(ref name) if name == "nonexistent_tool"));
}

#[test]
fn unknown_tool_in_enable_is_error() {
    let config = ToolGatingConfig {
        enable: Some(vec!["nonexistent_tool".into()]),
        ..Default::default()
    };
    let err = ToolFilter::new(config, &test_annotations()).unwrap_err();
    assert!(matches!(err, ToolFilterError::UnknownTool(ref name) if name == "nonexistent_tool"));
}

#[test]
fn per_client_safe() {
    let mut clients = HashMap::new();
    clients.insert(
        "agent-x".into(),
        ClientToolConfig {
            preset: Some(ToolPreset::Safe),
            ..Default::default()
        },
    );

    let config = ToolGatingConfig {
        clients: Some(clients),
        ..Default::default()
    };
    let filter = ToolFilter::new(config, &test_annotations()).unwrap();

    // Default client: all enabled.
    assert!(filter.is_enabled("doc_delete", None));

    // agent-x: destructive disabled.
    assert!(!filter.is_enabled("doc_delete", Some("agent-x")));
    assert!(filter.is_enabled("doc_read", Some("agent-x")));
}

#[test]
fn per_client_override_narrower() {
    let mut clients = HashMap::new();
    clients.insert(
        "agent-x".into(),
        ClientToolConfig {
            preset: Some(ToolPreset::All),
            deny: Some(vec!["issue_create".into()]),
            ..Default::default()
        },
    );

    let config = ToolGatingConfig {
        clients: Some(clients),
        ..Default::default()
    };
    let filter = ToolFilter::new(config, &test_annotations()).unwrap();

    // Default: all enabled.
    assert!(filter.is_enabled("issue_create", None));

    // agent-x: issue_create denied.
    assert!(!filter.is_enabled("issue_create", Some("agent-x")));
}

#[test]
fn reload_detects_change() {
    let mut filter = ToolFilter::new(ToolGatingConfig::default(), &test_annotations()).unwrap();

    // No change → reload returns false.
    let changed = filter.reload(ToolGatingConfig::default()).unwrap();
    assert!(!changed);

    // Change to safe → reload returns true.
    let config = ToolGatingConfig {
        preset: Some(ToolPreset::Safe),
        ..Default::default()
    };
    let changed = filter.reload(config).unwrap();
    assert!(changed);
    assert!(!filter.is_enabled("doc_delete", None));
}

#[test]
fn reload_rejects_invalid_config() {
    let mut filter = ToolFilter::new(ToolGatingConfig::default(), &test_annotations()).unwrap();

    let config = ToolGatingConfig {
        deny: Some(vec!["bad_tool".into()]),
        ..Default::default()
    };
    let err = filter.reload(config).unwrap_err();
    assert!(matches!(err, ToolFilterError::UnknownTool(ref name) if name == "bad_tool"));

    // Old state preserved.
    assert!(filter.is_enabled("doc_delete", None));
}

#[test]
fn enabled_tools_list() {
    let config = ToolGatingConfig {
        deny: Some(vec!["doc_delete".into()]),
        ..Default::default()
    };
    let filter = ToolFilter::new(config, &test_annotations()).unwrap();

    let enabled = filter.enabled_tools(None);
    assert!(!enabled.contains(&"doc_delete".to_string()));
    assert!(enabled.contains(&"doc_create".to_string()));
}

#[test]
fn all_enabled_no_config() {
    let filter = ToolFilter::all_enabled(&test_annotations());
    for ann in &test_annotations() {
        assert!(filter.is_enabled(&ann.name, None));
    }
}

#[test]
fn retired_routes_cover_the_frontmatter_quartet() {
    for name in [
        "doc_frontmatter_set",
        "doc_frontmatter_set_json",
        "doc_frontmatter_remove",
        "doc_category_set",
    ] {
        assert_eq!(
            retired_tool_route(name),
            Some("edit"),
            "{name} folded into edit"
        );
    }
    assert_eq!(
        retired_tool_route("edit"),
        None,
        "live tools are not retired"
    );
}

#[test]
fn retired_routes_cover_the_link_sextet() {
    // The link/wikilink mutation family folds into `edit`; the read
    // lists fold into `elements`.
    for name in [
        "doc_link_add",
        "doc_link_edit",
        "doc_link_remove",
        "doc_wikilink_add",
        "doc_wikilink_edit",
        "doc_wikilink_remove",
    ] {
        assert_eq!(
            retired_tool_route(name),
            Some("edit"),
            "{name} folded into edit"
        );
    }
    assert_eq!(
        retired_tool_route("doc_link_list"),
        Some("elements"),
        "the link read folds into elements"
    );
    assert_eq!(
        retired_tool_route("doc_wikilink_list"),
        Some("elements"),
        "the wikilink read folds into elements"
    );
}

#[test]
fn retired_routes_cover_the_element_list_family() {
    // The 12 element LIST reads route per capability: the seven kind
    // leaves fold into the ONE `elements` tool (the view value is the
    // route discriminator); the comment pair folds into `comments`;
    // the supersede pair and `issue_deps_list` route to `read`
    // (`view=meta` is their canonical op). The section/table reads stay
    // separate.
    for name in [
        "doc_codeblock_list",
        "doc_details_list",
        "doc_link_list",
        "doc_wikilink_list",
        "doc_related_list",
        "issue_related_list",
        "issue_subtask_list",
    ] {
        assert_eq!(
            retired_tool_route(name),
            Some("elements"),
            "{name} folded into elements"
        );
    }
    for name in ["doc_comment_list", "issue_comment_list"] {
        assert_eq!(
            retired_tool_route(name),
            Some("comments"),
            "{name} folded into comments"
        );
    }
    for name in [
        "doc_supersedes_list",
        "issue_supersedes_list",
        "issue_deps_list",
    ] {
        assert_eq!(
            retired_tool_route(name),
            Some("read"),
            "{name} routes to read (view=meta)"
        );
    }
    // The retired tool NAME itself is registered — the load-bearing
    // repair path for a `tools:` config naming the old element surface.
    assert_eq!(
        retired_tool_route("list_elements"),
        Some("elements"),
        "the retired list_elements name repairs to elements"
    );
}

#[test]
fn retired_routes_cover_the_block_family() {
    // The block-elements mutation family (sections, tables, items,
    // callouts, code blocks, details) folds into `edit`; the
    // codeblock/details list reads fold into `elements`; the
    // section/table reads fold into `read`'s view enum (covered by the
    // read-family test below).
    for name in [
        "doc_section_add",
        "doc_section_move",
        "doc_section_delete",
        "doc_table_insert_row",
        "doc_table_insert_column",
        "doc_item_add",
        "doc_callout_add",
        "doc_codeblock_add",
        "doc_codeblock_edit",
        "doc_codeblock_remove",
        "doc_details_add",
        "doc_details_edit",
        "doc_details_remove",
    ] {
        assert_eq!(
            retired_tool_route(name),
            Some("edit"),
            "{name} folded into edit"
        );
    }
    // The line trio folds into `edit` element ops.
    for name in ["doc_line_insert", "doc_line_replace", "doc_line_remove"] {
        assert_eq!(
            retired_tool_route(name),
            Some("edit"),
            "{name} folded into edit"
        );
    }
}

#[test]
fn retired_routes_cover_the_relationships_family() {
    // The relationships mutation family folds into `edit` on BOTH
    // entities; the comment writes fold into `comments`; the
    // related/supersedes list reads fold into `elements`.
    for name in [
        "doc_related_add",
        "doc_related_remove",
        "issue_related_add",
        "issue_related_remove",
        "doc_supersedes_add",
        "doc_supersedes_remove",
        "issue_supersedes_add",
        "issue_supersedes_remove",
    ] {
        assert_eq!(
            retired_tool_route(name),
            Some("edit"),
            "{name} folded into edit"
        );
    }
    for name in ["doc_comment_add", "issue_comment_add"] {
        assert_eq!(
            retired_tool_route(name),
            Some("comments"),
            "{name} folds into the comments tool (comment writes travel through it)"
        );
    }
}

#[test]
fn retired_routes_have_no_duplicate_names() {
    let mut names: Vec<&str> = RETIRED_TOOL_ROUTES.iter().map(|(name, _)| *name).collect();
    let total = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(
        names.len(),
        total,
        "RETIRED_TOOL_ROUTES carries duplicate rows: {names:?}"
    );
}

#[test]
fn normalize_substitutes_across_deny_enable_and_clients() {
    let mut clients = HashMap::new();
    clients.insert(
        "agent-x".into(),
        ClientToolConfig {
            preset: Some(ToolPreset::Safe),
            deny: Some(vec!["doc_frontmatter_remove".into()]),
            enable: None,
        },
    );
    let config = ToolGatingConfig {
        preset: Some(ToolPreset::All),
        deny: Some(vec![
            "doc_delete".into(),
            "doc_frontmatter_set".into(),
            "doc_category_set".into(),
        ]),
        enable: Some(vec!["doc_frontmatter_set_json".into()]),
        clients: Some(clients),
    };
    let (normalized, notes) = normalize_gating_config(config);
    assert_eq!(
        normalized.deny,
        Some(vec!["doc_delete".into(), "edit".into(), "edit".into()])
    );
    assert_eq!(normalized.enable, Some(vec!["edit".into()]));
    assert_eq!(
        normalized
            .clients
            .as_ref()
            .map(|clients| clients["agent-x"].deny.clone()),
        Some(Some(vec!["edit".to_string()]))
    );
    assert_eq!(notes.len(), 4, "one note per substitution: {notes:?}");
    // The rewritten config passes validation without the fatal unknown.
}

#[test]
fn normalize_leaves_unrelated_names_untouched() {
    let config = ToolGatingConfig {
        deny: Some(vec!["totally_bogus".into(), "vault_info".into()]),
        ..Default::default()
    };
    let (normalized, notes) = normalize_gating_config(config);
    assert!(
        notes.is_empty(),
        "unknown/live names are not rewrites: {notes:?}"
    );
    assert_eq!(
        normalized.deny,
        Some(vec!["totally_bogus".into(), "vault_info".into()])
    );
}

#[test]
fn normalize_substitutes_every_line_family_name() {
    // Doctor --fix normalization covers the three line-surgery names,
    // which fold into `edit` element ops; the read-side surface is
    // untouched and never rewritten.
    let names = ["doc_line_insert", "doc_line_replace", "doc_line_remove"];
    let config = ToolGatingConfig {
        deny: Some(names.iter().map(|name| (*name).to_string()).collect()),
        ..Default::default()
    };
    let (normalized, notes) = normalize_gating_config(config);
    assert_eq!(
        normalized.deny,
        Some(vec!["edit".to_string(); names.len()]),
        "every retired name substitutes to its successor"
    );
    assert_eq!(notes.len(), names.len(), "one note per name: {notes:?}");
}

#[test]
fn retired_routes_cover_the_read_family() {
    // The doc_read family folds into the `read` tool's `view` enum —
    // doc_read → full, doc_toc → toc, doc_section_read → section,
    // doc_table_rows → table, doc_links → links, and doc_category_get
    // + doc_frontmatter_get + doc_frontmatter_list → meta. The CLI
    // porcelain verbs stay live.
    let names = [
        "doc_read",
        "doc_toc",
        "doc_section_read",
        "doc_table_rows",
        "doc_links",
        "doc_category_get",
        "doc_frontmatter_get",
        "doc_frontmatter_list",
    ];
    for name in names {
        assert_eq!(
            retired_tool_route(name),
            Some("read"),
            "{name} folded into read"
        );
    }
    assert_eq!(
        retired_tool_route("read"),
        None,
        "the live read tool is not retired"
    );
}

#[test]
fn normalize_substitutes_every_read_family_name() {
    // Doctor --fix normalization covers all eight read-family names,
    // routing to `read`.
    let names = [
        "doc_read",
        "doc_toc",
        "doc_section_read",
        "doc_table_rows",
        "doc_links",
        "doc_category_get",
        "doc_frontmatter_get",
        "doc_frontmatter_list",
    ];
    let config = ToolGatingConfig {
        deny: Some(names.iter().map(|name| (*name).to_string()).collect()),
        ..Default::default()
    };
    let (normalized, notes) = normalize_gating_config(config);
    assert_eq!(
        normalized.deny,
        Some(vec!["read".to_string(); names.len()]),
        "every read-family name routes to read"
    );
    assert_eq!(notes.len(), names.len(), "one note per name: {notes:?}");
}

#[test]
fn normalize_substitutes_the_query_pair() {
    // The retired query pair folds into the `search` tool's scope param,
    // so doctor --fix normalizes both names onto `search`; the CLI
    // query verbs stay live leaves and the surviving `search` tool is
    // never rewritten.
    let names = ["doc_query", "issue_query"];
    let config = ToolGatingConfig {
        deny: Some(names.iter().map(|name| (*name).to_string()).collect()),
        ..Default::default()
    };
    let (normalized, notes) = normalize_gating_config(config);
    assert_eq!(
        normalized.deny,
        Some(vec!["search".to_string(); names.len()]),
        "both query names route to search"
    );
    assert_eq!(notes.len(), names.len(), "one note per name: {notes:?}");
    assert_eq!(
        retired_tool_route("doc_query"),
        Some("search"),
        "doc_query routes to search"
    );
    assert_eq!(
        retired_tool_route("issue_query"),
        Some("search"),
        "issue_query routes to search"
    );
    // The live surface is untouched.
    let live = ToolGatingConfig {
        deny: Some(vec!["search".to_string()]),
        ..Default::default()
    };
    let (normalized_live, notes_live) = normalize_gating_config(live);
    assert!(
        notes_live.is_empty(),
        "live names are never rewritten: {notes_live:?}"
    );
    assert_eq!(normalized_live.deny, Some(vec!["search".to_string()]));
}

#[test]
fn normalize_substitutes_every_relationships_family_name() {
    // Doctor --fix normalization covers
    // all ten relationships-family names.
    let names = [
        "doc_related_add",
        "doc_related_remove",
        "issue_related_add",
        "issue_related_remove",
        "doc_supersedes_add",
        "doc_supersedes_remove",
        "issue_supersedes_add",
        "issue_supersedes_remove",
        "doc_comment_add",
        "issue_comment_add",
    ];
    let config = ToolGatingConfig {
        deny: Some(names.iter().map(|name| (*name).to_string()).collect()),
        ..Default::default()
    };
    let (normalized, notes) = normalize_gating_config(config);
    assert_eq!(
        normalized.deny,
        Some(
            ["edit"; 8]
                .into_iter()
                .chain(["comments"; 2])
                .map(str::to_string)
                .collect::<Vec<String>>()
        ),
        "every retired name substitutes to its successor (the comment pair to `comments`)"
    );
    assert_eq!(notes.len(), names.len(), "one note per name: {notes:?}");
}

#[test]
fn normalize_substitutes_every_element_list_name() {
    // Doctor --fix normalization covers the whole element-list family
    // plus the retired tool name itself: the kind leaves route to
    // `elements`, the comment pair to `comments`, the edge lists to
    // `read`, and `list_elements` to `elements`.
    let names = [
        ("doc_codeblock_list", "elements"),
        ("doc_details_list", "elements"),
        ("doc_link_list", "elements"),
        ("doc_wikilink_list", "elements"),
        ("doc_related_list", "elements"),
        ("issue_related_list", "elements"),
        ("issue_subtask_list", "elements"),
        ("doc_supersedes_list", "read"),
        ("issue_supersedes_list", "read"),
        ("issue_deps_list", "read"),
        ("doc_comment_list", "comments"),
        ("issue_comment_list", "comments"),
        ("list_elements", "elements"),
    ];
    let config = ToolGatingConfig {
        deny: Some(names.iter().map(|(name, _)| (*name).to_string()).collect()),
        ..Default::default()
    };
    let (normalized, notes) = normalize_gating_config(config);
    assert_eq!(
        normalized.deny,
        Some(
            names
                .iter()
                .map(|(_, successor)| (*successor).to_string())
                .collect::<Vec<_>>()
        ),
        "every list-family name substitutes to its successor"
    );
    assert_eq!(notes.len(), names.len(), "one note per name: {notes:?}");
}
