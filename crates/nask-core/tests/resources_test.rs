// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Bundled resource layout tests: every content-like string
//! ships under `resources/`; the embedded consts resolve to those files
//! and parse as the data they claim to be.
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

use nask_core::archive::ArchiveConfig;
use nask_core::resources;
use nask_core::workflow::{DEFAULT_CONFIG_YAML, TypeMachine};

/// The bundled resource root for the core crate.
fn resources_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources")
}

fn read_relative(path: &str) -> String {
    fs::read_to_string(resources_root().join(path)).expect(path)
}

/// The repository root (`crates/nask-core` → `../..`).
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

/// One wiki-tree source page (or generated mirror).
fn wiki_page(path: &str) -> String {
    fs::read_to_string(repo_root().join("wiki").join(path))
        .unwrap_or_else(|error| panic!("wiki/{path}: {error}"))
}

/// The served bytes of one registry page — the bytes every read channel
/// returns.
fn served_page(uri: &str) -> String {
    let page = nask_core::guide::page_by_uri(uri).unwrap_or_else(|| panic!("{uri} is registered"));
    match &page.source {
        nask_core::guide::PageSource::Authored { body, .. } => (*body).to_string(),
        nask_core::guide::PageSource::Runtime { bytes } => {
            nask_core::guide::render_resource_page(page.wiki_path, &bytes.render())
                .unwrap_or_else(|error| panic!("{uri}: {error}"))
        }
    }
}

#[test]
fn guides_prompts_schema_and_gitignore_load_from_resource_files() {
    for (embedded, path) in [
        (resources::VAULT_GUIDE, "guides/vault-guide.md"),
        (resources::PROMPT_VAULT_GUIDE, "prompts/vault-guide.md"),
        (resources::PROMPT_NEW_ADR, "prompts/new_adr.md"),
        (resources::PROMPT_TRIAGE_ISSUE, "prompts/triage_issue.md"),
        (resources::PROMPT_CREATE_ISSUE, "prompts/create_issue.md"),
        (resources::PROMPT_FILE_FINDING, "prompts/file_finding.md"),
        (resources::PROMPT_PLAN_WORK, "prompts/plan_work.md"),
        (resources::PROMPT_REVIEW_ISSUE, "prompts/review_issue.md"),
        (resources::PROMPT_LINK_RECORDS, "prompts/link_records.md"),
        (resources::PROMPT_REPAIR_VAULT, "prompts/repair_vault.md"),
        (resources::PROMPT_SEARCH_VAULT, "prompts/search_vault.md"),
        (resources::PROMPT_IMPORT_DOCS, "prompts/import_docs.md"),
        (resources::DEFAULT_SCHEMA_YAML, "schemas/default.yaml"),
        (
            resources::ARCHIVE_GITIGNORE_SECTION,
            "misc/archive-gitignore.txt",
        ),
        (
            resources::VAULT_GITIGNORE_SECTION,
            "misc/vault-gitignore.txt",
        ),
        (
            resources::SCOPED_NASK_GITIGNORE,
            "misc/scoped-nask-gitignore.txt",
        ),
        (
            resources::SCOPED_DOCS_GITIGNORE,
            "misc/scoped-docs-gitignore.txt",
        ),
        (
            resources::SCOPED_ISSUES_GITIGNORE,
            "misc/scoped-issues-gitignore.txt",
        ),
    ] {
        let on_disk = read_relative(path);
        assert!(!on_disk.trim().is_empty(), "{path} must not be empty");
        assert_eq!(embedded, on_disk, "embedded const must load {path}");
    }
}

#[test]
fn default_config_fragment_parses_as_types_and_archive_config() {
    // The built-in default fragment: a vault without a `types:` key
    // behaves as if it were present, and `nask init --write-full` writes
    // it. It carries the default type map (flat task/bug/feature, leaf
    // sub-issue, epic rollup) plus the default archive policy.
    let on_disk = read_relative("misc/default-config.yaml");
    assert_eq!(
        DEFAULT_CONFIG_YAML, on_disk,
        "the embedded default config must load misc/default-config.yaml"
    );
    let machine = TypeMachine::load_from_config(DEFAULT_CONFIG_YAML).unwrap();
    assert_eq!(machine.default_type(), "task");
    for flat in ["task", "bug", "feature"] {
        let config = machine.machine_for(flat).expect("default type");
        assert!(!config.leaf, "{flat} must not be leaf");
        assert!(!config.done_when_children_done, "{flat}");
    }
    assert!(
        machine.machine_for("sub-issue").unwrap().leaf,
        "sub-issue is the default leaf type"
    );
    let epic = machine.machine_for("epic").unwrap();
    assert!(epic.done_when_children_done, "epic rolls up from children");
    assert!(!epic.leaf, "epic is the rollup parent");
    let archive = ArchiveConfig::load_from_config(DEFAULT_CONFIG_YAML).unwrap();
    assert_eq!(
        archive.archive_statuses,
        vec![nask_core::issue::IssueStatus::Closed],
        "default archive policy"
    );
}

#[test]
fn default_schema_is_valid_yaml_with_doc_types() {
    let doc: serde_yaml::Mapping = serde_yaml::from_str(resources::DEFAULT_SCHEMA_YAML).unwrap();
    let doc_types = doc
        .get(serde_yaml::Value::String("doc_types".to_string()))
        .expect("doc_types key");
    let types = doc_types.as_mapping().expect("doc_types mapping");
    assert!(types.contains_key(serde_yaml::Value::String("doc".to_string())));
    // The docs-side `issue` type is dropped: the tracker owns issues, so
    // the default schema no longer advertises an issue doc type (issue
    // files validate against a built-in spec).
    assert!(!types.contains_key(serde_yaml::Value::String("issue".to_string())));
}

#[test]
fn prompt_templates_render_with_context() {
    let adr = resources::render_prompt(
        resources::PROMPT_NEW_ADR,
        &[("title", "Choose a protocol"), ("status", "accepted")],
    )
    .unwrap();
    assert!(adr.contains("Choose a protocol"), "{adr}");
    assert!(adr.contains("\"accepted\""), "{adr}");
    assert!(adr.contains("doc_create"), "{adr}");
    // doc_create has no status argument: the prompt names the fields map
    // that overrides the ADR template's proposed default.
    assert!(
        adr.contains("fields {\"status\": \"accepted\"}"),
        "new_adr must tell the caller how the status reaches doc_create: {adr}"
    );

    let triage = resources::render_prompt(
        resources::PROMPT_TRIAGE_ISSUE,
        &[
            ("id", "NASK-0001"),
            ("title", "Broken sync"),
            ("status", "open"),
        ],
    )
    .unwrap();
    assert!(triage.contains("NASK-0001"), "{triage}");
    assert!(triage.contains("Broken sync"), "{triage}");
    assert!(triage.contains("currently open"), "{triage}");
    // The prompt must supply the preflight read and describe what
    // nask://schema actually serves (doc types plus declared issue_fields
    // overrides, not the fixed issue core).
    assert!(
        triage.contains("Read the issue first with the read tool"),
        "triage_issue must name the preflight read: {triage}"
    );
    assert!(
        triage.contains("doc-type manifest and any declared issue_fields: overrides are served"),
        "triage_issue must describe the nask://schema contract: {triage}"
    );
    assert!(
        !triage.contains("issue field contract"),
        "triage_issue must not point nask://schema at the fixed issue core: {triage}"
    );

    let guide = resources::render_prompt(
        resources::PROMPT_VAULT_GUIDE,
        &[("vault_root", "/tmp/vault")],
    )
    .unwrap();
    assert!(guide.contains("/tmp/vault"), "{guide}");
    // The guide advertises the folded `search(scope)` surface and the
    // query-dsl resource, never the folded-away tool pair.
    assert!(guide.contains("search"), "{guide}");
    assert!(guide.contains("nask://reference/query-dsl"), "{guide}");
    assert!(!guide.contains("doc_query"), "{guide}");
    assert!(!guide.contains("issue_query"), "{guide}");
    // The side-scoped template families render as single-brace placeholders.
    assert!(guide.contains("nask://template/docs/{name}"), "{guide}");
    assert!(guide.contains("nask://template/issues/{name}"), "{guide}");
    assert!(!guide.contains("{{name}}"), "{guide}");
    // The prompt is served over MCP: remedy its findings with the MCP
    // tool, not a CLI-only command, and describe rejections precisely.
    assert!(guide.contains("`doctor_fix`"), "{guide}");
    assert!(!guide.contains("nask vault doctor fix"), "{guide}");
    assert!(
        guide.contains("Every tool rejection returns"),
        "vault_guide must describe tool rejections precisely: {guide}"
    );
    assert!(
        !guide.contains("scratch vault"),
        "vault_guide must not carry test-scaffold wording: {guide}"
    );
}

