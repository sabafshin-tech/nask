// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Template resolution and rendering tests.
//!
//! Contract under test:
//! - Built-ins resolve even when the vault has no `.nask/` on disk.
//! - User templates shadow built-ins by name, from the side-split layout:
//!   doc-side shadows at
//!   `.nask/templates/docs/<name>/<name>.md`, issue-side templates at
//!   `.nask/templates/issues/<name>.md` — a doc shadow can never be
//!   found by the issue registry (the collision fix).
//! - `render` fills placeholders from a `serde_yaml::Mapping` context;
//!   missing variables render as the empty string (minijinja's default
//!   lenient behavior); loops and conditionals work.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fmt::Write as _;
use std::fs;

use nask_core::doc;
use nask_core::lint;
use nask_core::template::{
    self, BUILTIN_ISSUE_TEMPLATES, BUILTIN_TEMPLATES, LegacyFlatTemplateKind, TemplateError,
};
use nask_core::vault::{PathsConfig, Vault};
use serde_yaml::{Mapping, Value};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-template-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A vault-shaped handle over a directory with no `.nask/` on disk.
fn bare_vault(dir: &std::path::Path) -> Vault {
    Vault {
        root: dir.to_path_buf(),
        prefix: "NASK".to_string(),
        paths: PathsConfig::default(),
    }
}

/// The expected sorted valid-template list rendered as the error's
/// list segment (`(none)` when empty).
fn expected_valid_list(names: impl IntoIterator<Item = String>) -> String {
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort();
    names.dedup();
    if names.is_empty() {
        "(none)".to_string()
    } else {
        names.join(", ")
    }
}

