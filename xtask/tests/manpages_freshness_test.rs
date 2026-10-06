// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Man-page freshness gates: the committed goldens
//! under `crates/nask-cli/tests/man_snapshots/` must byte-equal the live
//! render from the CLI's clap tree, and the rendered shapes must stay
//! hook-clean.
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

#[test]
fn man_pages_match_the_live_cli_render() {
    if let Err(report) = xtask::manpages::check_outputs(&repo_root()) {
        panic!("{report}");
    }
}

#[test]
fn every_cli_leaf_has_a_page() {
    let pages = xtask::manpages::outputs();
    let files: BTreeSet<&str> = pages.iter().map(|page| page.path.as_str()).collect();
    for path in nask_cli::command_tree() {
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
