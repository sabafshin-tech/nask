// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! `nask vault fmt` CLI tests: the exit-code contract (0 = clean or every
//! changed file written, 1 = changes pending in check mode or conflicts,
//! 2 = error), the check/write split, and the `--diff`/`--json` renderings
//! over scratch vaults.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A plain-markdown file with one MD032 violation: the list is not
/// preceded by a blank line.
const MD032_PLAIN: &str = "# Plain\n\nSome text\n- one\n- two\n\nAfter.\n";

fn temp_dir(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-fmt-cli-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn nask(vault: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nask"));
    command.env("NASK_VAULT", vault);
    command.env("NASK_ACTOR", "cli-tester");
    command
}

/// Init a scratch vault and write one doc with the MD032 fixture.
fn vault_with_fixture(name: &str) -> (PathBuf, PathBuf) {
    let dir = temp_dir(name);
    let init = nask(&dir).current_dir(&dir).arg("init").output().unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let docs = dir.join("docs");
    fs::create_dir_all(&docs).unwrap();
    let path = docs.join("plain.md");
    fs::write(&path, MD032_PLAIN).unwrap();
    (dir, path)
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn check_mode_exits_one_on_pending_changes_and_writes_nothing() {
    let (dir, path) = vault_with_fixture("check");
    let out = nask(&dir)
        .args(["vault", "fmt", "--check"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout(&out).contains("would change"), "{}", stdout(&out));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        MD032_PLAIN,
        "check mode writes nothing"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn write_mode_exits_zero_and_fixes_the_file() {
    let (dir, path) = vault_with_fixture("write");
    let out = nask(&dir).args(["vault", "fmt"]).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {} stderr: {}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout(&out).contains("1 written"), "{}", stdout(&out));
    let fixed = fs::read_to_string(&path).unwrap();
    assert!(fixed.contains("Some text\n\n- one"), "{fixed:?}");

    // A second run is the clean no-op: exit 0, nothing written.
    let out = nask(&dir)
        .args(["vault", "fmt", "--check"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn diff_implies_check_and_renders_a_unified_diff() {
    let (dir, path) = vault_with_fixture("diff");
    let out = nask(&dir)
        .args(["vault", "fmt", "--diff"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    let text = stdout(&out);
    assert!(text.contains("--- a/docs/plain.md"), "{text}");
    assert!(text.contains("+++ b/docs/plain.md"), "{text}");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        MD032_PLAIN,
        "--diff writes nothing"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_unknown_rule_id_exits_two() {
    let (dir, _) = vault_with_fixture("unknown-rule");
    let out = nask(&dir)
        .args(["vault", "fmt", "--rules", "MD999"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "stdout: {} stderr: {}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("MD999"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_missing_issues_tree_is_walked_quietly() {
    // `nask init` itself leaves the trees absent (it only writes the
    // vault config and asks for `doctor fix`), and the walk must not log
    // a rumdl discovery warning for a tree that legitimately does not
    // exist yet.
    let (dir, path) = vault_with_fixture("missing-tree");
    fs::remove_dir_all(dir.join("issues")).ok();
    let out = nask(&dir)
        .args(["vault", "fmt", "--check"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout(&out).contains("docs/plain.md"), "{}", stdout(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("rumdl_lib::discovery"),
        "a missing tree must not log a discovery warning: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        MD032_PLAIN,
        "check mode writes nothing"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn json_mode_carries_the_run_envelope() {
    let (dir, _) = vault_with_fixture("json");
    let out = nask(&dir)
        .args(["vault", "fmt", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    let value: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(value["checked"], 1, "{value}");
    assert_eq!(value["changed"], 1, "{value}");
    assert_eq!(value["written"], 1, "{value}");
    assert!(
        value.get("check").is_none(),
        "false check is omitted: {value}"
    );
    assert!(
        value.get("conflicts").is_none(),
        "empty conflicts are omitted: {value}"
    );
    let file = &value["files"][0];
    assert_eq!(file["path"], "docs/plain.md", "{file}");
    assert_eq!(file["changed"], true, "{file}");
    assert_eq!(file["wrote"], true, "{file}");
    assert!(
        file["version"].as_str().unwrap().starts_with("sha256:"),
        "{file}"
    );
    fs::remove_dir_all(&dir).ok();
}
