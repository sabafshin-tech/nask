// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Porcelain grammar snapshots: freeze the folded families' CLI help
//! surfaces.
//!
//! Contract: the MCP side folds the frontmatter/category and
//! link/wikilink mutation tools into the unified `edit` element-op
//! union, but the human porcelain verbs (`nask doc frontmatter ...`,
//! `nask doc category ...`, `nask doc link ...`, `nask doc wikilink
//! ...`) keep their EXACT grammars — they desugar through the same core
//! seam. This test freezes every affected subtree's clap-rendered help
//! into golden files; ANY wording/arg drift fails loudly and must be a
//! deliberate review artifact (regenerate in the SAME PR).
//!
//! Determinism: rendering runs against `nask::cli_command()` (the
//! shared clap tree) with wrapping pinned via `max_term_width`,
//! colors off, and no terminal probing in this configuration —
//! byte-stable across machines and CI.
//!
//! Regeneration (deliberate):
//!
//! ```sh
//! UPDATE_SNAPSHOTS=1 cargo test -p nask --test cli_help_snapshot
//! ```
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fmt::Write as _;
use std::path::PathBuf;

/// Golden directory relative to the crate manifest.
const SNAPSHOTS_DIR: &str = "tests/help_snapshots";
/// Regeneration env var (house convention mirrors `UPDATE_SNAPSHOTS`).
const REGEN_ENV: &str = "UPDATE_SNAPSHOTS";

/// Golden file + subtrees frozen for the folded frontmatter/category
/// families' parent groups plus each leaf verb whose tool counterpart
/// died.
const SLICE1_GOLDEN: &str = "frontmatter_family_grammar.txt";
const SLICE1_PATHS: &[&[&str]] = &[
    &["doc", "frontmatter"],
    &["doc", "frontmatter", "get"],
    &["doc", "frontmatter", "set"],
    &["doc", "frontmatter", "set-json"],
    &["doc", "frontmatter", "remove"],
    &["doc", "frontmatter", "list"],
    &["doc", "category"],
    &["doc", "category", "get"],
    &["doc", "category", "set"],
    // The surviving general mutation surface both fronts route through.
    &["edit"],
];

/// Golden file + subtrees frozen for the folded link/wikilink family's
/// parent groups plus each leaf verb whose tool
/// counterpart died (the read `list` verbs stay dedicated and freeze
/// too — their indexes address the folded ops).
const SLICE2_GOLDEN: &str = "link_family_grammar.txt";
const SLICE2_PATHS: &[&[&str]] = &[
    &["doc", "link"],
    &["doc", "link", "add"],
    &["doc", "link", "edit"],
    &["doc", "link", "remove"],
    &["doc", "link", "list"],
    &["doc", "wikilink"],
    &["doc", "wikilink", "add"],
    &["doc", "wikilink", "edit"],
    &["doc", "wikilink", "remove"],
    &["doc", "wikilink", "list"],
];

/// Golden file + subtrees frozen for the folded block-elements
/// families (sections, tables, items, callouts, code blocks, details).
/// The read verbs (`section read`, `table rows`, `codeblock list`,
/// `details list`) stay dedicated tools and freeze too — the folded
/// ops' indices and paths address what they return.
const SLICE3_GOLDEN: &str = "block_family_grammar.txt";
const SLICE3_PATHS: &[&[&str]] = &[
    &["doc", "section"],
    &["doc", "section", "read"],
    &["doc", "section", "add"],
    &["doc", "section", "move"],
    &["doc", "section", "delete"],
    &["doc", "table"],
    &["doc", "table", "rows"],
    &["doc", "table", "insert-row"],
    &["doc", "table", "insert-column"],
    &["doc", "item"],
    &["doc", "item", "add"],
    &["doc", "callout"],
    &["doc", "callout", "add"],
    &["doc", "codeblock"],
    &["doc", "codeblock", "list"],
    &["doc", "codeblock", "add"],
    &["doc", "codeblock", "edit"],
    &["doc", "codeblock", "remove"],
    &["doc", "details"],
    &["doc", "details", "list"],
    &["doc", "details", "add"],
    &["doc", "details", "edit"],
    &["doc", "details", "remove"],
];

