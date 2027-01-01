// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Config registry + read surface: the
//! single-source registry, `list`/`get`, the loader-resolved `effective`
//! view, discovery (`where`), and candidate `check` findings.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use nask_core::config::{self, ConfigError, ConfigValueSource};
use nask_core::tool_filter::ToolAnnotation;
use nask_core::vault::Vault;

/// The known-tool table the frontends pass to the gating checks.
fn annotations() -> Vec<ToolAnnotation> {
    [
        ("read", false),
        ("edit", true),
        ("validate", false),
        ("vault_info", false),
        ("doc_create", true),
        ("doc_delete", true),
    ]
    .into_iter()
    .map(|(name, destructive)| ToolAnnotation {
        name: name.to_string(),
        destructive,
    })
    .collect()
}

/// A fresh temp vault with the minimal init config.
fn temp_vault(name: &str) -> PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-config-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "TEST").unwrap();
    dir
}

/// Append text to the vault config.
fn append_config(root: &std::path::Path, text: &str) {
    let path = root.join(".nask/nask.yaml");
    let mut current = fs::read_to_string(&path).unwrap();
    if !current.ends_with('\n') {
        current.push('\n');
    }
    current.push_str(text);
    fs::write(&path, current).unwrap();
}

#[test]
fn registry_rows_are_unique_wellformed_and_host_the_c8_seam() {
    let mut seen = BTreeSet::new();
    for entry in config::REGISTRY {
        assert!(
            seen.insert(entry.key),
            "duplicate registry key: {}",
            entry.key
        );
        assert_ne!(entry.key, "");
        assert!(
            entry.key.split('.').all(|segment| !segment.is_empty()),
            "empty dotted segment in {}",
            entry.key
        );
        assert!(!entry.effect.is_empty(), "missing effect on {}", entry.key);
        assert_ne!(entry.domain.label(), "");
    }
    // Dynamic rows carry `<...>` placeholders, so the statuses/fields
    // registry folds into this table (not a second one).
    let dynamic: Vec<&str> = config::REGISTRY
        .iter()
        .filter(|entry| entry.dynamic)
        .map(|entry| entry.key)
        .collect();
    assert!(
        dynamic.iter().any(|key| key.contains("<type>")),
        "dynamic doc/type rows present: {dynamic:?}"
    );
    assert!(
        dynamic.iter().any(|key| key.contains("<name>")),
        "dynamic field rows present: {dynamic:?}"
    );
    // Every top-level block nask reads has at least one row.
    for block in [
        "version",
        "prefix",
        "author",
        "projects",
        "paths",
        "status_fsm",
        "status_custom",
        "status_sequence",
        "status_exit_rules",
        "status_oslc_state",
        "types",
        "doc_types",
        "issue_fields",
        "disabled_templates",
        "doc_sections",
        "conformance",
        "lint",
        "archive",
        "index",
        "graph",
        "tools",
        "git_links",
    ] {
        assert!(
            config::REGISTRY
                .iter()
                .any(|entry| entry.key == block || entry.key.starts_with(&format!("{block}."))),
            "no registry row for block {block:?}"
        );
    }
}

#[test]
fn list_reports_file_default_and_unrecognized_keys() {
    let root = temp_vault("list");
    append_config(&root, "index:\n  auto: false\nbogus_top_key: 1\n");
    let vault = Vault::discover(&root).unwrap();

    let list = config::list(&vault).unwrap();
    assert_eq!(list.root, vault.root);
    assert!(list.file.ends_with(".nask/nask.yaml"));
    assert!(list.version.starts_with("sha256:"), "token minted");

    let by_key = |key: &str| {
        list.entries
            .iter()
            .find(|entry| entry.key == key)
            .unwrap_or_else(|| panic!("missing registry row {key}: run list"))
    };
    // A file-set value reads back with file source.
    let auto = by_key("index.auto");
    assert!(auto.present);
    assert_eq!(auto.value.as_deref(), Some("false"));
    assert_eq!(auto.source, ConfigValueSource::File);
    assert_eq!(auto.set_ability, "set");
    // A defaulted value reports its default and source.
    let dirty_ratio = by_key("archive.compact_dirty_ratio");
    assert!(!dirty_ratio.present);
    assert_eq!(dirty_ratio.value.as_deref(), None);
    assert_eq!(
        dirty_ratio.default.as_deref(),
        Some("unset (auto compaction off)")
    );
    assert_eq!(dirty_ratio.source, ConfigValueSource::Default);
    // Read-only and file-only verdicts are carried.
    assert_eq!(by_key("version").set_ability, "read-only");
    assert_eq!(by_key("paths.docs").set_ability, "file");
    assert_eq!(by_key("tools.preset").set_ability, "file");
    // Unknown top-level keys surface as unrecognized.
    assert_eq!(list.unrecognized, vec!["bogus_top_key".to_string()]);
}

#[test]
fn get_returns_one_row_and_suggests_close_matches() {
    let root = temp_vault("get");
    let vault = Vault::discover(&root).unwrap();

    let entry = config::get(&vault, "archive.compact_dirty_ratio").unwrap();
    assert_eq!(entry.entry.key, "archive.compact_dirty_ratio");
    assert_eq!(
        entry.entry.default.as_deref(),
        Some("unset (auto compaction off)")
    );
    // The view carries the file's current version token.
    assert_eq!(
        entry.version,
        config::version_token(&config::read_text(&vault).unwrap()),
        "get serves the token of the bytes it read"
    );

    // Concrete instances of a dynamic row resolve and report presence.
    append_config(&root, "issue_fields:\n  sprint:\n    kind: mandatory\n");
    let dynamic = config::get(&vault, "issue_fields.sprint.kind").unwrap();
    assert_eq!(dynamic.entry.key, "issue_fields.sprint.kind");
    assert!(dynamic.entry.dynamic);
    assert_eq!(dynamic.entry.value.as_deref(), Some("mandatory"));

    let unknown = config::get(&vault, "archive.archive_states").unwrap_err();
    let ConfigError::UnknownKey { key, suggestions } = unknown else {
        panic!("unknown keys must carry suggestions");
    };
    assert_eq!(key, "archive.archive_states");
    assert!(
        suggestions.iter().any(|s| s == "archive.archive_statuses"),
        "close match named: {suggestions:?}"
    );
}

#[test]
fn get_surfaces_env_shadowing_for_paths_and_author() {
    let root = temp_vault("env");
    let vault = Vault::discover(&root).unwrap();
    temp_env::with_var("NASK_DOCS_DIR", Some("elsewhere/docs"), || {
        let entry = config::get(&vault, "paths.docs").unwrap();
        assert_eq!(entry.entry.source, ConfigValueSource::Env);
        assert_eq!(entry.entry.value.as_deref(), Some("elsewhere/docs"));
        assert_eq!(entry.entry.env, Some("NASK_DOCS_DIR"));
    });
}

#[test]
fn effective_resolves_the_runtime_view() {
    let root = temp_vault("effective");
    append_config(
        &root,
        "status_fsm: true\n\
         status_custom: review,needs_changes,fix,re_review,integrate\n\
         status_sequence: open,in_progress,review,fix,re_review,integrate,closed\n\
         status_exit_rules: review:fix,needs_changes,integrate,blocked,deferred\n\
         tools:\n  deny: [edit]\n",
    );
    let vault = Vault::discover(&root).unwrap();

    let effective = config::effective(&vault, &annotations(), &["validate", "vault_info"]).unwrap();
    assert_eq!(effective.workflow.mode, "fsm");
    assert!(effective.workflow.fsm);
    assert_eq!(
        effective.workflow.sequence,
        vec![
            "open",
            "in_progress",
            "review",
            "fix",
            "re_review",
            "integrate",
            "closed"
        ]
    );
    assert_eq!(
        effective.archive.archive_statuses,
        vec!["closed".to_string()]
    );
    assert!(effective.index_auto);
    assert_eq!(effective.graph_stale_policy, "rebuild");
    assert!(effective.tools.disabled.contains(&"edit".to_string()));
    assert!(effective.tools.enabled.contains(&"read".to_string()));
    assert!(
        effective.doc_types.contains(&"adr".to_string()),
        "schema type list: {:?}",
        effective.doc_types
    );
}

#[test]
fn where_reports_discovery_and_env_overrides() {
    let root = temp_vault("where");
    let vault = Vault::discover(&root).unwrap();
    let where_is = config::where_is(&vault).unwrap();
    assert_eq!(where_is.root, vault.root);
    assert!(where_is.file.ends_with(".nask/nask.yaml"));
    assert!(where_is.exists);
    assert_eq!(
        where_is.version,
        config::version_token(&config::read_text(&vault).unwrap()),
        "where serves the token of the bytes it read"
    );
    temp_env::with_var("NASK_ISSUES_DIR", Some("alt/issues"), || {
        let shadowed = config::where_is(&vault).unwrap();
        assert!(
            shadowed
                .env
                .iter()
                .any(|(name, value)| name == "NASK_ISSUES_DIR" && value == "alt/issues")
        );
    });
}

/// A known block key present as a non-mapping must be a loud validation
/// finding for EVERY registered block key — the silent fail-open class
/// a bad-indent block (`deps:` with an unindented `close_gating:`) would
/// otherwise slip past `config check`.
#[test]
fn a_non_mapping_block_is_loud_for_every_registered_block_key() {
    let root = temp_vault("block-shapes");
    let vault = Vault::discover(&root).unwrap();

    // The DERIVED block-key set: every dotted registry key's first
    // segment. The walk is registry-driven, so a new block domain cannot
    // arrive uncovered.
    let block_keys: BTreeSet<&str> = config::REGISTRY
        .iter()
        .filter_map(|entry| {
            let mut segments = entry.key.split('.');
            let first = segments.next()?;
            segments.next().map(|_| first)
        })
        .collect();
    assert!(
        block_keys.contains("deps") && block_keys.contains("conformance"),
        "the registry carries the block keys: {block_keys:?}"
    );

    for key in &block_keys {
        let findings = config::validate_text(&vault, &format!("{key}: 5\n"), &annotations());
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains(key) && finding.contains("must be a mapping")),
            "{key}: a non-mapping block must be a loud finding: {findings:?}"
        );
    }

    // The well-formed shapes stay clean.
    let accepted = config::validate_text(&vault, "deps:\n  close_gating: block\n", &annotations());
    assert!(accepted.is_empty(), "{accepted:?}");
    fs::remove_dir_all(&root).ok();
}

