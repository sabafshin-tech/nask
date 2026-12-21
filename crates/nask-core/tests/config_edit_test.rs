// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Config write surface: `set`/`unset` and the
//! list `--add`/`--remove` ops — validate-the-result, lossless YAML
//! patch, atomic write, version-token CAS, byte-stable no-ops.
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

use nask_core::config;
use nask_core::config_edit::{self, ConfigOp};
use nask_core::tool_filter::ToolAnnotation;
use nask_core::vault::Vault;

/// The known-tool table the frontends pass to the gating checks.
fn annotations() -> Vec<ToolAnnotation> {
    [
        ("read", false),
        ("edit", true),
        ("validate", false),
        ("vault_info", false),
    ]
    .into_iter()
    .map(|(name, destructive)| ToolAnnotation {
        name: name.to_string(),
        destructive,
    })
    .collect()
}

/// A fresh temp vault with a comment-rich config.
fn temp_vault(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-config-edit-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "TEST").unwrap();
    dir
}

fn config_path(root: &std::path::Path) -> PathBuf {
    root.join(".nask/nask.yaml")
}

fn read_config(root: &std::path::Path) -> String {
    fs::read_to_string(config_path(root)).unwrap()
}

fn token(root: &std::path::Path) -> String {
    config::version_token(&read_config(root))
}

/// Append raw YAML text to the vault config.
fn append_config(root: &std::path::Path, text: &str) {
    let mut current = read_config(root);
    if !current.ends_with('\n') {
        current.push('\n');
    }
    current.push_str(text);
    fs::write(config_path(root), current).unwrap();
}