/// Golden file + subtrees frozen for the folded relationships
/// families (related, supersedes, deps, comments — doc AND issue
/// sides).
/// The read verbs (`related list`, `supersedes list`, `deps list`,
/// `comment list`)
/// stay dedicated tools and freeze too — the folded ops address the
/// threads they return.
const SLICE4_GOLDEN: &str = "relationships_family_grammar.txt";
const SLICE4_PATHS: &[&[&str]] = &[
    &["doc", "related"],
    &["doc", "related", "add"],
    &["doc", "related", "remove"],
    &["doc", "related", "list"],
    &["doc", "supersedes"],
    &["doc", "supersedes", "add"],
    &["doc", "supersedes", "remove"],
    &["doc", "supersedes", "list"],
    &["doc", "comment"],
    &["doc", "comment", "add"],
    &["doc", "comment", "list"],
    &["issue", "related"],
    &["issue", "related", "add"],
    &["issue", "related", "remove"],
    &["issue", "related", "list"],
    &["issue", "supersedes"],
    &["issue", "supersedes", "add"],
    &["issue", "supersedes", "remove"],
    &["issue", "supersedes", "list"],
    &["issue", "deps"],
    &["issue", "deps", "add"],
    &["issue", "deps", "remove"],
    &["issue", "deps", "list"],
    &["issue", "comment"],
    &["issue", "comment", "add"],
    &["issue", "comment", "list"],
];

/// Golden file + subtrees: the root help page plus every command whose
/// `about`/`long_about` restructured text is frozen (`wrap_help`
/// columnar layout, blank-line `about`/`long_about` discipline, no
/// id/dev-plan leaks in user-facing help, exit-code map documentation).
/// The root is `&[]` (empty path =
/// `nask --help`).
const ROOT_GOLDEN: &str = "root_help.txt";
const ROOT_PATHS: &[&[&str]] = &[
    &[],
    &["init"],
    &["vault"],
    &["read"],
    &["edit"],
    &["search"],
    &["config"],
    &["config", "list"],
    &["config", "set"],
    &["config", "schema"],
    &["resource"],
    &["doc"],
    &["doc", "read"],
    &["doc", "line"],
    &["doc", "import"],
    &["doc", "rename"],
    &["issue"],
    &["issue", "read"],
    &["issue", "update"],
    &["issue", "subtask", "set"],
];

/// Golden file + subtrees for the `vault` umbrella family — the group
/// card and every leaf under it (info, overview, index status/rebuild,
/// lint, fmt, validate, doctor, doctor fix), plus the archive subtree
/// (hydrate, list, inspect, verify).
const VAULT_GOLDEN: &str = "vault_family_grammar.txt";
const VAULT_PATHS: &[&[&str]] = &[
    &["vault"],
    &["vault", "info"],
    &["vault", "overview"],
    &["vault", "index"],
    &["vault", "index", "status"],
    &["vault", "index", "rebuild"],
    &["vault", "archive"],
    &["vault", "archive", "hydrate"],
    &["vault", "archive", "list"],
    &["vault", "archive", "inspect"],
    &["vault", "archive", "verify"],
    &["vault", "lint"],
    &["vault", "fmt"],
    &["vault", "validate"],
    &["vault", "doctor"],
    &["vault", "doctor", "fix"],
];

/// Render the long help of one subtree into deterministic text.
fn render_help(path: &[&str]) -> String {
    let mut command = nask::cli_command();
    // Pin wrapping so terminal size can never leak into the golden.
    command = command.max_term_width(100);
    command.build();
    let mut node = command.clone();
    for segment in path {
        node = node
            .find_subcommand_mut(*segment)
            .unwrap_or_else(|| panic!("subtree {segment:?} must exist in the clap tree"))
            .clone();
    }
    node.build();
    node.render_long_help().to_string()
}

