// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Man-page generation for the `nask` CLI.
//!
//! The pages render from the same clap metadata as the help goldens
//! ([`nask::cli_command`]) — `clap_mangen` on the shared tree — and
//! are committed under `crates/nask-cli/tests/man_snapshots/` as
//! byte-exact goldens. The writer and the freshness check share ONE
//! render function ([`outputs`]): `cargo xtask manpages` writes,
//! `cargo xtask manpages --check` compares in memory and fails on any
//! drift, and the workspace test (`xtask/tests/manpages_freshness_test.rs`)
//! runs the same check under `cargo test --workspace`.
//!
//! The goldens freeze the CLI surface, not the release number: the render
//! substitutes the fixed placeholder version [`GOLDEN_VERSION`] for the
//! live workspace version in both version sites — the `.TH` source field
//! and the `VERSION` section — so a release bump does not invalidate all
//! 140 pages. `nask --version` is the version's own surface.
//!
//! Determinism is a hard requirement — the goldens are byte-compared
//! across machines, and the commit hooks (`end-of-file-fixer`,
//! `trailing-whitespace`) must leave every page untouched. Rendered bytes
//! are normalised to that hook-clean shape (trailing whitespace stripped,
//! exactly one final newline, LF only) and the render is
//! terminal-independent, carries no date (the `.TH` date field stays
//! empty rather than faking a change date; a packaging step that wants a
//! dated page supplies one at package time), and overrides `source` and
//! `manual` uniformly (`nask <version>` / `Nask Manual`) — the crate
//! default names the subcommand (`create <version>`) rather than the program.
//!
//! The `help` pseudo-command clap materialises during `build()` is not a
//! nask command and gets no page: the render disables the help subcommand
//! before building the tree, and the recursion also skips a `help`
//! subcommand should one be present.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Repository-relative directory holding the man-page goldens — the
/// sibling of the CLI's `tests/help_snapshots/` goldens.
pub const OUTPUT_DIR: &str = "crates/nask-cli/tests/man_snapshots";

/// The version the goldens render with — a fixed placeholder, never the
/// live workspace version, so a release bump does not invalidate every
/// page. Both version sites (the `.TH` source field and the `VERSION`
/// section) carry this value.
pub const GOLDEN_VERSION: &str = "0.0.0";

/// One generated page.
#[derive(Debug)]
pub struct Page {
    /// Repository-relative output path, e.g.
    /// `crates/nask-cli/tests/man_snapshots/nask-doc-create.1`.
    pub path: String,
    /// Rendered roff bytes.
    pub bytes: Vec<u8>,
}

/// Render every page of the CLI tree, sorted by path.
///
/// One page per command node — the root and every non-hidden subcommand
/// at every depth — named `<display name>.1` by `clap_mangen`
/// (`nask.1`, `nask-doc.1`, `nask-doc-create.1`, …). The version field
/// renders as the [`GOLDEN_VERSION`] placeholder, never the live
/// workspace version.
#[must_use]
pub fn outputs() -> Vec<Page> {
    let root = nask::cli_command();
    let mut pages = Vec::new();
    collect(&root, &mut pages);
    pages.sort_by(|a, b| a.path.cmp(&b.path));
    pages
}

/// Render `cmd`, then recurse into its non-hidden subcommands.
fn collect(cmd: &clap::Command, out: &mut Vec<Page>) {
    let mut built = cmd.clone().disable_help_subcommand(true);
    built.build();
    built = built.version(GOLDEN_VERSION);
    let subcommands: Vec<clap::Command> = built
        .get_subcommands()
        .filter(|sub| !sub.is_hide_set() && sub.get_name() != "help")
        .cloned()
        .collect();
    let title = built
        .get_display_name()
        .unwrap_or_else(|| built.get_name())
        .to_uppercase();
    let man = clap_mangen::Man::new(built)
        .title(title)
        .source(format!("nask {GOLDEN_VERSION}"))
        .manual("Nask Manual");
    // `get_filename()` already carries the section suffix (`nask-doc.1`).
    let path = format!("{OUTPUT_DIR}/{}", man.get_filename());
    let mut raw = Vec::new();
    #[expect(
        clippy::expect_used,
        reason = "Vec<u8> implements io::Write infallibly, so rendering cannot fail"
    )]
    man.render(&mut raw)
        .expect("rendering roff into a Vec<u8> cannot fail");
    out.push(Page {
        path,
        bytes: normalize_hook_clean(&raw),
    });
    for subcommand in &subcommands {
        collect(subcommand, out);
    }
}