#[test]
fn check_reports_candidate_loader_findings() {
    let root = temp_vault("check");
    let vault = Vault::discover(&root).unwrap();

    // The current file is clean.
    let clean = config::check(&vault, &annotations()).unwrap();
    assert!(clean.findings.is_empty(), "{:?}", clean.findings);

    // A candidate that would not load is rejected with findings (never
    // silently accepted): an unknown tool name is fatal at startup.
    let findings = config::validate_text(&vault, "tools:\n  deny: [doc_delte]\n", &annotations());
    assert!(
        findings.iter().any(|f| f.contains("doc_delte")),
        "unknown tool name must be a finding: {findings:?}"
    );

    // An invalid status machine (fsm without sequence) is a finding too.
    let findings = config::validate_text(&vault, "status_fsm: true\n", &annotations());
    assert!(
        findings
            .iter()
            .any(|f| f.to_lowercase().contains("sequence")),
        "missing sequence must be a finding: {findings:?}"
    );

    // A candidate that adds an unknown top-level key is refused: the
    // strict-by-default posture makes every top-level typo loud.
    let findings = config::validate_text(&vault, "some_future_key: 1\n", &annotations());
    assert!(
        findings
            .iter()
            .any(|finding| finding.starts_with("block_keys: ")
                && finding.contains("some_future_key")),
        "an unknown top-level key must be a finding: {findings:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────

/// Strict-by-default for unknown top-level keys: a top-level key the
/// registry does not know is loud on every surface that reads the key
/// walk — a `block_keys` finding on the candidate validator (the shared
/// seam `config check`, `vault doctor`, and `config set`/`unset` all
/// read), and the `config set` candidate refusal itself. The open-ended
/// namespaces keep their user-named children tolerant; the closed blocks
/// keep their entry-shape closure.
#[test]
fn unknown_top_level_key_is_loud_on_every_surface() {
    let root = temp_vault("strict-top-level");
    let vault = Vault::discover(&root).unwrap();

    // A stray scalar, a misspelled block name with no guard child, and a
    // misspelled key are all loud by membership — no similarity heuristic
    // decides the loud/quiet boundary.
    for key in [
        "telemetry",
        "archve",
        "conformence",
        "index_auto",
        "some_future_key",
    ] {
        let candidate = format!("{key}: 1\n");
        let findings = config::block_key_findings(&candidate);
        assert!(
            findings
                .iter()
                .any(|finding| finding.starts_with(key) && finding.contains("unknown key")),
            "{key}: an unknown top-level key must be loud: {findings:?}"
        );
        let validated = config::validate_text(&vault, &candidate, &annotations());
        assert!(
            validated
                .iter()
                .any(|finding| finding.starts_with("block_keys: ") && finding.contains(key)),
            "{key}: the candidate validator must carry it: {validated:?}"
        );
    }

    // The loudness is the whole change: a non-guard unknown key is not
    // guard-shaped, so it never refuses the close (the guard's refusal
    // rule is unchanged).
    for key in ["telemetry", "archve", "some_future_key"] {
        let refused = config::deps_key_findings(&format!("{key}: 1\n"));
        assert!(
            refused.is_empty(),
            "{key}: a non-guard unknown key must not refuse the close: {refused:?}"
        );
    }

    // The same rule reads the current file: `config check` is loud.
    append_config(&root, "telemetry: 1\n");
    let check = config::check(&vault, &annotations()).unwrap();
    assert!(
        check
            .findings
            .iter()
            .any(|finding| finding.contains("telemetry")),
        "config check must flag an unknown top-level key: {:?}",
        check.findings
    );

    // `config set` refuses a candidate carrying the unknown key: the write
    // pipeline validates the patched result through the shared seam.
    let refused = nask_core::config_edit::apply(
        &vault,
        nask_core::config_edit::ConfigOp::Set,
        "author",
        Some("alice"),
        &config::version_token(&fs::read_to_string(root.join(".nask/nask.yaml")).unwrap()),
        false,
        &annotations(),
    );
    match refused {
        Err(ConfigError::ValidationFailed { findings }) => assert!(
            findings.iter().any(|finding| finding.contains("telemetry")),
            "the set refusal names the unknown key: {findings:?}"
        ),
        other => panic!("a candidate carrying an unknown top-level key must be refused: {other:?}"),
    }

    // The open-ended namespaces keep their user-named children tolerant.
    for candidate in [
        "types:\n  my_type:\n    leaf: true\n",
        "issue_fields:\n  my_field:\n    kind: optional\n",
        "doc_types:\n  my_type:\n    sections: []\n",
        "doc_sections:\n  my_type:\n    history: true\n",
        "status_oslc_state:\n  in_progress: Inprogress\n",
        "tools:\n  clients:\n    my_client:\n      preset: safe\n",
    ] {
        let findings = config::block_key_findings(candidate);
        assert!(
            findings.is_empty(),
            "an open namespace keeps its user-named children: {candidate:?} -> {findings:?}"
        );
    }

    // The closed blocks keep their entry-shape closure: an unknown child
    // stays loud.
    let closed = config::block_key_findings("deps:\n  zz_unknown: block\n");
    assert!(
        closed
            .iter()
            .any(|finding| finding.contains("deps.zz_unknown")),
        "an unknown child of a closed block stays loud: {closed:?}"
    );

    fs::remove_dir_all(&root).ok();
}

/// The close refusal stays anchored to the guard, not to "the config fails
/// validation": a non-guard unknown top-level key is loud but never refuses
/// the close, whether its literal YAML name is plain or dotted. The guard
/// path spelled as one literal top-level key, and a guard-shaped name, stay
/// loud and refuse.
#[test]
fn top_level_loudness_does_not_refuse_a_non_guard_close() {
    // Loud but not refused: a plain typo, a dotted literal that would
    // otherwise masquerade as a `deps` child, a dotted literal whose last
    // segment spells the guard key, and a dotted literal that looks like a
    // misplaced child.
    for key in [
        "telemetry",
        "deps.whatever",
        "aaaaaa.close_gating",
        "conformance.zz_unknown",
    ] {
        let candidate = format!("{key}: 1\n");
        let loud = config::block_key_findings(&candidate);
        assert!(
            loud.iter()
                .any(|finding| finding.starts_with(key) && finding.contains("unknown key")),
            "{key}: an unknown top-level key must be loud: {loud:?}"
        );
        let refused = config::deps_key_findings(&candidate);
        assert!(
            refused.is_empty(),
            "{key}: a non-guard unknown key must not refuse the close: {refused:?}"
        );
    }

    // Loud and refused: the guard path as one literal top-level key, and a
    // guard-shaped name.
    for key in [
        "deps.close_gating",
        "close_gating",
        "clsoe_gating",
        "closeGating",
    ] {
        let candidate = format!("{key}: block\n");
        let loud = config::block_key_findings(&candidate);
        assert!(!loud.is_empty(), "{key}: must be loud: {loud:?}");
        let refused = config::deps_key_findings(&candidate);
        assert!(
            !refused.is_empty(),
            "{key}: must refuse the close: {refused:?}"
        );
    }

    // The block's own fail-closed rule is unchanged: a real unknown child
    // of the `deps` block still refuses.
    let refused = config::deps_key_findings("deps:\n  zz_unknown: 1\n");
    assert!(
        !refused.is_empty(),
        "an unknown child of the deps block still refuses: {refused:?}"
    );
}

/// A non-string top-level key is an unknown top-level key like any other:
/// loud on the key walk, the candidate validator, `config check`, and the
/// `config set` refusal.
#[test]
fn non_string_top_level_keys_are_loud() {
    let root = temp_vault("non-string-keys");
    let vault = Vault::discover(&root).unwrap();

    for (candidate, rendered) in [
        ("123: 1\n", "123"),
        ("true: 1\n", "true"),
        ("null: 1\n", "null"),
        ("[a, b]: 1\n", "[a, b]"),
    ] {
        let findings = config::block_key_findings(candidate);
        assert!(
            findings
                .iter()
                .any(|finding| finding.starts_with(rendered) && finding.contains("unknown key")),
            "{candidate:?}: a non-string top-level key must be loud: {findings:?}"
        );
        let validated = config::validate_text(&vault, candidate, &annotations());
        assert!(
            validated
                .iter()
                .any(|finding| finding.starts_with("block_keys: ") && finding.contains(rendered)),
            "{candidate:?}: the candidate validator must carry it: {validated:?}"
        );
    }

    // The same rule reads the current file: `config check` is loud.
    append_config(&root, "123: 1\n");
    let check = config::check(&vault, &annotations()).unwrap();
    assert!(
        check.findings.iter().any(|finding| finding.contains("123")),
        "config check must flag a non-string top-level key: {:?}",
        check.findings
    );

    // `config set` refuses a candidate carrying it.
    let refused = nask_core::config_edit::apply(
        &vault,
        nask_core::config_edit::ConfigOp::Set,
        "author",
        Some("alice"),
        &config::version_token(&fs::read_to_string(root.join(".nask/nask.yaml")).unwrap()),
        false,
        &annotations(),
    );
    match refused {
        Err(ConfigError::ValidationFailed { findings }) => assert!(
            findings.iter().any(|finding| finding.contains("123")),
            "the set refusal names the non-string key: {findings:?}"
        ),
        other => panic!("a non-string top-level key must refuse the set: {other:?}"),
    }

    fs::remove_dir_all(&root).ok();
}

// ─────────────────────────────────────────────────────────────────────

/// `config check` must flag an `id_length` key (the
/// `ids.rs` loud rejection) and a `git_links` value its loader
/// hard-fails on; missing either would report `config ok`.
#[test]
fn check_flags_id_length_and_broken_git_links() {
    for (name, bad) in [
        ("id-length", "id_length: 8\n"),
        ("git-links", "git_links:\n  max_commits: notanumber\n"),
    ] {
        let root = temp_vault(&format!("check-f1-{name}"));
        append_config(&root, bad);
        let vault = Vault::discover(&root).unwrap();
        let check = config::check(&vault, &annotations()).unwrap();
        assert!(
            !check.findings.is_empty(),
            "{name}: a broken config must not report ok"
        );
        let rendered = check.findings.join("\n");
        assert!(
            rendered.contains("id_length")
                || rendered.contains("max_commits")
                || rendered.contains("invalid"),
            "{name}: finding names the loader: {rendered}"
        );
    }
}

/// The unknown-key posture: inside a known block whose namespace the
/// registry closes, an unknown child key is loud; an unknown top-level key
/// is loud, whether it is a stray scalar or a known block child at the
/// wrong level (the misplaced spelling); the open-ended namespaces (type,
/// field, status, and toggle names) keep their user-named children
/// tolerant.
#[test]
fn unknown_and_misplaced_block_keys_are_loud() {
    let root = temp_vault("block-keys");
    let vault = Vault::discover(&root).unwrap();

    // The closed/open split, derived from the registry: a block whose
    // level-2 segment carries a `<...>` placeholder has a user-named
    // namespace and cannot reject unknown children.
    let mut children: std::collections::BTreeMap<&str, BTreeSet<&str>> =
        std::collections::BTreeMap::new();
    let mut open: BTreeSet<&str> = BTreeSet::new();
    for entry in config::REGISTRY {
        let mut segments = entry.key.split('.');
        let Some(block) = segments.next() else {
            continue;
        };
        let Some(child) = segments.next() else {
            continue;
        };
        if child.starts_with('<') {
            open.insert(block);
        } else {
            children.entry(block).or_default().insert(child);
        }
    }
    assert!(
        open.contains("types") && open.contains("issue_fields"),
        "the open-ended namespaces are derived: {open:?}"
    );

    for (block, known) in &children {
        if open.contains(block) {
            continue;
        }
        let candidate = format!("{block}:\n  zz_unknown_key: 1\n");
        let findings = config::block_key_findings(&candidate);
        assert!(
            findings.iter().any(
                |finding| finding.contains(&format!("{block}.zz_unknown_key"))
                    && finding.contains("unknown key")
            ),
            "{block}: an unknown child key must be loud: {findings:?}"
        );

        // The candidate validator runs the same walk.
        let validated = config::validate_text(&vault, &candidate, &annotations());
        assert!(
            validated
                .iter()
                .any(|finding| finding.starts_with("block_keys: ")
                    && finding.contains(&format!("{block}.zz_unknown_key"))),
            "{block}: the loader must report the unknown child key: {validated:?}"
        );

        // Every known child name is a misplaced-key trap at the top level.
        // A guard-shaped child is loud through the guard scan's message; the
        // other children through the misplaced-key message.
        for child in known {
            let findings = config::block_key_findings(&format!("{child}: 1\n"));
            assert!(
                findings.iter().any(|finding| {
                    finding.starts_with(child)
                        && finding.contains("unknown")
                        && finding.contains(block)
                }),
                "{child}: a misplaced `{block}` key must be loud: {findings:?}"
            );
        }
    }

    // Open-ended namespaces accept user-named children; an unknown
    // top-level key is loud.
    for block in &open {
        let findings = config::block_key_findings(&format!("{block}:\n  zz_user_name: 1\n"));
        assert!(findings.is_empty(), "{block}: {findings:?}");
    }
    assert!(
        config::block_key_findings("some_future_key: 1\n")
            .iter()
            .any(|finding| finding.contains("some_future_key") && finding.contains("unknown key")),
        "an unknown top-level key must be loud"
    );

    // The well-formed shapes stay clean.
    let accepted = config::block_key_findings("deps:\n  close_gating: block\n");
    assert!(accepted.is_empty(), "{accepted:?}");
    fs::remove_dir_all(&root).ok();
}

/// The editor schema's unknown-key posture agrees with the runtime walk:
/// an unknown top-level key is rejected, every namespace-closed block the
/// walk flags an unknown child in is closed in the schema, and every
/// open-ended namespace keeps a tolerant child level. The closed/open
/// split is derived from the registry, so a new block arrives covered and
/// a schema regeneration cannot silently re-tolerate the top level.
#[test]
fn editor_schema_unknown_key_posture_matches_the_walk() {
    let schema = nask_core::editor::nask_yaml_json_schema();
    assert_eq!(
        schema["additionalProperties"],
        serde_json::json!(false),
        "an unknown top-level key is loud; the editor schema must reject one"
    );

    // The closed/open split, derived exactly as the key-walk test above
    // derives it: a block whose level-2 segment carries a `<...>`
    // placeholder has a user-named namespace and cannot reject unknown
    // children; every other block with a declared child is closed.
    let mut children: BTreeSet<&str> = BTreeSet::new();
    let mut open: BTreeSet<&str> = BTreeSet::new();
    for entry in config::REGISTRY {
        let mut segments = entry.key.split('.');
        let Some(block) = segments.next() else {
            continue;
        };
        let Some(child) = segments.next() else {
            continue;
        };
        if child.starts_with('<') {
            open.insert(block);
        } else {
            children.insert(block);
        }
    }
    assert!(
        open.contains("types") && open.contains("issue_fields"),
        "the open-ended namespaces are derived: {open:?}"
    );

    for block in children.difference(&open) {
        assert_eq!(
            schema["properties"][block]["additionalProperties"],
            serde_json::json!(false),
            "{block} is namespace-closed; the editor schema must reject an unknown child"
        );
    }
    for block in &open {
        assert!(
            schema["properties"][block]["additionalProperties"].is_object(),
            "{block} is an open namespace: its child level stays typed, not closed"
        );
    }
}

/// The structural gate: every loader the candidate validator runs has
/// a bad-candidate row here, and every row is exercised. A loader added
/// to `validate_text` without a row fails the inventory comparison —
/// the "candidate validation misses a loader" risk made mechanical.
#[test]
fn candidate_validation_covers_every_loader() {
    let root = temp_vault("loader-coverage");
    let vault = Vault::discover(&root).unwrap();

    // (loader name, candidate that must fail it, a needle in its finding)
    let cases: &[(&str, &str, &str)] = &[
        ("workflow", "status_fsm: true\n", "sequence"),
        (
            "status_oslc_state",
            "status_oslc_state:\n  fix: Reviewed\n",
            "fix",
        ),
        ("types", "types:\n  task:\n    leaf: notabool\n", "types"),
        ("archive", "archive:\n  format: bogus\n", "archive"),
        (
            "doc_sections",
            "doc_sections:\n  default:\n    bogus: true\n",
            "doc_sections",
        ),
        (
            "schema",
            "issue_fields:\n  id:\n    kind: mandatory\n",
            "issue_fields",
        ),
        (
            "disabled_templates",
            "disabled_templates: [no-such-template]\n",
            "no-such-template",
        ),
        ("lint.blocks", "lint:\n  blocks: bogus\n", "lint.blocks"),
        ("index.auto", "index:\n  auto: notabool\n", "index.auto"),
        (
            "graph.stale_policy",
            "graph:\n  stale_policy: sometimes\n",
            "graph.stale_policy",
        ),
        ("deps", "deps:\n  close_gating: bogus\n", "bogus"),
        (
            "conformance",
            "conformance:\n  sections: loud\n",
            "conformance.sections",
        ),
        ("block_shapes", "deps: 5\n", "deps"),
        (
            "block_keys",
            "deps:\n  close_gatting: block\n",
            "close_gatting",
        ),
        ("projects", "projects: nope\n", "projects"),
        ("tools", "tools:\n  deny: [doc_delte]\n", "doc_delte"),
        ("paths", "paths:\n  docs: .\n", "paths.docs"),
        (
            "doc_types.dir",
            "doc_types:\n  doc:\n    dir: ../escape\n",
            "doc_types.doc.dir",
        ),
        (
            "managed_paths",
            "managed_paths:\n  ./README.md: raw\n",
            "./README.md",
        ),
        (
            "git_links",
            "git_links:\n  max_commits: notanumber\n",
            "git_links",
        ),
        ("id_length", "id_length: 8\n", "id_length"),
    ];
    for (name, candidate, needle) in cases {
        let findings = config::validate_text(&vault, candidate, &annotations());
        assert!(
            findings
                .iter()
                .any(|finding| finding.starts_with(&format!("{name}: "))),
            "{name}: the loader must run and prefix its finding: {findings:?}"
        );
        assert!(
            findings.iter().any(|finding| finding.contains(needle)),
            "{name}: finding must carry {needle:?}: {findings:?}"
        );
    }

    let covered: BTreeSet<&str> = cases.iter().map(|(name, _, _)| *name).collect();
    let loaders: BTreeSet<&str> = config::validated_loaders().collect();
    assert_eq!(
        covered, loaders,
        "a loader in validate_text lacks a coverage row (or vice versa)"
    );
}

#[test]
fn lint_blocks_non_string_value_is_a_loud_candidate_finding() {
    let root = temp_vault("lint-blocks-non-string");
    let vault = Vault::discover(&root).unwrap();

    let findings =
        config::validate_text(&vault, "lint:\n  blocks: {bogus: nope}\n", &annotations());
    assert_eq!(
        findings,
        vec![
            "lint.blocks: unknown lint.blocks value \"{...}\" (valid: strict, heuristic)"
                .to_string()
        ],
        "a mapping lint.blocks value must be a loud finding"
    );

    let scalar = config::validate_text(&vault, "lint:\n  blocks: bogus\n", &annotations());
    assert_eq!(
        scalar,
        vec![
            "lint.blocks: unknown lint.blocks value \"bogus\" (valid: strict, heuristic)"
                .to_string()
        ],
        "the scalar unknown value stays loud"
    );

    fs::remove_dir_all(&root).ok();
}

#[test]
fn conformance_writes_defaults_report_and_opts_into_block() {
    // The write-strictness opt-in: `conformance.writes: report | block`,
    // default `report`; an explicit `block` restores the write-time
    // rejection of newly introduced markdown and Error-severity
    // conformance findings.
    let root = temp_vault("conformance-writes");
    let vault = Vault::discover(&root).unwrap();

    // Default: `report` (resolved from the registry row).
    let entry = config::get(&vault, "conformance.writes").unwrap();
    assert_eq!(entry.entry.default.as_deref(), Some("report"));
    assert_eq!(entry.entry.source, ConfigValueSource::Default);
    assert_eq!(
        vault.conformance_writes_mode().unwrap(),
        nask_core::conformance::ConformanceWrites::Report
    );

    // Explicit opt-in: `block`.
    append_config(&root, "conformance:\n  writes: block\n");
    let entry = config::get(&vault, "conformance.writes").unwrap();
    assert_eq!(entry.entry.value.as_deref(), Some("block"));
    assert_eq!(
        vault.conformance_writes_mode().unwrap(),
        nask_core::conformance::ConformanceWrites::Block
    );

    // Unknown value: loud, never a silent fallback to `report`.
    let unknown = temp_vault("conformance-writes-unknown");
    append_config(&unknown, "conformance:\n  writes: sometimes\n");
    let unknown_vault = Vault::discover(&unknown).unwrap();
    let error = unknown_vault.conformance_writes_mode().unwrap_err();
    assert!(
        error.to_string().contains("conformance.writes"),
        "the refusal names the key: {error}"
    );
}

/// `conformance.adr_identity` is a registered conformance severity: default
/// `warn`, settable, and loud on an invalid value.
#[test]
fn conformance_adr_identity_defaults_to_warn_and_is_settable() {
    let root = temp_vault("conformance-adr-identity");
    let vault = Vault::discover(&root).unwrap();

    let entry = config::get(&vault, "conformance.adr_identity").unwrap();
    assert_eq!(entry.entry.default.as_deref(), Some("warn"));
    assert_eq!(entry.entry.source, ConfigValueSource::Default);

    append_config(&root, "conformance:\n  adr_identity: error\n");
    let entry = config::get(&vault, "conformance.adr_identity").unwrap();
    assert_eq!(entry.entry.value.as_deref(), Some("error"));

    let findings = config::validate_text(
        &vault,
        "conformance:\n  adr_identity: loud\n",
        &annotations(),
    );
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("conformance.adr_identity")),
        "an invalid severity is loud: {findings:?}"
    );
}

