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

/// Render one subtree the way the live binary renders `nask <path> --help`
/// at the pinned 100-column width.
fn render_help(path: &[&str]) -> String {
    let mut node = nask::cli_command().term_width(100);
    let mut bin_name = String::from("nask");
    for segment in path {
        // Build this level lazily as the parser does before descending, so
        // command width and settings propagate without pre-expanding the
        // auto `help` subcommand tree the way `Command::build()` does.
        let _ = node.render_help();
        node = node
            .find_subcommand_mut(*segment)
            .unwrap_or_else(|| panic!("subtree {segment:?} must exist in the clap tree"))
            .clone();
        write!(bin_name, " {segment}").expect("write to String cannot fail");
        node = node.bin_name(bin_name.clone());
    }
    let short_help = node.render_help();
    let has_long_help = node
        .get_arguments()
        .find(|arg| arg.get_id() == "help")
        .is_some_and(|arg| arg.get_long_help().is_some());
    if has_long_help {
        node.render_long_help().to_string()
    } else {
        short_help.to_string()
    }
}

fn compose(label: &str, paths: &[&[&str]]) -> String {
    let mut out = String::new();
    writeln!(out, "# Frozen porcelain grammars — {label}").expect("write to String cannot fail");
    out.push_str(
        "# Rendered live clap --help selection (long help when present, short help otherwise);\n",
    );
    out.push_str("# regenerate ONLY deliberately with\n");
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
    normalize_help(&out)
}

/// Strip trailing whitespace per line and collapse the EOF to exactly one
/// newline — the hook-clean shape every golden section is stored in.
fn normalize_help(text: &str) -> String {
    let trimmed: String = text
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    trimmed.trim_end().to_string() + "\n"
}

/// One `nask <path>` section body, normalised the way the golden stores it.
fn golden_section(golden: &str, path: &[&str]) -> String {
    let header = format!("===== nask {} =====", path.join(" "));
    let mut found = false;
    let mut body = String::new();
    for line in golden.lines() {
        if found {
            if line.starts_with("===== nask ") && line.ends_with(" =====") {
                break;
            }
            body.push_str(line);
            body.push('\n');
        } else if line == header {
            found = true;
        }
    }
    assert!(
        found,
        "golden must carry a section for `nask {}`",
        path.join(" ")
    );
    normalize_help(&body)
}

#[test]
fn folded_family_grammars_stay_frozen() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOTS_DIR);

    let goldens = [
        ("frontmatter family", SLICE1_GOLDEN, SLICE1_PATHS),
        ("link family", SLICE2_GOLDEN, SLICE2_PATHS),
        ("block-elements families", SLICE3_GOLDEN, SLICE3_PATHS),
        ("relationships families", SLICE4_GOLDEN, SLICE4_PATHS),
        ("root and restructured commands", ROOT_GOLDEN, ROOT_PATHS),
        ("vault umbrella family", VAULT_GOLDEN, VAULT_PATHS),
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
/// Parity is 23 MCP tools / 20 exact pairs / 113 CLI leaves
/// (`parity.rs` is the single source: `PARITY` = 20, `MCP_ONLY` =
/// [`comments`, `list`, `elements`], the rest CLI-only porcelain/host leaves) —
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
    assert_eq!(nask_api::parity::MCP_ONLY, ["comments", "list", "elements"]);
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

/// The golden sections must match what the built binary prints for
/// `nask <path> --help` — the live parsing and help-selection path, not
/// the test renderer.
#[test]
fn live_help_matches_every_frozen_path() {
    const GOLDENS: [(&str, &str, &[&[&str]]); 6] = [
        ("frontmatter family", SLICE1_GOLDEN, SLICE1_PATHS),
        ("link family", SLICE2_GOLDEN, SLICE2_PATHS),
        ("block-elements families", SLICE3_GOLDEN, SLICE3_PATHS),
        ("relationships families", SLICE4_GOLDEN, SLICE4_PATHS),
        ("root and restructured commands", ROOT_GOLDEN, ROOT_PATHS),
        ("vault umbrella family", VAULT_GOLDEN, VAULT_PATHS),
    ];
    // Regeneration rewrites the goldens while tests run in parallel; the
    // parity check runs on the regenerated files in the clean re-run.
    if std::env::var(REGEN_ENV).is_ok_and(|v| v == "1") {
        return;
    }
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOTS_DIR);
    let mut seen = std::collections::BTreeSet::new();

    for (label, golden_file, paths) in GOLDENS {
        let golden = std::fs::read_to_string(dir.join(golden_file))
            .unwrap_or_else(|error| panic!("read {golden_file}: {error}"));
        for path in paths {
            let key = path.join(" ");
            if !seen.insert(key.clone()) {
                continue;
            }
            let expected = golden_section(&golden, path);
            let output = std::process::Command::new(env!("CARGO_BIN_EXE_nask"))
                .current_dir(std::env::temp_dir())
                .env_remove("NASK_VAULT")
                .env_remove("COLUMNS")
                .env_remove("LINES")
                .args(*path)
                .arg("--help")
                .output()
                .unwrap_or_else(|error| panic!("spawn nask {key} --help: {error}"));
            assert!(
                output.status.success(),
                "`nask {key} --help` failed ({label}): {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let live = normalize_help(&String::from_utf8_lossy(&output.stdout));
            assert_eq!(
                expected, live,
                "live `nask {key} --help` diverged from {golden_file} ({label})"
            );
        }
    }
    assert_eq!(seen.len(), 103, "every unique frozen path is compared");
}
