// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Man-page freshness gates: the committed goldens
//! under `crates/nask-cli/tests/man_snapshots/` must byte-equal the
//! render from the CLI's clap tree — with the version field normalised
//! to [`xtask::manpages::GOLDEN_VERSION`], so a release bump leaves them
//! current — and the rendered shapes must stay hook-clean.
//!
//! Runs under `cargo test --workspace` (CI runs it). Regeneration is
//! deliberate and never hand-edited:
//!
//! ```sh
//! cargo xtask manpages
//! ```
//!
//! Beyond byte-equality, the invariants pin what a fresh checkout needs:
//! every page is UTF-8, ends with exactly one newline, and carries no
//! carriage return or trailing whitespace — the commit hooks
//! (`end-of-file-fixer`, `trailing-whitespace`, `mixed-line-ending`) must
//! leave every page untouched, or a fresh checkout would fail its own
//! snapshot.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::collections::BTreeSet;
use std::path::PathBuf;

/// The repository root from this crate's manifest directory.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask has a repository root")
        .to_path_buf()
}

/// Count every command node that renders a man page: the node itself plus
/// its non-hidden, non-help subcommands.
fn command_node_count(command: &clap::Command) -> usize {
    1 + command
        .get_subcommands()
        .filter(|subcommand| !subcommand.is_hide_set() && subcommand.get_name() != "help")
        .map(command_node_count)
        .sum::<usize>()
}

#[test]
fn man_pages_match_the_live_cli_render() {
    if let Err(report) = xtask::manpages::check_outputs(&repo_root()) {
        panic!("{report}");
    }
}

#[test]
fn no_man_page_references_the_help_pseudo_command() {
    let pages = xtask::manpages::outputs();
    let mut tree = nask::cli_command();
    tree.build();
    assert_eq!(
        pages.len(),
        command_node_count(&tree),
        "one page per non-help command node"
    );

    for page in &pages {
        assert!(
            !page.path.ends_with("-help.1"),
            "the auto help subcommand must not get a page: {}",
            page.path
        );
        let text = std::str::from_utf8(&page.bytes)
            .unwrap_or_else(|error| panic!("{} is not UTF-8: {error}", page.path));
        assert!(
            !text.contains("-help(1)"),
            "{} references the auto help subcommand",
            page.path
        );
    }
}

#[test]
fn every_cli_leaf_has_a_page() {
    let pages = xtask::manpages::outputs();
    let files: BTreeSet<&str> = pages.iter().map(|page| page.path.as_str()).collect();
    for path in nask::command_tree() {
        let expected = format!("{}/nask-{}.1", xtask::manpages::OUTPUT_DIR, path.join("-"));
        assert!(
            files.contains(expected.as_str()),
            "no page for `nask {}` (expected {expected})",
            path.join(" ")
        );
    }
    let root_page = format!("{}/nask.1", xtask::manpages::OUTPUT_DIR);
    assert!(
        files.contains(root_page.as_str()),
        "no root page (expected {root_page})"
    );
}

/// Every page-bearing command node must carry the workspace version:
/// `nask --version` prints it, and the man render's `VERSION` section is
/// built from it. The goldens normalise the value to
/// [`xtask::manpages::GOLDEN_VERSION`], so the tree's version wiring is
/// asserted here instead of through a page diff.
#[test]
fn every_cli_node_carries_the_workspace_version() {
    fn walk(command: &clap::Command, label: &str) {
        assert_eq!(
            command.get_version(),
            Some(env!("CARGO_PKG_VERSION")),
            "`{label}` must carry the workspace version"
        );
        for subcommand in command.get_subcommands() {
            if subcommand.is_hide_set() || subcommand.get_name() == "help" {
                continue;
            }
            walk(subcommand, &format!("{label} {}", subcommand.get_name()));
        }
    }
    let mut command = nask::cli_command();
    command.build();
    walk(&command, "nask");
}

#[test]
fn page_bytes_stay_hook_clean() {
    for page in xtask::manpages::outputs() {
        let text = std::str::from_utf8(&page.bytes)
            .unwrap_or_else(|error| panic!("{} is not UTF-8: {error}", page.path));
        assert!(
            text.ends_with('\n'),
            "{} must end with a newline",
            page.path
        );
        assert!(
            !text.ends_with("\n\n"),
            "{} must end with exactly one newline",
            page.path
        );
        assert!(
            !text.contains('\r'),
            "{} must not carry CR bytes",
            page.path
        );
        for (index, line) in text.lines().enumerate() {
            assert_eq!(
                line.trim_end(),
                line,
                "{}: line {} has trailing whitespace",
                page.path,
                index + 1
            );
        }
    }
}