/// The `conformance:` values the editor schema constrains are loud on the
/// checker too: an unparseable severity, an unknown `writes` policy, and
/// a non-boolean `strict` all fail `config check` instead of falling back
/// to the defaults, so the checker and the schema agree. The runtime
/// readers stay tolerant — the checker is where the typo becomes visible.
#[test]
fn conformance_values_are_loud_on_the_checker() {
    let root = temp_vault("conformance-values");
    let vault = Vault::discover(&root).unwrap();

    for (candidate, needle) in [
        (
            "conformance:\n  blocked_cycle: loud\n",
            "conformance.blocked_cycle",
        ),
        ("conformance:\n  sections: loud\n", "conformance.sections"),
        ("conformance:\n  writes: nope\n", "conformance.writes"),
        ("conformance:\n  strict: maybe\n", "conformance.strict"),
        ("conformance:\n  reltarget: 3\n", "conformance.reltarget"),
    ] {
        let findings = config::validate_text(&vault, candidate, &annotations());
        assert!(
            findings.iter().any(|finding| finding.contains(needle)),
            "{candidate:?} must be loud: {findings:?}"
        );
    }

    // `config check` reads the file, so the same two values reject there.
    for (name, block, needle) in [
        (
            "blocked-cycle",
            "conformance:\n  blocked_cycle: loud\n",
            "conformance.blocked_cycle",
        ),
        (
            "writes",
            "conformance:\n  writes: nope\n",
            "conformance.writes",
        ),
    ] {
        let dir = temp_vault(&format!("conformance-check-{name}"));
        append_config(&dir, block);
        let check = config::check(&Vault::discover(&dir).unwrap(), &annotations()).unwrap();
        assert!(
            check
                .findings
                .iter()
                .any(|finding| finding.contains(needle)),
            "{block:?} must reject on `config check`: {:?}",
            check.findings
        );
    }

    // The valid spellings stay green, the legacy `warning` alias included.
    for candidate in [
        "conformance:\n  blocked_cycle: warn\n  writes: block\n  strict: true\n",
        "conformance:\n  sections: warning\n",
    ] {
        let findings = config::validate_text(&vault, candidate, &annotations());
        assert!(
            findings.is_empty(),
            "{candidate:?} must stay green: {findings:?}"
        );
    }
}

