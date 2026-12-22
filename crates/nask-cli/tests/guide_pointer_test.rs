// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Guide pointer gates (CLI surface): every `nask://` token in the clap
//! command tree resolves, and every registry page is served
//! byte-identically through `nask resource get`.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::process::Command;

use clap::Command as ClapCommand;
use nask_core::guide;

/// Collect every help string of the clap tree (about, long about, and
/// the argument help strings, recursively).
fn walk_help(command: &ClapCommand, out: &mut Vec<String>) {
    for styled in [command.get_about(), command.get_long_about()]
        .into_iter()
        .flatten()
    {
        out.push(styled.to_string());
    }
    for arg in command.get_arguments() {
        for styled in [arg.get_help(), arg.get_long_help()].into_iter().flatten() {
            out.push(styled.to_string());
        }
    }
    for subcommand in command.get_subcommands() {
        walk_help(subcommand, out);
    }
}

#[test]
fn cli_help_pointers_resolve() {
    let mut texts = Vec::new();
    walk_help(&nask::cli_command(), &mut texts);
    let joined = texts.join("\n");
    let tokens = guide::nask_tokens(&joined);
    assert!(
        tokens.len() >= 2,
        "the CLI help must name the served URIs: {tokens:?}"
    );
    for token in tokens {
        assert!(
            guide::resolves_nask_token(&token),
            "the CLI help advertises the unresolvable {token}"
        );
    }
}

#[test]
fn cli_help_template_pointers_are_side_scoped() {
    for token in [
        "nask://template/docs/{name}",
        "nask://template/issues/{name}",
    ] {
        assert!(
            guide::resolves_nask_token(token),
            "the CLI help template pointer must resolve: {token}"
        );
    }
    for token in ["nask://template/adr", "nask://template/{name}"] {
        assert!(
            !guide::resolves_nask_token(token),
            "retired unqualified template token must not resolve: {token}"
        );
    }
}

#[test]
fn every_registry_page_is_served_byte_identically_by_the_cli() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-cli-guide-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let vault = nask_core::vault::Vault::init(&dir, "TEST").expect("fixture vault");
    for page in guide::PAGES {
        let output = Command::new(env!("CARGO_BIN_EXE_nask"))
            .current_dir(&dir)
            .env("NASK_ACTOR", "cli-tester")
            .env("NASK_VAULT", &dir)
            .args(["resource", "get", page.uri])
            .output()
            .expect("the CLI runs");
        assert!(
            output.status.success(),
            "{}: {}",
            page.uri,
            String::from_utf8_lossy(&output.stderr)
        );
        let (expected, _) =
            nask_core::resources::read_resource_uri(&vault, page.uri).expect("the page is served");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "{} must serve byte-identically through the CLI",
            page.uri
        );
    }
    let _ = fs::remove_dir_all(&dir);
}