/// Render the three workflow prompts with their fixture values.
fn render_workflow_prompts() -> (String, String, String) {
    let create = resources::render_prompt(
        resources::PROMPT_CREATE_ISSUE,
        &[
            ("title", "Capture the sync gap"),
            ("type", "task"),
            ("issue_types", "bug, epic, feature, sub-issue, task"),
            ("default_type", "task"),
            (
                "project_note",
                "This vault requires project on every issue; pass one of the configured projects: alpha, beta.",
            ),
        ],
    )
    .unwrap();
    let finding = resources::render_prompt(
        resources::PROMPT_FILE_FINDING,
        &[
            ("title", "Stale token accepted"),
            ("issue_types", "bug, epic, feature, sub-issue, task"),
            ("default_type", "task"),
            (
                "project_note",
                "This vault configures no projects; pass project only when the request names one.",
            ),
            ("severity_clause", "Set the severity field to Major."),
        ],
    )
    .unwrap();
    let plan = resources::render_prompt(
        resources::PROMPT_PLAN_WORK,
        &[
            ("id", "TEST-0001"),
            ("title", "Ship the prompt"),
            ("type", "task"),
            ("status", "open"),
            (
                "project_note",
                "This vault configures no projects; pass project only when the request names one.",
            ),
            (
                "parent_clause",
                "Issue TEST-0001 has type task, which can parent children.",
            ),
        ],
    )
    .unwrap();
    (create, finding, plan)
}

#[test]
fn workflow_prompt_templates_render_preflight_contract_and_recovery() {
    let (create, finding, plan) = render_workflow_prompts();
    for fragment in [
        "\"Capture the sync gap\"",
        "with type task",
        "Preflight:",
        "vault_info",
        "nask://schema",
        "bug, epic, feature, sub-issue, task",
        "default type is task",
        "configured projects: alpha, beta",
        "priority, label, and fields",
        "the read entry carries its path",
        "Output contract:",
        "Recovery:",
        "applied:false",
    ] {
        assert!(
            create.contains(fragment),
            "create_issue must carry {fragment:?}: {create}"
        );
    }
    assert!(
        !create.contains("labels, and fields"),
        "create_issue must not name a labels argument: {create}"
    );

    for fragment in [
        "\"Stale token accepted\"",
        "Set the severity field to Major.",
        "configured issue types are bug, epic, feature, sub-issue, task",
        "default type is task",
        "bug issue with the bug template when the vault configures that type and template",
        "Preflight:",
        "read the affected vault document with the read tool",
        "inspect the affected source or configuration file with your own file tools",
        "Output contract:",
        "Recovery:",
        "applied:false",
    ] {
        assert!(
            finding.contains(fragment),
            "file_finding must carry {fragment:?}: {finding}"
        );
    }

    for fragment in [
        "issue TEST-0001 (Ship the prompt), type task, currently open",
        "can parent children",
        "configures no projects",
        "Preflight:",
        "read the issue first with the read tool",
        "List its live children with the list tool",
        "Output contract:",
        "Recovery:",
        "applied:false",
    ] {
        assert!(
            plan.contains(fragment),
            "plan_work must carry {fragment:?}: {plan}"
        );
    }
    assert!(
        !plan.contains("missing or unreadable"),
        "plan_work recovery does not duplicate the handler's not-found recovery: {plan}"
    );
}

#[test]
fn workflow_prompt_preflights_name_the_right_context_sources() {
    let (create, finding, plan) = render_workflow_prompts();
    // vault_info carries the status workflow and issue type map;
    // nask://schema carries declared issue_fields and doc types;
    // nask://guide/issues carries the workflow and type prose. A
    // sentence naming nask://schema must not claim issue types or the
    // workflow.
    for (label, text) in [
        ("create_issue", &create),
        ("file_finding", &finding),
        ("plan_work", &plan),
    ] {
        let schema_sentences: Vec<&str> = text
            .split(". ")
            .filter(|sentence| sentence.contains("nask://schema"))
            .collect();
        assert!(
            !schema_sentences.is_empty(),
            "{label} names nask://schema: {text}"
        );
        for sentence in schema_sentences {
            assert!(
                !sentence.contains("issue type")
                    && !sentence.contains("workflow")
                    && !sentence.contains("status machine"),
                "{label} must not point nask://schema at issue types or workflow: {sentence}"
            );
            assert!(
                sentence.contains("issue_fields") || sentence.contains("doc types"),
                "{label} states what nask://schema carries: {sentence}"
            );
        }
        assert!(
            text.contains("vault_info"),
            "{label} names vault_info for the workflow and type map: {text}"
        );
        assert!(
            text.contains("nask://guide/issues"),
            "{label} names nask://guide/issues for the workflow and type prose: {text}"
        );
    }
}