/// The key-placement class for config block/key names: a misspelled block
/// name carrying the guard child, a guard-shaped key, a known block child
/// out of position, and a bare misspelled block name are all loud, while a
/// real workspace config stays green. The decider is membership — an
/// unknown top-level key is loud (see `config::block_key_findings`).
#[test]
fn near_miss_block_names_and_unrelated_top_level_keys_are_loud() {
    let root = temp_vault("near-miss");
    let vault = Vault::discover(&root).unwrap();

    // The review fixture: a misspelled `deps` block name carrying the
    // guard child. `dependencies` sits far outside any sane
    // name-similarity threshold (`deps` ↔ `dependencies` diverge by eight
    // edits over twelve characters), so the guard child is what closes
    // this spelling — exactly the fail-open the finding reproduced.
    for block in ["dependencies", "debs", "dep", "deps_", "Deps", "dependency"] {
        let candidate = format!("{block}:\n  close_gating: block\n");
        let findings = config::block_key_findings(&candidate);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "{block}: a misspelled block name must be loud: {findings:?}"
        );
        let validated = config::validate_text(&vault, &candidate, &annotations());
        assert!(
            validated
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "{block}: the candidate validator must carry it: {validated:?}"
        );
    }

    // A bare scalar spelling of a near-miss block name (no guard child) is
    // loud: the loud/quiet boundary is membership, so the typo is reported
    // whether or not it carries the guard child.
    for block in ["debs", "dep", "deps_", "Deps", "conformence", "archiv"] {
        let findings = config::block_key_findings(&format!("{block}: 1\n"));
        assert!(
            findings
                .iter()
                .any(|finding| finding.starts_with(block) && finding.contains("unknown key")),
            "{block}: a bare near-miss block name is loud: {findings:?}"
        );
    }

    // A near-miss of the guard key name itself, at the top level.
    let typo = config::block_key_findings("close_gatting: block\n");
    assert!(
        typo.iter().any(|finding| finding.contains("close_gatting")),
        "a near-miss guard key must be loud: {typo:?}"
    );

    // A real workspace config (nask-dev's `.nask/nask.yaml`, the FSM plus
    // the classification fields) stays green.
    let real = "\
version: \"1\"
prefix: NASK
status_fsm: true
status_custom: review,needs_changes,fix,re_review,integrate
status_sequence: open,in_progress,review,fix,re_review,integrate,closed
status_exit_rules: review:fix,needs_changes,integrate,blocked,deferred
status_oslc_state:
  in_progress: Inprogress
  review: Reviewed
issue_fields:
  severity:
    kind: optional
    enum_values: [Blocker, Critical, Major, Minor, SeverityUnassigned]
";
    let real_findings = config::block_key_findings(real);
    assert!(
        real_findings.is_empty(),
        "a real config stays green: {real_findings:?}"
    );

    // The open-ended namespaces keep their tolerance: a user-named child
    // that happens to spell the guard key (`close_gating` as a field or
    // type name) is user data, not a misplaced opt-in.
    for candidate in [
        "issue_fields:\n  close_gating:\n    kind: optional\n",
        "types:\n  close_gating:\n    leaf: true\n",
        "doc_sections:\n  close_gating:\n    history: true\n",
        "doc_types:\n  close_gating:\n    sections: []\n",
    ] {
        let findings = config::block_key_findings(candidate);
        assert!(
            findings.is_empty(),
            "an open namespace keeps its tolerance: {candidate:?} -> {findings:?}"
        );
        let refused = config::deps_key_findings(candidate);
        assert!(
            refused.is_empty(),
            "an open-namespace user name never refuses the close: {candidate:?} -> {refused:?}"
        );
    }

    // The well-formed guard and the round-2 spellings are unchanged.
    for accepted in [
        "deps:\n  close_gating: block\n",
        "deps: {}\n",
        "types:\n  task:\n    leaf: true\n",
    ] {
        let findings = config::block_key_findings(accepted);
        assert!(
            findings.is_empty(),
            "well-formed stays green: {accepted:?} -> {findings:?}"
        );
    }

    fs::remove_dir_all(&root).ok();
}

/// The unified near-match boundary, both directions: the guard-key
/// spelling rule is position-independent (the top level and the in-block
/// walk agree), the round-3 block-name spellings stay loud and refuse, a
/// declared child of a strict domain out of position is loud by
/// membership, and a bare misspelled block name is loud too.
#[test]
fn guard_near_miss_is_position_independent_and_unrelated_keys_are_loud() {
    let root = temp_vault("near-miss-unified");
    let vault = Vault::discover(&root).unwrap();

    // FALSE NEGATIVE: a guard-key spelling that is loud as a block child
    // must be equally loud at the top level, and the guard must refuse it
    // in both positions.
    for name in [
        "closeGating",
        "clsoe_gating",
        "closegatinng",
        "close_gating_",
        "Close_Gating",
    ] {
        let top = config::block_key_findings(&format!("{name}: block\n"));
        assert!(
            top.iter().any(|finding| finding.contains("close_gating")),
            "top-level `{name}` must be loud: {top:?}"
        );
        let in_block = config::block_key_findings(&format!("deps:\n  {name}: block\n"));
        assert!(
            in_block
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "in-block `{name}` must be loud: {in_block:?}"
        );
        let refused = config::deps_key_findings(&format!("{name}: block\n"));
        assert!(
            refused
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "the guard must refuse a top-level `{name}`: {refused:?}"
        );
        let validated = config::validate_text(&vault, &format!("{name}: block\n"), &annotations());
        assert!(
            validated
                .iter()
                .any(|finding| finding.starts_with("block_keys: ")),
            "the candidate validator must carry top-level `{name}`: {validated:?}"
        );
    }

    // The round-3 block-name spellings stay loud and refuse.
    for name in [
        "dependencies",
        "debs",
        "dep",
        "deps_",
        "Deps",
        "deps2",
        "depts",
        "dependency",
    ] {
        let candidate = format!("{name}:\n  close_gating: block\n");
        let findings = config::block_key_findings(&candidate);
        assert!(!findings.is_empty(), "`{name}` must be loud: {findings:?}");
        let refused = config::deps_key_findings(&candidate);
        assert!(
            refused
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "the guard must refuse `{name}`: {refused:?}"
        );
    }

    // A guard child nested under unknown keys stays loud at any depth.
    let nested = config::block_key_findings("foo:\n  bar:\n    close_gating: block\n");
    assert!(
        nested
            .iter()
            .any(|finding| finding.contains("close_gating")),
        "a nested guard child must be loud: {nested:?}"
    );
    let nested_refused = config::deps_key_findings("foo:\n  bar:\n    close_gating: block\n");
    assert!(
        nested_refused
            .iter()
            .any(|finding| finding.contains("close_gating")),
        "the guard must refuse a nested guard child: {nested_refused:?}"
    );

    // The position rule generalises past the guard key: a declared child of
    // a namespace-closed domain out of position is loud by membership.
    let misplaced = config::block_key_findings("conformace:\n  writes: block\n");
    assert!(
        misplaced
            .iter()
            .any(|finding| finding.contains("conformance") && finding.contains("writes")),
        "a declared child of a closed domain out of position must be loud: {misplaced:?}"
    );

    // A bare misspelled block name with no guard child is loud: the
    // loud/quiet boundary is membership, so it does not depend on the
    // guard child.
    for candidate in ["debs: 1\n", "debs:\n"] {
        let findings = config::block_key_findings(candidate);
        assert!(
            findings
                .iter()
                .any(|finding| finding.starts_with("debs") && finding.contains("unknown key")),
            "a bare misspelled block name is loud: {candidate:?} -> {findings:?}"
        );
    }

    fs::remove_dir_all(&root).ok();
}

