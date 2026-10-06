// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! rumdl lockstep guard: one version across the crate pin, the resolved
//! lockfile entry, and the mise-pinned CLI.
//!
//! The drift class this guards against: the workspace pin in `Cargo.toml`,
//! the `Cargo.lock` resolution, and the mise manifest's `rumdl` entry are
//! three separate declarations that can move without one another — the
//! in-process rule set (`nask lint` via `rumdl_lib`) then disagrees with the
//! `rumdl check` prek hook rule-for-rule.
//!
//! The pin and the lockfile are always-on checks (CI runs them). The
//! worktree `mise.toml` and the mise-managed CLI probe is `#[ignore]`d on
//! purpose: a manifest bump can be carried ahead of the crate bump, so a
//! default-run comparison would redden the tree during that window. Run it
//! at every lockstep bump:
//!
//! ```text
//! cargo test -p nask-core --test rumdl_lockstep_test -- --ignored
//! ```
//!
//! The ignored leg fails when the CLI is missing or exits non-zero: at
//! precisely the bump where a freshly pinned CLI can fail to install or
//! run, a silent skip would green-light the leg without the CLI ≡ pin
//! check.
//!
//! The prose surfaces (the `Cargo.toml` comment, the `lint.rs` module doc)
//! carry no version numbers by design, so there is nothing there to drift.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The workspace manifest: only the fields the guard reads.
#[derive(serde::Deserialize)]
struct Manifest {
    workspace: ManifestWorkspace,
}

#[derive(serde::Deserialize)]
struct ManifestWorkspace {
    dependencies: ManifestDeps,
}

#[derive(serde::Deserialize)]
struct ManifestDeps {
    rumdl: RumdlSpec,
}

#[derive(serde::Deserialize)]
struct RumdlSpec {
    version: String,
}

/// The mise manifest: only the fields the guard reads.
#[derive(serde::Deserialize)]
struct MiseManifest {
    tools: BTreeMap<String, toml::Value>,
}

/// The lockfile: only the package name/version pairs the guard reads.
#[derive(serde::Deserialize)]
struct Lockfile {
    package: Vec<LockPackage>,
}

#[derive(serde::Deserialize)]
struct LockPackage {
    name: String,
    version: String,
}

/// The workspace root: two directories above this crate's manifest.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root must exist")
}

/// The exact `=x.y.z` version the workspace manifest pins for `rumdl`.
fn manifest_pin(root: &Path) -> String {
    let text = fs::read_to_string(root.join("Cargo.toml")).expect("read the workspace manifest");
    let manifest: Manifest = toml::from_str(&text).expect("parse the workspace manifest");
    let pin = manifest.workspace.dependencies.rumdl.version;
    assert!(
        pin.starts_with('=') && pin.len() > 1,
        "the rumdl pin must be exact (`=x.y.z`), got {pin:?}"
    );
    pin.trim_start_matches('=').to_string()
}

/// The resolved `rumdl` version in `Cargo.lock`.
fn lockfile_version(root: &Path) -> String {
    let text = fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
    let lock: Lockfile = toml::from_str(&text).expect("parse Cargo.lock");
    lock.package
        .iter()
        .find(|package| package.name == "rumdl")
        .map(|package| package.version.clone())
        .expect("Cargo.lock resolves the rumdl package")
}

/// The `rumdl` version the mise manifest pins — any backend-qualified
/// `.../rumdl` entry (e.g. `aqua:rvben/rumdl`) or the `rumdl` shorthand.
fn mise_version(root: &Path) -> String {
    let text = fs::read_to_string(root.join("mise.toml")).expect("read mise.toml");
    let mise: MiseManifest = toml::from_str(&text).expect("parse mise.toml");
    mise.tools
        .into_iter()
        .find(|(tool, _)| tool == "rumdl" || tool.ends_with("/rumdl"))
        .and_then(|(_, value)| value.as_str().map(str::to_owned))
        .expect("mise.toml pins rumdl to a plain version string")
}

#[test]
fn exact_pin_matches_the_lockfile_resolution() {
    let root = workspace_root();
    let pin = manifest_pin(&root);
    let locked = lockfile_version(&root);
    assert_eq!(
        pin, locked,
        "Cargo.toml pins rumdl ={pin} but Cargo.lock resolves {locked}; move both together (`cargo update -p rumdl --precise <version>`)"
    );
}

#[test]
fn linked_engine_carries_the_lockstep_marker_rule() {
    // MD094 (file is not valid UTF-8) landed in rumdl 0.2.76; an engine
    // pinned below the CLI silently runs one rule fewer. The marker fails
    // loudly on the version set that broke lockstep and needs no external
    // tooling.
    let rules = rumdl_lib::rules::all_rules(&rumdl_lib::config::Config::default());
    assert!(
        rules.iter().any(|rule| rule.name() == "MD094"),
        "the linked rumdl engine lacks the MD094 marker rule (rumdl >= 0.2.76); the crate pin has fallen behind the mise-pinned CLI"
    );
}

#[test]
#[ignore = "manual bump-time check: reads the worktree mise.toml and the mise-managed CLI"]
fn mise_pin_and_cli_name_the_manifest_pin() {
    let root = workspace_root();
    let pin = manifest_pin(&root);
    let manifest = mise_version(&root);
    assert_eq!(
        manifest, pin,
        "mise.toml pins rumdl {manifest} but Cargo.toml pins ={pin}; bump both together"
    );
    let output = Command::new("mise")
        .args(["exec", "--", "rumdl", "--version"])
        .current_dir(&root)
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "the mise binary must be on PATH for this bump-time leg (provision the \
                 mise-managed CLI via `mise install` in the repository root): {error}"
            )
        });
    assert!(
        output.status.success(),
        "the mise-managed rumdl CLI is not runnable ({}); this bump-time leg fails without \
         the CLI ≡ pin check\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let cli = text
        .split_whitespace()
        .last()
        .expect("`rumdl --version` prints a version")
        .to_string();
    assert_eq!(
        cli, pin,
        "the mise-managed rumdl CLI reports {cli} but Cargo.toml pins ={pin}; run \
         `mise install` to resync the provisioned CLI"
    );
}
