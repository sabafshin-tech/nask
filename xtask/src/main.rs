// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Repository tasks (`cargo xtask`) — tooling that belongs to no shipped
//! crate.
//!
//! `guides` renders the wiki source tree (`wiki/` at the repository
//! root) to its outputs: the embedded resource pages under
//! `crates/nask-core/resources/guides/`, and the wiki mirrors of the
//! runtime-rendered pages. `guides --check` regenerates in memory and
//! byte-compares every output without writing — the manual/pre-commit
//! freshness path. The registry and the pure render functions live in
//! `nask-core::guide`; this crate owns only the file IO.
//!
//! `manpages` renders the CLI man pages from the same clap tree as the
//! help goldens into `crates/nask-cli/tests/man_snapshots/`;
//! `manpages --check` is the same regenerate-and-diff freshness path (see
//! [`xtask::manpages`]).
//!
//! `placement` runs the placement-value parity gate: the shared case
//! table is evaluated by the runtime predicate in Rust and by the emitted
//! schema pattern in ECMA-262 through Node (see [`xtask::placement`]).
//!
//! Outputs deliberately carry no generated-file banner: the freshness gate
//! is the guard, and the served bytes stay manpage-clean.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use nask_core::guide::{self, PageSource};

const fn sum_pair(a: i32, b: i32) -> i32 {
    a + b
}

fn main() -> ExitCode {
    debug_assert_eq!(sum_pair(1, 2), 3);
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("guides") => match args.next().as_deref() {
            None => run_guides(false),
            Some("--check") => run_guides(true),
            Some(other) => {
                eprintln!("xtask: unknown `guides` flag {other:?} (expected `--check`)");
                ExitCode::FAILURE
            }
        },
        Some("manpages") => match args.next().as_deref() {
            None => run_manpages(false),
            Some("--check") => run_manpages(true),
            Some(other) => {
                eprintln!("xtask: unknown `manpages` flag {other:?} (expected `--check`)");
                ExitCode::FAILURE
            }
        },
        Some("placement") => match args.next().as_deref() {
            None => xtask::placement::run(),
            Some(other) => {
                eprintln!("xtask: `placement` takes no flags (found {other:?})");
                ExitCode::FAILURE
            }
        },
        Some(other) => {
            eprintln!(
                "xtask: unknown task {other:?} (expected `guides`, `manpages` or `placement`)"
            );
            ExitCode::FAILURE
        }
        None => {
            eprintln!(
                "xtask: missing task (expected `guides [--check]`, `manpages [--check]` or `placement`)"
            );
            ExitCode::FAILURE
        }
    }
}

/// Run `guides [--check]` against the repository this binary was built in.
fn run_guides(check: bool) -> ExitCode {
    let root = match repo_root() {
        Ok(root) => root,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    let result = if check {
        check_outputs(&root)
    } else {
        write_outputs(&root)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// Run `manpages [--check]` against the repository this binary was built in.
fn run_manpages(check: bool) -> ExitCode {
    let root = match xtask::repository_root() {
        Ok(root) => root,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    let result = if check {
        xtask::manpages::check_outputs(&root)
    } else {
        xtask::manpages::write_outputs(&root)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// The repository root — the parent of this crate's manifest directory,
/// with the guides task's wiki/-tree guard on top.
fn repo_root() -> Result<PathBuf, String> {
    let root = xtask::repository_root()?;
    if !root.join("wiki").is_dir() {
        return Err(format!(
            "xtask: {} has no wiki/ source tree — run from the repository checkout",
            root.display()
        ));
    }
    Ok(root)
}

/// Every generated output: the repository-relative path and its bytes.
///
/// Authored pages render from their wiki source; runtime-rendered pages
/// render from their code-owned renderer (fully generated, or a hybrid
/// of an authored half and a generated catalogue).
fn outputs(root: &Path) -> Result<Vec<(String, String)>, String> {
    let mut outputs = Vec::with_capacity(guide::PAGES.len());
    for page in guide::PAGES {
        match &page.source {
            PageSource::Authored { resource_path, .. } => {
                let wiki_file = root.join("wiki").join(page.wiki_path);
                let source = read_file(&wiki_file)?;
                let rendered = guide::render_resource_page(page.wiki_path, &source)
                    .map_err(|error| format!("xtask: {error}"))?;
                outputs.push((format!("crates/nask-core/{resource_path}"), rendered));
            }
            PageSource::Runtime { bytes } => {
                outputs.push((format!("wiki/{}", page.wiki_path), bytes.render()));
            }
        }
    }
    Ok(outputs)
}

/// Write every output, leaving byte-identical files untouched.
fn write_outputs(root: &Path) -> Result<(), String> {
    let outputs = outputs(root)?;
    let mut written = 0usize;
    for (path, contents) in &outputs {
        let target = root.join(path);
        if file_has(&target, contents) {
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("xtask: {}: {error}", parent.display()))?;
        }
        fs::write(&target, contents)
            .map_err(|error| format!("xtask: {}: {error}", target.display()))?;
        println!("wrote {path}");
        written += 1;
    }
    if written == 0 {
        println!("guides: all {} outputs already current", outputs.len());
    } else {
        println!("guides: {written} of {} outputs regenerated", outputs.len());
    }
    Ok(())
}

/// Regenerate in memory and byte-compare every output; fail listing all
/// stale or missing files.
fn check_outputs(root: &Path) -> Result<(), String> {
    let outputs = outputs(root)?;
    let mut stale = Vec::new();
    for (path, contents) in &outputs {
        let target = root.join(path);
        if file_has(&target, contents) {
            continue;
        }
        match fs::read_to_string(&target) {
            Ok(_) => stale.push(format!("{path} is stale (bytes differ)")),
            Err(error) => stale.push(format!("{path} is missing or unreadable ({error})")),
        }
    }
    if stale.is_empty() {
        println!("guides --check: all {} outputs current", outputs.len());
        return Ok(());
    }
    Err(format!(
        "guides --check: {} stale output(s):\n  {}\nrun `cargo xtask guides` to regenerate",
        stale.len(),
        stale.join("\n  ")
    ))
}

/// Read one file as a string, with the path in the error.
fn read_file(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("xtask: {}: {error}", path.display()))
}

/// True when `path` exists and its bytes equal `contents`.
fn file_has(path: &Path, contents: &str) -> bool {
    fs::read_to_string(path).is_ok_and(|on_disk| on_disk == contents)
}
