// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Author resolution tests: `NASK_ACTOR` env → vault config `author:` →
//! git identity, with a loud error when nothing resolves. There is NO
//! OS-user fallback.
//!
//! Env-sensitive scenarios run in ONE sequential test: `std::env::set_var`
//! is process-global and integration-test threads run in parallel, so any
//! test that mutates the environment must not share that binary with
//! concurrent env readers.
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
use std::process::Command;

use nask_core::author::{AuthorError, resolve};
use nask_core::vault::Vault;

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-author-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Turn `dir` into a git repo with a configured local identity.
fn git_repo_with_identity(dir: &std::path::Path, name: &str, email: &str) {
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", name]);
    git(&["config", "user.email", email]);
}

/// Write an `author:` key into the vault's `nask.yaml`.
fn set_vault_author(vault: &Vault, author: &str) {
    use std::fmt::Write as _;
    let nask_yaml = vault.root.join(".nask").join("nask.yaml");
    let mut text = fs::read_to_string(&nask_yaml).expect("read nask.yaml");
    let _ = writeln!(text, "author: \"{author}\"");
    fs::write(&nask_yaml, text).expect("write nask.yaml");
}

#[test]
fn chain_nask_actor_then_vault_config_then_git_identity() {
    // Neutralize any machine-global git identity so every stage of the
    // chain resolves only from what this test configures locally. The
    // env mutations are scoped (`temp-env`): vars snap back on scope
    // exit, so no process state leaks.
    temp_env::with_vars(
        [
            ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
            ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
            ("NASK_ACTOR", None),
        ],
        || {
            // Stage 3: git identity resolves when env and config are silent.
            let git_dir = temp_dir("git");
            git_repo_with_identity(&git_dir, "Jane Doe", "jane@example.com");
            let vault = Vault::init(&git_dir, "TEST").expect("init");
            assert_eq!(
                resolve(&vault).expect("git identity"),
                "Jane Doe <jane@example.com>",
                "email must be appended when configured"
            );

            // Stage 3, no email: the name alone resolves.
            let git_dir_no_email = temp_dir("git-no-email");
            git_repo_with_identity(&git_dir_no_email, "Bob", "bob@example.com");
            let vault = Vault::init(&git_dir_no_email, "TEST").expect("init");
            Command::new("git")
                .args(["config", "--unset", "user.email"])
                .current_dir(&git_dir_no_email)
                .output()
                .expect("unset email");
            assert_eq!(resolve(&vault).expect("git name"), "Bob");

            // Stage 2: the vault config `author:` beats git.
            let git_dir_config = temp_dir("config-beats-git");
            git_repo_with_identity(&git_dir_config, "Jane Doe", "jane@example.com");
            let vault = Vault::init(&git_dir_config, "TEST").expect("init");
            set_vault_author(&vault, "Config Author");
            assert_eq!(
                resolve(&vault).expect("vault author"),
                "Config Author",
                "vault config must win over git"
            );

            // Stage 1: NASK_ACTOR beats the vault config and git.
            temp_env::with_var("NASK_ACTOR", Some("actor-env"), || {
                assert_eq!(
                    resolve(&vault).expect("env actor"),
                    "actor-env",
                    "NASK_ACTOR must win over the vault config"
                );
            });

            // An empty NASK_ACTOR is treated as unset (the CI unset idiom).
            temp_env::with_var("NASK_ACTOR", Some("   "), || {
                assert_eq!(
                    resolve(&vault).expect("empty actor falls through"),
                    "Config Author",
                    "whitespace NASK_ACTOR must fall through the chain"
                );
            });

            // Stage 4: nothing resolves → loud error, never the OS user.
            let bare_dir = temp_dir("bare");
            let vault = Vault::init(&bare_dir, "TEST").expect("init");
            let err = resolve(&vault).expect_err("no identity must error");
            assert!(
                matches!(err, AuthorError::Unresolved),
                "unexpected error: {err:?}"
            );
            let message = err.to_string();
            assert!(message.contains("NASK_ACTOR"), "{message}");
            assert!(message.contains("author:"), "{message}");
            assert!(message.contains("user.name"), "{message}");

            fs::remove_dir_all(&git_dir).ok();
            fs::remove_dir_all(&git_dir_no_email).ok();
            fs::remove_dir_all(&git_dir_config).ok();
            fs::remove_dir_all(&bare_dir).ok();
        },
    );
}