fn compose(label: &str, paths: &[&[&str]]) -> String {
    let mut out = String::new();
    writeln!(out, "# Frozen porcelain grammars — NASK-bjdr {label}")
        .expect("write to String cannot fail");
    out.push_str("# Rendered clap long help; regenerate ONLY deliberately with\n");
    out.push_str("# UPDATE_SNAPSHOTS=1 cargo test -p nask --test cli_help_snapshot\n\n");
    for path in paths {
        writeln!(out, "===== nask {} =====", path.join(" ")).expect("write to String cannot fail");
        out.push_str(&render_help(path));
        out.push('\n');
    }
    // Normalize exactly the way the repo's prek hooks would rewrite the
    // golden on commit (`trailing-whitespace` + `end-of-file-fixer`):
    // without this, the committed golden can never match the raw render
    // — a fresh checkout fails its own snapshot. Clap emits indented
    // blank lines inside
    // wrapped arg help plus one final blank line; both are render
    // noise, not grammar.
    let trimmed: String = out
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    trimmed.trim_end().to_string() + "\n"
}

#[test]
fn folded_family_grammars_stay_frozen() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOTS_DIR);

    let goldens = [
        ("slice 1 (frontmatter family)", SLICE1_GOLDEN, SLICE1_PATHS),
        ("slice 2 (link family)", SLICE2_GOLDEN, SLICE2_PATHS),
        (
            "slice 3 (block-elements families)",
            SLICE3_GOLDEN,
            SLICE3_PATHS,
        ),
        (
            "slice 4 (relationships families)",
            SLICE4_GOLDEN,
            SLICE4_PATHS,
        ),
        (
            "root + restructured commands (NASK-6tha)",
            ROOT_GOLDEN,
            ROOT_PATHS,
        ),
        (
            "vault umbrella family (B3, NASK-2hmtjn)",
            VAULT_GOLDEN,
            VAULT_PATHS,
        ),
    ];
    for (label, golden_file, paths) in goldens {
        let golden_path = dir.join(golden_file);
        let live = compose(label, paths);

        if std::env::var(REGEN_ENV).is_ok_and(|v| v == "1") {
            std::fs::create_dir_all(&dir).expect("create snapshots dir");
            std::fs::write(&golden_path, &live).expect("write grammar golden");
            println!("{REGEN_ENV}=1: wrote {}", golden_path.display());
        }

        let expected = std::fs::read_to_string(&golden_path).unwrap_or_else(|error| {
            panic!(
                "grammar golden {} unreadable ({error}) — capture with \
                 {REGEN_ENV}=1 cargo test -p nask --test cli_help_snapshot",
                golden_path.display()
            )
        });
        assert_eq!(
            expected, live,
            "porcelain grammar drift — the folded family's CLI help changed ({label}).\n\
             Byte-stability is an acceptance criterion: restore the grammar or \
             regenerate deliberately ({REGEN_ENV}=1) and review the diff like code."
        );
    }
}

/// `nask mcp`'s help states what the command does — the serving shape —
/// and carries no packaging story: nothing about siblings, second or
/// single binaries, install routes, or where the server is composed.
#[test]
fn mcp_help_states_the_serving_shape_without_packaging_narrative() {
    let help = render_help(&["mcp"]);
    let unwrapped = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        unwrapped.contains("Run the MCP server"),
        "the mcp help must state what the command does:\n{help}"
    );
    assert!(
        unwrapped.contains("stdio") && unwrapped.contains("streamable HTTP"),
        "the mcp help must name both transports:\n{help}"
    );
    for phrase in [
        "nask-mcp",
        "sibling",
        "second binary",
        "single binary",
        "ships inside",
        "in this process",
        "install",
        "alongside",
    ] {
        assert!(
            !unwrapped.contains(phrase),
            "the mcp help must carry no packaging narrative ({phrase:?}):\n{help}"
        );
    }
}