/// The guard-name rule is membership, not similarity: the guard key's exact
/// name, or the same name after case/separator normalisation
/// (`CLOSE_GATING`, `CLOSE-GATING`, `close_GATING`, `CLOSE_gating`,
/// `Close_Gating`, `closegating`, `close_gating`), is guard-shaped — loud on
/// the key walk and refused by the guard — at the top level, inside `deps`,
/// and under a misspelled block name. The guard-shape false-positive set stays
/// empty: the curated legitimate keys and a bare misspelled block name are
/// loud on the key walk but never refused by the guard.
#[test]
fn guard_name_membership_is_case_and_separator_insensitive() {
    let root = temp_vault("guard-membership");
    let vault = Vault::discover(&root).unwrap();

    for name in [
        "CLOSE_GATING",
        "CLOSE-GATING",
        "close_GATING",
        "CLOSE_gating",
        "Close_Gating",
        "closegating",
        "close_gating",
    ] {
        let top = config::block_key_findings(&format!("{name}: block\n"));
        assert!(
            top.iter().any(|finding| finding.contains("close_gating")),
            "top-level `{name}` must be loud: {top:?}"
        );
        let refused = config::deps_key_findings(&format!("{name}: block\n"));
        assert!(
            refused
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "the guard must refuse top-level `{name}`: {refused:?}"
        );
        let validated = config::validate_text(&vault, &format!("{name}: block\n"), &annotations());
        assert!(
            validated
                .iter()
                .any(|finding| finding.starts_with("block_keys: ")),
            "the candidate validator must carry top-level `{name}`: {validated:?}"
        );

        // The same spelling inside `deps` is an unknown child of a closed
        // namespace — loud and refused — except the exact guard key, which is
        // the one valid path and stays green.
        if name == "close_gating" {
            let valid = config::block_key_findings("deps:\n  close_gating: block\n");
            assert!(valid.is_empty(), "the valid path stays green: {valid:?}");
        } else {
            let in_block = config::block_key_findings(&format!("deps:\n  {name}: block\n"));
            assert!(
                in_block.iter().any(|finding| finding.contains(name)),
                "in-block `{name}` must be loud: {in_block:?}"
            );
            let in_block_refused = config::deps_key_findings(&format!("deps:\n  {name}: block\n"));
            assert!(
                in_block_refused
                    .iter()
                    .any(|finding| finding.contains(name)),
                "the guard must refuse in-block `{name}`: {in_block_refused:?}"
            );
        }

        // A misspelled block name carrying the case/separator variant child.
        let misspelled = config::block_key_findings(&format!("dependencies:\n  {name}: block\n"));
        assert!(
            misspelled
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "`dependencies: {{{name}: block}}` must be loud: {misspelled:?}"
        );
        let misspelled_refused =
            config::deps_key_findings(&format!("dependencies:\n  {name}: block\n"));
        assert!(
            misspelled_refused
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "the guard must refuse `dependencies: {{{name}: block}}`: {misspelled_refused:?}"
        );
    }

    // The guard-shape false-positive set stays empty: the curated legitimate
    // keys and a bare misspelled block name are loud as unknown top-level
    // keys, but never guard-shaped, so they never refuse the close.
    for candidate in [
        "auth: 1\n",
        "versioning: 1\n",
        "link: 1\n",
        "index_auto: true\n",
        "debs: 1\n",
        "conformence: 1\n",
        "archiv: 1\n",
    ] {
        let findings = config::block_key_findings(candidate);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("unknown key")),
            "an unrelated top-level key is loud: {candidate:?} -> {findings:?}"
        );
        let refused = config::deps_key_findings(candidate);
        assert!(
            refused.is_empty(),
            "an unrelated key is never guard-shaped: {candidate:?} -> {refused:?}"
        );
    }

    fs::remove_dir_all(&root).ok();
}

/// A guard child carried inside a sequence under an unknown key is walked the
/// same as a mapping-borne one — mapping-in-sequence, sequence-in-sequence,
/// and sequence-in-mapping — so it is loud on the key walk and refused by the
/// guard.
#[test]
fn sequence_borne_guard_children_are_walked() {
    let root = temp_vault("guard-sequence");
    let _ = Vault::discover(&root).unwrap();

    for candidate in [
        "foo:\n  - close_gating: block\n",
        "foo:\n  - - close_gating: block\n",
        "foo:\n  - bar:\n      close_gating: block\n",
        "foo:\n  bar:\n    - close_gating: block\n",
        "foo:\n  - bar:\n      - close_gating: block\n",
    ] {
        let findings = config::block_key_findings(candidate);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "a sequence-borne guard child must be loud: {candidate:?} -> {findings:?}"
        );
        let refused = config::deps_key_findings(candidate);
        assert!(
            refused
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "the guard must refuse a sequence-borne guard child: {candidate:?} -> {refused:?}"
        );
    }

    fs::remove_dir_all(&root).ok();
}

/// The one guard-shape scan covers the whole document, so a guard-shaped key
/// inside a known block whose value is not a mapping — `archive:` as a
/// sequence, or a non-mapping `archive.archive_statuses` — is loud on the key
/// walk and refused by the guard. These are the positions the earlier
/// position-specific checks left loud-but-not-refused.
#[test]
fn guard_keys_inside_known_blocks_are_loud_and_refused() {
    let root = temp_vault("guard-known-blocks");
    let _ = Vault::discover(&root).unwrap();

    for candidate in [
        "archive:\n  - close_gating: block\n",
        "archive:\n  archive_statuses:\n    - close_gating: block\n",
    ] {
        let findings = config::block_key_findings(candidate);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "a guard key inside a known block must be loud: {candidate:?} -> {findings:?}"
        );
        let refused = config::deps_key_findings(candidate);
        assert!(
            refused
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "the guard must refuse a guard key inside a known block: {candidate:?} -> {refused:?}"
        );
    }

    fs::remove_dir_all(&root).ok();
}

#[test]
fn config_list_names_retired_archive_keys_as_unrecognized() {
    // The discovery surface must not report a healthy list while the vault
    // cannot load: retired keys under the known `archive:` block are named.
    let root = temp_vault("retired-unrecognized");
    append_config(
        &root,
        "archive:\n  hard_limit: 1000\n  retention:\n    max_lines: 5\n",
    );
    let vault = Vault::discover(&root).unwrap();
    let listed = config::list(&vault).unwrap();
    for key in ["archive.hard_limit", "archive.retention"] {
        assert!(
            listed.unrecognized.iter().any(|listed| listed == key),
            "unrecognized must name {key}: {:?}",
            listed.unrecognized
        );
    }
    fs::remove_dir_all(&root).ok();
}

/// The in-place register is ONE structured registry row (a mapping), so
/// every config surface covers it without a second key list: the row
/// itself, `config list`/`config get`, the generated reference page and
/// the editor schema. `config set` grows no structured editor for it.
#[test]
fn managed_paths_is_one_registry_row_covering_every_config_surface() {
    let rows: Vec<&config::ConfigEntry> = config::REGISTRY
        .iter()
        .filter(|entry| entry.key == "managed_paths")
        .collect();
    assert_eq!(rows.len(), 1, "one row, not a per-path row family");
    let row = rows[0];
    assert_eq!(row.domain.label(), "paths");
    assert_eq!(row.kind.label(), "map");
    assert_eq!(row.strictness.label(), "fatal");
    assert_eq!(row.set_ability.label(), "file");
    assert!(!row.dynamic, "the register is not a `<path>` dynamic row");
    assert!(row.env.is_none(), "no environment shadow");

    let root = temp_vault("managed-row");
    append_config(&root, "managed_paths:\n  README.md: raw\n");
    let vault = Vault::discover(&root).unwrap();

    let listed = config::list(&vault).unwrap();
    let entry = listed
        .entries
        .iter()
        .find(|entry| entry.key == "managed_paths")
        .unwrap();
    assert_eq!(entry.kind, "map");
    assert!(entry.present);
    assert_eq!(entry.source, ConfigValueSource::File);
    assert!(
        entry
            .raw
            .as_deref()
            .unwrap_or_default()
            .contains("README.md: raw"),
        "the raw rendering carries the block: {:?}",
        entry.raw
    );
    assert_eq!(
        config::get(&vault, "managed_paths").unwrap().entry.kind,
        "map"
    );

    // The reference page IS the registry, so the row renders there.
    let page = config::reference_page();
    assert!(page.contains("`managed_paths`"), "the row renders");
    assert!(page.contains(row.effect), "with its effect");

    // The editor schema documents the block as a mapping of path to type
    // name (the registry coverage gate asserts the key walk).
    let schema: serde_json::Value =
        serde_json::from_str(nask_core::resources::NASK_YAML_SCHEMA).unwrap();
    assert_eq!(schema["properties"]["managed_paths"]["type"], "object");
    assert_eq!(
        schema["properties"]["managed_paths"]["additionalProperties"]["type"],
        "string"
    );

    // Per-entry management belongs to the docs domain: `config set` has no
    // structured editor for the block.
    let token = config::version_token(&fs::read_to_string(root.join(".nask/nask.yaml")).unwrap());
    let refused = nask_core::config_edit::apply(
        &vault,
        nask_core::config_edit::ConfigOp::Set,
        "managed_paths",
        Some("raw"),
        &token,
        false,
        &annotations(),
    );
    assert!(
        refused.is_err(),
        "config set must refuse the register block"
    );
    assert!(
        refused.unwrap_err().to_string().contains("managed_paths"),
        "the refusal names the key"
    );

    fs::remove_dir_all(&root).ok();
}