/// Write every page under `root`, leaving byte-identical files untouched
/// and removing `*.1` pages that no longer correspond to a command
/// (goldens are regenerated, never hand-edited, so a stale page must not
/// linger).
///
/// # Errors
///
/// When the output directory cannot be created or a page cannot be
/// written or an orphan cannot be removed.
pub fn write_outputs(root: &Path) -> Result<(), String> {
    let pages = outputs();
    let mut written = 0usize;
    for page in &pages {
        let target = root.join(&page.path);
        if file_has(&target, &page.bytes) {
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("xtask: {}: {error}", parent.display()))?;
        }
        fs::write(&target, &page.bytes)
            .map_err(|error| format!("xtask: {}: {error}", target.display()))?;
        println!("wrote {}", page.path);
        written += 1;
    }
    let removed = remove_orphans(root, &pages)?;
    if written == 0 && removed == 0 {
        println!("manpages: all {} outputs already current", pages.len());
    } else {
        println!(
            "manpages: {written} of {} outputs regenerated, {removed} orphan(s) removed",
            pages.len()
        );
    }
    Ok(())
}

/// Regenerate in memory and byte-compare every page, plus every `*.1`
/// file in the output directory; fail listing all drift and orphans.
///
/// # Errors
///
/// The failure report naming every stale, missing, or unexpected page.
pub fn check_outputs(root: &Path) -> Result<(), String> {
    let pages = outputs();
    let mut stale = Vec::new();
    for page in &pages {
        let target = root.join(&page.path);
        match fs::read(&target) {
            Ok(on_disk) if on_disk == page.bytes => {}
            Ok(_) => stale.push(format!("{} is stale (bytes differ)", page.path)),
            Err(error) => stale.push(format!("{} is missing or unreadable ({error})", page.path)),
        }
    }
    let expected: BTreeSet<&str> = pages.iter().map(|page| page.path.as_str()).collect();
    let dir = root.join(OUTPUT_DIR);
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".1") {
                continue;
            }
            let relative = format!("{OUTPUT_DIR}/{name}");
            if !expected.contains(relative.as_str()) {
                stale.push(format!("{relative} has no matching command (orphan page)"));
            }
        }
    }
    if stale.is_empty() {
        println!("manpages --check: all {} outputs current", pages.len());
        return Ok(());
    }
    Err(format!(
        "manpages --check: {} stale output(s):\n  {}\nrun `cargo xtask manpages` to regenerate",
        stale.len(),
        stale.join("\n  ")
    ))
}

/// Remove every `*.1` page in the output directory that is not in the
/// expected set; return the count removed.
fn remove_orphans(root: &Path, pages: &[Page]) -> Result<usize, String> {
    let expected: BTreeSet<&str> = pages.iter().map(|page| page.path.as_str()).collect();
    let dir = root.join(OUTPUT_DIR);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Ok(0);
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".1") {
            continue;
        }
        let relative = format!("{OUTPUT_DIR}/{name}");
        if expected.contains(relative.as_str()) {
            continue;
        }
        let target = entry.path();
        fs::remove_file(&target)
            .map_err(|error| format!("xtask: {}: {error}", target.display()))?;
        println!("removed {relative}");
        removed += 1;
    }
    Ok(removed)
}

/// Normalise the rendered bytes the way the repository commit hooks would
/// rewrite the golden (`trailing-whitespace`, `end-of-file-fixer`,
/// `mixed-line-ending`): strip trailing whitespace (CR included) per line
/// and collapse the EOF to exactly one newline. Without this the raw roff
/// output is not committable — the hook would rewrite it on commit and a
/// fresh checkout would fail its own snapshot. The same normalisation the
/// help goldens apply.
fn normalize_hook_clean(bytes: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        out.push_str(line.trim_end());
        out.push('\n');
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out.into_bytes()
}

/// True when `path` exists and its bytes equal `contents`.
fn file_has(path: &Path, contents: &[u8]) -> bool {
    fs::read(path).is_ok_and(|on_disk| on_disk == contents)
}