#[test]
fn set_appends_a_new_key_and_preserves_every_comment() {
    let root = temp_vault("set-append");
    append_config(
        &root,
        "# Index policy: comment line one\n# and comment line two.\nindex:\n  auto: true\n",
    );
    let vault = Vault::discover(&root).unwrap();
    let before = read_config(&root);

    let result = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "author",
        Some("alice"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    assert!(result.changed);
    assert!(!result.dry_run);
    assert_eq!(result.key, "author");
    assert_eq!(result.old, None);
    assert_eq!(result.new.as_deref(), Some("alice"));

    let after = read_config(&root);
    assert!(
        after.starts_with(&before),
        "an append touches no existing byte:\n--- before\n{before}\n--- after\n{after}"
    );
    assert!(
        after.contains("# Index policy: comment line one"),
        "comments preserved: {after}"
    );
    assert!(after.contains("author: alice"), "{after}");
    assert_eq!(
        result.version,
        config::version_token(&after),
        "the result carries the new token"
    );
}

#[test]
fn set_replaces_a_value_and_keeps_unrelated_lines_byte_identical() {
    let root = temp_vault("set-replace");
    append_config(&root, "index:\n  auto: true # keep this comment\n");
    let vault = Vault::discover(&root).unwrap();

    let result = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "index.auto",
        Some("false"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    assert!(result.changed);
    assert_eq!(result.old.as_deref(), Some("true"));
    assert_eq!(result.new.as_deref(), Some("false"));
    let after = read_config(&root);
    assert!(after.contains("auto: false # keep this comment"), "{after}");
}

#[test]
fn set_creates_missing_parent_chains() {
    let root = temp_vault("set-chain");
    let vault = Vault::discover(&root).unwrap();

    config_edit::apply(
        &vault,
        ConfigOp::Set,
        "graph.stale_policy",
        Some("notify"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    let after = read_config(&root);
    assert!(after.contains("graph:"), "{after}");
    assert!(after.contains("stale_policy: notify"), "{after}");
    // The composed value loads: the graph policy reads back.
    let effective = config::effective(
        &Vault::discover(&root).unwrap(),
        &annotations(),
        &["validate", "vault_info"],
    )
    .unwrap();
    assert_eq!(effective.graph_stale_policy, "notify");
}

#[test]
fn set_is_a_byte_stable_noop_when_the_value_matches() {
    let root = temp_vault("set-noop");
    append_config(&root, "index:\n  auto: true\n");
    let vault = Vault::discover(&root).unwrap();
    let before = read_config(&root);
    let before_token = token(&root);

    let result = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "index.auto",
        Some("true"),
        &before_token,
        false,
        &annotations(),
    )
    .unwrap();
    assert!(!result.changed, "same value = no write");
    assert_eq!(read_config(&root), before, "no-op is byte-stable");
    assert_eq!(result.version, before_token);
}

#[test]
fn set_rejects_a_stale_version_with_the_current_token() {
    let root = temp_vault("set-stale");
    let vault = Vault::discover(&root).unwrap();
    let current = token(&root);

    let error = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "author",
        Some("alice"),
        "sha256:0000",
        false,
        &annotations(),
    )
    .unwrap_err();
    let rendered = error.to_string();
    assert!(rendered.contains("stale"), "{rendered}");
    assert!(
        rendered.contains(&current),
        "names the current token: {rendered}"
    );
    assert!(read_config(&root).is_empty() || !read_config(&root).contains("alice"));
}

#[test]
fn set_validates_the_result_not_the_value() {
    let root = temp_vault("set-validate");
    let vault = Vault::discover(&root).unwrap();

    // A cross-key invariant: `status_custom` without `status_fsm` is a
    // loud loader error, so the candidate must be rejected before any
    // byte is written.
    let before = read_config(&root);
    let error = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "status_custom",
        Some("a,b"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("status_fsm"), "{error}");
    assert_eq!(read_config(&root), before, "nothing written on rejection");

    // A scalar-kind mismatch is caught by the same result validation.
    let error = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "index.auto",
        Some("notabool"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("index.auto"),
        "finding names the key: {error}"
    );
}

#[test]
fn set_refuses_non_settable_keys_with_guidance() {
    let root = temp_vault("set-refusals");
    let vault = Vault::discover(&root).unwrap();

    for (key, needle) in [
        ("version", "read-only"),
        ("paths.docs", "file-only"),
        ("tools.preset", "file-only"),
        ("id_length", "rejected"),
    ] {
        let error = config_edit::apply(
            &vault,
            ConfigOp::Set,
            key,
            Some("x"),
            &token(&root),
            false,
            &annotations(),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains(needle),
            "{key}: expected {needle:?} in {error}"
        );
    }
    // `disabled_templates` is list-managed: a scalar set is refused.
    let error = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "disabled_templates",
        Some("[a]"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("--add"), "{error}");
}

#[test]
fn unset_removes_a_key_and_noops_when_absent() {
    let root = temp_vault("unset");
    append_config(&root, "index:\n  auto: true\nauthor: alice\n");
    let vault = Vault::discover(&root).unwrap();

    let result = config_edit::apply(
        &vault,
        ConfigOp::Unset,
        "author",
        None,
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    assert!(result.changed);
    let after = read_config(&root);
    assert!(!after.contains("author"), "{after}");
    assert!(after.contains("index:"), "unrelated keys stay: {after}");

    // Absent key: a byte-stable no-op.
    let result = config_edit::apply(
        &vault,
        ConfigOp::Unset,
        "author",
        None,
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    assert!(!result.changed);
    assert_eq!(read_config(&root), after);
}

#[test]
fn list_add_and_remove_manage_disabled_templates() {
    let root = temp_vault("list-ops");
    let vault = Vault::discover(&root).unwrap();

    config_edit::apply(
        &vault,
        ConfigOp::Add,
        "disabled_templates",
        Some("decision-log"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    config_edit::apply(
        &vault,
        ConfigOp::Add,
        "disabled_templates",
        Some("plan-release"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    let after_add = read_config(&root);
    assert!(after_add.contains("decision-log"), "{after_add}");
    assert!(after_add.contains("plan-release"), "{after_add}");

    // A duplicate add is a byte-stable no-op.
    let duplicate = config_edit::apply(
        &vault,
        ConfigOp::Add,
        "disabled_templates",
        Some("decision-log"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    assert!(!duplicate.changed, "duplicate add must not churn bytes");
    assert_eq!(read_config(&root), after_add);

    // Removing one leaves the other.
    config_edit::apply(
        &vault,
        ConfigOp::Remove,
        "disabled_templates",
        Some("decision-log"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    let after_remove = read_config(&root);
    assert!(!after_remove.contains("decision-log"), "{after_remove}");
    assert!(after_remove.contains("plan-release"), "{after_remove}");

    // Removing the last item removes the key (defaults resume).
    config_edit::apply(
        &vault,
        ConfigOp::Remove,
        "disabled_templates",
        Some("plan-release"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    let after_last = read_config(&root);
    assert!(!after_last.contains("disabled_templates"), "{after_last}");
}

#[test]
fn list_ops_validate_unknown_template_names() {
    let root = temp_vault("list-validate");
    let vault = Vault::discover(&root).unwrap();
    let error = config_edit::apply(
        &vault,
        ConfigOp::Add,
        "disabled_templates",
        Some("no-such-template"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("no-such-template"), "{error}");
}

#[test]
fn dry_run_reports_the_candidate_without_writing() {
    let root = temp_vault("dry-run");
    let vault = Vault::discover(&root).unwrap();
    let before = read_config(&root);

    let result = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "author",
        Some("alice"),
        &token(&root),
        true,
        &annotations(),
    )
    .unwrap();
    assert!(result.changed);
    assert!(result.dry_run);
    assert_eq!(result.new.as_deref(), Some("alice"));
    assert_eq!(read_config(&root), before, "dry run writes nothing");
}

// ─────────────────────────────────────────────────────────────────────

/// The validate-the-result path must run the `git_links`
/// loader — a value it hard-fails on must be rejected before any byte is
/// written (a pipeline that skips the loader would accept `max_commits:
/// notanumber` and write it).
#[test]
fn set_rejects_git_links_values_that_would_not_load() {
    let root = temp_vault("git-links-validate");
    let vault = Vault::discover(&root).unwrap();
    let before = read_config(&root);

    for (key, value) in [
        ("git_links.max_commits", "notanumber"),
        ("git_links.case_insensitive", "maybe"),
    ] {
        let error = config_edit::apply(
            &vault,
            ConfigOp::Set,
            key,
            Some(value),
            &token(&root),
            false,
            &annotations(),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("git_links"),
            "{key} must be rejected by the git_links loader: {error}"
        );
        assert_eq!(read_config(&root), before, "{key}: nothing written");
    }

    // A prefix pattern that cannot compile is the same class.
    let error = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "git_links.max_commits",
        Some("2500"),
        "sha256:0000",
        false,
        &annotations(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("stale"), "{error}");

    // The valid value writes and then loads through the same loader.
    config_edit::apply(
        &vault,
        ConfigOp::Set,
        "git_links.max_commits",
        Some("2500"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    assert!(read_config(&root).contains("max_commits: 2500"));
    let check = config::check(&vault, &annotations()).unwrap();
    assert!(check.findings.is_empty(), "{:?}", check.findings);
}

/// Appending to a block sequence that is
/// immediately followed by a comment must not fuse the comment into the
/// appended item (yamlpatch's `Append` does); the wrapper verifies the
/// candidate value and falls back to a sequence replace.
#[test]
fn list_add_with_a_following_comment_appends_cleanly() {
    let root = temp_vault("add-comment-adjacent");
    append_config(
        &root,
        "disabled_templates:\n  - decision-log\n# comment after seq\nindex:\n  auto: true\n",
    );
    let vault = Vault::discover(&root).unwrap();

    let result = config_edit::apply(
        &vault,
        ConfigOp::Add,
        "disabled_templates",
        Some("plan-release"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    assert!(result.changed);
    let after = read_config(&root);
    assert!(after.contains("decision-log"), "{after}");
    assert!(after.contains("plan-release"), "{after}");
    assert!(
        !after.contains("plan-release#"),
        "the comment must not fuse into the item: {after}"
    );
    let check = config::check(&vault, &annotations()).unwrap();
    assert!(check.findings.is_empty(), "{:?}", check.findings);
}

/// The append candidate is value-verified, so a
/// comment-adjacent sequence cannot absorb arbitrary following text — the
/// written file always parses back to exactly `old + item`.
#[test]
fn list_add_candidate_is_value_verified() {
    let root = temp_vault("add-verified");
    append_config(
        &root,
        "disabled_templates:\n  - decision-log\n# trailing comment\nauthor: alice\n",
    );
    let vault = Vault::discover(&root).unwrap();
    config_edit::apply(
        &vault,
        ConfigOp::Add,
        "disabled_templates",
        Some("plan-release"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    let after = read_config(&root);
    let list = config::get(&vault, "disabled_templates").unwrap();
    let rendered = list.entry.value.unwrap_or_default();
    assert!(
        rendered.contains("decision-log") && rendered.contains("plan-release"),
        "both items present: {rendered}"
    );
    assert!(
        !rendered.contains('#'),
        "no comment text in the item: {rendered}"
    );
    assert!(
        after.contains("author: alice"),
        "unrelated keys stay: {after}"
    );
}

#[test]
fn unknown_doc_sections_type_is_refused_by_config_set_and_unset() {
    let root = temp_vault("doc-sections-unknown-write");
    let vault = Vault::discover(&root).unwrap();
    let before = read_config(&root);
    let token = token(&root);
    let error = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "doc_sections.dco.history",
        Some("false"),
        &token,
        false,
        &annotations(),
    )
    .expect_err("an unknown doc type is refused");
    match error {
        config::ConfigError::ValidationFailed { findings } => assert!(
            findings.iter().any(|finding| {
                finding.contains("doc_sections")
                    && finding.contains("unknown doc type")
                    && finding.contains("dco")
            }),
            "the refusal names the unknown type: {findings:?}"
        ),
        other => panic!("expected ValidationFailed, got {other:?}"),
    }
    assert_eq!(
        read_config(&root),
        before,
        "a refused set writes zero bytes"
    );

    // A valid built-in type still writes through the same seam.
    let result = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "doc_sections.doc.history",
        Some("false"),
        &token,
        false,
        &annotations(),
    )
    .unwrap();
    assert!(result.changed);
    assert!(read_config(&root).contains("doc_sections"));
    fs::remove_dir_all(&root).ok();
}

#[test]
fn unknown_doc_sections_type_unset_is_refused_without_writing() {
    let root = temp_vault("doc-sections-unknown-unset");
    append_config(
        &root,
        "doc_sections:\n  dco:\n    history: false\n    comments: false\n",
    );
    let vault = Vault::discover(&root).unwrap();
    let before = read_config(&root);
    let token = token(&root);
    let error = config_edit::apply(
        &vault,
        ConfigOp::Unset,
        "doc_sections.dco.history",
        None,
        &token,
        false,
        &annotations(),
    )
    .expect_err("the remaining unknown type still refuses the candidate");
    match error {
        config::ConfigError::ValidationFailed { findings } => assert!(
            findings
                .iter()
                .any(|finding| { finding.contains("unknown doc type") && finding.contains("dco") }),
            "the refusal names the unknown type: {findings:?}"
        ),
        other => panic!("expected ValidationFailed, got {other:?}"),
    }
    assert_eq!(
        read_config(&root),
        before,
        "a refused unset writes zero bytes"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn declared_doc_sections_type_can_be_set() {
    let root = temp_vault("doc-sections-declared-set");
    append_config(
        &root,
        "doc_types:\n  dco:\n    fields:\n      title:\n        kind: mandatory\n",
    );
    let vault = Vault::discover(&root).unwrap();
    let result = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "doc_sections.dco.history",
        Some("false"),
        &token(&root),
        false,
        &annotations(),
    )
    .unwrap();
    assert!(result.changed);
    let check = config::check(&vault, &annotations()).unwrap();
    assert!(check.findings.is_empty(), "{:?}", check.findings);
    fs::remove_dir_all(&root).ok();
}

#[test]
fn a_retired_archive_key_is_refused_with_its_retirement_route() {
    let root = temp_vault("retired-route");
    let vault = Vault::discover(&root).unwrap();
    let before = read_config(&root);
    let token = token(&root);
    for (op, key, value) in [
        (ConfigOp::Set, "archive.hard_limit", Some("100")),
        (ConfigOp::Unset, "archive.protected_statuses", None),
        (ConfigOp::Set, "archive.retention.max_lines", Some("10")),
        (ConfigOp::Unset, "archive.retention", None),
    ] {
        let err = config_edit::apply(&vault, op, key, value, &token, false, &annotations())
            .expect_err("a retired key must be refused with its route");
        let message = err.to_string();
        assert!(message.contains("is retired"), "{key}: {message}");
        assert!(
            message.contains("archive.segment.max_bytes"),
            "{key}: the route explains the replacement: {message}"
        );
        assert!(
            message.contains("nask vault doctor fix --only archive"),
            "{key}: the route names the repair: {message}"
        );
        assert!(
            !message.contains("unknown config key"),
            "{key}: a retired key is not a typo: {message}"
        );
    }
    assert_eq!(
        read_config(&root),
        before,
        "a refused write must not touch the config"
    );
    fs::remove_dir_all(&root).ok();
}