/// `config check` reports a register fatal on the current file, and every
/// fatal names its key.
#[test]
fn config_check_reports_a_fatal_register_by_key() {
    let root = temp_vault("managed-check");
    let vault = Vault::discover(&root).unwrap();
    append_config(&root, "managed_paths:\n  ./README.md: raw\n");
    let check = config::check(&vault, &annotations()).unwrap();
    assert!(
        check
            .findings
            .iter()
            .any(|finding| finding.contains("./README.md")
                && finding.contains("vault-root-relative")),
        "the register fatal is a check finding: {:?}",
        check.findings
    );
    fs::remove_dir_all(&root).ok();
}

// ---------------------------------------------------------------------------
// The register record patch: one literal key, through the block patcher,
// under the config lock. `config set` never grows a structured editor for
// the block, so this is the one write path that adds or removes an entry.
// ---------------------------------------------------------------------------

#[test]
fn set_managed_path_writes_one_literal_key_and_preserves_every_comment() {
    let root = temp_vault("managed-patch-set");
    append_config(
        &root,
        "# Register policy: comment line one\n# and comment line two.\nmanaged_paths:\n  README.md: raw\n",
    );
    append_config(
        &root,
        "# Trailing comment for the index block.\nindex:\n  auto: true\n",
    );
    let vault = Vault::discover(&root).unwrap();
    let before = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();

    let result =
        nask_core::config_edit::set_managed_path(&vault, "AGENTS.md", "raw", &annotations())
            .unwrap();
    assert!(result.changed);
    assert_eq!(result.key, "AGENTS.md");
    assert_eq!(result.old, None);
    assert_eq!(result.new.as_deref(), Some("raw"));

    let after = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();
    for comment in [
        "# Register policy: comment line one",
        "# and comment line two.",
        "# Trailing comment for the index block.",
    ] {
        assert!(after.contains(comment), "the comment survives: {comment}");
    }
    assert!(
        after.contains("index:\n  auto: true"),
        "unrelated keys survive"
    );
    assert!(
        after.contains("README.md: raw"),
        "the existing entry survives"
    );
    let register = config::managed_paths_register(&after);
    assert_eq!(
        register.keys().collect::<Vec<&str>>(),
        vec!["README.md", "AGENTS.md"],
        "the new key is appended in declaration order"
    );
    assert_ne!(after, before);
    fs::remove_dir_all(&root).ok();
}