/// The README quick start must document one install route and the
/// `nask mcp` invocation — never a binary pair. The route must exist at
/// HEAD (`cargo install --path crates/nask-cli`) and must not claim a
/// release carrier that does not ship yet.
#[test]
#[ignore = "the README is not yet populated; re-enable when its Quick start lands"]
fn readme_quick_start_documents_the_single_binary() {
    let readme = std::fs::read_to_string(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../README.md"),
    )
    .expect("workspace README must be readable");
    assert!(
        !readme.contains("cargo install --path crates/nask-mcp"),
        "the README must document a single install, not a binary pair"
    );
    let quick_start = readme
        .split("## Quick start")
        .nth(1)
        .expect("README must carry a Quick start section")
        .split("\n## ")
        .next()
        .expect("quick start body");
    assert!(
        !quick_start.contains("nask-mcp"),
        "the Quick start must not document a nask-mcp requirement:\n{quick_start}"
    );
    // The working route at HEAD is the single crate's per-crate install —
    // the README names the one invocation.
    assert!(
        quick_start.contains("cargo install --path crates/nask-cli"),
        "the Quick start must name the working install invocation:\n{quick_start}"
    );
    // And it must not promise a release carrier that does not exist yet.
    assert!(
        !quick_start.contains("release archive"),
        "the Quick start must not claim a release carrier that does not exist at HEAD:\n{quick_start}"
    );
}

/// The root help's parity claim must state the direction that holds.
/// Parity is 23 MCP tools / 21 exact pairs / 105 CLI leaves
/// (`parity.rs` is the single source: `PARITY` = 21, `MCP_ONLY` =
/// [`list`, `list_elements`], the rest CLI-only porcelain/host leaves) —
/// "Every command has a matching MCP tool" overstates the pair mapping.
#[test]
fn root_help_parity_claim_states_the_direction_that_holds() {
    let help = render_help(&[]);
    // Clap wraps at the pinned width, so compare on the unwrapped view.
    let unwrapped = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !unwrapped.contains("Every command has a matching MCP tool"),
        "the root help must not claim every CLI command has an MCP tool:\n{help}"
    );
    assert!(
        unwrapped.contains("Every MCP tool has a CLI counterpart"),
        "the root help names the direction that holds:\n{help}"
    );
    // The live parity tables stay the single source of truth the claim
    // rides on: exact pairs + the documented MCP-only folds equal the
    // registry-walk surface (asserted structurally in `mcp_test.rs`),
    // and the CLI tree is exactly the mapped leaves plus CLI-only
    // porcelain/host leaves.
    assert_eq!(
        nask::command_tree().len(),
        nask_api::parity::PARITY.len() + nask_api::parity::CLI_ONLY.len(),
        "the CLI leaf count must equal PARITY + CLI_ONLY"
    );
    assert_eq!(
        nask_api::parity::MCP_ONLY,
        ["comments", "list", "list_elements"]
    );
}

/// The first page (`nask --help`) carries user-facing verbs only. The
/// top-level `query` DSL parse/explain debugger command is absent; its
/// output lives on the `--explain` flag of `search` / `doc query` /
/// `issue query`. No dev-talk on page 1.
#[test]
fn root_help_first_page_is_user_facing_only() {
    // The clap tree carries no top-level `query` command.
    assert!(
        !nask::command_tree()
            .iter()
            .any(|path| { path.first().map(String::as_str) == Some("query") }),
        "the top-level query command must be removed from the CLI tree"
    );
    let help = render_help(&[]);
    // No `query` command row on the rendered first page.
    assert!(
        !help
            .lines()
            .any(|line| line.trim_start().starts_with("query ")),
        "first page must not list a query command:\n{help}"
    );
    // No developer/debug surface phrasing on the first page.
    for fragment in [
        "for debugging",
        "Parse and explain",
        "no search, no index required",
        "debugger",
        "debug",
    ] {
        assert!(
            !help.contains(fragment),
            "first page leaks dev-surface text {fragment:?}:\n{help}"
        );
    }
}