/// Render the five vault-operation workflow prompts with their fixture values.
fn render_vault_operation_prompts() -> [(&'static str, String); 5] {
    let review = resources::render_prompt(
        resources::PROMPT_REVIEW_ISSUE,
        &[
            ("id", "TEST-0001"),
            ("title", "Ship the review prompt"),
            ("type", "task"),
            ("status", "open"),
        ],
    )
    .unwrap();
    let link = resources::render_prompt(
        resources::PROMPT_LINK_RECORDS,
        &[
            ("source", "TEST-0001"),
            ("source_kind", "issue"),
            ("target", "docs/design-note.md"),
            ("target_kind", "doc"),
            ("relation", "related"),
            (
                "op_clause",
                "Call the edit tool with target TEST-0001 and a related_add operation naming docs/design-note.md through the issue, doc, or uri field that matches its kind, with an optional label; docs gain a ## Related entry and issues gain a history entry.",
            ),
        ],
    )
    .unwrap();
    let repair = resources::render_prompt(
        resources::PROMPT_REPAIR_VAULT,
        &[(
            "scope_clause",
            "Scope: the whole vault across every repair area.",
        )],
    )
    .unwrap();
    let search = resources::render_prompt(
        resources::PROMPT_SEARCH_VAULT,
        &[("query", "type:adr \"decision\""), ("scope", "all")],
    )
    .unwrap();
    let import = resources::render_prompt(
        resources::PROMPT_IMPORT_DOCS,
        &[
            ("path", "docs/foreign-note.md"),
            ("route", "frontmatter"),
            (
                "type_clause",
                "Do not pass doc_type: a docs-tree file takes its type from its own frontmatter when the schema knows that type, and otherwise imports as the schema default type doc.",
            ),
        ],
    )
    .unwrap();
    [
        ("review_issue", review),
        ("link_records", link),
        ("repair_vault", repair),
        ("search_vault", search),
        ("import_docs", import),
    ]
}

#[test]
fn vault_operation_prompt_templates_render_preflight_contract_and_recovery() {
    let prompts = render_vault_operation_prompts();
    let cases: [(&str, &[&str]); 5] = [
        (
            "review_issue",
            &[
                "TEST-0001",
                "Ship the review prompt",
                "type task, currently open",
                "Preflight:",
                "vault_info",
                "nask://schema",
                "nask://guide/validation",
                "Run the validate tool",
                "comments tool with op add",
                "file_finding prompt",
                "Output contract:",
                "Recovery:",
                "applied:false",
            ],
        ),
        (
            "link_records",
            &[
                "Relate the issue TEST-0001 and the doc docs/design-note.md through the related relation.",
                "Preflight:",
                "nask://guide/links",
                "nask://reference/op",
                "vault_info",
                "nask://schema",
                "related_add",
                "precondition_required",
                "Output contract:",
                "Recovery:",
            ],
        ),
        (
            "repair_vault",
            &[
                "Scope: the whole vault across every repair area.",
                "Preflight:",
                "vault_info",
                "nask://schema",
                "nask://guide/validation",
                "validate tool",
                "doctor_fix",
                "dry_run: true",
                "vault_fmt",
                "workflow, gating, layout, slugs, sections, templates, archive, managed, and index",
                "Output contract:",
                "Recovery:",
            ],
        ),
        (
            "search_vault",
            &[
                "Search the vault for type:adr \"decision\" with scope all.",
                "Preflight:",
                "vault_info",
                "nask://reference/query-dsl",
                "nask://guide/search",
                "nask://schema",
                "search tool",
                "list tool",
                "reindex",
                "matches nothing rather than erroring",
                "list tool's doc_type and status filters reject",
                "Output contract:",
                "Recovery:",
            ],
        ),
        (
            "import_docs",
            &[
                "Import the foreign Markdown file docs/foreign-note.md as a nask doc on the frontmatter route.",
                "Preflight:",
                "vault_info",
                "nask://schema",
                "nask://guide/docs",
                "doc_import",
                "dry_run: true",
                "takes its type from its own frontmatter",
                "schema default type doc",
                "Output contract:",
                "Recovery:",
            ],
        ),
    ];
    for (label, fragments) in cases {
        let text = prompts
            .iter()
            .find(|(name, _)| *name == label)
            .map_or("", |(_, text)| text.as_str());
        for fragment in fragments {
            assert!(
                text.contains(fragment),
                "{label} must carry {fragment:?}: {text}"
            );
        }
    }
}

#[test]
fn vault_operation_prompt_preflights_name_the_right_context_sources() {
    for (label, text) in render_vault_operation_prompts() {
        let schema_sentences: Vec<&str> = text
            .split(". ")
            .filter(|sentence| sentence.contains("nask://schema"))
            .collect();
        assert!(
            !schema_sentences.is_empty(),
            "{label} names nask://schema: {text}"
        );
        for sentence in schema_sentences {
            assert!(
                !sentence.contains("issue type")
                    && !sentence.contains("workflow")
                    && !sentence.contains("status machine"),
                "{label} must not point nask://schema at issue types or workflow: {sentence}"
            );
            assert!(
                sentence.contains("issue_fields") || sentence.contains("doc types"),
                "{label} states what nask://schema carries: {sentence}"
            );
        }
        assert!(
            text.contains("vault_info"),
            "{label} names vault_info for the workflow and type map: {text}"
        );
        assert!(
            text.contains("nask://guide/"),
            "{label} names a guide page for the task prose: {text}"
        );
    }
}

#[test]
fn guide_and_prompt_instruct_template_following() {
    // Agents must follow the template structure and preserve every field
    // and section when creating a doc from a template — the MCP tool
    // guides instruct exactly that.
    let guide = resources::VAULT_GUIDE;
    for fragment in [
        "template structure exactly",
        "keep every frontmatter field and body",
    ] {
        assert!(
            guide.contains(fragment),
            "vault-guide must instruct template following: missing {fragment:?}"
        );
    }
    let prompt = resources::PROMPT_VAULT_GUIDE;
    assert!(
        prompt.contains("template structure")
            && prompt.contains("preserve all fields and sections"),
        "vault_guide prompt must instruct template following: {prompt}"
    );
}

#[test]
fn doc_template_families_live_in_consolidated_subdirs() {
    // Consolidated families: the research doc types (research-brief /
    // research-note / experiment-report) share one `research/` subdir
    // and the decision types (decision / decision-brief / decision-log)
    // one `decision/` subdir, with dash naming for the individual
    // templates. No per-type subdir remains for a consolidated family.
    let docs = resources_root().join("templates").join("docs");
    for (family, files) in [
        (
            "research",
            &[
                "research-brief.md",
                "research-note.md",
                "experiment-report.md",
            ][..],
        ),
        (
            "decision",
            &["decision.md", "decision-brief.md", "decision-log.md"][..],
        ),
    ] {
        for file in files {
            assert!(
                docs.join(family).join(file).exists(),
                "missing {family}/{file}"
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
            !docs.join(gone).exists(),
            "per-type subdir {gone}/ must be consolidated away"
        );
    }
}

#[test]
fn the_guide_corpus_lists_details_tools_and_all_conformance_keys() {
    // The MCP-facing guide pages must keep pace with the tool set and
    // the conformance rules (the topic pages split the vault-guide
    // corpus): the issues guide names the unified `elements` read and
    // the `read` surface's view switch, and the conformance config
    // page documents the supersede_*/details_summary/table_separator
    // severity keys. The retired codeblock/details LIST tools are gone
    // (folded into `elements`); the section/table reads are the
    // `read` tool's `section`/`table` views.
    let issues = served_page("nask://guide/issues");
    for tool in ["elements", "view"] {
        assert!(
            issues.contains(tool),
            "the issues guide must list the {tool} tool/view:\n{issues}"
        );
    }
    let conformance = wiki_page("config/conformance.md");
    for key in [
        "supersede_cycle",
        "supersede_orphan",
        "supersede_self",
        "supersede_symmetry",
        "supersede_adr",
        "blocked_cycle",
        "blocked_orphan",
        "blocked_self",
        "details_summary",
        "table_separator",
    ] {
        assert!(
            conformance.contains(key),
            "the conformance page must document the {key} conformance key:\n{conformance}"
        );
    }
}

#[test]
fn vault_guide_never_advertises_retired_mcp_tool_names() {
    // The guide is served at runtime (`nask://guide` plus the server
    // instructions), so advertising a retired MCP tool name makes every
    // follower call a nonexistent tool (method-not-found). The retired
    // families fold into `edit` element ops, `search`'s scope,
    // `elements`'s views, `comments`'s ops, and `read`'s view enum; the
    // guide must present them through the fold successors only.
    //
    // The guard iterates THE one table
    // (`nask_core::tool_filter::RETIRED_TOOL_ROUTES`); the table is the
    // single place retirements land — never a duplicated literal list.
    let guide = resources::VAULT_GUIDE;
    let routes = nask_core::tool_filter::RETIRED_TOOL_ROUTES;
    assert!(
        routes.len() >= 57,
        "the retired-route table lost entries: {routes:?}"
    );
    for (retired, successor) in routes {
        // The guard validates the successor is a LIVE fold successor,
        // not `edit` specifically.
        assert!(
            matches!(
                *successor,
                "edit" | "search" | "elements" | "comments" | "read" | "list" | "issue_update"
            ),
            "every fold routes into a live successor tool: {retired} -> {successor}"
        );
        assert!(
            !guide.contains(retired),
            "vault-guide advertises retired MCP tool {retired:?} \
             — present it as an `edit` element op or a `search` scope instead:\n{guide}"
        );
    }
}

#[test]
fn the_issues_guide_documents_the_close_rules_and_escape_hatch() {
    // An agent reading nask://guide/issues discovers the default simple
    // close rule (in_progress only) AND the opt-in FSM's close wall +
    // deferred escape hatch without hitting a transition error first.
    let guide = served_page("nask://guide/issues");
    for fragment in [
        "close rule",
        "only `in_progress`",
        "done-adjacent",
        "close wall",
        "only `integrate`",
        "may close directly",
        "deferred",
        "not a universal escape",
        "off-sequence and rule-less",
        "enterable from a status whose exit rule",
        "from a rule-less status",
        "transition to `closed`",
        "nask init --workflow fsm",
    ] {
        assert!(
            guide.contains(fragment),
            "the issues guide must document the close rules: missing {fragment:?}\n{guide}"
        );
    }
}

// The system-instruction payloads are task-oriented front doors at the
// recorded budget: main 1,192 chars (budget 1,200), codex-safe 510 chars
// (budget 512, the harness truncation ceiling). Both are single-paragraph
// plain prose, zero tool-inventory enumeration.
#[test]
fn instructions_are_locked_directives_without_enumeration() {
    let main = resources::INSTRUCTIONS.trim();
    let codex = resources::INSTRUCTIONS_CODEX_SAFE.trim();
    // Locked payload sizes (1,192 / 510) inside the recorded budgets
    // (1,200 / 512).
    assert_eq!(main.chars().count(), 1192, "{main}");
    assert_eq!(codex.chars().count(), 510, "{codex}");
    assert_eq!(main.len(), 1192, "main instructions stay ASCII: {main}");
    assert_eq!(
        codex.len(),
        510,
        "codex-safe instructions stay ASCII: {codex}"
    );
    assert!(
        main.chars().count() <= 1_200,
        "main instructions exceed the 1,200-char budget"
    );
    assert!(
        codex.chars().count() <= 512,
        "codex-safe instructions exceed the 512-char truncation budget"
    );
    assert!(
        !main.contains('\n') && !codex.contains('\n'),
        "both instruction variants must be a single paragraph with no embedded newlines"
    );
    assert!(
        !main.contains('`') && !codex.contains('`'),
        "both instruction variants must be plain prose without markdown"
    );

    for fragment in [
        "closes from in_progress only",
        "follow the template exactly",
        "Never hand-edit frontmatter or links",
        "unique substring",
        "call validate",
        "nask://guide",
        "Work in order",
        "Prompts are user-invoked guidance only",
        "call tools directly",
        "refused close names allowed targets",
        "re-read and retry",
        "Token economy",
        "doctor_fix",
    ] {
        assert!(
            main.contains(fragment),
            "instructions must carry {fragment:?}:\n{main}"
        );
    }
    // Mirror of the vault_guide guard: the MCP-served payload names the
    // MCP doctor_fix tool, never the CLI-only command.
    assert!(
        !main.contains("nask vault doctor fix"),
        "instructions must not route MCP clients through the CLI:\n{main}"
    );
    // The codex-safe variant keeps the same front-door coverage in its
    // compressed form.
    for fragment in [
        "closes from in_progress only",
        "follow the template exactly",
        "Never hand-edit frontmatter or links",
        "call validate",
        "Order: orient, find, read, write, validate",
        "Prompts give guidance; tools act",
        "refused close names allowed targets",
        "Stale token: re-read, retry",
        "Read map/slice before full",
        "nask://guide",
    ] {
        assert!(
            codex.contains(fragment),
            "codex-safe instructions must carry {fragment:?}:\n{codex}"
        );
    }

    // Zero enumeration: no tool-name list, no prompt/resource list —
    // the two anti-pattern arms.
    for fragment in ["Tools:", "Resources:", "Prompts:", "tool list"] {
        assert!(
            !main.contains(fragment),
            "instructions must not enumerate: found {fragment:?}:\n{main}"
        );
    }

    // No exact retired MCP tool name may appear (the prefixes as
    // anchors are the ratified shape; an exact retired name would make
    // followers call a nonexistent MCP tool).
    for (retired, _) in nask_core::tool_filter::RETIRED_TOOL_ROUTES {
        assert!(
            !main.contains(retired),
            "instructions advertise retired MCP tool {retired:?}:\n{main}"
        );
    }
    // Family globs (`doc_frontmatter_*`) evade the exact-name check; the
    // folded families must never appear in either payload, even as a
    // prefix.
    for prefix in [
        "doc_frontmatter_",
        "doc_link_",
        "doc_wikilink_",
        "doc_line_",
    ] {
        for (label, payload) in [("main", main), ("codex", codex)] {
            assert!(
                !payload.contains(prefix),
                "{label} instructions advertise the retired family {prefix}*:\n{payload}"
            );
        }
    }
}

#[test]
fn the_validation_guide_documents_lint_blocks_gate() {
    // The validation guide documents the lint.blocks gate in
    // current-state terms: the gate, both modes, and the diagram/math
    // languages it validates — no forward-looking parser-version
    // promises.
    let guide = wiki_page("guide/validation.md");
    for fragment in [
        "lint.blocks",
        "heuristic",
        "strict",
        "mermaid",
        "katex",
        "plantuml",
    ] {
        assert!(
            guide.contains(fragment),
            "the validation guide must document the lint.blocks gate: missing {fragment:?}:\n{guide}"
        );
    }
}

#[test]
fn bundled_resources_are_project_generic() {
    // Everything bundled under `resources/` ships into user
    // vaults (the guide, prompt templates, schema, doc templates,
    // presets), so it is written for users running nask in THEIR OWN
    // projects — no nask-repo-only artifacts: no nask-internal issue
    // ids (`NASK-xxxx`) and no research-note paths that only nask's own
    // repo has (users' vaults cannot have them; dangling references
    // read as broken promises). The `docs/research/<category>/`
    // convention and `<slug>` placeholders are the tool's own generic
    // behavior and stay. (`NASK_ACTOR` is an env var, not an id — the
    // id pattern is `NASK-` + alphanumeric.)
    let files = resource_files(&resources_root());
    assert!(
        files.len() > 10,
        "expected the whole bundled resource tree, got {} files",
        files.len()
    );
    for (path, text) in &files {
        assert!(
            !has_internal_issue_id(text),
            "{path} must not reference nask-internal issue ids:\n{text}"
        );
        for slug in [
            "block-parser-assessment-2026-08-07",
            "design-doc-variants-2026-08-09",
            "issue-scale-storage-2026-08-04",
            "import-performance-2026-08-08",
        ] {
            assert!(
                !text.contains(slug),
                "{path} must not reference the nask-repo research note {slug}"
            );
        }
    }
}

/// All files under `resources/`, as `(path, content)`.
fn resource_files(root: &std::path::Path) -> Vec<(String, String)> {
    fn walk(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
        for entry in fs::read_dir(dir).expect("resource dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                let text = fs::read_to_string(&path).expect("resource file");
                out.push((path.to_string_lossy().to_string(), text));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

/// True when `text` contains a nask-internal issue id (`NASK-` followed
/// by an alphanumeric run, e.g. `NASK-aaaaaa`). Case-sensitive on
/// purpose: prose spells the tool name `Nask`, and `NASK_ACTOR` is an
/// environment variable, not an id.
fn has_internal_issue_id(text: &str) -> bool {
    let mut rest = text;
    while let Some(pos) = rest.find("NASK-") {
        let tail = &rest[pos + "NASK-".len()..];
        if tail
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        {
            return true;
        }
        rest = tail;
    }
    false
}

#[test]
fn op_reference_never_advertises_retired_mcp_tool_names() {
    // The retired-name guard covers the op-reference too: it is served
    // at runtime (`nask://reference/op`), so the same no-retired-names
    // contract applies — it presents the folded families as `{op: ...}`
    // operations only (bare op tags like `related_add` are fine, no
    // `doc_`/`issue_` tool prefix). Iterates THE one table.
    let reference = resources::OP_REFERENCE;
    let routes = nask_core::tool_filter::RETIRED_TOOL_ROUTES;
    assert!(
        routes.len() >= 57,
        "the retired-route table lost entries: {routes:?}"
    );
    for (retired, successor) in routes {
        // `search`, `elements`, `comments`, `read`, `list`, and
        // `issue_update` join `edit` as live fold successors (the query
        // pair folds into search's scope param; the list reads fold into
        // elements's views; the comment reads fold into comments's list
        // op; the read family folds into read's view param; the entity
        // listings fold into list's kind param; the subtask toggle folds
        // into issue_update's subtask op).
        assert!(
            matches!(
                *successor,
                "edit" | "search" | "elements" | "comments" | "read" | "list" | "issue_update"
            ),
            "every fold routes into a live successor tool: {retired} -> {successor}"
        );
        assert!(
            !reference.contains(retired),
            "op-reference must not advertise retired MCP tool name {retired:?} — \
             present the op tag instead"
        );
    }
}

#[test]
fn op_reference_documents_every_element_op_tag() {
    // The resource carries the FULL op reference — every ElementOp kind
    // must be documented by its `op` tag. Tags are extracted from the
    // schemars schema (the same oneOf const discriminators the
    // surface-eval harness extracts), so the guard stays in sync with
    // the union without a duplicate list.
    let schema = serde_json::to_value(schemars::schema_for!(nask_core::element_ops::ElementOp))
        .expect("schema serializes");
    let mut tags = Vec::new();
    collect_op_consts(&schema, &mut tags);
    assert!(
        tags.len() >= 28,
        "expected the full 28-variant union, got {tags:?}"
    );
    for tag in tags {
        assert!(
            resources::OP_REFERENCE.contains(&format!("`{tag}`")),
            "op-reference must document the `{tag}` op"
        );
    }
}

#[test]
fn op_reference_enumerates_the_curated_codeblock_languages() {
    // The curated fence-language list must be discoverable from the
    // served per-op reference, not only from the runtime rejection the
    // caller triggers by failing.
    let reference = resources::OP_REFERENCE;
    for lang in nask_core::codeblock::CODEBLOCK_LANGS {
        assert!(
            reference.contains(&format!("`{lang}`")),
            "op-reference must enumerate the `{lang}` language"
        );
    }
}

/// Collect every `properties.op.const` string in the schema tree.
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

// ---------------------------------------------------------------------------
// The single-source resource read arms — the ONE function both
// frontends (MCP `resources/read` + `resource_get` tool, CLI `nask
// resource get`) compose for every nask:// URI. Byte-exact serving is the
// contract: the same URI returns the same bytes through every channel.
// ---------------------------------------------------------------------------

#[test]
fn read_resource_uri_serves_every_uri_family_from_one_source() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-read-uri-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");

    // Static bundled references serve verbatim: one assertion per
    // page-registry row, so a page can never be omitted from the
    // byte-identity list.
    for page in nask_core::guide::PAGES {
        let (body, caching) = resources::read_resource_uri(&vault, page.uri).expect(page.uri);
        let expected = match &page.source {
            nask_core::guide::PageSource::Authored { body: embedded, .. } => embedded.to_string(),
            nask_core::guide::PageSource::Runtime { bytes } => {
                nask_core::guide::render_resource_page(page.wiki_path, &bytes.render())
                    .unwrap_or_else(|error| panic!("{}: {error}", page.uri))
            }
        };
        assert_eq!(body, expected, "{} must serve its registry bytes", page.uri);
        assert_eq!(
            caching,
            resources::ResourceCaching::Static,
            "{} is a static bundled page",
            page.uri
        );
    }

    // The effective schema is vault-derived YAML.
    let (schema_yaml, schema_caching) =
        resources::read_resource_uri(&vault, "nask://schema").expect("schema");
    assert!(schema_yaml.contains("doc_types:"), "{schema_yaml}");
    assert_eq!(schema_caching, resources::ResourceCaching::VaultDerived);

    // A template renders with an empty context, scoped to its side.
    let (adr, adr_caching) = resources::read_resource_uri(&vault, "nask://template/docs/adr")
        .expect("template/docs/adr");
    assert!(adr.contains("### Context"), "{adr}");
    assert_eq!(adr_caching, resources::ResourceCaching::VaultDerived);
    let (epic, epic_caching) = resources::read_resource_uri(&vault, "nask://template/issues/epic")
        .expect("template/issues/epic");
    assert!(epic.contains("### Definition of Done"), "{epic}");
    assert_eq!(epic_caching, resources::ResourceCaching::VaultDerived);

    // Unknown URIs fail loudly naming the valid families.
    let error = resources::read_resource_uri(&vault, "nask://nope").expect_err("unknown uri");
    let message = error.to_string();
    assert!(message.contains("unknown resource"), "{message}");
    for valid in [
        "nask://guide",
        "nask://schema",
        "nask://template/docs/{name}",
        "nask://template/issues/{name}",
    ] {
        assert!(
            message.contains(valid),
            "the error must name valid URIs: missing {valid}: {message}"
        );
    }
    // The retired unqualified family prefix takes the unknown-resource
    // arm, not the empty-name arm.
    let error =
        resources::read_resource_uri(&vault, "nask://template/").expect_err("retired bare family");
    assert!(
        matches!(error, resources::ResourceReadError::Unknown { .. }),
        "{error:?}"
    );
    // An empty template name on a valid side is its own loud error.
    for uri in ["nask://template/docs/", "nask://template/issues/"] {
        let error = resources::read_resource_uri(&vault, uri).expect_err("empty name");
        assert!(
            matches!(error, resources::ResourceReadError::EmptyTemplateName),
            "{uri}: {error:?}"
        );
        assert_eq!(error.to_string(), "empty template name");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resource_caching_class_carries_the_ttl_decision_table() {
    // Caching values, single-sourced: static references cache long and
    // public; vault-derived results cache briefly and privately.
    assert_eq!(resources::ResourceCaching::Static.ttl_ms(), 300_000);
    assert_eq!(resources::ResourceCaching::Static.cache_scope(), "public");
    assert_eq!(resources::ResourceCaching::VaultDerived.ttl_ms(), 60_000);
    assert_eq!(
        resources::ResourceCaching::VaultDerived.cache_scope(),
        "private"
    );
}

#[test]
fn schema_resource_serves_templated_declaration_unresolved_and_round_trips() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-schema-templated-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ndoc_types:\n  probe:\n    fields:\n      title:\n        kind: mandatory\n    sections:\n      - name: \"What {{ title }} is\"\n        kind: required\n",
    )
    .unwrap();
    let (schema_yaml, caching) =
        resources::read_resource_uri(&vault, "nask://schema").expect("schema resource");
    assert!(schema_yaml.contains("What {{ title }} is"), "{schema_yaml}");
    assert_eq!(caching, resources::ResourceCaching::VaultDerived);
    let parsed: nask_core::schema::DocSchema = serde_yaml::from_str(&schema_yaml).unwrap();
    assert_eq!(
        parsed.doc_types["probe"].sections[0].name, "What {{ title }} is",
        "schema surfaces show the unresolved declaration"
    );

    // Template resources still render with the empty context.
    let (readme, readme_caching) =
        resources::read_resource_uri(&vault, "nask://template/docs/readme")
            .expect("template/docs/readme");
    assert!(!readme.is_empty(), "readme template renders");
    assert_eq!(readme_caching, resources::ResourceCaching::VaultDerived);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn readme_resource_serves_the_declared_section_template_and_schema() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-readme-resource-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");

    let (template_text, template_caching) =
        resources::read_resource_uri(&vault, "nask://template/docs/readme")
            .expect("template/docs/readme");
    assert_eq!(template_caching, resources::ResourceCaching::VaultDerived);
    assert!(
        template_text.starts_with("---\n") && template_text.contains("\n# "),
        "readme resource carries frontmatter and an H1 title: {template_text}"
    );
    for heading in [
        "## What ",
        "## Highlights",
        "## Quick start",
        "## Documentation",
        "## Feedback and participation",
        "## Status",
        "## Support",
        "## Licence",
    ] {
        assert!(
            template_text.contains(heading),
            "readme resource missing {heading:?}: {template_text}"
        );
    }
    for old in ["## What this contains", "## Project status", "## Related"] {
        assert!(
            !template_text.contains(old),
            "readme resource still carries {old:?}: {template_text}"
        );
    }
    assert!(
        template_text.contains("required for a nask-managed `readme` document")
            && template_text.contains("`raw` caliber")
            && template_text.contains("managed-path import"),
        "readme resource must state that frontmatter is required and route frontmatter-free READMEs to the raw caliber or managed-path import: {template_text}"
    );
    assert!(
        !template_text.contains("Remove it if you do not need it"),
        "readme resource must not tell authors to remove the frontmatter: {template_text}"
    );

    let (schema_yaml, schema_caching) =
        resources::read_resource_uri(&vault, "nask://schema").expect("schema");
    assert_eq!(schema_caching, resources::ResourceCaching::VaultDerived);
    assert!(
        schema_yaml.contains("What {{ title }} is"),
        "schema surface shows the unresolved declaration: {schema_yaml}"
    );
    assert!(schema_yaml.contains("Licence"), "{schema_yaml}");
    let parsed: nask_core::schema::DocSchema = serde_yaml::from_str(&schema_yaml).unwrap();
    let readme = &parsed.doc_types["readme"];
    let names: Vec<&str> = readme.sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "What {{ title }} is",
            "Highlights",
            "Quick start",
            "Documentation",
            "Feedback and participation",
            "Status",
            "Support",
            "Licence",
        ]
    );
    assert_eq!(
        readme.sections[6].kind,
        nask_core::schema::SectionKind::Optional
    );
    assert_eq!(readme.sections[7].pattern.as_deref(), Some("^Licen[cs]e$"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn decision_log_resource_describes_a_manual_index_with_a_source_of_truth() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-decision-log-resource-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");

    let (template_text, template_caching) =
        resources::read_resource_uri(&vault, "nask://template/docs/decision-log")
            .expect("template/docs/decision-log");
    assert_eq!(template_caching, resources::ResourceCaching::VaultDerived);
    for heading in [
        "## Decisions",
        "## How this index is maintained",
        "## Related",
    ] {
        assert!(
            template_text.contains(heading),
            "decision-log resource missing {heading:?}: {template_text}"
        );
    }
    assert!(
        template_text.contains("Maintain the table by hand"),
        "decision-log resource must state that the index is maintained by hand: {template_text}"
    );
    assert!(
        template_text.contains("nask does not generate or update it"),
        "decision-log resource must not imply tool maintenance: {template_text}"
    );
    assert!(
        template_text.contains("source of truth"),
        "decision-log resource must state the source of truth for the rows: {template_text}"
    );
    for false_promise in [
        "The tool generates",
        "Do not maintain the table by hand",
        "regenerate it whenever records change",
        "How this index is generated",
        "Generated from the",
    ] {
        assert!(
            !template_text.contains(false_promise),
            "decision-log resource must not carry auto-generation promise {false_promise:?}: \
             {template_text}"
        );
    }

    let (schema_yaml, schema_caching) =
        resources::read_resource_uri(&vault, "nask://schema").expect("schema");
    assert_eq!(schema_caching, resources::ResourceCaching::VaultDerived);
    let parsed: nask_core::schema::DocSchema = serde_yaml::from_str(&schema_yaml).unwrap();
    let decision_log = &parsed.doc_types["decision-log"];
    let names: Vec<&str> = decision_log
        .sections
        .iter()
        .map(|section| section.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["Decisions", "How this index is maintained", "Related"]
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn template_resources_are_side_scoped_listed_and_read_back() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-template-resources-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");

    let ctx = nask_core::template::ctx_for("", "", "");
    let doc_source = nask_core::template::resolve_template(&vault, "adr").expect("doc source");
    let doc_expected = nask_core::template::render(&doc_source, &ctx).expect("doc render");
    let (doc_body, doc_caching) =
        resources::read_resource_uri(&vault, "nask://template/docs/adr").expect("docs/adr");
    assert_eq!(
        doc_body, doc_expected,
        "docs/adr renders the doc registry entry"
    );
    assert_eq!(doc_caching, resources::ResourceCaching::VaultDerived);

    let issue_source =
        nask_core::template::resolve_issue_template(&vault, "epic").expect("issue source");
    let issue_expected = nask_core::template::render(&issue_source, &ctx).expect("issue render");
    let (issue_body, issue_caching) =
        resources::read_resource_uri(&vault, "nask://template/issues/epic").expect("issues/epic");
    assert_eq!(
        issue_body, issue_expected,
        "issues/epic renders the issue registry entry"
    );
    assert_eq!(issue_caching, resources::ResourceCaching::VaultDerived);

    let docs = resources::template_resource_names(&vault, nask_core::template::TemplateSide::Docs)
        .expect("doc names");
    let issues =
        resources::template_resource_names(&vault, nask_core::template::TemplateSide::Issues)
            .expect("issue names");
    let mut sorted_docs = docs.clone();
    sorted_docs.sort();
    assert_eq!(docs, sorted_docs, "doc template names sort ascending");
    let mut sorted_issues = issues.clone();
    sorted_issues.sort();
    assert_eq!(issues, sorted_issues, "issue template names sort ascending");

    let listing = resources::resource_listing(&vault).expect("listing");
    let static_entries = 1 + nask_core::guide::PAGES.len();
    assert_eq!(
        listing.len(),
        static_entries + docs.len() + issues.len(),
        "one entry per (side, name)"
    );
    let expected_uris: Vec<String> = docs
        .iter()
        .map(|name| format!("nask://template/docs/{name}"))
        .chain(
            issues
                .iter()
                .map(|name| format!("nask://template/issues/{name}")),
        )
        .collect();
    let template_entries = &listing[static_entries..];
    let actual_uris: Vec<String> = template_entries
        .iter()
        .map(|entry| entry.uri.clone())
        .collect();
    assert_eq!(
        actual_uris, expected_uris,
        "docs sorted, then issues sorted"
    );

    for (entry, name) in template_entries.iter().take(docs.len()).zip(&docs) {
        assert_eq!(entry.uri, format!("nask://template/docs/{name}"));
        assert_eq!(entry.name, format!("Doc template: {name}"));
        assert_eq!(entry.title, entry.name);
        assert_eq!(
            entry.description,
            "A built-in or user doc-side template, rendered with an empty context."
        );
        assert_eq!(entry.mime_type, "text/markdown");
        assert!(entry.audience.is_none(), "{entry:?}");
        assert!(entry.order_key.is_none(), "{entry:?}");
    }
    for (entry, name) in template_entries.iter().skip(docs.len()).zip(&issues) {
        assert_eq!(entry.uri, format!("nask://template/issues/{name}"));
        assert_eq!(entry.name, format!("Issue template: {name}"));
        assert_eq!(entry.title, entry.name);
        assert_eq!(
            entry.description,
            "A built-in or user issue-side template, rendered with an empty context."
        );
        assert_eq!(entry.mime_type, "text/markdown");
        assert!(entry.audience.is_none(), "{entry:?}");
        assert!(entry.order_key.is_none(), "{entry:?}");
    }
    for entry in template_entries {
        let (body, caching) = resources::read_resource_uri(&vault, &entry.uri)
            .unwrap_or_else(|error| panic!("{} must read back: {error}", entry.uri));
        assert!(!body.is_empty(), "{}", entry.uri);
        assert_eq!(caching, resources::ResourceCaching::VaultDerived);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn template_resources_resolve_collisions_by_side() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-template-collision-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");
    fs::create_dir_all(dir.join(".nask/templates/docs/epic")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/epic/epic.md"),
        "USER-DOC-EPIC-SHADOW\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/issues")).unwrap();
    fs::write(
        dir.join(".nask/templates/issues/adr.md"),
        "USER-ISSUE-ADR-SHADOW\n",
    )
    .unwrap();

    let (doc_epic, _) = resources::read_resource_uri(&vault, "nask://template/docs/epic")
        .expect("docs/epic serves the doc shadow");
    assert_eq!(doc_epic, "USER-DOC-EPIC-SHADOW");
    let (issue_epic, _) = resources::read_resource_uri(&vault, "nask://template/issues/epic")
        .expect("issues/epic serves the built-in issue template");
    assert!(
        issue_epic.contains("### Definition of Done"),
        "{issue_epic}"
    );
    assert_ne!(doc_epic, issue_epic);

    let (doc_adr, _) = resources::read_resource_uri(&vault, "nask://template/docs/adr")
        .expect("docs/adr serves the built-in doc template");
    assert!(doc_adr.contains("### Context"), "{doc_adr}");
    let (issue_adr, _) = resources::read_resource_uri(&vault, "nask://template/issues/adr")
        .expect("issues/adr serves the issue shadow");
    assert_eq!(issue_adr, "USER-ISSUE-ADR-SHADOW");

    let listing = resources::resource_listing(&vault).expect("listing");
    for uri in [
        "nask://template/docs/epic",
        "nask://template/issues/epic",
        "nask://template/docs/adr",
        "nask://template/issues/adr",
    ] {
        assert!(
            listing.iter().any(|entry| entry.uri == uri),
            "listing must carry {uri}"
        );
    }
    let epic_entries: Vec<&resources::ResourceEntry> = listing
        .iter()
        .filter(|entry| entry.name.ends_with(": epic"))
        .collect();
    assert_eq!(
        epic_entries.len(),
        2,
        "a colliding name is two resources: {epic_entries:?}"
    );
    assert!(
        epic_entries
            .iter()
            .any(|entry| entry.name == "Doc template: epic")
    );
    assert!(
        epic_entries
            .iter()
            .any(|entry| entry.name == "Issue template: epic")
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn template_resources_are_isolated_by_side_and_errors_are_loud() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-template-isolation-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");

    let error = resources::read_resource_uri(&vault, "nask://template/issues/adr")
        .expect_err("issues/adr has no built-in issue template");
    assert!(
        matches!(&error, resources::ResourceReadError::UnknownTemplate { .. }),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("unknown issues template: adr"),
        "{message}"
    );
    assert!(message.contains("valid issues templates:"), "{message}");
    assert!(
        !message.contains("valid issues templates: adr"),
        "cross-side names must not complete the valid set: {message}"
    );

    let error = resources::read_resource_uri(&vault, "nask://template/docs/task")
        .expect_err("docs/task has no built-in doc template");
    let message = error.to_string();
    assert!(message.contains("unknown docs template: task"), "{message}");
    assert!(message.contains("valid docs templates:"), "{message}");

    for uri in [
        "nask://template/adr",
        "nask://template/",
        "nask://template/docs",
        "nask://template/issues",
        "nask://template/foo/adr",
        "nask://template/docs/a/b",
        "nask://template/issues/a/b",
    ] {
        let error = resources::read_resource_uri(&vault, uri).expect_err("unknown form");
        assert!(
            matches!(&error, resources::ResourceReadError::Unknown { .. }),
            "{uri}: {error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("unknown resource"), "{uri}: {message}");
        for family in [
            "nask://template/docs/{name}",
            "nask://template/issues/{name}",
        ] {
            assert!(
                message.contains(family),
                "{uri}: error must name {family}: {message}"
            );
        }
    }

    for uri in ["nask://template/docs/", "nask://template/issues/"] {
        let error = resources::read_resource_uri(&vault, uri).expect_err("empty side name");
        assert!(
            matches!(error, resources::ResourceReadError::EmptyTemplateName),
            "{uri}: {error:?}"
        );
        assert_eq!(error.to_string(), "empty template name");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn template_resource_names_are_side_aware_about_disabled_and_shadows() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-template-names-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ndisabled_templates:\n  - decision-log\n  - chore\n  - epic\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/adr")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/adr/adr.md"),
        "DOC-SHADOW-ADR\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/epic")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/epic/epic.md"),
        "DOC-SHADOW-EPIC\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/empty")).unwrap();
    fs::write(dir.join(".nask/templates/docs/flat.md"), "FLAT-DOC\n").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/issues")).unwrap();
    fs::write(
        dir.join(".nask/templates/issues/epic.md"),
        "ISSUE-SHADOW-EPIC\n",
    )
    .unwrap();

    let docs = resources::template_resource_names(&vault, nask_core::template::TemplateSide::Docs)
        .expect("doc names");
    let issues =
        resources::template_resource_names(&vault, nask_core::template::TemplateSide::Issues)
            .expect("issue names");
    assert!(
        !docs.contains(&"decision-log".to_string()),
        "disabled doc built-in without a shadow is hidden: {docs:?}"
    );
    assert!(
        docs.contains(&"adr".to_string()),
        "a doc shadow re-adds its disabled built-in name: {docs:?}"
    );
    assert!(
        docs.contains(&"epic".to_string()),
        "a doc shadow adds its name even when the issue built-in is disabled: {docs:?}"
    );
    assert!(
        !docs.contains(&"flat".to_string()),
        "a flat doc file is not listed: {docs:?}"
    );
    assert!(
        !docs.contains(&"empty".to_string()),
        "a doc directory without <name>.md is not listed: {docs:?}"
    );
    assert!(
        !issues.contains(&"chore".to_string()),
        "disabled issue built-in without a shadow is hidden: {issues:?}"
    );
    assert!(
        issues.contains(&"epic".to_string()),
        "an issue shadow re-adds its disabled built-in name: {issues:?}"
    );
    assert!(
        docs.contains(&"epic".to_string()) && issues.contains(&"epic".to_string()),
        "a colliding name is kept on both sides: docs={docs:?} issues={issues:?}"
    );

    let listing = resources::resource_listing(&vault).expect("listing");
    let uris: Vec<&str> = listing.iter().map(|entry| entry.uri.as_str()).collect();
    assert!(!uris.contains(&"nask://template/docs/decision-log"));
    assert!(!uris.contains(&"nask://template/issues/chore"));
    assert!(uris.contains(&"nask://template/docs/adr"));
    assert!(uris.contains(&"nask://template/docs/epic"));
    assert!(uris.contains(&"nask://template/issues/epic"));

    let error = resources::read_resource_uri(&vault, "nask://template/docs/decision-log")
        .expect_err("disabled doc built-in without a shadow fails");
    let message = error.to_string();
    assert!(
        message.contains("unknown docs template: decision-log"),
        "{message}"
    );
    assert!(
        !message.contains("decision-log,") && !message.contains("decision-log\n"),
        "the disabled name must not be offered as valid: {message}"
    );
    let error = resources::read_resource_uri(&vault, "nask://template/issues/chore")
        .expect_err("disabled issue built-in without a shadow fails");
    assert!(
        error.to_string().contains("unknown issues template: chore"),
        "{error}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dotted_template_names_are_side_scoped_resources() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-template-dotted-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");
    fs::create_dir_all(dir.join(".nask/templates/docs/v1.2")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/v1.2/v1.2.md"),
        "DOTTED-DOC-RESOURCE\n",
    )
    .unwrap();

    let (body, _) = resources::read_resource_uri(&vault, "nask://template/docs/v1.2")
        .expect("docs/v1.2 serves the dotted shadow");
    assert_eq!(body, "DOTTED-DOC-RESOURCE");
    let error = resources::read_resource_uri(&vault, "nask://template/issues/v1.2")
        .expect_err("issues/v1.2 has no issue shadow");
    assert!(
        matches!(&error, resources::ResourceReadError::UnknownTemplate { .. }),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("unknown issues template: v1.2"),
        "{error}"
    );
    let listing = resources::resource_listing(&vault).expect("listing");
    assert!(
        listing
            .iter()
            .any(|entry| entry.uri == "nask://template/docs/v1.2")
    );
    assert!(
        !listing
            .iter()
            .any(|entry| entry.uri == "nask://template/issues/v1.2")
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unknown_template_valid_list_reports_none_when_a_side_has_no_templates() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-template-none-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: TEST\ndisabled_templates:\n  - task\n  - bug\n  - feature\n  \
         - sub-issue\n  - epic\n  - chore\n  - qa-review\n  - security-review\n",
    )
    .unwrap();
    let error = resources::read_resource_uri(&vault, "nask://template/issues/nope")
        .expect_err("unknown issue template on an empty side");
    let message = error.to_string();
    assert_eq!(
        message,
        "unknown issues template: nope; valid issues templates: (none)"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resource_listing_template_names_match_the_builtin_registries() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-template-registry-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");
    let mut expected_docs: Vec<String> = nask_core::template::builtin_doc_template_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    expected_docs.sort();
    let mut expected_issues: Vec<String> = nask_core::template::builtin_issue_template_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    expected_issues.sort();
    let docs = resources::template_resource_names(&vault, nask_core::template::TemplateSide::Docs)
        .expect("doc names");
    let issues =
        resources::template_resource_names(&vault, nask_core::template::TemplateSide::Issues)
            .expect("issue names");
    assert_eq!(
        docs, expected_docs,
        "the built-in vault lists exactly the built-in doc template names"
    );
    assert_eq!(
        issues, expected_issues,
        "the built-in vault lists exactly the built-in issue template names"
    );
    let listing = resources::resource_listing(&vault).expect("listing");
    let page_end = 1 + nask_core::guide::PAGES.len();
    let template_entries = &listing[page_end..];
    let listed_docs: Vec<String> = template_entries
        .iter()
        .filter_map(|entry| {
            entry
                .name
                .strip_prefix("Doc template: ")
                .map(str::to_string)
        })
        .collect();
    let listed_issues: Vec<String> = template_entries
        .iter()
        .filter_map(|entry| {
            entry
                .name
                .strip_prefix("Issue template: ")
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        listed_docs, expected_docs,
        "the listing carries exactly the built-in doc template names"
    );
    assert_eq!(
        listed_issues, expected_issues,
        "the listing carries exactly the built-in issue template names"
    );
    assert_eq!(
        template_entries.len(),
        expected_docs.len() + expected_issues.len(),
        "every listing entry after the pages is a template entry"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resource_listing_template_uris_match_the_side_scoped_families() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-template-listing-uri-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");
    let listing = resources::resource_listing(&vault).expect("listing");
    let page_end = 1 + nask_core::guide::PAGES.len();
    let template_entries = &listing[page_end..];

    let mut expected: Vec<(String, String)> = Vec::new();
    for (side_names, side_segment, label) in [
        (
            nask_core::template::builtin_doc_template_names(),
            "docs",
            "Doc template",
        ),
        (
            nask_core::template::builtin_issue_template_names(),
            "issues",
            "Issue template",
        ),
    ] {
        let mut names: Vec<String> = side_names.into_iter().map(ToString::to_string).collect();
        names.sort();
        for name in names {
            expected.push((
                format!("nask://template/{side_segment}/{name}"),
                format!("{label}: {name}"),
            ));
        }
    }

    let actual: Vec<(String, String)> = template_entries
        .iter()
        .map(|entry| (entry.uri.clone(), entry.name.clone()))
        .collect();
    assert_eq!(
        actual, expected,
        "template listing entries must be the built-in registries' side-scoped URI and name pairs, docs sorted then issues sorted"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resource_listing_template_metadata_matches_the_side_scoped_shapes() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-template-listing-meta-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");
    let listing = resources::resource_listing(&vault).expect("listing");
    let page_end = 1 + nask_core::guide::PAGES.len();
    let template_entries = &listing[page_end..];

    let mut checked = 0usize;
    for (side_names, side_segment, label, description) in [
        (
            nask_core::template::builtin_doc_template_names(),
            "docs",
            "Doc template",
            "A built-in or user doc-side template, rendered with an empty context.",
        ),
        (
            nask_core::template::builtin_issue_template_names(),
            "issues",
            "Issue template",
            "A built-in or user issue-side template, rendered with an empty context.",
        ),
    ] {
        for name in side_names {
            let uri = format!("nask://template/{side_segment}/{name}");
            let entry = template_entries
                .iter()
                .find(|entry| entry.uri == uri)
                .unwrap_or_else(|| panic!("{uri} is listed"));
            assert_eq!(
                entry.name,
                format!("{label}: {name}"),
                "{uri} name carries the side label"
            );
            assert_eq!(entry.title, entry.name, "{uri} title equals its name");
            assert_eq!(entry.description, description, "{uri} description");
            assert_eq!(entry.mime_type, "text/markdown", "{uri} mime type");
            assert!(entry.audience.is_none(), "{uri} has no audience");
            assert!(entry.order_key.is_none(), "{uri} has no order key");
            checked += 1;
        }
    }
    assert_eq!(
        template_entries.len(),
        checked,
        "every template listing entry is a built-in template on its side"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resource_listing_page_entries_match_the_page_registry() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-page-listing-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("vault init");
    let listing = resources::resource_listing(&vault).expect("listing");
    assert_eq!(
        listing[0].uri, "nask://schema",
        "the listing leads with the schema entry"
    );
    let page_end = 1 + nask_core::guide::PAGES.len();
    assert!(listing.len() >= page_end);
    let page_entries = &listing[1..page_end];
    for (entry, page) in page_entries.iter().zip(nask_core::guide::PAGES) {
        assert_eq!(entry.uri, page.uri, "listing order follows the registry");
        assert_eq!(
            entry.name, page.title,
            "{} name equals the registry title",
            page.uri
        );
        assert_eq!(
            entry.title, page.title,
            "{} title equals the registry title",
            page.uri
        );
        assert_eq!(
            entry.description, page.description,
            "{} description equals the registry description",
            page.uri
        );
        assert_eq!(entry.mime_type, "text/markdown", "{} mime", page.uri);
        assert_eq!(
            entry.audience,
            Some(page.audience),
            "{} audience equals the registry audience",
            page.uri
        );
        assert_eq!(
            entry.order_key,
            Some(page.priority),
            "{} order key equals the registry priority",
            page.uri
        );
    }
    for entry in &listing[page_end..] {
        assert!(
            entry.uri.starts_with("nask://template/"),
            "entries after the pages are template entries: {}",
            entry.uri
        );
    }
    let _ = fs::remove_dir_all(&dir);
}