#[test]
fn set_managed_path_stores_a_dotted_stem_as_one_literal_key() {
    let root = temp_vault("managed-patch-dotted");
    append_config(&root, "managed_paths:\n  README.md: raw\n");
    let vault = Vault::discover(&root).unwrap();

    nask_core::config_edit::set_managed_path(&vault, "notes/README.v2.md", "raw", &annotations())
        .unwrap();

    let after = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();
    // The dotted-path splitter would have produced three segments and a
    // nested mapping; the literal key is one line.
    assert!(
        after.contains("notes/README.v2.md: raw"),
        "the key is stored whole: {after}"
    );
    let register = config::managed_paths_register(&after);
    assert_eq!(
        register.keys().collect::<Vec<&str>>(),
        vec!["README.md", "notes/README.v2.md"]
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn set_managed_path_replaces_an_existing_entrys_type_and_preserves_order_and_comments() {
    let root = temp_vault("managed-patch-replace");
    append_config(
        &root,
        "# Register policy survives a type change.\nmanaged_paths:\n  README.md: raw\n  AGENTS.md: raw\n",
    );
    let vault = Vault::discover(&root).unwrap();
    let before = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();

    let result =
        nask_core::config_edit::set_managed_path(&vault, "README.md", "readme", &annotations())
            .unwrap();
    assert!(result.changed);
    assert_eq!(result.key, "README.md");
    assert_eq!(result.old.as_deref(), Some("raw"));
    assert_eq!(result.new.as_deref(), Some("readme"));

    let after = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();
    assert!(
        after.contains("# Register policy survives a type change."),
        "{after}"
    );
    assert!(after.contains("  README.md: readme"), "{after}");
    assert!(after.contains("  AGENTS.md: raw"), "{after}");
    assert!(
        after.find("README.md").unwrap() < after.find("AGENTS.md").unwrap(),
        "declaration order is preserved: {after}"
    );
    let register = config::managed_paths_register(&after);
    assert_eq!(register.get("README.md").unwrap().declared_type, "readme");
    assert_eq!(register.get("AGENTS.md").unwrap().declared_type, "raw");
    assert_ne!(after, before);

    let result =
        nask_core::config_edit::set_managed_path(&vault, "README.md", "readme", &annotations())
            .unwrap();
    assert!(!result.changed, "the same value is a byte-stable no-op");
    assert_eq!(
        fs::read_to_string(root.join(".nask/nask.yaml")).unwrap(),
        after
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn remove_managed_path_removes_one_literal_key_and_keeps_the_rest() {
    let root = temp_vault("managed-patch-remove");
    append_config(
        &root,
        "# Register policy survives the removal.\nmanaged_paths:\n  README.md: raw\n  notes/README.v2.md: raw\n",
    );
    let vault = Vault::discover(&root).unwrap();

    let result =
        nask_core::config_edit::remove_managed_path(&vault, "notes/README.v2.md", &annotations())
            .unwrap();
    assert!(result.changed);
    assert_eq!(result.old.as_deref(), Some("raw"));

    let after = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();
    assert!(
        after.contains("# Register policy survives the removal."),
        "{after}"
    );
    let register = config::managed_paths_register(&after);
    assert_eq!(register.keys().collect::<Vec<&str>>(), vec!["README.md"]);

    // A key the register does not declare is a byte-stable no-op.
    let stable =
        nask_core::config_edit::remove_managed_path(&vault, "GONE.md", &annotations()).unwrap();
    assert!(!stable.changed);
    assert_eq!(
        fs::read_to_string(root.join(".nask/nask.yaml")).unwrap(),
        after,
        "a no-op removal writes nothing"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn a_register_patch_the_loader_would_reject_writes_nothing() {
    let root = temp_vault("managed-patch-rejected");
    append_config(&root, "managed_paths:\n  README.md: raw\n");
    let vault = Vault::discover(&root).unwrap();
    let before = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();

    // An entry inside the docs root is a fatal register overlap: the patch
    // validates its candidate and refuses, so the file keeps its bytes.
    let refused =
        nask_core::config_edit::set_managed_path(&vault, "docs/inside.md", "raw", &annotations());
    assert!(refused.is_err(), "the candidate is rejected");
    assert_eq!(
        fs::read_to_string(root.join(".nask/nask.yaml")).unwrap(),
        before,
        "a rejected patch writes nothing"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn rekey_managed_path_rewrites_a_case_only_key_in_one_candidate() {
    let root = temp_vault("managed-rekey-case");
    fs::write(root.join("README.md"), "# Readme\n").unwrap();
    append_config(
        &root,
        "# Register policy survives the rekey.\nmanaged_paths:\n  FIRST.md: raw\n  readme.md: raw\n  LAST.md: raw\n",
    );
    append_config(
        &root,
        "# Trailing comment for the index block.\nindex:\n  auto: true\n",
    );
    let vault = Vault::discover(&root).unwrap();
    let before_file = fs::read(root.join("README.md")).unwrap();
    let before = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();

    // The paired set-then-remove validates an intermediate candidate that
    // declares both case twins, so it refuses before writing anything.
    let stopped = nask_core::config_edit::rewrite_managed_path(
        &vault,
        "readme.md",
        "README.md",
        "raw",
        &annotations(),
    );
    assert!(stopped.is_err(), "the intermediate candidate is fatal");
    assert_eq!(
        fs::read_to_string(root.join(".nask/nask.yaml")).unwrap(),
        before,
        "the refused paired rewrite writes nothing"
    );

    let result = nask_core::config_edit::rekey_managed_path(
        &vault,
        "readme.md",
        "README.md",
        "raw",
        &annotations(),
    )
    .unwrap();
    assert!(result.changed, "the key was rewritten");
    assert_eq!(result.key, "README.md");
    assert_eq!(result.old.as_deref(), Some("raw"));
    assert_eq!(result.new.as_deref(), Some("raw"));

    let after = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();
    for comment in [
        "# Register policy survives the rekey.",
        "# Trailing comment for the index block.",
    ] {
        assert!(after.contains(comment), "the comment survives: {comment}");
    }
    assert!(
        after.contains("index:\n  auto: true"),
        "unrelated keys survive: {after}"
    );
    assert!(after.contains("README.md: raw"), "{after}");
    assert!(!after.contains("readme.md: raw"), "{after}");
    let register = config::managed_paths_register(&after);
    let keys: Vec<&str> = register.keys().collect();
    assert_eq!(keys.len(), 3, "{keys:?}");
    assert!(keys.contains(&"README.md") && keys.contains(&"FIRST.md") && keys.contains(&"LAST.md"));
    let first = keys.iter().position(|key| *key == "FIRST.md").unwrap();
    let last = keys.iter().position(|key| *key == "LAST.md").unwrap();
    assert!(first < last, "unrelated key order survives: {keys:?}");
    assert_eq!(register.get("README.md").unwrap().declared_type, "raw");
    assert_eq!(
        fs::read(root.join("README.md")).unwrap(),
        before_file,
        "the registered file is untouched"
    );
    fs::remove_dir_all(&root).ok();
}

#[cfg(unix)]
#[test]
fn rekey_managed_path_writes_through_the_atomic_seam() {
    use std::os::unix::fs::MetadataExt;

    let root = temp_vault("managed-rekey-atomic");
    fs::write(root.join("README.md"), "# Readme\n").unwrap();
    append_config(&root, "managed_paths:\n  readme.md: raw\n");
    let vault = Vault::discover(&root).unwrap();
    let config_path = root.join(".nask/nask.yaml");
    let before_ino = fs::metadata(&config_path).unwrap().ino();

    nask_core::config_edit::rekey_managed_path(
        &vault,
        "readme.md",
        "README.md",
        "raw",
        &annotations(),
    )
    .unwrap();

    let after_ino = fs::metadata(&config_path).unwrap().ino();
    assert_ne!(
        before_ino, after_ino,
        "the rekey must replace the config (temp + rename), not truncate it in place"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn rekey_managed_path_is_a_no_op_for_the_same_key() {
    let root = temp_vault("managed-rekey-noop");
    fs::write(root.join("README.md"), "# Readme\n").unwrap();
    append_config(&root, "managed_paths:\n  README.md: raw\n");
    let vault = Vault::discover(&root).unwrap();
    let before = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();

    let result = nask_core::config_edit::rekey_managed_path(
        &vault,
        "README.md",
        "README.md",
        "raw",
        &annotations(),
    )
    .unwrap();
    assert!(!result.changed, "the same key is a byte-stable no-op");
    assert_eq!(
        fs::read_to_string(root.join(".nask/nask.yaml")).unwrap(),
        before
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn rekey_managed_path_writes_nothing_when_the_candidate_is_rejected() {
    let root = temp_vault("managed-rekey-rejected");
    fs::write(root.join("README.md"), "# Readme\n").unwrap();
    append_config(&root, "managed_paths:\n  readme.md: raw\n");
    let vault = Vault::discover(&root).unwrap();
    let before = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();

    let refused = nask_core::config_edit::rekey_managed_path(
        &vault,
        "readme.md",
        "docs/inside.md",
        "raw",
        &annotations(),
    );
    assert!(refused.is_err(), "the final candidate is rejected");
    assert_eq!(
        fs::read_to_string(root.join(".nask/nask.yaml")).unwrap(),
        before,
        "a rejected rekey writes nothing"
    );
    fs::remove_dir_all(&root).ok();
}

// ---------------------------------------------------------------------------
// Declared placement: `doc_types.<name>.dir`
// ---------------------------------------------------------------------------

#[test]
fn the_builtin_placement_default_is_visible_per_type() {
    let root = temp_vault("doc-type-dir-default");
    let vault = Vault::discover(&root).unwrap();

    let entry = config::get(&vault, "doc_types.doc.dir").unwrap().entry;
    assert_eq!(entry.default.as_deref(), Some("knowledge"));
    assert_eq!(entry.source, ConfigValueSource::Default);
    assert_eq!(entry.value, None, "the key is not declared in the file");

    for (doc_type, directory) in [
        ("decision-brief", "knowledge"),
        ("api-reference", "engineering"),
        ("research-brief", "research"),
        ("plan", "planning"),
        ("adr", "adr"),
        ("research-note", "research"),
    ] {
        let entry = config::get(&vault, &format!("doc_types.{doc_type}.dir"))
            .unwrap()
            .entry;
        assert_eq!(entry.default.as_deref(), Some(directory), "{doc_type}");
    }

    // The six register types and the shape-free caliber carry no
    // placement, so the row has no default at all.
    for doc_type in [
        "changelog",
        "contributing-guide",
        "code-of-conduct",
        "security-policy",
        "vulnerability-advisory",
        "agents",
        "raw",
    ] {
        let entry = config::get(&vault, &format!("doc_types.{doc_type}.dir"))
            .unwrap()
            .entry;
        assert_eq!(entry.default, None, "{doc_type} carries no placement");
    }
    fs::remove_dir_all(&root).ok();
}

#[test]
fn config_check_surfaces_retired_bug_report_entries() {
    let root = temp_vault("retired-bug-report-config");
    let vault = Vault::discover(&root).unwrap();
    let annotations = annotations();
    let expected_doc_types = "doc_types.bug-report: \"bug-report\" is a retired doc type name \
                              — bug reports are tracker issues; remove it from .nask/nask.yaml";
    let expected_disabled = "disabled_templates: \"bug-report\" is a retired doc type name \
                             — bug reports are tracker issues; remove it from .nask/nask.yaml";

    let doc_types_text =
        "doc_types:\n  bug-report:\n    fields:\n      title:\n        kind: mandatory\n";
    let findings = config::validate_text(&vault, doc_types_text, &annotations);
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains(expected_doc_types)),
        "candidate validation reports the retired doc type: {findings:?}"
    );

    let disabled_text = "disabled_templates: [bug-report]\n";
    let findings = config::validate_text(&vault, disabled_text, &annotations);
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains(expected_disabled)),
        "candidate validation reports the retired template name: {findings:?}"
    );

    append_config(&root, doc_types_text);
    let check = config::check(&vault, &annotations).unwrap();
    assert!(
        check
            .findings
            .iter()
            .any(|finding| finding.contains(expected_doc_types)),
        "config check reports the retired doc type: {:?}",
        check.findings
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn a_declared_dir_overrides_the_builtin_and_is_visible() {
    let root = temp_vault("doc-type-dir-declared");
    append_config(&root, "doc_types:\n  doc:\n    dir: reference\n");
    let vault = Vault::discover(&root).unwrap();

    let entry = config::get(&vault, "doc_types.doc.dir").unwrap().entry;
    assert_eq!(entry.value.as_deref(), Some("reference"));
    assert_eq!(entry.source, ConfigValueSource::File);
    assert_eq!(
        config::doc_type_dir(&vault, "doc"),
        Some(vault.docs_dir().join("reference"))
    );
    // A sibling type keeps its built-in family.
    assert_eq!(
        config::doc_type_dir(&vault, "decision-brief"),
        Some(vault.docs_dir().join("knowledge"))
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn unsafe_declared_dirs_are_loud_on_the_checker() {
    let root = temp_vault("doc-type-dir-unsafe");
    let vault = Vault::discover(&root).unwrap();
    for candidate in [
        "/tmp/absolute",
        "../escape",
        "a/../b",
        "a/../../b",
        ".hidden",
        "a/.hidden/b",
        "",
        "a//b",
        "C:/windows",
        "with space",
    ] {
        let text = format!("doc_types:\n  doc:\n    dir: {candidate:?}\n");
        let findings = config::validate_text(&vault, &text, &annotations());
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("doc_types.doc.dir")),
            "{candidate:?} must be loud: {findings:?}"
        );
    }
    // A safe multi-segment value passes.
    let findings = config::validate_text(
        &vault,
        "doc_types:\n  doc:\n    dir: reference/guides\n",
        &annotations(),
    );
    assert!(
        !findings
            .iter()
            .any(|finding| finding.contains("doc_types.doc.dir")),
        "{findings:?}"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn the_schema_loader_ignores_the_placement_key() {
    // `dir` belongs to vault config, not the manifest: the same
    // `doc_types:` block feeds both readers, and the manifest struct
    // carries `fields` and `sections` only.
    let root = temp_vault("doc-type-dir-schema");
    append_config(
        &root,
        "doc_types:\n  doc:\n    dir: reference\n    fields:\n      title:\n        kind: mandatory\n",
    );
    let vault = Vault::discover(&root).unwrap();
    let schema = nask_core::doc::load_schema(&vault).unwrap();
    assert!(schema.doc_types.contains_key("doc"));
    assert_eq!(
        config::doc_type_dir(&vault, "doc"),
        Some(vault.docs_dir().join("reference"))
    );
    let findings = config::validate_text(
        &vault,
        "doc_types:\n  doc:\n    dir: reference\n",
        &annotations(),
    );
    assert!(
        !findings
            .iter()
            .any(|finding| finding.contains("doc_types.doc")),
        "{findings:?}"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn placement_declarations_refuse_register_research_and_unknown_names() {
    let root = temp_vault("doc-type-dir-refusals");
    let vault = Vault::discover(&root).unwrap();

    // Refused: a register type claims no placement; a research-note cannot
    // move off `research`; an undeclared name has no type to place.
    for (text, needle) in [
        (
            "doc_types:\n  changelog:\n    dir: knowledge\n",
            "must not be declared",
        ),
        (
            "doc_types:\n  research-note:\n    dir: notes\n",
            "must be research",
        ),
        (
            "doc_types:\n  research-note:\n    dir: research/notes\n",
            "must be research",
        ),
        (
            "doc_types:\n  desicion-brief:\n    dir: knowledge\n",
            "names no doc type",
        ),
    ] {
        let findings = config::validate_text(&vault, text, &annotations());
        assert!(
            findings.iter().any(|finding| finding.contains(needle)),
            "{text:?} must be loud: {findings:?}"
        );
    }

    // Accepted: the research-note's one legal declaration, a built-in
    // override, and a new type that declares its shape beside the dir.
    for text in [
        "doc_types:\n  research-note:\n    dir: research\n",
        "doc_types:\n  doc:\n    dir: reference\n",
        "doc_types:\n  custom-type:\n    fields: {}\n    dir: notes\n",
        "doc_types:\n  custom-type:\n    fields: {}\n    sections: []\n    dir: notes\n",
    ] {
        let findings = config::validate_text(&vault, text, &annotations());
        assert!(
            !findings.iter().any(|finding| finding.contains(".dir")),
            "{text:?} must be clean: {findings:?}"
        );
    }

    // The shape line: `fields` is required once a section skeleton is
    // present, so `{dir, sections}` registers nothing and is refused by
    // the manifest parser, not by the placement loader.
    let findings = config::validate_text(
        &vault,
        "doc_types:\n  custom-type:\n    dir: notes\n    sections: []\n",
        &annotations(),
    );
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("missing field `fields`")),
        "{findings:?}"
    );
    assert!(
        !findings
            .iter()
            .any(|finding| finding.contains("names no doc type")),
        "the shape error already names the entry: {findings:?}"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn the_placement_table_never_honours_a_refused_declaration() {
    let root = temp_vault("doc-type-dir-use-refusal");
    append_config(
        &root,
        "doc_types:\n  research-note:\n    dir: notes\n  changelog:\n    dir: knowledge\n  doc:\n    dir: ../escape\n",
    );
    let vault = Vault::discover(&root).unwrap();
    let table = config::PlacementTable::load(&vault);

    // Reads: research-note keeps its real base, a register type has none,
    // and an unsafe value falls back to the built-in family.
    assert_eq!(
        table.dir("research-note"),
        Some(vault.docs_dir().join("research"))
    );
    assert_eq!(table.dir("changelog"), None);
    assert_eq!(table.dir("doc"), Some(vault.docs_dir().join("knowledge")));

    // Writes: the same declarations are refused, with the key named.
    assert!(
        table
            .refusal("research-note")
            .is_some_and(|reason| reason.contains("must be research"))
    );
    assert!(
        table
            .refusal("changelog")
            .is_some_and(|reason| reason.contains("must not be declared"))
    );
    assert!(
        table
            .refusal("doc")
            .is_some_and(|reason| reason.contains("doc_types.doc.dir"))
    );
    assert_eq!(table.refusal("plan"), None);
    fs::remove_dir_all(&root).ok();
}

#[test]
fn the_portable_value_predicate_matches_the_shared_table() {
    for case in nask_core::test_support::PLACEMENT_VALUE_CASES {
        assert_eq!(
            config::is_portable_placement_dir(case.value),
            case.runtime_accepts,
            "runtime verdict for {:?}",
            case.value
        );
        assert!(
            case.schema_accepts || !case.runtime_accepts,
            "the schema must accept every value the runtime accepts: {:?}",
            case.value
        );
    }
}

#[test]
fn the_documented_windows_classes_are_refused_on_linux() {
    let root = temp_vault("doc-type-dir-windows-classes");
    let vault = Vault::discover(&root).unwrap();
    for value in ["NUL", "nul.txt", "reference.", "a:b", "a\u{0001}b"] {
        let mut entry = serde_yaml::Mapping::new();
        entry.insert(
            serde_yaml::Value::String("dir".to_string()),
            serde_yaml::Value::String(value.to_string()),
        );
        let mut types = serde_yaml::Mapping::new();
        types.insert(
            serde_yaml::Value::String("doc".to_string()),
            serde_yaml::Value::Mapping(entry),
        );
        let mut config = serde_yaml::Mapping::new();
        config.insert(
            serde_yaml::Value::String("doc_types".to_string()),
            serde_yaml::Value::Mapping(types),
        );
        let text = serde_yaml::to_string(&config).unwrap();
        let findings = config::validate_text(&vault, &text, &annotations());
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("doc_types.doc.dir")),
            "{value:?} must be refused on every platform: {findings:?}"
        );
    }
    fs::remove_dir_all(&root).ok();
}

#[test]
fn the_placement_key_is_file_only_and_the_checker_is_what_validates_it() {
    // `doc_types.<name>.dir` is a file-only key in v1: `config set` never
    // accepts it, so the value is never validated at the set seam. The
    // hand-edited file is the only writer, and `config check` (the same
    // checker the loader runs) is what refuses a value the resolver
    // cannot honour.
    let root = temp_vault("doc-type-dir-file-only");
    let vault = Vault::discover(&root).unwrap();
    let text = fs::read_to_string(config::config_path(&vault)).unwrap();
    let error = nask_core::config_edit::apply(
        &vault,
        nask_core::config_edit::ConfigOp::Set,
        "doc_types.doc.dir",
        Some("reference"),
        &config::version_token(&text),
        false,
        &annotations(),
    )
    .expect_err("a file-only key is not settable");
    assert!(
        error.to_string().contains("file-only"),
        "the refusal names the file-only ability: {error}"
    );

    for value in ["C:foo", "NUL", "reference."] {
        let candidate = format!("doc_types:\n  doc:\n    dir: {value:?}\n");
        let findings = config::validate_text(&vault, &candidate, &annotations());
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("doc_types.doc.dir")),
            "{value:?} is refused by the checker: {findings:?}"
        );
    }
    let accepted = config::validate_text(
        &vault,
        "doc_types:\n  doc:\n    dir: reference\n",
        &annotations(),
    );
    assert!(
        !accepted
            .iter()
            .any(|finding| finding.contains("doc_types.doc.dir")),
        "a portable value passes: {accepted:?}"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn the_placement_table_drops_a_directory_no_declared_type_names() {
    // The loader refuses a placement-only `dir` for a name no type
    // declares; the read path must agree, or lint reports a placement for
    // a type that does not exist.
    let root = temp_vault("doc-type-dir-undeclared-read");
    append_config(&root, "doc_types:\n  desicion-brief:\n    dir: knowledge\n");
    let vault = Vault::discover(&root).unwrap();
    let text = fs::read_to_string(config::config_path(&vault)).unwrap();
    let findings = config::validate_text(&vault, &text, &annotations());
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("names no doc type")),
        "the loader refuses the name: {findings:?}"
    );
    let placement = config::PlacementTable::load(&vault);
    assert_eq!(
        placement.dir("desicion-brief"),
        None,
        "the read path agrees with the loader"
    );
    // A declared type's own placement still resolves.
    append_config(&root, "  custom-type:\n    fields: {}\n    dir: notes\n");
    let vault = Vault::discover(&root).unwrap();
    let placement = config::PlacementTable::load(&vault);
    assert_eq!(
        placement.dir("custom-type"),
        Some(vault.docs_dir().join("notes")),
        "a declared type keeps its placement"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn doc_sections_unknown_type_is_reported_and_declared_types_are_accepted() {
    let root = temp_vault("doc-sections-types");
    let vault = Vault::discover(&root).unwrap();
    let typo = "doc_sections:\n  dco:\n    history: false\n";
    let findings = config::validate_text(&vault, typo, &annotations());
    assert!(
        findings.iter().any(|finding| {
            finding.starts_with("doc_sections: ")
                && finding.contains("unknown doc type")
                && finding.contains("dco")
        }),
        "candidate validation reports the unknown doc type: {findings:?}"
    );

    let declared = "doc_sections:\n  dco:\n    history: false\ndoc_types:\n  dco:\n    fields:\n      title:\n        kind: mandatory\n";
    let findings = config::validate_text(&vault, declared, &annotations());
    assert!(
        !findings
            .iter()
            .any(|finding| finding.starts_with("doc_sections: ")),
        "a type declared under doc_types: in the same candidate is accepted: {findings:?}"
    );

    let placement_only =
        "doc_sections:\n  dco:\n    history: false\ndoc_types:\n  dco:\n    dir: knowledge\n";
    let findings = config::validate_text(&vault, placement_only, &annotations());
    assert!(
        findings.iter().any(|finding| {
            finding.starts_with("doc_sections: ")
                && finding.contains("unknown doc type")
                && finding.contains("dco")
        }),
        "a placement-only dir registers no doc type: {findings:?}"
    );

    append_config(&root, typo);
    let check = config::check(&vault, &annotations()).unwrap();
    assert!(
        check.findings.iter().any(|finding| {
            finding.starts_with("doc_sections: ")
                && finding.contains("unknown doc type")
                && finding.contains("dco")
        }),
        "config check on the current file reports the unknown type: {:?}",
        check.findings
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn doc_sections_accepts_types_from_a_legacy_vault_schema() {
    let root = temp_vault("doc-sections-legacy-schema");
    fs::write(
        root.join(".nask/schema.yaml"),
        "doc_types:\n  legacy-type:\n    fields:\n      title:\n        kind: mandatory\n",
    )
    .unwrap();
    append_config(&root, "doc_sections:\n  legacy-type:\n    history: false\n");
    let vault = Vault::discover(&root).unwrap();
    let check = config::check(&vault, &annotations()).unwrap();
    assert!(
        check.findings.is_empty(),
        "a type declared by the legacy schema is known: {:?}",
        check.findings
    );
    let sections = vault.doc_sections_config().unwrap();
    assert!(!sections.enabled("legacy-type", nask_core::doc_sections::Section::History));
    fs::remove_dir_all(&root).ok();
}

/// Config check and managed-path findings name vault-internal paths
/// vault-relative; only a root-equals rejection names the absolute root.
#[test]
fn check_findings_project_content_root_and_overlap_paths_vault_relative() {
    let root = temp_vault("check-content-root");
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs/README.md"), "# Doc\n").unwrap();
    let vault = Vault::discover(&root).unwrap();
    append_config(&root, "managed_paths:\n  docs/README.md: raw\n");
    let checked = config::check(&vault, &annotations()).unwrap();
    let fatal = checked
        .findings
        .iter()
        .find(|finding| finding.contains("content root"))
        .unwrap_or_else(|| panic!("a content-root fatal is reported: {:?}", checked.findings));
    assert!(fatal.contains("(docs)"), "{fatal}");
    assert!(
        !fatal.contains(&root.display().to_string()),
        "the content root is vault-relative: {fatal}"
    );

    let mut base = fs::read_to_string(root.join(".nask/nask.yaml")).unwrap();
    if !base.ends_with('\n') {
        base.push('\n');
    }
    let overlap_text = format!("{base}paths:\n  docs: notes\n  issues: notes/board\n");
    let findings = config::validate_text(&vault, &overlap_text, &annotations());
    let overlap = findings
        .iter()
        .find(|finding| finding.contains("overlap"))
        .unwrap_or_else(|| panic!("overlap is reported: {findings:?}"));
    assert!(overlap.contains("paths.docs (notes)"), "{overlap}");
    assert!(overlap.contains("paths.issues (notes/board)"), "{overlap}");
    assert!(
        !overlap.contains(&root.display().to_string()),
        "overlap names vault-relative roots: {overlap}"
    );

    let same_text = format!("{base}paths:\n  docs: notes\n  issues: notes\n");
    let findings = config::validate_text(&vault, &same_text, &annotations());
    let same = findings
        .iter()
        .find(|finding| finding.contains("same directory"))
        .unwrap_or_else(|| panic!("same-dir is reported: {findings:?}"));
    assert!(same.contains("same directory (notes)"), "{same}");
    assert!(
        !same.contains(&root.display().to_string()),
        "same-dir names the vault-relative root: {same}"
    );

    let root_text = format!("{base}paths:\n  docs: .\n");
    let findings = config::validate_text(&vault, &root_text, &annotations());
    let root_finding = findings
        .iter()
        .find(|finding| finding.contains("resolves to the vault root"))
        .unwrap_or_else(|| panic!("root-equals is reported: {findings:?}"));
    assert!(
        root_finding.contains(&root.display().to_string()),
        "the root-equals rejection names the absolute root: {root_finding}"
    );
    fs::remove_dir_all(&root).ok();
}

#[cfg(unix)]
#[test]
fn managed_path_findings_name_the_resolved_symlink_target_vault_relative() {
    let root = temp_vault("check-symlink");
    fs::write(root.join("real.md"), "# Real\n").unwrap();
    std::os::unix::fs::symlink(root.join("real.md"), root.join("README.md")).unwrap();
    append_config(&root, "managed_paths:\n  README.md: raw\n");
    let vault = Vault::discover(&root).unwrap();
    let findings = config::managed_path_findings(&vault);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].rule, "MANAGED-SYMLINK");
    let rendered = findings[0].to_string();
    assert!(rendered.contains("resolving to real.md"), "{rendered}");
    assert!(
        !rendered.contains(&root.display().to_string()),
        "the resolved path is vault-relative: {rendered}"
    );
    fs::remove_dir_all(&root).ok();
}