#[test]
fn builtins_resolve_without_a_vault() {
    let dir = temp_dir("no-vault");
    let vault = bare_vault(&dir);
    for (name, expected) in BUILTIN_TEMPLATES {
        let source = template::resolve_template(&vault, name).expect(name);
        assert_eq!(source, *expected, "builtin {name} source mismatch");
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn builtin_library_has_required_types() {
    let names: Vec<&str> = BUILTIN_TEMPLATES.iter().map(|(name, _)| *name).collect();
    for required in ["doc", "adr", "meeting", "session-note"] {
        assert!(names.contains(&required), "missing builtin {required}");
    }
    // No docs-side `issue` type is registered: the tracker owns issues
    // (per-type issue templates).
    assert!(
        !names.contains(&"issue"),
        "the docs-side issue type must be dropped: {names:?}"
    );
}

// ---------------------------------------------------------------------------
// bundled doc + issue template sets
// ---------------------------------------------------------------------------

#[test]
fn builtin_library_includes_docs_writing_types() {
    let names: Vec<&str> = BUILTIN_TEMPLATES.iter().map(|(name, _)| *name).collect();
    for required in [
        "adr",
        "api-reference",
        "decision-brief",
        "design-doc",
        "experiment-report",
        "glossary",
        "plan",
        "postmortem",
        "prd",
        "protocol",
        "readme",
        "research-brief",
        "research-note",
        "runbook",
        "session-note",
    ] {
        assert!(
            names.contains(&required),
            "missing built-in doc template {required}: {names:?}"
        );
    }
}

#[test]
fn builtin_library_includes_new_types_and_variants() {
    let names: Vec<&str> = BUILTIN_TEMPLATES.iter().map(|(name, _)| *name).collect();
    for required in [
        // The extended docs-formatting set (researched skeletons).
        "changelog",
        "contributing-guide",
        "code-of-conduct",
        "security-policy",
        "architecture",
        "migration-guide",
        "faq",
        "vulnerability-advisory",
        "decision-log",
        "tutorial",
        "onboarding",
        "incident-report",
        // readme x6: open-source baseline + 5 variants (dash naming).
        "readme-internal",
        "readme-library",
        "readme-cli",
        "readme-service",
        "readme-monorepo",
        // plan x3: roadmap baseline + sprint + release.
        "plan-sprint",
        "plan-release",
        // postmortem x3: full baseline + lite + incident-report.
        "postmortem-lite",
    ] {
        assert!(
            names.contains(&required),
            "missing built-in doc template {required}: {names:?}"
        );
    }
}

#[test]
fn issue_template_library_includes_nd_types() {
    let names: Vec<&str> = BUILTIN_ISSUE_TEMPLATES
        .iter()
        .map(|(name, _)| *name)
        .collect();
    for required in [
        // Hierarchy templates: every default-map type has one.
        "task",
        "bug",
        "feature",
        "sub-issue", // GitHub preset
        "epic",
        // Kept well-used templates.
        "chore",
        "qa-review",
        "security-review",
    ] {
        assert!(
            names.contains(&required),
            "missing built-in issue template {required}: {names:?}"
        );
    }
    // Type-adjacent names the built-in default type map never declared
    // are DROPPED: no bundled body, no compat shim. The shared type
    // resolver rejects the name loudly instead of silently falling back
    // to the default type.
    for dropped in ["story", "subtask"] {
        assert!(
            !names.contains(&dropped),
            "type-adjacent template {dropped} must be dropped: {names:?}"
        );
    }
    // The issue-side registry is exactly the canonical set — no legacy
    // bug-report/feature-request/backend-story/frontend-story remaps.
    for gone in [
        "bug-report",
        "feature-request",
        "backend-story",
        "frontend-story",
    ] {
        assert!(
            !names.contains(&gone),
            "legacy issue template {gone} must be stripped: {names:?}"
        );
    }
    // The generic `issue` skeleton is superseded by the per-type set:
    // the registry is per-level.
    assert!(
        !names.contains(&"issue"),
        "the generic issue skeleton must be superseded: {names:?}"
    );
    // Decisions are documents, not issues: the decision-adr issue
    // template must not be registered.
    assert!(
        !names.contains(&"decision-adr"),
        "decision-adr must not be a registered issue template: {names:?}"
    );
}

#[test]
fn decision_adr_issue_template_is_removed() {
    // ADRs live only as docs: the issue-side template file must not
    // ship, and `issue create --template decision-adr` fails with
    // NotFound.
    assert!(
        !templates_root()
            .join("issues")
            .join("decision-adr.md")
            .is_file(),
        "issues/decision-adr.md must be deleted (ADRs are docs-only)"
    );
    let dir = temp_dir("no-decision-adr");
    let vault = bare_vault(&dir);
    assert!(matches!(
        template::resolve_issue_template(&vault, "decision-adr"),
        Err(TemplateError::NotFound { .. })
    ));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn every_default_type_map_type_has_a_template() {
    let names: Vec<&str> = BUILTIN_ISSUE_TEMPLATES
        .iter()
        .map(|(name, _)| *name)
        .collect();
    // The built-in default type map's types: flat task/bug/feature, the
    // leaf sub-issue, and the epic rollup.
    for default_type in ["task", "bug", "feature", "sub-issue", "epic"] {
        assert!(
            names.contains(&default_type),
            "default type map type {default_type} must have a template: {names:?}"
        );
    }
}

#[test]
fn hierarchy_templates_render_with_per_level_sections() {
    let dir = temp_dir("hierarchy-render");
    let vault = bare_vault(&dir);
    let ctx = template::ctx_for("Big epic", "NASK-0001", "2026-08-03T10:00:00Z");
    // (template, anchors that must appear, snippets that must appear)
    let cases: &[(&str, &[&str], &[&str])] = &[
        (
            "epic",
            &[
                "## Goal",
                "### Scope",
                "### Definition of Done",
                "### Child Issues",
                "### Milestones",
            ],
            &["rolls up from children"],
        ),
        (
            "task",
            &[
                "## Objective",
                "### Acceptance criteria",
                "### Effort estimate",
                "### Parent",
                "## Subtasks",
            ],
            &["- [ ]"],
        ),
        (
            "bug",
            &[
                "## Summary",
                "### Steps to reproduce",
                "### Expected behavior",
                "### Actual behavior",
                "### Environment",
                "### Acceptance criteria",
                "### Parent",
            ],
            &[],
        ),
        (
            "feature",
            &[
                "## Problem statement",
                "### User story",
                "### Acceptance criteria",
                "### Non-goals",
                "### Parent",
                "## Subtasks",
            ],
            &["As a"],
        ),
        ("sub-issue", &["## Outcome"], &["Required", "leaf"]),
    ];
    for (name, anchors, snippets) in cases {
        let source = template::resolve_issue_template(&vault, name).unwrap();
        let rendered = template::render(&source, &ctx).unwrap();
        for anchor in *anchors {
            assert!(
                rendered.contains(anchor),
                "{name}: missing section {anchor:?} in:\n{rendered}"
            );
        }
        for snippet in *snippets {
            assert!(
                rendered.contains(snippet),
                "{name}: missing content {snippet:?} in:\n{rendered}"
            );
        }
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn hierarchy_templates_use_title_and_created_date_placeholders() {
    let dir = temp_dir("hierarchy-placeholders");
    let vault = bare_vault(&dir);
    let ctx = template::ctx_for("Big epic", "NASK-0001", "2026-08-03T10:00:00Z");
    for name in ["epic", "task", "bug", "feature", "sub-issue"] {
        let source = template::resolve_issue_template(&vault, name).unwrap();
        let rendered = template::render(&source, &ctx).unwrap();
        assert!(
            rendered.contains("# Big epic"),
            "{name}: {{ title }} must render: {rendered}"
        );
        assert!(
            rendered.contains("2026-08-03"),
            "{name}: {{ created_date }} must render: {rendered}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn legacy_issue_template_names_error_with_not_found() {
    let dir = temp_dir("remap");
    let vault = bare_vault(&dir);
    for legacy in [
        "bug-report",
        "feature-request",
        "backend-story",
        "frontend-story",
    ] {
        assert!(
            matches!(
                template::resolve_issue_template(&vault, legacy),
                Err(TemplateError::NotFound { .. })
            ),
            "{legacy} must not resolve to an issue template anymore"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn dropped_type_adjacent_templates_resolve_not_found() {
    // story/subtask carry no bundled bodies: the default type map never
    // declared those types, and dead bodies are not carried (no compat
    // shims). A user shadow still resolves (the user-owned template
    // path).
    let dir = temp_dir("dropped-type-adjacent");
    let vault = bare_vault(&dir);
    for dropped in ["story", "subtask"] {
        assert!(
            matches!(
                template::resolve_issue_template(&vault, dropped),
                Err(TemplateError::NotFound { .. })
            ),
            "{dropped} must not resolve to a bundled body anymore"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn bundled_docs_template_has_nask_frontmatter_placeholders() {
    let dir = temp_dir("bundled-adr");
    let vault = bare_vault(&dir);
    let source = template::resolve_template(&vault, "adr").unwrap();
    let Some((fm_source, body_source)) =
        template::split_frontmatter(&source).expect("split should parse")
    else {
        panic!("bundled adr must carry frontmatter");
    };
    let ctx = template::ctx_for("Adopt ZFS", "NASK-adr1", "2026-08-03T10:00:00Z");
    let rendered_fm = template::render(fm_source, &ctx).unwrap();
    let fm: Mapping = serde_yaml::from_str(&rendered_fm).unwrap();
    let get = |key: &str| {
        fm.get(Value::String(key.to_string()))
            .and_then(Value::as_str)
    };
    assert_eq!(get("title"), Some("Adopt ZFS"));
    assert_eq!(get("date"), Some("2026-08-03"));
    assert_eq!(get("status"), Some("proposed"));
    // The body renders the real title, not a placeholder heading.
    let body = template::render(body_source, &ctx).unwrap();
    assert!(body.contains("## Adopt ZFS"), "{body}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_templates_are_body_only_with_nd_sections() {
    let dir = temp_dir("issue-bodies");
    let vault = bare_vault(&dir);
    for (name, anchor) in [
        ("epic", "## Goal"),
        ("bug", "## Steps to reproduce"),
        ("security-review", "## Threat model"),
    ] {
        let source = template::resolve_issue_template(&vault, name).unwrap();
        assert!(source.contains(anchor), "{name} missing {anchor:?}");
        assert!(
            template::split_frontmatter(&source).unwrap().is_none(),
            "{name} must be body-only (no frontmatter)"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

/// Bundled issue templates teach capabilities, never exact CLI
/// invocations — a recipe embedded in a template body drifts as the CLI
/// evolves, and every template-derived issue then carries stale
/// instructions. The templates stay current-state prose; the CLI's own
/// help and the guides are the command reference.
///
/// The predicate requires command-shaped evidence — a real command path,
/// a flag, a placeholder, or a quoted argument — so the documented
/// allowance ("the nask vault"; ordinary two-word prose in a code span
/// like `` `read view` ``) never trips. `command_recipe` is the single
/// predicate; the tests below pin both directions.
#[test]
fn bundled_issue_templates_carry_no_cli_command_recipes() {
    for (name, source) in BUILTIN_ISSUE_TEMPLATES {
        for (line_no, line) in source.lines().enumerate() {
            assert!(
                !command_recipe(line),
                "{name}:{}: bundled issue templates must not embed CLI recipes: {line}",
                line_no + 1
            );
        }
    }
}

/// Command nouns: CLI top-level verbs (and the only words `nask` is
/// followed by in a recipe). A mention alone is not a recipe.
const COMMAND_NOUNS: &[&str] = &[
    "issue", "doc", "vault", "read", "edit", "delete", "restore", "search", "config", "resource",
    "mcp", "init", "reindex",
];

/// The CLI's real command paths as `<noun> <second token>` (curated from
/// the clap tree; extend when the CLI grows a command). Two-token
/// matches keep the guard precise: `` `issue show` `` reads as a command,
/// while `` `read view` ``/`` `search index` `` are ordinary prose.
const COMMAND_PATHS: &[&str] = &[
    "issue create",
    "issue list",
    "issue show",
    "issue read",
    "issue update",
    "issue edit",
    "issue delete",
    "issue close",
    "issue reopen",
    "issue subtask",
    "issue comment",
    "issue related",
    "issue supersedes",
    "issue history",
    "issue links",
    "doc create",
    "doc list",
    "doc read",
    "doc edit",
    "doc delete",
    "doc import",
    "doc rename",
    "doc frontmatter",
    "doc category",
    "doc link",
    "doc wikilink",
    "doc section",
    "doc table",
    "doc item",
    "doc callout",
    "doc codeblock",
    "doc details",
    "doc comment",
    "doc related",
    "doc supersedes",
    "doc query",
    "doc line",
    "vault info",
    "vault overview",
    "vault index",
    "vault lint",
    "vault validate",
    "vault doctor",
    "config list",
    "config effective",
    "config set",
    "config schema",
    "resource get",
    "resource list",
];

/// Command nouns that name a single leaf (`nask init` is complete) —
/// never prose words. A bare `nask <leaf-only>` is a recipe.
const LEAF_ONLY: &[&str] = &["init", "reindex", "mcp"];

/// `true` when a line embeds a command-shaped recipe:
/// `nask <noun>` with a command tail — a known command path, a flag, a
/// placeholder, or a quoted argument — or a backticked span of the same
/// shape; a bare `nask <leaf-only>` counts too. Product mentions with no
/// command tail ("the nask vault") and ordinary two-word prose in a code
/// span ("`read view`") do not.
fn command_recipe(line: &str) -> bool {
    let lower = line.to_lowercase();
    let mut search_from = 0;
    while let Some(pos) = lower[search_from..].find("nask ") {
        let after = &lower[search_from + pos + "nask ".len()..];
        let mut words = after.split_whitespace();
        let noun = words.next().unwrap_or("");
        if COMMAND_NOUNS.contains(&noun) {
            // A leaf-only noun is a complete invocation by itself
            // (`nask init`), whatever follows the sentence.
            if LEAF_ONLY.contains(&noun) {
                return true;
            }
            if let Some(tail) = words.next() {
                // A flag, placeholder, or quoted argument is
                // command-shaped on its own; otherwise the two words
                // must be a real command path.
                let pair = format!("{noun} {tail}");
                if tail.starts_with('-')
                    || tail.starts_with('<')
                    || tail.starts_with('"')
                    || tail.starts_with('\'')
                    || COMMAND_PATHS.contains(&pair.as_str())
                {
                    return true;
                }
            }
        }
        search_from += pos + "nask ".len();
    }
    // The bare backticked command shape (`issue show`, `doc create`): a
    // span whose first word is a command noun must carry a flag or open
    // a real command path to count.
    for span in lower.split('`').skip(1).step_by(2) {
        let mut words = span.split_whitespace();
        let first = words.next().unwrap_or("");
        if !COMMAND_NOUNS.contains(&first) {
            continue;
        }
        let rest: Vec<&str> = words.collect();
        let pair = rest
            .first()
            .map_or_default(|second| format!("{first} {second}"));
        if rest.iter().any(|word| word.starts_with('-')) || COMMAND_PATHS.contains(&pair.as_str()) {
            return true;
        }
    }
    false
}

/// The two-direction pin for the recipe guard: every real recipe shape
/// trips, every documented-allowance shape passes.
#[test]
fn recipe_guard_trips_recipes_and_passes_the_allowance() {
    // Real recipe shapes — command paths, flags, placeholders, quoted
    // arguments, plus the backticked command span and leaf-only
    // invocations. These must all trip.
    let recipes = [
        "`nask issue create --parent <id>`; `issue show` prints it back.>",
        "> `nask issue subtask set <id> <n> --done`; `issue show` prints the",
        "`nask issue create --parent <id>`.>",
        "(`issue show` prints `children: n (k/n closed)`)",
        "Create children with `nask issue create --parent <this-id>` — they link",
        "set it with `nask issue create --type sub-issue --parent <id>`.",
        "Run nask init to begin.",
        "`nask vault doctor fix` rebuilds the index.",
        "Search with `nask search \"type:adr\"`.",
        "Read it with `nask read <target>`.",
    ];
    for line in recipes {
        assert!(command_recipe(line), "must trip (recipe): {line}");
    }

    // The documented allowance: product mentions and ordinary two-word
    // prose spans. These must NOT trip.
    let allowance = [
        "the nask vault is a typed Markdown knowledge base",
        "a nask read surface",
        "nask issue tracking lives in the repo",
        "the issue's read view reports the rollup",
        "the `read view` reports the rollup",
        "`issue tracking`",
        "`edit loop`",
        "`search index`",
        "`issue type`",
        "`read surface`",
        "the `nask vault`",
        "`nask mcp` server install notes",
        "children: n (k/n closed)",
    ];
    for line in allowance {
        assert!(!command_recipe(line), "must pass (allowance): {line}");
    }
}

/// The same rule at the serving boundary: the rendered
/// `nask://template/issues/task` resource carries no CLI recipe and keeps its
/// real sections.
#[test]
fn template_resource_renders_without_recipes() {
    let dir = temp_dir("resource-render");
    let vault = bare_vault(&dir);
    let (rendered, _caching) =
        nask_core::resources::read_resource_uri(&vault, "nask://template/issues/task")
            .expect("template/issues/task serves");
    assert!(
        !rendered.contains("nask issue") && !rendered.contains("nask doc"),
        "the served template must not teach exact commands:\n{rendered}"
    );
    for anchor in ["## Objective", "### Parent", "## Subtasks"] {
        assert!(
            rendered.contains(anchor),
            "served template must keep {anchor:?}:\n{rendered}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn user_template_overrides_builtin_issue_template() {
    let dir = temp_dir("issue-override");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/issues")).unwrap();
    fs::write(
        dir.join(".nask/templates/issues/epic.md"),
        "Custom epic body\n",
    )
    .unwrap();
    assert_eq!(
        template::resolve_issue_template(&vault, "epic").unwrap(),
        "Custom epic body\n"
    );
    // The hierarchy additions honor overrides too.
    fs::write(
        dir.join(".nask/templates/issues/story.md"),
        "Custom story body\n",
    )
    .unwrap();
    assert_eq!(
        template::resolve_issue_template(&vault, "story").unwrap(),
        "Custom story body\n"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn ctx_includes_short_created_date() {
    let ctx = template::ctx_for("T", "NASK-0001", "2026-08-03T10:00:00Z");
    assert_eq!(ctx["created_date"], "2026-08-03");
    let empty = template::ctx_for("T", "NASK-0001", "");
    assert_eq!(empty["created_date"], "");
}

#[test]
fn unknown_template_errors_not_found() {
    let dir = temp_dir("unknown");
    let vault = bare_vault(&dir);
    let valid = expected_valid_list(
        template::builtin_doc_template_names()
            .into_iter()
            .map(str::to_string),
    );
    match template::resolve_template(&vault, "nope") {
        Err(TemplateError::NotFound { name, valid }) => {
            assert_eq!(name, "nope");
            assert_eq!(
                valid,
                expected_valid_list(
                    template::builtin_doc_template_names()
                        .into_iter()
                        .map(str::to_string)
                )
            );
        }
        other => panic!("expected NotFound, got {other:?}"),
    }
    let err = template::resolve_template(&vault, "nope").expect_err("unknown doc template");
    assert_eq!(
        err.to_string(),
        format!("template not found: nope (valid: {valid})")
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn unknown_issue_template_lists_enabled_builtins_and_shadows() {
    let dir = temp_dir("unknown-issue-valid");
    let vault = Vault::init(&dir, "NASK").unwrap();
    write_nask_yaml(&dir, "disabled_templates:\n  - chore\n");
    fs::create_dir_all(dir.join(".nask/templates/issues")).unwrap();
    fs::write(
        dir.join(".nask/templates/issues/custom-issue.md"),
        "Custom body\n",
    )
    .unwrap();

    let mut expected: Vec<String> = template::builtin_issue_template_names()
        .into_iter()
        .filter(|name| *name != "chore")
        .map(str::to_string)
        .collect();
    expected.push("custom-issue".to_string());
    let valid = expected_valid_list(expected);
    let err = template::resolve_issue_template(&vault, "nope").expect_err("unknown issue template");
    assert_eq!(
        err.to_string(),
        format!("template not found: nope (valid: {valid})")
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn unknown_issue_template_reports_none_when_no_template_names_remain() {
    let dir = temp_dir("unknown-issue-none");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let mut disabled = String::from("disabled_templates:\n");
    for name in template::builtin_issue_template_names() {
        writeln!(disabled, "  - {name}").expect("writing to a String cannot fail");
    }
    write_nask_yaml(&dir, &disabled);
    for name in ["nope", "task"] {
        let err = template::resolve_issue_template(&vault, name)
            .expect_err("no issue template names remain");
        assert_eq!(
            err.to_string(),
            format!("template not found: {name} (valid: (none))")
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn user_template_overrides_builtin() {
    let dir = temp_dir("override");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let templates = dir.join(".nask/templates/docs/doc");
    fs::create_dir_all(&templates).unwrap();
    fs::write(templates.join("doc.md"), "# Custom {{ title }}\n").unwrap();
    assert_eq!(
        template::resolve_template(&vault, "doc").unwrap(),
        "# Custom {{ title }}\n"
    );
    // Non-overridden names still resolve to built-ins.
    assert!(
        template::resolve_template(&vault, "adr")
            .unwrap()
            .contains("## Context")
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn custom_user_template_resolves_by_name() {
    let dir = temp_dir("custom");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/widget")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/widget/widget.md"),
        "widget body\n",
    )
    .unwrap();
    assert_eq!(
        template::resolve_template(&vault, "widget").unwrap(),
        "widget body\n"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// side-split user template namespace
// ---------------------------------------------------------------------------

#[test]
fn doc_shadow_never_resolves_from_issue_registry() {
    // A doc-side shadow carrying frontmatter must not render into issue
    // bodies: a shadow at `.nask/templates/docs/<name>/<name>.md` is only
    // visible to the doc registry — the issue registry cannot see it.
    let dir = temp_dir("split-doc-shadow");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/incident")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/incident/incident.md"),
        "---\nseverity: \"\"\n---\n\n# Incident\n",
    )
    .unwrap();
    assert_eq!(
        template::resolve_template(&vault, "incident").unwrap(),
        "---\nseverity: \"\"\n---\n\n# Incident\n"
    );
    match template::resolve_issue_template(&vault, "incident") {
        Err(TemplateError::NotFound { name, .. }) => assert_eq!(name, "incident"),
        other => panic!("doc shadow must not resolve on the issue side, got {other:?}"),
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_side_template_never_resolves_for_docs() {
    // The split is symmetric: a user issue template at
    // `.nask/templates/issues/<name>.md` is invisible to the doc
    // registry.
    let dir = temp_dir("split-issue-shadow");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/issues")).unwrap();
    fs::write(
        dir.join(".nask/templates/issues/epic.md"),
        "Custom epic body\n",
    )
    .unwrap();
    assert_eq!(
        template::resolve_issue_template(&vault, "epic").unwrap(),
        "Custom epic body\n"
    );
    match template::resolve_template(&vault, "epic") {
        Err(TemplateError::NotFound { name, .. }) => assert_eq!(name, "epic"),
        other => panic!("issue-side template must not resolve for docs, got {other:?}"),
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_template_render_splits_frontmatter() {
    // Issue-template rendering splits off and IGNORES a leading
    // frontmatter block (issue frontmatter is tracker-owned; the raw
    // `---` block would lint dirty in the body: MD065/MD003/MD022).
    // Body-only sources render whole; an unclosed block is the loud
    // delimiter error.
    let ctx = template::ctx_for("Big epic", "NASK-0001", "2026-08-03T10:00:00Z");
    let with_fm = "---\nseverity: \"\"\n---\n\n# {{ title }}\n\n## Goal\n\n- TBD\n";
    let rendered = template::render_issue_template(with_fm, &ctx).unwrap();
    assert!(
        !rendered.contains("---"),
        "frontmatter fence must be split off: {rendered}"
    );
    assert!(
        !rendered.contains("severity"),
        "frontmatter keys must be split off: {rendered}"
    );
    assert!(rendered.contains("# Big epic"), "{rendered}");
    assert!(rendered.contains("## Goal"), "{rendered}");
    // A body-only source renders whole (minijinja strips the single
    // trailing newline, matching the existing `render` semantics).
    let plain = template::render_issue_template("# {{ title }}\n", &ctx).unwrap();
    assert_eq!(plain, "# Big epic");
    // An unclosed block errors loudly (never rendered half-open).
    let err = template::render_issue_template("---\nseverity: x\n", &ctx)
        .expect_err("unclosed frontmatter block");
    assert!(
        matches!(err, TemplateError::MissingFrontmatterDelimiter),
        "{err}"
    );
}

#[test]
fn legacy_flat_user_template_no_longer_resolves() {
    // A flat `.nask/templates/<name>.md` must not resolve — doctor --fix
    // normalizes it (never a silent read-both fallback).
    let dir = temp_dir("split-flat-gone");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::write(dir.join(".nask/templates/doc.md"), "# flat\n").unwrap();
    let source = template::resolve_template(&vault, "doc").expect("doc must resolve");
    assert!(
        !source.contains("# flat"),
        "flat shadow must be ignored: {source}"
    );
    assert!(
        source.contains("{{ title }}"),
        "built-in must win: {source}"
    );
    // The issue side ignores flat files too.
    fs::write(dir.join(".nask/templates/task.md"), "flat task\n").unwrap();
    let source = template::resolve_issue_template(&vault, "task").expect("task must resolve");
    assert!(
        !source.contains("flat task"),
        "flat issue shadow must be ignored: {source}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn legacy_flat_template_findings_classify_and_fix() {
    // Doctor normalization: flat `.nask/templates/<name>.md` files are
    // reported as [TEMPLATE] findings; `--fix` moves built-in doc names
    // to `docs/<name>/<name>.md`, built-in issue names to
    // `issues/<name>.md`, refuses names that match both registries, and
    // leaves names matching neither in place (warn).
    let dir = temp_dir("legacy-flat");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::write(dir.join(".nask/templates/adr.md"), "ADR body\n").unwrap();
    fs::write(dir.join(".nask/templates/task.md"), "Task body\n").unwrap();
    fs::write(dir.join(".nask/templates/whatever.md"), "W\n").unwrap();

    let findings = template::legacy_flat_template_findings(&vault).unwrap();
    assert_eq!(findings.len(), 3, "{findings:?}");
    let kinds: Vec<_> = findings
        .iter()
        .map(|finding| (&finding.stem, &finding.kind))
        .collect();
    assert!(kinds.contains(&(&"adr".to_string(), &LegacyFlatTemplateKind::DocShadow)));
    assert!(kinds.contains(&(&"task".to_string(), &LegacyFlatTemplateKind::IssueTemplate)));
    assert!(kinds.contains(&(&"whatever".to_string(), &LegacyFlatTemplateKind::Unknown)));

    let moved = template::fix_legacy_flat_templates(&vault).unwrap();
    assert_eq!(moved.len(), 2, "{moved:?}");
    assert!(dir.join(".nask/templates/docs/adr/adr.md").is_file());
    assert!(dir.join(".nask/templates/issues/task.md").is_file());
    assert!(
        dir.join(".nask/templates/whatever.md").is_file(),
        "unknown-name flat file must stay put"
    );
    // Post-fix resolution works from the new paths.
    assert_eq!(
        template::resolve_template(&vault, "adr").unwrap(),
        "ADR body\n"
    );
    assert_eq!(
        template::resolve_issue_template(&vault, "task").unwrap(),
        "Task body\n"
    );
    // The finding walk only sees the unclassifiable file now — the moved
    // ones are gone, the unknown one stays put (leave + warn).
    let remaining = template::legacy_flat_template_findings(&vault).unwrap();
    assert_eq!(remaining.len(), 1, "{remaining:?}");
    assert_eq!(remaining[0].stem, "whatever");
    assert_eq!(remaining[0].kind, LegacyFlatTemplateKind::Unknown);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn legacy_flat_fix_refuses_when_split_destination_exists() {
    // `doctor --fix` must never silently overwrite a split-layout
    // template — when BOTH layouts exist, the flat file's move is
    // REFUSED: it stays put (and keeps reporting, so doctor keeps
    // warning), the split template's content survives untouched, and
    // unconflicted moves still proceed.
    let dir = temp_dir("legacy-flat-conflict");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::write(dir.join(".nask/templates/adr.md"), "FLAT BODY\n").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/adr")).unwrap();
    fs::write(dir.join(".nask/templates/docs/adr/adr.md"), "SPLIT BODY\n").unwrap();
    // Control: a flat issue template with no split destination still
    // moves.
    fs::write(dir.join(".nask/templates/task.md"), "Task body\n").unwrap();

    let moved = template::fix_legacy_flat_templates(&vault).unwrap();
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(
        moved[0].1,
        dir.join(".nask/templates/issues/task.md"),
        "{moved:?}"
    );
    // The conflicting flat file is refused: still present, content
    // intact, and the split template was NOT overwritten.
    assert_eq!(
        fs::read_to_string(dir.join(".nask/templates/adr.md")).unwrap(),
        "FLAT BODY\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join(".nask/templates/docs/adr/adr.md")).unwrap(),
        "SPLIT BODY\n"
    );
    // The refused flat file still reports as a legacy finding, so
    // doctor keeps warning on it.
    let remaining = template::legacy_flat_template_findings(&vault).unwrap();
    assert!(
        remaining.iter().any(|finding| finding.stem == "adr"),
        "{remaining:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn legacy_flat_template_findings_propagates_unreadable_dir() {
    // The doctor template checks promise TemplateError::Io when the
    // templates directory cannot be read — read_dir errors must not be
    // swallowed by `if let Ok`.
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("legacy-unreadable");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let templates = dir.join(".nask/templates");
    let original = fs::metadata(&templates).unwrap().permissions();
    fs::set_permissions(&templates, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&templates).is_ok() {
        // Root (containers) bypasses permission checks — nothing to
        // assert.
        fs::set_permissions(&templates, original).unwrap();
        fs::remove_dir_all(&dir).ok();
        return;
    }
    let err = template::legacy_flat_template_findings(&vault)
        .expect_err("unreadable templates dir must error");
    assert!(matches!(err, TemplateError::Io(_)), "{err}");
    let schema = doc::load_schema(&vault).unwrap();
    let err = template::template_pairing_findings(&vault, &schema)
        .expect_err("unreadable templates dir must error");
    assert!(matches!(err, TemplateError::Io(_)), "{err}");
    fs::set_permissions(&templates, original).unwrap();
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// doctor pairing checks
// ---------------------------------------------------------------------------

#[test]
fn template_pairing_findings_fire() {
    // A custom doc type registered in doc_types without a matching
    // template dir is a warn; a user template dir whose name is neither
    // a built-in doc type nor declared in doc_types is an orphan warn;
    // shadows of built-ins and fully-paired custom types are clean.
    let dir = temp_dir("pairing");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  incident:\n    fields:\n      title:\n        kind: mandatory\n  changelog:\n    fields:\n      title:\n        kind: mandatory\n",
    )
    .unwrap();
    // incident: manifest without template → warn.
    // changelog: fully paired (template exists) → clean.
    fs::create_dir_all(dir.join(".nask/templates/docs/changelog")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/changelog/changelog.md"),
        "# {{ title }}\n",
    )
    .unwrap();
    // indcident: orphan template (typo'd name, no manifest, not built-in)
    // → warn.
    fs::create_dir_all(dir.join(".nask/templates/docs/indcident")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/indcident/indcident.md"),
        "# {{ title }}\n",
    )
    .unwrap();
    // docs/doc/doc.md: shadow of a built-in → clean.
    fs::create_dir_all(dir.join(".nask/templates/docs/doc")).unwrap();
    fs::write(dir.join(".nask/templates/docs/doc/doc.md"), "# X\n").unwrap();

    let schema = doc::load_schema(&vault).unwrap();
    let findings = template::template_pairing_findings(&vault, &schema).unwrap();
    let messages: Vec<String> = findings
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    assert!(
        messages
            .iter()
            .any(|m| m.contains("incident") && m.contains("no template")),
        "manifest without template must warn: {messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m.contains("indcident") && m.contains("orphan")),
        "orphan template must warn: {messages:?}"
    );
    assert!(
        !messages.iter().any(|m| m.contains("changelog")),
        "paired custom type must be clean: {messages:?}"
    );
    assert!(
        !messages.iter().any(|m| m.contains("`doc`")),
        "built-in shadow must be clean: {messages:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_template_carrying_frontmatter_warns_in_pairing() {
    // An issue-side user template carrying a frontmatter block is a user
    // error — the block is never rendered
    // (issue frontmatter is tracker-owned) — surfaced as a [TEMPLATE]
    // pairing warning naming the template; body-only issue templates
    // are clean.
    let dir = temp_dir("pairing-issue-fm");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/issues")).unwrap();
    fs::write(
        dir.join(".nask/templates/issues/epic.md"),
        "---\nseverity: \"\"\n---\n\n# {{ title }}\n",
    )
    .unwrap();
    fs::write(
        dir.join(".nask/templates/issues/task.md"),
        "# {{ title }}\n",
    )
    .unwrap();

    let schema = doc::load_schema(&vault).unwrap();
    let findings = template::template_pairing_findings(&vault, &schema).unwrap();
    let messages: Vec<String> = findings
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    assert!(
        messages
            .iter()
            .any(|m| m.contains("epic") && m.contains("frontmatter")),
        "frontmatter-carrying issue template must warn: {messages:?}"
    );
    assert!(
        !messages.iter().any(|m| m.contains("task")),
        "body-only issue template must be clean: {messages:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// eager disabled_templates validation
// ---------------------------------------------------------------------------

#[test]
fn disabled_templates_unknown_name_errors_even_with_shadow() {
    // With a user shadow present, a lazy resolution-time check would
    // short-circuit before validating the disabled list, so an unknown
    // name silently passes. Validation is eager at every config load,
    // shadow or not.
    let dir = temp_dir("disabled-eager");
    let vault = Vault::init(&dir, "NASK").unwrap();
    write_nask_yaml(&dir, "disabled_templates:\n  - nope\n");
    fs::create_dir_all(dir.join(".nask/templates/docs/nope")).unwrap();
    fs::write(dir.join(".nask/templates/docs/nope/nope.md"), "Nope\n").unwrap();

    let err = template::resolve_template(&vault, "doc").expect_err("unknown name");
    let msg = err.to_string();
    assert!(msg.contains("nope"), "{msg}");
    assert!(msg.contains("valid"), "{msg}");
    // The issue registry must surface the same config error eagerly.
    let err = template::resolve_issue_template(&vault, "task").expect_err("unknown name");
    assert!(err.to_string().contains("nope"), "{err}");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// user-template sweep gate
// ---------------------------------------------------------------------------

#[test]
fn user_templates_lint_clean_under_default_rules() {
    // The user-space analogue of the built-in sweep — every user
    // template in a vault must lint clean under the default markdown
    // rule set. Doc-side templates are judged by creating a doc (the
    // frontmatter is split off; the rendered body is linted); issue-side
    // templates by linting the rendered body.
    let dir = temp_dir("user-sweep");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  incident:\n    fields:\n      title:\n        kind: mandatory\n      severity:\n        kind: mandatory\n    sections:\n      - name: \"Impact\"\n        kind: required\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/incident")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/incident/incident.md"),
        "---\nseverity: \"high\"\n---\n\n# {{ title }}\n\n## Impact\n\n- TBD\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/issues")).unwrap();
    fs::write(
        dir.join(".nask/templates/issues/epic.md"),
        "# {{ title }}\n\n**Created**: {{ created_date }}\n\n## Goal\n\n- TBD\n",
    )
    .unwrap();

    let schema = doc::load_schema(&vault).unwrap();
    let rules = lint::vault_markdown_rules(&vault);

    // Doc side: create a doc from the user template and lint it.
    let doc = doc::create_doc_with(&vault, "incident", "Server down", None, None).unwrap();
    let (graph, machine, layout, issues, trashed, links) =
        lint::lint_context(&vault).expect("lint context");
    let input = lint::LintInput {
        vault: &vault,
        placement: nask_core::config::PlacementTable::load(&vault),
        register: nask_core::target::RegisterSnapshot::load(&vault),
        schema: &schema,
        conformance: &vault.conformance_config(),
        doc_sections: &vault.doc_sections_config().expect("doc sections"),
        rules: &rules,
        graph: &graph,
        machine: machine.as_ref(),
        layout: &layout,
        issues: &issues,
        trashed: &trashed,
        links: &links,
        blocks_mode: lint::BlockParserMode::Heuristic,
    };
    let report = lint::lint_file(&input, &doc.path).expect("lint doc");
    assert!(
        report.is_clean(),
        "user doc template must create a lint-clean doc: {:?}",
        report.findings
    );
    fs::remove_file(&doc.path).unwrap();

    // Issue side: render the user issue template and lint the body.
    // The real issue-create path splits off a frontmatter block before
    // rendering, so the sweep exercises the same helper.
    let ctx = template::ctx_for("Epic sweep", "NASK-0001", "2026-08-03T00:00:00Z");
    let source = template::resolve_issue_template(&vault, "epic").unwrap();
    let rendered = format!(
        "{}\n",
        template::render_issue_template(&source, &ctx).unwrap()
    );
    let findings = lint::lint_markdown(&rendered, &rules);
    assert!(
        findings.is_empty(),
        "user issue template must render a lint-clean body: {findings:?}\n---\n{rendered}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn render_fills_placeholders_from_context() {
    let source = "# {{ title }}\nid={{ id }}\ncreated={{ created }}\nstatus={{ status }}\n";
    let mut ctx = template::ctx_for("Hello", "NASK-0001", "2026-08-02T00:00:00Z");
    ctx.insert(
        Value::String("status".into()),
        Value::String("draft".into()),
    );
    let out = template::render(source, &ctx).unwrap();
    assert!(out.contains("# Hello"), "{out}");
    assert!(out.contains("id=NASK-0001"), "{out}");
    assert!(out.contains("created=2026-08-02T00:00:00Z"), "{out}");
    assert!(out.contains("status=draft"), "{out}");
}

#[test]
fn render_missing_variable_is_empty_not_error() {
    let out = template::render("a={{ missing }}b", &Mapping::new()).unwrap();
    assert_eq!(out, "a=b");
}

#[test]
fn render_supports_loops_and_conditionals() {
    let mut ctx = Mapping::new();
    ctx.insert(
        Value::String("items".into()),
        Value::Sequence(vec![
            Value::String("one".into()),
            Value::String("two".into()),
        ]),
    );
    ctx.insert(Value::String("draft".into()), Value::Bool(true));
    let source = "{% if draft %}draft{% else %}final{% endif %}\n\
                  {% for item in items %}- {{ item }}\n{% endfor %}";
    let out = template::render(source, &ctx).unwrap();
    assert_eq!(out, "draft\n- one\n- two\n");
}

#[test]
fn invalid_template_source_errors() {
    match template::render("{{ ", &Mapping::new()) {
        Err(TemplateError::Render(_)) => {}
        other => panic!("expected Render error, got {other:?}"),
    }
}

#[test]
fn issue_doc_template_is_dropped() {
    let dir = temp_dir("no-issue-doc");
    let vault = bare_vault(&dir);
    assert!(
        !templates_root().join("docs").join("issue.md").is_file(),
        "docs/issue.md must be deleted (docs-side issue type dropped)"
    );
    assert!(matches!(
        template::resolve_template(&vault, "issue"),
        Err(TemplateError::NotFound { .. })
    ));
    // The issue tracker keeps its per-type body templates.
    assert!(template::resolve_issue_template(&vault, "task").is_ok());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn meeting_is_a_registry_alias_of_session_note() {
    let dir = temp_dir("meeting-alias");
    let vault = bare_vault(&dir);
    assert!(
        !templates_root().join("docs").join("meeting.md").is_file(),
        "docs/meeting.md must be deleted (meeting aliases session-note)"
    );
    let meeting = template::resolve_template(&vault, "meeting").unwrap();
    let session_note = template::resolve_template(&vault, "session-note").unwrap();
    assert_eq!(
        meeting, session_note,
        "meeting must resolve to the session-note source"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// bundled template layout (docs/ vs issues/ subdirs)
// ---------------------------------------------------------------------------

/// The on-disk bundled template root for the core crate.
fn templates_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join("templates")
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end template scenario: layout walk plus render assertions read as one checklist"
)]
fn bundled_templates_live_in_per_type_subdirs() {
    let root = templates_root();
    // Doc templates live under docs/<type>/<type>.md — single-variant
    // types get subdirs too, for consistency with variant-bearing types.
    // Consolidated families live in one family subdir
    // with dash-named files instead (checked separately below).
    let docs: &[&str] = &[
        "doc",
        "decision",
        "journal",
        "adr",
        "api-reference",
        "design-doc",
        "glossary",
        "plan",
        "postmortem",
        "prd",
        "protocol",
        "readme",
        "runbook",
        "session-note",
    ];
    for name in docs {
        assert!(
            root.join("docs")
                .join(name)
                .join(format!("{name}.md"))
                .is_file(),
            "docs template missing: resources/templates/docs/{name}/{name}.md"
        );
    }
    // Consolidated families: research and
    // decision types share one family subdir with dash-named files —
    // no per-type subdir remains for a consolidated family.
    let families: &[(&str, &[&str])] = &[
        (
            "research",
            &[
                "research-brief.md",
                "research-note.md",
                "experiment-report.md",
            ],
        ),
        (
            "decision",
            &["decision.md", "decision-brief.md", "decision-log.md"],
        ),
    ];
    for (family, files) in families {
        for file in *files {
            assert!(
                root.join("docs").join(family).join(file).is_file(),
                "family template missing: resources/templates/docs/{family}/{file}"
            );
        }
    }
    for gone in [
        "research-brief",
        "research-note",
        "experiment-report",
        "decision-brief",
        "decision-log",
    ] {
        assert!(
            !root.join("docs").join(gone).is_dir(),
            "per-type subdir resources/templates/docs/{gone}/ must be consolidated away"
        );
    }
    // New types + variants live under their type's subdir with dash
    // variant naming (<type>/<type>-<variant>.md).
    let variants: &[(&str, &str)] = &[
        ("readme", "readme-internal.md"),
        ("readme", "readme-library.md"),
        ("readme", "readme-cli.md"),
        ("readme", "readme-service.md"),
        ("readme", "readme-monorepo.md"),
        ("plan", "plan-sprint.md"),
        ("plan", "plan-release.md"),
        ("postmortem", "postmortem-lite.md"),
        ("postmortem", "incident-report.md"),
    ];
    for (type_dir, file) in variants {
        assert!(
            root.join("docs").join(type_dir).join(file).is_file(),
            "variant template missing: resources/templates/docs/{type_dir}/{file}"
        );
    }
    let new_types: &[&str] = &[
        "changelog",
        "contributing-guide",
        "code-of-conduct",
        "security-policy",
        "architecture",
        "migration-guide",
        "faq",
        "vulnerability-advisory",
        "tutorial",
        "onboarding",
    ];
    for name in new_types {
        assert!(
            root.join("docs")
                .join(name)
                .join(format!("{name}.md"))
                .is_file(),
            "new type template missing: resources/templates/docs/{name}/{name}.md"
        );
    }
    // The dropped issue type and the meeting alias leave no files.
    for removed in ["issue", "meeting"] {
        assert!(
            !root.join("docs").join(format!("{removed}.md")).is_file(),
            "docs/{removed}.md must not exist"
        );
    }
    // The retired bug-report doc type leaves no doc template tree behind.
    assert!(
        !root.join("docs").join("bug-report").exists(),
        "the retired docs/bug-report/ template directory must not exist"
    );
    // Issue bodies live under issues/ (aliases like backend-story and
    // feature-request are registry-only, remapped onto the hierarchy
    // files).
    let issues: &[&str] = &[
        "bug",
        "chore",
        "epic",
        "feature",
        "qa-review",
        "security-review",
        "sub-issue",
        "task",
    ];
    for name in issues {
        assert!(
            root.join("issues").join(format!("{name}.md")).is_file(),
            "issue template missing: resources/templates/issues/{name}.md"
        );
    }
    assert!(
        !root.join("issues").join("bug-report.md").exists(),
        "the stale issue template filename must be gone"
    );
    // Type-adjacent names carry no bundled bodies: the default type map
    // never declared the types, so no body ships and no file lingers.
    for dropped in ["story", "subtask"] {
        assert!(
            !root.join("issues").join(format!("{dropped}.md")).exists(),
            "resources/templates/issues/{dropped}.md must be dropped"
        );
    }
    // No stray files remain at the root (the flat pre-restructure layout).
    let flat: Vec<String> = fs::read_dir(&root)
        .unwrap()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| {
            std::path::Path::new(name)
                .extension()
                .is_some_and(|extension| extension == "md")
        })
        .collect();
    assert!(
        flat.is_empty(),
        "bundled templates must not sit at the root: {flat:?}"
    );
}

#[test]
fn bug_report_doc_type_is_retired() {
    let dir = temp_dir("bug-report-retired");
    let vault = bare_vault(&dir);
    assert!(matches!(
        template::resolve_template(&vault, "bug-report"),
        Err(TemplateError::NotFound { .. })
    ));
    assert!(matches!(
        template::resolve_issue_template(&vault, "bug-report"),
        Err(TemplateError::NotFound { .. })
    ));
    // The issue template name stays `bug` and resolves to its body.
    let bug = template::resolve_issue_template(&vault, "bug").expect("bug issue template resolves");
    for section in [
        "## Summary",
        "### Steps to reproduce",
        "### Environment",
        "### Regression assessment",
    ] {
        assert!(
            bug.contains(section),
            "issue template `bug` missing {section:?}: {bug}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn retired_bug_report_shadow_stays_user_owned_and_served() {
    let dir = temp_dir("bug-report-shadow");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let shadow_dir = dir.join(".nask/templates/docs/bug-report");
    fs::create_dir_all(&shadow_dir).unwrap();
    fs::write(shadow_dir.join("bug-report.md"), "User shadow body").unwrap();

    assert_eq!(
        template::resolve_template(&vault, "bug-report").unwrap(),
        "User shadow body"
    );
    let names = nask_core::resources::template_resource_names(&vault, template::TemplateSide::Docs)
        .unwrap();
    assert!(
        names.contains(&"bug-report".to_string()),
        "the shadow is listed on the docs side: {names:?}"
    );
    let listing = nask_core::resources::resource_listing(&vault).unwrap();
    assert!(
        listing
            .iter()
            .any(|entry| entry.uri == "nask://template/docs/bug-report"),
        "the shadow is listed as a doc-side resource"
    );
    let (body, caching) =
        nask_core::resources::read_resource_uri(&vault, "nask://template/docs/bug-report")
            .expect("the shadow is served");
    assert!(body.contains("User shadow body"), "{body}");
    assert_eq!(caching, nask_core::resources::ResourceCaching::VaultDerived);
    // The shadow never creates a doc type.
    let err = doc::create_doc(&vault, "bug-report", "Crash", None)
        .expect_err("a shadow cannot create the retired doc type");
    let message = err.to_string();
    assert!(
        message.contains("unknown doc type: bug-report"),
        "{message}"
    );
    assert!(message.contains("valid types:"), "{message}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn retired_bug_report_resource_is_absent_without_a_shadow() {
    let dir = temp_dir("bug-report-noshadow");
    let vault = Vault::init(&dir, "NASK").unwrap();
    assert!(matches!(
        template::resolve_template(&vault, "bug-report"),
        Err(TemplateError::NotFound { .. })
    ));
    let doc_names =
        nask_core::resources::template_resource_names(&vault, template::TemplateSide::Docs)
            .unwrap();
    assert!(
        !doc_names.contains(&"bug-report".to_string()),
        "the retired template is not listed on the docs side: {doc_names:?}"
    );
    let issue_names =
        nask_core::resources::template_resource_names(&vault, template::TemplateSide::Issues)
            .unwrap();
    assert!(
        issue_names.contains(&"bug".to_string()),
        "the issue template `bug` stays listed: {issue_names:?}"
    );
    let listing = nask_core::resources::resource_listing(&vault).unwrap();
    assert!(
        !listing
            .iter()
            .any(|entry| entry.uri == "nask://template/docs/bug-report"),
        "the retired docs template resource is absent"
    );
    assert!(
        listing
            .iter()
            .any(|entry| entry.uri == "nask://template/issues/bug"),
        "the issue-side bug template resource remains"
    );
    assert!(
        !listing
            .iter()
            .any(|entry| entry.uri == "nask://template/bug"),
        "the unqualified template resource is retired"
    );
    let err = nask_core::resources::read_resource_uri(&vault, "nask://template/docs/bug-report")
        .expect_err("unknown docs template");
    let message = err.to_string();
    assert!(message.contains("bug-report"), "{message}");
    assert!(
        message.contains("unknown docs template: bug-report"),
        "{message}"
    );
    assert!(message.contains("valid docs templates:"), "{message}");
    let (bug_body, _) =
        nask_core::resources::read_resource_uri(&vault, "nask://template/issues/bug")
            .expect("issues/bug serves");
    assert!(bug_body.contains("## Summary"), "{bug_body}");
    let err = doc::create_doc(&vault, "bug-report", "Crash", None).expect_err("unknown type");
    let message = err.to_string();
    assert!(
        message.contains("unknown doc type: bug-report"),
        "{message}"
    );
    assert!(message.contains("valid types:"), "{message}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn retired_bug_report_orphan_warning_states_retirement_and_remedy() {
    let dir = temp_dir("pairing-retired");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/bug-report")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/bug-report/bug-report.md"),
        "# {{ title }}\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/indcident")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/indcident/indcident.md"),
        "# {{ title }}\n",
    )
    .unwrap();

    let schema = doc::load_schema(&vault).unwrap();
    let findings = template::template_pairing_findings(&vault, &schema).unwrap();
    let messages: Vec<String> = findings
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    let expected = "orphan template `bug-report` — `bug-report` is a retired doc type name \
                    (bug reports are tracker issues); remove or rename the template — do not \
                    register the type";
    assert!(
        messages.iter().any(|message| message == expected),
        "the retired-name orphan carries the exact warning: {messages:?}"
    );
    assert!(
        !messages.iter().any(|message| message.contains("bug-report")
            && message.contains("register the type or remove the template")),
        "the retired name must not carry the generic register-the-type advice: {messages:?}"
    );
    let generic = "orphan template `indcident` — no doc_types entry and no built-in type of \
                   that name (a typo? register the type or remove the template)";
    assert!(
        messages.iter().any(|message| message == generic),
        "other orphan names keep the generic message: {messages:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn disabled_templates_bug_report_refusal_names_the_retirement() {
    let dir = temp_dir("disabled-retired");
    let vault = Vault::init(&dir, "NASK").unwrap();
    write_nask_yaml(&dir, "disabled_templates:\n  - bug-report\n");
    let expected = "disabled_templates: \"bug-report\" is a retired doc type name — bug reports \
                    are tracker issues; remove it from .nask/nask.yaml";
    let err = template::resolve_template(&vault, "doc").expect_err("retired name");
    assert!(err.to_string().contains(expected), "{err}");
    let err = template::resolve_issue_template(&vault, "task").expect_err("retired name");
    assert!(err.to_string().contains(expected), "{err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn enriched_core_templates_render_researched_sections() {
    let dir = temp_dir("core-enrich");
    let vault = bare_vault(&dir);
    let ctx = template::ctx_for("T", "NASK-0001", "2026-08-03T00:00:00Z");
    let cases: &[(&str, &[&str])] = &[
        (
            "doc",
            &[
                "## Summary",
                "## Context",
                "## Details",
                "## Open questions",
                "## Related",
            ],
        ),
        (
            "decision",
            &[
                "## Decision",
                "## Context",
                "## Alternatives considered",
                "## Consequences",
                "## Revisit trigger",
                "## Related",
            ],
        ),
        (
            "journal",
            &[
                "## Focus",
                "## Log",
                "## Learned",
                "## Blocked",
                "## Tomorrow",
                "## Related",
            ],
        ),
        // The meeting alias renders the session-note skeleton.
        (
            "meeting",
            &[
                "## Purpose and agenda",
                "## Decisions made",
                "## Action items",
            ],
        ),
    ];
    for (name, anchors) in cases {
        let source = template::resolve_template(&vault, name).unwrap();
        let rendered = template::render(&source, &ctx).unwrap();
        for anchor in *anchors {
            assert!(
                rendered.contains(anchor),
                "{name}: missing section {anchor:?} in:\n{rendered}"
            );
        }
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end template scenario: layout walk plus render assertions read as one checklist"
)]
fn new_type_templates_render_researched_sections() {
    let dir = temp_dir("new-types");
    let vault = bare_vault(&dir);
    let ctx = template::ctx_for("T", "NASK-0001", "2026-08-03T00:00:00Z");
    let cases: &[(&str, &[&str])] = &[
        // changelog: Keep a Changelog 2.0.0 shape.
        (
            "changelog",
            &[
                "## [Unreleased]",
                "### Added",
                "### Changed",
                "### Deprecated",
                "### Removed",
                "### Fixed",
                "### Security",
                "**Breaking:**",
            ],
        ),
        (
            "contributing-guide",
            &[
                "## Welcome",
                "## Ground rules",
                "## Community engagement",
                "## Share ideas",
                "## Before you start",
                "## Environment setup",
                "## Best practices",
                "## Contribution workflow",
                "## Recognition",
            ],
        ),
        (
            "code-of-conduct",
            &[
                "## Our Pledge",
                "## Our Standards",
                "## Enforcement Responsibilities",
                "## Scope",
                "## Enforcement",
                "## Enforcement Guidelines",
                "## Attribution",
            ],
        ),
        (
            "security-policy",
            &[
                "## Supported Versions",
                "## Reporting a Vulnerability",
                "## Response expectations",
                "## Disclosure",
                "## Not in scope",
            ],
        ),
        (
            "architecture",
            &[
                "## Introduction and Goals",
                "## Constraints",
                "## Context and Scope",
                "## Solution Strategy",
                "## Building Block View",
                "## Runtime View",
                "## Deployment View",
                "## Crosscutting Concepts",
                "## Architectural Decisions",
                "## Quality Requirements",
                "## Risks and Technical Debt",
                "## Glossary",
            ],
        ),
        (
            "migration-guide",
            &[
                "## Overview",
                "## Feature differences",
                "## Migration paths",
                "## Prerequisites and readiness checklist",
                "## Migration steps",
                "## Timeline",
                "## Rollback",
                "## Post-migration tasks",
                "## Support",
            ],
        ),
        ("faq", &["## Review"]),
        (
            "vulnerability-advisory",
            &[
                "## Summary",
                "## Impact",
                "## Affected versions",
                "## Patched versions",
                "## Workarounds",
                "## Timeline",
                "## Credits",
                "## References",
            ],
        ),
        (
            "decision-log",
            &["## Decisions", "## How this index is maintained"],
        ),
        (
            "tutorial",
            &["## Audience and prerequisites", "## Steps", "## End state"],
        ),
        (
            "onboarding",
            &[
                "## Organizational setup",
                "## Technical setup",
                "## Social onboarding",
                "## First 30 days",
            ],
        ),
        // Variants.
        (
            "readme-internal",
            &[
                "## Quick Start",
                "## Prerequisites",
                "## Installation",
                "## Usage / Core features",
                "## Architecture",
                "## Docs",
                "## Common operations",
                "## On-call",
                "## Known gotchas",
            ],
        ),
        (
            "readme-library",
            &[
                "## Install",
                "## Quick start",
                "## Features",
                "## API",
                "## Configuration",
            ],
        ),
        (
            "readme-cli",
            &[
                "## Installation",
                "## Quick start",
                "## Commands",
                "## Flags & options",
                "## Configuration",
                "## Examples",
                "## Shell completion",
                "## Exit codes",
                "## Supported platforms",
            ],
        ),
        (
            "readme-service",
            &[
                "## Quick Start",
                "## Endpoints",
                "## Authentication",
                "## Rate limits",
                "## Errors",
                "## Deployment",
                "## Operations",
                "## On-call",
            ],
        ),
        (
            "readme-monorepo",
            &[
                "## Layout",
                "## Workspace",
                "## Common commands",
                "## Adding a package",
                "## Dependency rules",
                "## Package index",
            ],
        ),
        (
            "plan-sprint",
            &[
                "## Sprint goal",
                "## Commitments",
                "## Breakdown and capacity",
                "## Definition of Done",
                "## Tracking",
            ],
        ),
        (
            "plan-release",
            &[
                "## Release scope",
                "## Milestones",
                "## Forecast",
                "## Feature freeze",
                "## Risks and dependencies",
            ],
        ),
        (
            "postmortem-lite",
            &[
                "## Key information",
                "## Summary",
                "## Timeline",
                "## Action items",
                "## Lessons learned",
            ],
        ),
        (
            "incident-report",
            &[
                "## Summary",
                "## Current status",
                "## Timeline",
                "## Open actions",
                "## Communications log",
            ],
        ),
    ];
    for (name, anchors) in cases {
        let source = template::resolve_template(&vault, name).unwrap();
        let rendered = template::render(&source, &ctx).unwrap();
        for anchor in *anchors {
            assert!(
                rendered.contains(anchor),
                "{name}: missing section {anchor:?} in:\n{rendered}"
            );
        }
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn new_type_templates_render_title_and_created_date() {
    let dir = temp_dir("new-types-ctx");
    let vault = bare_vault(&dir);
    let ctx = template::ctx_for("Adopt Rust", "NASK-0001", "2026-08-03T10:00:00Z");
    for name in [
        "changelog",
        "contributing-guide",
        "code-of-conduct",
        "security-policy",
        "architecture",
        "migration-guide",
        "faq",
        "vulnerability-advisory",
        "decision-log",
        "tutorial",
        "onboarding",
        "incident-report",
        "readme-internal",
        "readme-library",
        "readme-cli",
        "readme-service",
        "readme-monorepo",
        "plan-sprint",
        "plan-release",
        "postmortem-lite",
    ] {
        let source = template::resolve_template(&vault, name).unwrap();
        let rendered = template::render(&source, &ctx).unwrap();
        assert!(
            rendered.contains("Adopt Rust"),
            "{name}: {{ title }} must render: {rendered}"
        );
        assert!(
            rendered.contains("2026-08-03"),
            "{name}: {{ created_date }} must render: {rendered}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn enriched_format_templates_render_researched_sections() {
    let dir = temp_dir("format-enrich");
    let vault = bare_vault(&dir);
    let ctx = template::ctx_for("T", "NASK-0001", "2026-08-03T00:00:00Z");
    let cases: &[(&str, &[&str])] = &[
        // adr: Risks split from Consequences (uncertain future harms vs
        // incurred costs).
        ("adr", &["#### Risks"]),
        // api-reference: optional protocol-behavior sections.
        (
            "api-reference",
            &[
                "## Pagination",
                "## Rate limits",
                "## Idempotency",
                "## Versioning policy",
                "## Webhooks",
            ],
        ),
        // design-doc: privacy cross-cutting concern + size guidance.
        ("design-doc", &["#### Privacy", "mini design doc"]),
    ];
    for (name, anchors) in cases {
        let source = template::resolve_template(&vault, name).unwrap();
        let rendered = template::render(&source, &ctx).unwrap();
        for anchor in *anchors {
            assert!(
                rendered.contains(anchor),
                "{name}: missing content {anchor:?} in:\n{rendered}"
            );
        }
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn docs_templates_have_real_frontmatter_keys_not_comments() {
    let dir = temp_dir("docs-keys");
    let vault = bare_vault(&dir);
    // Template -> keys that must be REAL frontmatter fields (not
    // commented-out as `# key:` lines).
    let expected: &[(&str, &[&str])] = &[
        ("adr", &["consulted", "informed", "category"]),
        ("design-doc", &["links"]),
        ("prd", &["tracking"]),
        ("readme", &["badges"]),
    ];
    for (name, keys) in expected {
        let source = template::resolve_template(&vault, name).unwrap();
        let (fm_source, _) = template::split_frontmatter(&source)
            .expect("split should parse")
            .expect("bundled docs templates must carry frontmatter");
        for line in fm_source.lines() {
            assert!(
                !line.trim_start().starts_with('#'),
                "{name}: commented-out frontmatter line {line:?} must become a real key"
            );
        }
        let ctx = template::ctx_for("T", "NASK-0001", "2026-08-03T00:00:00Z");
        let rendered_fm = template::render(fm_source, &ctx).unwrap();
        let fm: Mapping = serde_yaml::from_str(&rendered_fm).unwrap();
        for key in *keys {
            assert!(
                fm.contains_key(Value::String(key.to_string())),
                "{name} frontmatter must carry real key {key}: {rendered_fm}"
            );
        }
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn bundled_templates_have_no_third_party_tool_names() {
    // Word-boundary match: the banned names must not match inside
    // identifiers like `end`, so compare token-by-token rather than a raw
    // substring. The names are spelled with escapes so this test file
    // itself stays clean for the shipped-content grep.
    let banned = [
        "n\u{64}",
        "docs-\u{77}riting",
        "ripg\u{72}ep",
        "git-\u{69}ssue",
        "git-\u{62}ug",
        "pa\u{69}vot",
        "bea\u{64}s",
    ];
    for (registry, name, source) in template::BUILTIN_TEMPLATES
        .iter()
        .map(|(name, source)| ("doc", *name, *source))
        .chain(
            template::BUILTIN_ISSUE_TEMPLATES
                .iter()
                .map(|(name, source)| ("issue", *name, *source)),
        )
    {
        for token in source.split(|c: char| !c.is_alphanumeric()) {
            assert!(
                !banned.contains(&token),
                "{registry} template {name} names third-party tool {token:?}"
            );
        }
    }
}

// ── design-doc variants + AI-era convention types ──

#[test]
fn builtin_library_includes_expected_types() {
    let names: Vec<&str> = BUILTIN_TEMPLATES.iter().map(|(name, _)| *name).collect();
    for required in [
        // Design-doc platform variants.
        "design-doc-web-app",
        "design-doc-mobile-app",
        "design-doc-desktop-app",
        "design-doc-universal-app",
        // AI-era convention types.
        "spec-spec-kit",
        "spec-openspec",
        "design",
        "agents",
    ] {
        assert!(
            names.contains(&required),
            "missing built-in template {required}: {names:?}"
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end template scenario: layout walk plus render assertions read as one checklist"
)]
fn templates_render_researched_sections() {
    let dir = temp_dir("variants");
    let vault = bare_vault(&dir);
    let ctx = template::ctx_for("T", "NASK-0001", "2026-08-03T00:00:00Z");
    let cases: &[(&str, &[&str])] = &[
        // design-doc-web-app: base design-doc + web-specific sections.
        (
            "design-doc-web-app",
            &[
                "## Browser compatibility",
                "## Responsive design strategy",
                "## Client-side vs server-side rendering",
                "## CDN and edge caching",
                "## SEO considerations",
                "## Bundle size and performance budget",
                "## Accessibility (WCAG target)",
                "## Cookie and session management",
            ],
        ),
        // design-doc-mobile-app: base design-doc + mobile-specific sections.
        (
            "design-doc-mobile-app",
            &[
                "## Platform decision",
                "## Minimum OS versions",
                "## Device capabilities",
                "## Offline behavior",
                "## Push notifications",
                "## App store compliance",
                "## Permissions model",
                "## Screen support (size, orientation)",
                "## Accessibility (Dynamic Type, screen readers)",
                "## Battery and data usage",
            ],
        ),
        // design-doc-desktop-app: base design-doc + desktop-specific sections.
        (
            "design-doc-desktop-app",
            &[
                "## Target OS matrix",
                "## Installation and packaging",
                "## Auto-update mechanism",
                "## Process architecture",
                "## IPC communication",
                "## Native dependencies",
                "## Window management",
                "## System tray / menu bar",
                "## File system access",
                "## Offline-first strategy",
                "## Hardware acceleration",
            ],
        ),
        // design-doc-universal-app: base design-doc + universal/cross-platform sections.
        (
            "design-doc-universal-app",
            &[
                "## Platform matrix",
                "## Shared vs platform-specific code",
                "## Adaptive layout strategy",
                "## Platform-conditional API decisions",
                "## UI adaptation strategy",
                "## Shared business logic boundaries",
                "## Testing matrix",
                "## Build and CI pipeline",
            ],
        ),
        // spec-spec-kit: GitHub Spec Kit format.
        (
            "spec-spec-kit",
            &[
                "## Context",
                "## User stories",
                "**As a**",
                "**Acceptance criteria**",
                "## Non-functional requirements",
                "## Out of scope",
                "## Dependencies",
                "## Open questions",
            ],
        ),
        // spec-openspec: OpenSpec delta-spec format.
        (
            "spec-openspec",
            &[
                "## Context",
                "## Requirements",
                "**The system SHALL**",
                "**GIVEN**",
                "**WHEN**",
                "**THEN**",
                "## Delta (for change proposals)",
                "#### ADDED",
                "#### MODIFIED",
                "#### REMOVED",
                "## Non-functional requirements",
                "## Out of scope",
                "## Dependencies",
                "## Open questions",
            ],
        ),
        // design: Google DESIGN.md visual-design-system spec.
        (
            "design",
            &[
                "## Overview",
                "## Colors",
                "## Typography",
                "## Layout",
                "## Elevation and depth",
                "## Shapes",
                "## Components",
                "## Do's and Don'ts",
            ],
        ),
        // agents: AGENTS.md Linux Foundation standard.
        (
            "agents",
            &[
                "## Project overview",
                "## Build and test commands",
                "## Code conventions",
                "## Gotchas and edge cases",
                "## External dependencies",
                "## Don'ts",
                "## Related files",
            ],
        ),
    ];
    for (name, anchors) in cases {
        let source = template::resolve_template(&vault, name).unwrap();
        let rendered = template::render(&source, &ctx).unwrap();
        for anchor in *anchors {
            assert!(
                rendered.contains(anchor),
                "{name}: missing section {anchor:?} in:\n{rendered}"
            );
        }
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn templates_carry_template_source_and_version() {
    let dir = temp_dir("source-and-version");
    let vault = bare_vault(&dir);
    let ctx = template::ctx_for("T", "NASK-0001", "2026-08-03T00:00:00Z");
    for name in [
        "design-doc-web-app",
        "design-doc-mobile-app",
        "design-doc-desktop-app",
        "design-doc-universal-app",
        "spec-spec-kit",
        "spec-openspec",
        "design",
        "agents",
    ] {
        let source = template::resolve_template(&vault, name).unwrap();
        let (fm_source, _body) = template::split_frontmatter(&source)
            .expect("split should parse")
            .unwrap_or_else(|| panic!("{name}: template must carry frontmatter"));
        let rendered_fm = template::render(fm_source, &ctx).unwrap();
        let fm: Mapping = serde_yaml::from_str(&rendered_fm)
            .unwrap_or_else(|e| panic!("{name}: frontmatter must parse as YAML: {e}"));
        // Every template in this set carries template_source + template_version.
        let source_val = fm
            .get(Value::String("template_source".into()))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{name}: missing template_source"));
        assert!(
            !source_val.is_empty(),
            "{name}: template_source must be non-empty"
        );
        let version_val = fm
            .get(Value::String("template_version".into()))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{name}: missing template_version"));
        assert!(
            !version_val.is_empty(),
            "{name}: template_version must be non-empty"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn design_template_has_google_design_md_token_fields() {
    let dir = temp_dir("design-token-fields");
    let vault = bare_vault(&dir);
    let source = template::resolve_template(&vault, "design").unwrap();
    let (fm_source, _body) = template::split_frontmatter(&source)
        .expect("split should parse")
        .expect("design template must carry frontmatter");
    let ctx = template::ctx_for("T", "NASK-0001", "2026-08-03T00:00:00Z");
    let rendered_fm = template::render(fm_source, &ctx).unwrap();
    let fm: Mapping = serde_yaml::from_str(&rendered_fm).unwrap();
    // Google DESIGN.md token fields — the manifest declares these in the
    // schema alongside the nask mandatory fields.
    for token_field in ["colors", "typography", "spacing", "rounded"] {
        assert!(
            fm.contains_key(Value::String(token_field.into())),
            "design template frontmatter must carry Google DESIGN.md token field {token_field}: {rendered_fm}"
        );
    }
    // Colors is a mapping with the Google spec's sub-keys.
    let colors = fm
        .get(Value::String("colors".into()))
        .and_then(Value::as_mapping)
        .expect("colors must be a mapping");
    for color_key in [
        "primary",
        "secondary",
        "accent",
        "background",
        "surface",
        "error",
    ] {
        assert!(
            colors.contains_key(Value::String(color_key.into())),
            "colors mapping must contain {color_key}: {colors:?}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn templates_use_nask_frontmatter_placeholders() {
    let dir = temp_dir("frontmatter-placeholders");
    let vault = bare_vault(&dir);
    let ctx = template::ctx_for("My Feature Spec", "NASK-0001", "2026-08-03T00:00:00Z");
    for name in [
        "design-doc-web-app",
        "design-doc-mobile-app",
        "design-doc-desktop-app",
        "design-doc-universal-app",
        "spec-spec-kit",
        "spec-openspec",
        "design",
        "agents",
    ] {
        let source = template::resolve_template(&vault, name).unwrap();
        let rendered = template::render(&source, &ctx).unwrap();
        assert!(
            rendered.contains("My Feature Spec"),
            "{name}: {{ title }} must render"
        );
        assert!(
            rendered.contains("2026-08-03"),
            "{name}: {{ created_date }} must render"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn templates_live_in_per_type_subdirs() {
    let root = templates_root();
    let new_dirs: &[(&str, &str)] = &[
        ("spec-spec-kit", "spec-spec-kit.md"),
        ("spec-openspec", "spec-openspec.md"),
        ("design", "design.md"),
        ("agents", "agents.md"),
    ];
    for (type_dir, file) in new_dirs {
        assert!(
            root.join("docs").join(type_dir).join(file).is_file(),
            "built-in template missing: resources/templates/docs/{type_dir}/{file}"
        );
    }
    let variants: &[(&str, &str)] = &[
        ("design-doc", "design-doc-web-app.md"),
        ("design-doc", "design-doc-mobile-app.md"),
        ("design-doc", "design-doc-desktop-app.md"),
        ("design-doc", "design-doc-universal-app.md"),
    ];
    for (type_dir, file) in variants {
        assert!(
            root.join("docs").join(type_dir).join(file).is_file(),
            "template variant missing: resources/templates/docs/{type_dir}/{file}"
        );
    }
}

// ---------------------------------------------------------------------------
// template lint-clean sweep
// ---------------------------------------------------------------------------

/// The register doc types: their paths are read by the consuming tool, so a
/// path-less create under the docs tree carries the placement warning by
/// design; the template's content is still judged clean by every other rule.
const REGISTER_DOC_TYPES: &[&str] = &[
    "agents",
    "changelog",
    "code-of-conduct",
    "contributing-guide",
    "security-policy",
    "vulnerability-advisory",
];

#[test]
fn every_template_type_creates_a_lint_clean_doc() {
    // A doc created from ANY bundled doc template must lint clean in an
    // otherwise empty vault — no template may ship a live placeholder
    // that cannot resolve (wikilinks, issue refs, paths). A template
    // shipping an uncommented `[[glossary]]` fails WIKILINK whenever the
    // vault has no glossary doc. One shared scratch vault keeps the sweep
    // cheap, and the doc under test is removed after its lint so every
    // type is judged in isolation — no earlier template's doc can
    // accidentally satisfy a later one's wikilink.
    let dir = temp_dir("lint-sweep");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let schema = nask_core::schema::builtin_schema();
    let rules = lint::vault_markdown_rules(&vault);
    let mut swept = 0usize;
    for (name, _) in BUILTIN_TEMPLATES {
        // The title must not equal any static template heading (e.g.
        // `decision` would duplicate the decision template's own
        // `## Decision`), and must slug to a unique path per type.
        let title = format!("{name} sweep");
        let doc = doc::create_doc_with(&vault, name, &title, None, None)
            .unwrap_or_else(|error| panic!("create from template `{name}`: {error}"));
        let (graph, machine, layout, issues, trashed, links) =
            lint::lint_context(&vault).expect("lint context");
        let input = lint::LintInput {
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
            blocks_mode: lint::BlockParserMode::Heuristic,
        };
        let report = lint::lint_file(&input, &doc.path).expect("lint doc");
        if REGISTER_DOC_TYPES.contains(name) {
            let unexpected: Vec<&lint::Finding> = report
                .findings
                .iter()
                .filter(|finding| finding.rule != "PLACEMENT")
                .collect();
            assert!(
                unexpected.is_empty(),
                "template `{name}` must create a lint-clean doc apart from the register-type \
                 placement warning: {unexpected:?}"
            );
            assert!(
                report
                    .findings
                    .iter()
                    .all(|finding| finding.severity == lint::Severity::Warning),
                "the register-type placement finding is a warning: {:?}",
                report.findings
            );
            assert_eq!(
                report.failing_blocks(),
                0,
                "template `{name}` must have only passing blocks: {:?}",
                report.blocks
            );
        } else {
            assert!(
                report.is_clean(),
                "template `{name}` must create a lint-clean doc in an empty vault: {:?}",
                report.findings
            );
        }
        // Remove the doc before the next type: the shared vault must
        // stay empty so each template is judged against no other docs.
        fs::remove_file(&doc.path).unwrap();
        swept += 1;
    }
    assert_eq!(
        swept,
        schema.doc_types.len(),
        "sweep must cover every declared doc type (got {swept}, schema has {})",
        schema.doc_types.len()
    );
    // Issue-side sweep: the body-only issue templates must
    // also render lint-clean under the default markdown rule set. Issue
    // frontmatter is writer-generated, so the template contract is
    // exactly the rendered body — linting it standalone is the same
    // judgement the doc sweep makes. This is the gate that keeps the
    // issue templates rule-clean now that MD001/MD034/MD040/MD071 and
    // friends run in the default set (the prek hook excludes
    // `resources/` from `rumdl check`).
    //
    // The rendered body gets one trailing newline appended — the issue
    // writer's contract (`render_issue` embeds `body.trim()` followed by
    // `\n\n## History`). minijinja strips the template's trailing
    // newline (`keep_trailing_newline` defaults to false), so a bare
    // render ends without one and would trip MD047 for every template.
    let mut swept_issues = 0usize;
    for (name, _) in BUILTIN_ISSUE_TEMPLATES {
        let ctx = template::ctx_for(
            &format!("{name} sweep"),
            "NASK-0001",
            "2026-08-03T00:00:00Z",
        );
        let source = template::resolve_issue_template(&vault, name).unwrap();
        let rendered = format!("{}\n", template::render(&source, &ctx).unwrap());
        let findings = lint::lint_markdown(&rendered, &rules);
        assert!(
            findings.is_empty(),
            "issue template `{name}` must render a lint-clean body under the default \
             markdown rule set: {findings:?}\n---\n{rendered}"
        );
        swept_issues += 1;
    }
    assert_eq!(
        swept_issues,
        BUILTIN_ISSUE_TEMPLATES.len(),
        "sweep must cover every registered issue template (got {swept_issues})"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// disabled_templates
// ---------------------------------------------------------------------------

/// Overwrite the vault's nask.yaml, appending the given block after the
/// minimal version/prefix header.
fn write_nask_yaml(dir: &std::path::Path, extra: &str) {
    fs::write(
        dir.join(".nask/nask.yaml"),
        format!("version: \"1\"\nprefix: NASK\n{extra}"),
    )
    .unwrap();
}

#[test]
fn disabled_template_hides_builtin() {
    // A disabled built-in template is gone — resolution
    // is NotFound and `doc create` fails loudly.
    let dir = temp_dir("disabled");
    let vault = Vault::init(&dir, "NASK").unwrap();
    write_nask_yaml(&dir, "disabled_templates:\n  - adr\n");

    match template::resolve_template(&vault, "adr") {
        Err(TemplateError::NotFound { name, valid }) => {
            assert_eq!(name, "adr");
            assert!(
                !valid.split(", ").any(|name| name == "adr"),
                "disabled template must be excluded from the valid list: {valid}"
            );
            assert_eq!(
                valid,
                expected_valid_list(
                    template::builtin_doc_template_names()
                        .into_iter()
                        .filter(|name| *name != "adr")
                        .map(str::to_string)
                )
            );
        }
        other => panic!("expected NotFound for disabled template, got {other:?}"),
    }
    // doc create with the disabled type fails with the template error.
    let err = doc::create_doc_with(&vault, "adr", "ADR X", None, None).expect_err("create");
    assert!(err.to_string().contains("template not found: adr"), "{err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn non_disabled_templates_still_available() {
    // Only the listed templates are filtered.
    let dir = temp_dir("disabled-partial");
    let vault = Vault::init(&dir, "NASK").unwrap();
    write_nask_yaml(&dir, "disabled_templates:\n  - adr\n  - decision-log\n");

    assert!(
        template::resolve_template(&vault, "doc").is_ok(),
        "doc must stay"
    );
    assert!(
        template::resolve_template(&vault, "glossary").is_ok(),
        "glossary must stay"
    );
    assert!(
        template::resolve_template(&vault, "decision").is_ok(),
        "decision must stay"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn disabled_issue_template_hidden_from_issue_create() {
    // The filter applies to the issue-template registry
    // too (`nask issue create --template <name>`).
    let dir = temp_dir("disabled-issue");
    let vault = Vault::init(&dir, "NASK").unwrap();
    write_nask_yaml(&dir, "disabled_templates:\n  - task\n");

    match template::resolve_issue_template(&vault, "task") {
        Err(TemplateError::NotFound { name, .. }) => assert_eq!(name, "task"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert!(
        template::resolve_issue_template(&vault, "epic").is_ok(),
        "epic must stay"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn user_shadow_wins_over_disabled_builtin() {
    // A user template is a separate, user-owned template —
    // a disabled built-in does not hide the shadow.
    let dir = temp_dir("disabled-shadow");
    let vault = Vault::init(&dir, "NASK").unwrap();
    write_nask_yaml(&dir, "disabled_templates:\n  - adr\n");
    fs::create_dir_all(dir.join(".nask/templates/docs/adr")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/adr/adr.md"),
        "Custom ADR body\n",
    )
    .unwrap();

    assert_eq!(
        template::resolve_template(&vault, "adr").unwrap(),
        "Custom ADR body\n"
    );
    // The built-in source is gone even when the shadow exists — a
    // resolution never falls through to the disabled built-in.
    assert!(
        !template::resolve_template(&vault, "adr")
            .unwrap()
            .contains("## Context"),
        "shadow must win, not fall through to the disabled built-in"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn unknown_template_in_disabled_templates_errors_loudly() {
    // Unknown names in disabled_templates are loud
    // errors (the tools: config convention — a typo must never silently
    // no-op).
    let dir = temp_dir("disabled-unknown");
    let vault = Vault::init(&dir, "NASK").unwrap();
    write_nask_yaml(&dir, "disabled_templates:\n  - nope\n");

    let err = template::resolve_template(&vault, "doc").expect_err("unknown name");
    let msg = err.to_string();
    assert!(msg.contains("nope"), "{msg}");
    assert!(msg.contains("valid"), "{msg}");
    // The same config also breaks the issue registry.
    let err = template::resolve_issue_template(&vault, "task").expect_err("unknown name");
    assert!(err.to_string().contains("nope"), "{err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn disabled_templates_malformed_errors() {
    // A non-list value and non-string entries error loudly
    // (the config strictness convention).
    let dir = temp_dir("disabled-malformed");
    let vault = Vault::init(&dir, "NASK").unwrap();

    write_nask_yaml(&dir, "disabled_templates: adr\n");
    let err = template::resolve_template(&vault, "doc").expect_err("non-list");
    assert!(
        err.to_string()
            .contains("disabled_templates must be a list"),
        "{err}"
    );

    write_nask_yaml(&dir, "disabled_templates:\n  - 12\n");
    let err = template::resolve_template(&vault, "doc").expect_err("non-string");
    assert!(err.to_string().contains("entries must be strings"), "{err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn disabled_templates_missing_key_means_all_enabled() {
    // Absent `disabled_templates:` = the registry is
    // unfiltered (the "missing = enabled" default).
    let dir = temp_dir("disabled-absent");
    let vault = Vault::init(&dir, "NASK").unwrap();
    write_nask_yaml(&dir, "");
    assert!(
        template::resolve_template(&vault, "adr").is_ok(),
        "absent key must keep every built-in enabled"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Template-name validation
// ---------------------------------------------------------------------------

#[test]
fn template_resolvers_reject_path_forms_before_reading_files() {
    let base = nask_core::test_support::scratch_dir(format!(
        "nask-template-traversal-{}",
        std::process::id()
    ));
    let vault = Vault::init(&base.join("vault"), "NASK").unwrap();
    let outside = nask_core::test_support::scratch_dir(format!(
        "nask-template-outside-{}",
        std::process::id()
    ));
    fs::write(outside.join("secret.md"), "SECRET-MARKER\n").unwrap();
    fs::write(base.join("probe.md"), "TRAVERSAL-MARKER\n").unwrap();

    let absolute = outside.join("secret");
    let absolute = absolute.to_str().unwrap();
    let invalid = [
        absolute.to_string(),
        "../../../../probe".to_string(),
        "..".to_string(),
        ".".to_string(),
        "a/b".to_string(),
        "a\\b".to_string(),
        "C:secret".to_string(),
        "nul\0name".to_string(),
        String::new(),
    ];

    for name in &invalid {
        match template::resolve_template(&vault, name) {
            Err(TemplateError::InvalidName { name: rejected }) => assert_eq!(&rejected, name),
            other => panic!("resolve_template must reject {name:?} as invalid, got {other:?}"),
        }
        match template::resolve_issue_template(&vault, name) {
            Err(TemplateError::InvalidName { name: rejected }) => assert_eq!(&rejected, name),
            other => {
                panic!("resolve_issue_template must reject {name:?} as invalid, got {other:?}")
            }
        }
    }
    fs::remove_dir_all(&vault.root).ok();
    fs::remove_dir_all(&outside).ok();
    fs::remove_dir_all(&base).ok();
}

#[test]
fn read_resource_uri_rejects_invalid_template_names() {
    let dir = temp_dir("resource-traversal");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let outside = nask_core::test_support::scratch_dir(format!(
        "nask-resource-outside-{}",
        std::process::id()
    ));
    fs::write(outside.join("secret.md"), "SECRET-MARKER\n").unwrap();
    let absolute = outside.join("secret");
    let absolute = absolute.to_str().unwrap();
    let mut uris = Vec::new();
    for side in ["docs", "issues"] {
        uris.extend([
            format!("nask://template/{side}/{absolute}"),
            format!("nask://template/{side}/.."),
            format!("nask://template/{side}/."),
            format!("nask://template/{side}/a/b"),
            format!("nask://template/{side}/a\\b"),
            format!("nask://template/{side}/C:secret"),
            format!("nask://template/{side}/nul\0name"),
        ]);
    }
    for uri in &uris {
        match nask_core::resources::read_resource_uri(&vault, uri) {
            Err(nask_core::resources::ResourceReadError::Unknown { valid, .. }) => {
                assert!(valid.contains("nask://template/docs/{name}"), "{valid}");
                assert!(valid.contains("nask://template/issues/{name}"), "{valid}");
            }
            other => panic!("{uri:?} must be rejected as an unknown resource, got {other:?}"),
        }
    }
    fs::remove_dir_all(&dir).ok();
    fs::remove_dir_all(&outside).ok();
}

#[test]
fn validate_template_name_enforces_single_normal_segment() {
    for invalid in [
        "",
        ".",
        "..",
        "/tmp/escape",
        "a/b",
        "a\\b",
        "C:\\drive",
        "C:name",
        "a\0b",
    ] {
        let err = template::validate_template_name(invalid).expect_err(invalid);
        match &err {
            TemplateError::InvalidName { name } => assert_eq!(name, invalid),
            other => panic!("expected InvalidName for {invalid:?}, got {other:?}"),
        }
        assert!(err.to_string().contains("invalid template name"), "{err}");
    }
    for valid in ["task", "v1.2", "a..b", ".hidden"] {
        template::validate_template_name(valid).expect(valid);
    }
}

#[test]
fn template_path_builders_reject_invalid_names_and_accept_dotted() {
    let dir = temp_dir("path-builder");
    let vault = Vault::init(&dir, "NASK").unwrap();
    for invalid in ["", ".", "..", "/abs", "a/b", "a\\b", "C:name", "a\0b"] {
        for result in [
            template::user_doc_template_path(&vault, invalid),
            template::user_issue_template_path(&vault, invalid),
        ] {
            match result {
                Err(TemplateError::InvalidName { name }) => assert_eq!(name, invalid),
                other => panic!("expected InvalidName for {invalid:?}, got {other:?}"),
            }
        }
    }
    assert_eq!(
        template::user_doc_template_path(&vault, "v1.2").unwrap(),
        vault.root.join(".nask/templates/docs/v1.2/v1.2.md")
    );
    assert_eq!(
        template::user_issue_template_path(&vault, "v1.2").unwrap(),
        vault.root.join(".nask/templates/issues/v1.2.md")
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn dotted_template_names_resolve_from_both_registries() {
    let dir = temp_dir("dotted-names");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/v1.2")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/v1.2/v1.2.md"),
        "DOTTED-DOC-TEMPLATE\n",
    )
    .unwrap();
    fs::write(
        dir.join(".nask/templates/issues/v1.2.md"),
        "DOTTED-ISSUE-TEMPLATE\n",
    )
    .unwrap();
    assert_eq!(
        template::resolve_template(&vault, "v1.2").unwrap(),
        "DOTTED-DOC-TEMPLATE\n"
    );
    assert_eq!(
        template::resolve_issue_template(&vault, "v1.2").unwrap(),
        "DOTTED-ISSUE-TEMPLATE\n"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn invalid_template_name_is_rejected_before_config_validation() {
    let dir = temp_dir("invalid-before-config");
    let vault = Vault::init(&dir, "NASK").unwrap();
    write_nask_yaml(&dir, "disabled_templates: not-a-list\n");
    for resolver in [
        template::resolve_template as fn(&Vault, &str) -> Result<String, TemplateError>,
        template::resolve_issue_template as fn(&Vault, &str) -> Result<String, TemplateError>,
    ] {
        match resolver(&vault, "../evil") {
            Err(TemplateError::InvalidName { name }) => assert_eq!(name, "../evil"),
            other => panic!("expected InvalidName before config validation, got {other:?}"),
        }
    }
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn invalid_named_user_templates_are_skipped_and_warned() {
    let dir = temp_dir("invalid-template-names");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/a:b")).unwrap();
    fs::write(dir.join(".nask/templates/docs/a:b/a:b.md"), "INVALID-DOC\n").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/a\\b")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/a\\b/a\\b.md"),
        "INVALID-DOC-BACKSLASH\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/issues")).unwrap();
    fs::write(dir.join(".nask/templates/issues/c:d.md"), "INVALID-ISSUE\n").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/doc")).unwrap();
    fs::write(dir.join(".nask/templates/docs/doc/doc.md"), "VALID\n").unwrap();

    let docs = nask_core::resources::template_resource_names(&vault, template::TemplateSide::Docs)
        .unwrap();
    assert!(
        !docs.iter().any(|name| name == "a:b" || name == "a\\b"),
        "invalid doc names must be skipped: {docs:?}"
    );
    assert!(docs.contains(&"doc".to_string()), "{docs:?}");
    let issues =
        nask_core::resources::template_resource_names(&vault, template::TemplateSide::Issues)
            .unwrap();
    assert!(
        !issues.iter().any(|name| name == "c:d"),
        "invalid issue names must be skipped: {issues:?}"
    );

    let listing = nask_core::resources::resource_listing(&vault).unwrap();
    for uri in [
        "nask://template/docs/a:b",
        "nask://template/docs/a\\b",
        "nask://template/issues/c:d",
    ] {
        assert!(
            !listing.iter().any(|entry| entry.uri == uri),
            "{uri} must not be listed"
        );
        let error = nask_core::resources::read_resource_uri(&vault, uri)
            .expect_err("invalid template name is rejected");
        assert!(
            matches!(
                &error,
                nask_core::resources::ResourceReadError::Unknown { .. }
            ),
            "{uri}: {error:?}"
        );
    }

    let schema = doc::load_schema(&vault).unwrap();
    let findings = template::template_pairing_findings(&vault, &schema).unwrap();
    let messages: Vec<String> = findings
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    for needle in [
        ".nask/templates/docs/a:b",
        ".nask/templates/docs/a\\b",
        ".nask/templates/issues/c:d",
    ] {
        assert!(
            messages.iter().any(|message| {
                message.contains(needle)
                    && message.contains("cannot be addressed as a resource")
                    && message.contains("rename")
            }),
            "missing invalid-name warning for {needle}: {messages:?}"
        );
    }
    assert!(
        !messages.iter().any(|message| message.contains("`doc`")),
        "a valid shadow must stay clean: {messages:?}"
    );
    fs::remove_dir_all(&dir).ok();
}
