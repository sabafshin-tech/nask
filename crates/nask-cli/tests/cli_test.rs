// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! CLI smoke tests: help, subcommand parsing, and a full
//! init → create → list → show → delete round-trip in a temp vault.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
#![expect(
    clippy::too_many_lines,
    reason = "end-to-end CLI scenarios read as one checklist; splitting scatters fixtures and assertions across helpers"
)]

use std::cell::RefCell;
use std::fs;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

use unicode_width::UnicodeWidthStr;

// The thread-local scratch dir registered by `temp_dir`. The `nask()`
// helper pins `NASK_VAULT` to it by default: discovery then starts at
// the registered vault instead of walking up from the subprocess cwd,
// so a stray cwd can never accidentally ride the workspace's own vault.
// Deliberate discovery-semantics tests clear it (via
// `temp_dir_docs_walk`) so the cwd up-walk is what determines the
// result.
thread_local! {
    static SCRATCH: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
}

fn nask() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nask"));
    // Deterministic author for history/comment entries: every CLI
    // subprocess gets an identity through the NASK_ACTOR stage of the
    // author chain (the CLI itself never falls back to the OS user).
    command.env("NASK_ACTOR", "cli-tester");
    // The fixture's vault pin. Explicit per-test `.env("NASK_VAULT", ..)`
    // / `.env_remove("NASK_VAULT")` calls come after this and win — the
    // command-env ordering invariant (helper first, test override after).
    if let Some(dir) = SCRATCH.with(|slot| slot.borrow().clone()) {
        command.env("NASK_VAULT", dir);
    }
    command
}

/// Fresh scratch dir under the shared containment root
/// (`<temp>/nask-test-env`, the `nask_core::test_support` seam) and the
/// registered thread-local slot that `nask()` pins `NASK_VAULT` to.
///
/// The scratch deliberately stays OFF `target/tmp` for vault-carrying
/// placements: `Vault::discover` walks up from the `NASK_VAULT` start
/// path, and a fresh scratch inside the repo tree still resolves the
/// workspace's OWN vault at the repo root before `nask init` can create
/// one there — so init refuses ("already initialized"). The temp root has
/// no vault ancestor, so init and discovery are genuine.
fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-cli-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    SCRATCH.with(|slot| *slot.borrow_mut() = Some(dir.clone()));
    dir
}

/// Escape hatch: a scratch dir that does NOT register a
/// `NASK_VAULT` pin — for the deliberate discovery-semantics tests
/// (env-vault, env-other, doctor-novault) that must exercise the cwd
/// up-walk itself. Clears any earlier registration so a prior
/// [`temp_dir`] in the same test cannot leak a pin.
fn temp_dir_docs_walk(name: &str) -> std::path::PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-cli-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    SCRATCH.with(|slot| *slot.borrow_mut() = None);
    dir
}

/// Scratch dir under `target/tmp` — for placements that must stay OFF the
/// container's `/tmp` overlayfs. Files written there are created fresh
/// (pid-unique) but live on the same filesystem cargo itself writes and
/// immediately execs fresh binaries from (target/debug), so the
/// write-then-exec handoff has a long stable record — unlike `/tmp`,
/// where the overlayfs post-write exec ETXTBSY class makes a
/// just-written freshly-closed file transiently refuse exec with
/// "Text file busy".
/// VAULT-CARRYING scratch may NEVER move here: the up-walk vault
/// discovery (`Vault::discover`) resolves the workspace's own vault at
/// the repo root before reaching an uninited `target/tmp` subtree (and
/// `nask init` refuses to even create one inside a recognized ancestor
/// vault).
fn target_tmp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

// ---------------------------------------------------------------------------
// Fixture contract: temp_dir() + nask() pin NASK_VAULT
// ---------------------------------------------------------------------------

#[test]
fn nask_fixture_pins_nask_vault_independent_of_cwd() {
    // `temp_dir()` registers the scratch dir thread-locally and the
    // `nask()` helper pins `NASK_VAULT` to it, so a subprocess resolves
    // the registered vault even when its cwd would discover nothing (a
    // vault-free dir under /tmp). Without the pin, `vault info` from
    // that cwd fails with "no nask vault found".
    let dir = temp_dir("pin-precedence");
    init_ok(&dir);
    let other = nask_core::test_support::scratch_path(format!(
        "nask-cli-pin-other-cwd-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&other);
    fs::create_dir_all(&other).unwrap();

    let out = nask()
        .current_dir(&other)
        .args(["vault", "info"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "pinned NASK_VAULT must resolve from a hostile cwd: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(&dir.display().to_string()),
        "vault info must name the pinned vault: {text}"
    );

    fs::remove_dir_all(&dir).ok();
    fs::remove_dir_all(&other).ok();
}

#[test]
fn nask_fixture_escape_hatch_leaves_discovery_to_the_walk() {
    // `temp_dir_docs_walk()` creates a scratch WITHOUT registering a
    // `NASK_VAULT` pin, so a subprocess in that dir must discover by the
    // cwd up-walk alone. A registered (real) vault must NOT leak a pin
    // here: if it did, doctor would resolve that vault ("vault: ok")
    // instead of reporting the genuine missing-vault condition, and the
    // discovery-semantics tests (env-vault, env-other, doctor-novault)
    // could not exercise the walk.
    let registered = temp_dir("escape-reg");
    init_ok(&registered);
    let walk = temp_dir_docs_walk("escape-walk");

    let out = nask()
        .current_dir(&walk)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        all.contains("no nask vault found"),
        "the escape hatch must leave discovery to the cwd walk (no pin leak \
         to the registered vault): {all}"
    );

    fs::remove_dir_all(&registered).ok();
    fs::remove_dir_all(&walk).ok();
}

#[test]
fn help_exits_zero_and_lists_subcommands() {
    let out = nask().arg("--help").output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    for sub in [
        "init",
        "doc",
        "issue",
        "search",
        "mcp",
        "completion",
        "config",
        "vault",
    ] {
        assert!(text.contains(sub), "--help missing {sub}: {text}");
    }
}

#[test]
fn every_subcommand_parses_help() {
    for sub in [
        "init",
        "vault",
        "doc",
        "issue",
        "search",
        "mcp",
        "completion",
        "config",
    ] {
        let out = nask().arg(sub).arg("--help").output().unwrap();
        assert!(
            out.status.success(),
            "{sub} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // The vault umbrella's nested leaves parse their help too (the
    // flattened family grammar is frozen by the snapshot test; this is
    // the live smoke check).
    for path in [
        &["vault", "info"][..],
        &["vault", "overview"][..],
        &["vault", "index"][..],
        &["vault", "index", "status"][..],
        &["vault", "index", "rebuild"][..],
        &["vault", "archive"][..],
        &["vault", "archive", "hydrate"][..],
        &["vault", "archive", "list"][..],
        &["vault", "archive", "inspect"][..],
        &["vault", "archive", "verify"][..],
        &["vault", "lint"][..],
        &["vault", "validate"][..],
        &["vault", "doctor"][..],
        &["vault", "doctor", "fix"][..],
    ] {
        let out = nask().args(path).arg("--help").output().unwrap();
        assert!(
            out.status.success(),
            "{} --help failed: {}",
            path.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn help_text_reflects_post_hash_epic_reality() {
    // The HASH lint does not exist and `.nask/schema.yaml` is never written
    // (schema is built-in) — the help text must not advertise either.
    let lint = nask().args(["vault", "lint", "--help"]).output().unwrap();
    assert!(
        lint.status.success(),
        "lint --help: {}",
        String::from_utf8_lossy(&lint.stderr)
    );
    let lint_text = String::from_utf8_lossy(&lint.stdout);
    assert!(
        !lint_text.contains("content hash"),
        "lint help must not advertise the removed HASH check: {lint_text}"
    );

    let create = nask().args(["doc", "create", "--help"]).output().unwrap();
    assert!(
        create.status.success(),
        "doc create --help: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let create_text = String::from_utf8_lossy(&create.stdout);
    assert!(
        !create_text.contains("schema.yaml"),
        "doc create help must not require .nask/schema.yaml: {create_text}"
    );
    assert!(
        create_text.contains("built-in"),
        "doc create help should point at the built-in schema: {create_text}"
    );
}

#[test]
fn doc_subcommands_parse_help() {
    for sub in [
        "create",
        "show",
        "list",
        "query",
        "toc",
        "line",
        "links",
        "delete",
        "edit",
        "import",
        "category",
        "codeblock",
        "details",
        "comment",
        "section",
        "table",
        "item",
        "callout",
        "link",
        "wikilink",
    ] {
        let out = nask().args(["doc", sub, "--help"]).output().unwrap();
        assert!(
            out.status.success(),
            "doc {sub} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn doc_link_and_wikilink_subcommands_parse_help() {
    for args in [
        "doc link add",
        "doc link edit",
        "doc link remove",
        "doc link list",
        "doc wikilink add",
        "doc wikilink edit",
        "doc wikilink remove",
        "doc wikilink list",
    ] {
        let out = nask().args(args.split(' ')).arg("--help").output().unwrap();
        assert!(
            out.status.success(),
            "{args} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn doc_item_and_callout_subcommands_parse_help() {
    for args in ["doc item add", "doc callout add"] {
        let out = nask().args(args.split(' ')).arg("--help").output().unwrap();
        assert!(
            out.status.success(),
            "{args} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn doc_details_subcommands_parse_help() {
    for sub in ["list", "add", "edit", "remove"] {
        let out = nask()
            .args(["doc", "details", sub, "--help"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "doc details {sub} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn doc_writer_ops_keep_history_last_and_lint_clean() {
    // `doc details add` and `doc section add --position end` must land
    // BEFORE `## History` (History-last invariant), the history append on
    // the next write must stay inside History, and the written doc must
    // lint without HISTORY/MD022 findings (the tool passes its own lint).
    let dir = temp_dir("writer-order");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Writer order"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let path = dir.join("docs/knowledge/writer-order.md");
    let file = fs::read_to_string(&path).unwrap();
    assert!(file.contains("## History"), "auto History: {file}");

    let version = read_doc_version(&dir, "writer-order");
    let details = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "details",
            "add",
            "writer-order",
            "--expect-version",
            &version,
            "--summary",
            "Why",
            "--content",
            "Because",
        ])
        .output()
        .unwrap();
    assert!(
        details.status.success(),
        "details add: {}",
        String::from_utf8_lossy(&details.stderr)
    );
    let version = read_doc_version(&dir, "writer-order");

    let section = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "section",
            "add",
            "writer-order",
            "--expect-version",
            &version,
            "--content",
            "## Appendix",
            "--position",
            "end",
        ])
        .output()
        .unwrap();
    assert!(
        section.status.success(),
        "section add: {}",
        String::from_utf8_lossy(&section.stderr)
    );

    // The second write appended an auto `updated` history entry: History
    // must still be the last section, entries contiguous, and the
    // details block + new section BEFORE it.
    let file = fs::read_to_string(&path).unwrap();
    let history_at = file.find("## History").expect("history present");
    let details_at = file.find("<details>").expect("details present");
    let appendix_at = file.find("# Appendix").expect("appendix present");
    assert!(
        details_at < history_at,
        "details block must precede History: {file}"
    );
    assert!(
        appendix_at < history_at,
        "appendix section must precede History: {file}"
    );
    let after_history = &file[history_at..];
    assert!(
        !after_history.contains("<details>") && !after_history.contains("Appendix"),
        "nothing may follow History: {file}"
    );
    assert!(
        after_history.contains("updated"),
        "the history append stays inside History: {file}"
    );

    // The tool's own write passes its own lint for the writer-order
    // rules: no HISTORY finding (History is last) and no MD022 (blank
    // lines between headings). A RELATED "no links" warning is
    // legitimate until real links are added (`doc related add`).
    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint", "docs/writer-order.md"])
        .output()
        .unwrap();
    let lint_text = String::from_utf8_lossy(&lint.stdout);
    assert!(
        !lint_text.contains("HISTORY") && !lint_text.contains("MD022"),
        "no HISTORY/MD022 findings: {lint_text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_table_subcommands_parse_help() {
    for sub in ["rows", "insert-row", "insert-column"] {
        let out = nask()
            .args(["doc", "table", sub, "--help"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "doc table {sub} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn doc_section_subcommands_parse_help() {
    for sub in ["read", "add", "move", "delete"] {
        let out = nask()
            .args(["doc", "section", sub, "--help"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "doc section {sub} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn doc_frontmatter_subcommands_parse_help() {
    for sub in ["get", "set", "set-json", "remove", "list"] {
        let out = nask()
            .args(["doc", "frontmatter", sub, "--help"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "doc frontmatter {sub} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// The full frontmatter-edit e2e: set/get/list/remove/set-json
/// with tricky values (`value:with:colons`, `# hash`, quotes, unicode),
/// YAML-verified edits, quoted storage in the file, the auto fields
/// refreshed, and the body preserved byte-for-byte (the only body delta
/// is the canonical auto `## History` entry every doc edit appends).
#[test]
fn doc_frontmatter_ops_e2e_in_temp_vault() {
    let dir = temp_dir("frontmatter-e2e");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Frontmatter e2e",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = docs_file(&dir, "frontmatter-e2e");
    let before = fs::read_to_string(&doc_path).unwrap();
    let body_before = before.split("---").nth(2).unwrap_or_default().to_string();
    let updated_before = frontmatter_updated(&before);

    // Tricky values: colons, a leading `#`, quotes, unicode.
    let mut version = read_doc_version(&dir, "frontmatter-e2e");
    let set_colon = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "frontmatter-e2e",
            "--expect-version",
            &version,
            "note",
            "value:with:colons",
        ])
        .output()
        .unwrap();
    assert!(
        set_colon.status.success(),
        "set colons: {}",
        String::from_utf8_lossy(&set_colon.stderr)
    );
    version = read_doc_version(&dir, "frontmatter-e2e");
    let set_hash = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "frontmatter-e2e",
            "--expect-version",
            &version,
            "hashfield",
            "# hash",
        ])
        .output()
        .unwrap();
    assert!(
        set_hash.status.success(),
        "set hash: {}",
        String::from_utf8_lossy(&set_hash.stderr)
    );
    version = read_doc_version(&dir, "frontmatter-e2e");
    let set_quoted = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "frontmatter-e2e",
            "--expect-version",
            &version,
            "quoted",
            "say \"hi\"",
        ])
        .output()
        .unwrap();
    assert!(
        set_quoted.status.success(),
        "set quotes: {}",
        String::from_utf8_lossy(&set_quoted.stderr)
    );
    version = read_doc_version(&dir, "frontmatter-e2e");
    let set_unicode = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "frontmatter-e2e",
            "--expect-version",
            &version,
            "uni",
            "ünïcødé 日本語",
        ])
        .output()
        .unwrap();
    assert!(
        set_unicode.status.success(),
        "set unicode: {}",
        String::from_utf8_lossy(&set_unicode.stderr)
    );

    // get returns the YAML-serialized values (the SHA-256 version token
    // is appended as a footer so a human or scraper can pipe it into a
    // subsequent mutating call).
    for (field, expected) in [
        ("note", "value:with:colons"),
        ("hashfield", "'# hash'"),
        ("quoted", "say \"hi\""),
        ("uni", "ünïcødé 日本語"),
    ] {
        let got = nask()
            .current_dir(&dir)
            .args(["doc", "frontmatter", "get", "frontmatter-e2e", field])
            .output()
            .unwrap();
        assert!(
            got.status.success(),
            "get {field}: {}",
            String::from_utf8_lossy(&got.stderr)
        );
        let stdout = String::from_utf8_lossy(&got.stdout);
        let trimmed = stdout.trim_end();
        // The body line keeps the YAML value; the last line carries
        // the SHA-256 token.
        let (body, version_line) = trimmed.rsplit_once('\n').unwrap_or((trimmed, ""));
        assert_eq!(body, expected, "get {field} value");
        assert!(
            version_line.starts_with("version: sha256:"),
            "get {field} must end with version footer: {stdout}"
        );
    }

    // YAML value semantics: flow lists round-trip.
    let version = read_doc_version(&dir, "frontmatter-e2e");
    let set_list = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "frontmatter-e2e",
            "--expect-version",
            &version,
            "tags",
            "[a, b]",
        ])
        .output()
        .unwrap();
    assert!(
        set_list.status.success(),
        "set list: {}",
        String::from_utf8_lossy(&set_list.stderr)
    );
    let got = nask()
        .current_dir(&dir)
        .args(["doc", "frontmatter", "get", "frontmatter-e2e", "tags"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&got.stdout);
    let trimmed = stdout.trim_end();
    let (body, version_line) = trimmed.rsplit_once('\n').unwrap_or((trimmed, ""));
    assert_eq!(body, "- a\n- b", "list value");
    assert!(
        version_line.starts_with("version: sha256:"),
        "frontmatter get must end with version footer: {stdout}"
    );

    // The string-needing-quotes value is stored QUOTED in the .md file.
    let after = fs::read_to_string(&doc_path).unwrap();
    assert!(
        after.contains("hashfield: \"# hash\""),
        "quoted storage required: {after}"
    );

    // list shows every field.
    let listed = nask()
        .current_dir(&dir)
        .args(["doc", "frontmatter", "list", "frontmatter-e2e"])
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout);
    for field in ["note:", "hashfield:", "quoted:", "uni:", "tags:"] {
        assert!(listed.contains(field), "list missing {field}: {listed}");
    }

    // remove drops a field; a second remove is a no-op.
    let version = read_doc_version(&dir, "frontmatter-e2e");
    let removed = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "remove",
            "frontmatter-e2e",
            "--expect-version",
            &version,
            "uni",
        ])
        .output()
        .unwrap();
    assert!(
        removed.status.success(),
        "remove: {}",
        String::from_utf8_lossy(&removed.stderr)
    );
    let got = nask()
        .current_dir(&dir)
        .args(["doc", "frontmatter", "get", "frontmatter-e2e", "uni"])
        .output()
        .unwrap();
    // The version footer still rides along; an absent field prints a
    // loud marker — silent-empty is indistinguishable from an
    // empty-string value.
    let stdout = String::from_utf8_lossy(&got.stdout);
    let trimmed = stdout.trim_end();
    let (body, version_line) = if let Some((body, version)) = trimmed.rsplit_once('\n') {
        (body, version)
    } else {
        // Empty body: the whole trimmed line is the version footer.
        ("", trimmed)
    };
    assert_eq!(
        body, "uni: <absent>",
        "removed field prints the loud absent marker, never silent-empty: {stdout}"
    );
    assert!(
        version_line.starts_with("version: sha256:"),
        "frontmatter get must end with version footer: {stdout}"
    );

    // set-json merges a nested object.
    let version = read_doc_version(&dir, "frontmatter-e2e");
    let merged = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set-json",
            "frontmatter-e2e",
            "--expect-version",
            &version,
            r#"{"a":1,"nested":{"b":true}}"#,
        ])
        .output()
        .unwrap();
    assert!(
        merged.status.success(),
        "set-json: {}",
        String::from_utf8_lossy(&merged.stderr)
    );
    let after = fs::read_to_string(&doc_path).unwrap();
    assert!(
        after.contains("nested:\n  b: true"),
        "nested JSON becomes nested YAML: {after}"
    );

    // The doc still re-validates cleanly (schema + FRONTMATTER rules).
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "validate: {}",
        String::from_utf8_lossy(&validate.stdout)
    );

    // The managed pair moves with content changes only: a frontmatter-only
    // edit leaves `updated` exactly where it was, so the last History
    // entry and `updated` stay equal.
    let final_file = fs::read_to_string(&doc_path).unwrap();
    let updated_after = frontmatter_updated(&final_file);
    assert_eq!(
        updated_before, updated_after,
        "a frontmatter-only write must not move `updated`"
    );
    // The obsolete derived keys are never emitted.
    assert!(!final_file.contains("content_hash"), "{final_file}");
    assert!(!final_file.contains("word_count"), "{final_file}");

    // The body is byte-identical: the canonical auto `## History` entry
    // is appended only when the content changes.
    let body_after = final_file
        .split("---")
        .nth(2)
        .unwrap_or_default()
        .to_string();
    assert!(
        body_after.starts_with(body_before.trim_end()),
        "original body must be preserved verbatim:\nBEFORE: {body_before}\nAFTER: {body_after}"
    );
    assert!(
        body_after.contains("## History"),
        "the only body delta is the auto History section: {body_after}"
    );

    // Error cases: malformed YAML value, non-object JSON, unknown doc.
    let version = read_doc_version(&dir, "frontmatter-e2e");
    let bad = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "frontmatter-e2e",
            "--expect-version",
            &version,
            "bad",
            "[a, b",
        ])
        .output()
        .unwrap();
    assert!(!bad.status.success(), "malformed YAML must fail loudly");
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("--string"),
        "hint in error: {}",
        String::from_utf8_lossy(&bad.stderr)
    );
    let not_object = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set-json",
            "frontmatter-e2e",
            "--expect-version",
            &version,
            "[1]",
        ])
        .output()
        .unwrap();
    assert!(!not_object.status.success(), "non-object JSON must fail");
    let unknown = nask()
        .current_dir(&dir)
        .args(["doc", "frontmatter", "set", "nope", "a", "b"])
        .output()
        .unwrap();
    assert!(!unknown.status.success(), "unknown doc must fail loudly");

    fs::remove_dir_all(&dir).ok();
}

/// The reserved-key guard: `doc frontmatter set` / `set-json` reject the
/// tool-managed keys (`id`, `type`) and malformed id values loudly,
/// leaving the doc untouched — CLI parity with the MCP tools and the
/// `doc create --field` guard.
#[test]
fn doc_frontmatter_set_reserved_keys_and_bad_ids_rejected() {
    let dir = temp_dir("frontmatter-guard");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Guard"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = dir.join("docs/knowledge/guard.md");
    let before = fs::read_to_string(&doc_path).unwrap();
    let id = before
        .split("---")
        .nth(1)
        .unwrap_or_default()
        .lines()
        .find_map(|line| line.strip_prefix("id: "))
        .unwrap_or_default()
        .to_string();
    assert!(!id.is_empty(), "doc must carry an id: {before}");

    // A well-formed id value is rejected as reserved (tool-managed); a
    // malformed id is an id-format error.
    let version = read_doc_version(&dir, "guard");
    let reserved_id = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "guard",
            "--expect-version",
            &version,
            "id",
        ])
        .arg(&id)
        .output()
        .unwrap();
    assert!(!reserved_id.status.success(), "id must be rejected");
    let err = String::from_utf8_lossy(&reserved_id.stderr);
    assert!(err.contains("id") && err.contains("reserved"), "{err}");
    let bad_id = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "guard",
            "--expect-version",
            &version,
            "id",
            "abc",
        ])
        .output()
        .unwrap();
    assert!(!bad_id.status.success(), "malformed id must be rejected");
    assert!(
        String::from_utf8_lossy(&bad_id.stderr).contains("invalid id format"),
        "{}",
        String::from_utf8_lossy(&bad_id.stderr)
    );

    // `type` is reserved on both set and set-json.
    let reserved_type = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "guard",
            "--expect-version",
            &version,
            "type",
            "doc",
        ])
        .output()
        .unwrap();
    assert!(!reserved_type.status.success(), "type must be rejected");
    assert!(
        String::from_utf8_lossy(&reserved_type.stderr).contains("reserved"),
        "{}",
        String::from_utf8_lossy(&reserved_type.stderr)
    );
    let json_type = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set-json",
            "guard",
            "--expect-version",
            &version,
            r#"{"type": "doc"}"#,
        ])
        .output()
        .unwrap();
    assert!(!json_type.status.success(), "json type must be rejected");
    let json_id = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set-json",
            "guard",
            "--expect-version",
            &version,
        ])
        .arg(format!(r#"{{"id": "{id}"}}"#))
        .output()
        .unwrap();
    assert!(!json_id.status.success(), "json id must be rejected");

    // Nothing was written: the doc is untouched and still valid.
    let after = fs::read_to_string(&doc_path).unwrap();
    assert_eq!(after, before, "doc must be byte-identical after rejections");
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "validate: {}",
        String::from_utf8_lossy(&validate.stdout)
    );

    // Legitimate user keys still set fine.
    let version = read_doc_version(&dir, "guard");
    let ok = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "guard",
            "--expect-version",
            &version,
            "owner",
            "alice",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "legitimate set: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let after = fs::read_to_string(&doc_path).unwrap();
    assert!(after.contains("owner: \"alice\""), "owner set: {after}");

    fs::remove_dir_all(&dir).ok();
}

/// The `updated:` value from a doc file, or "" when absent.
fn frontmatter_updated(text: &str) -> String {
    text.split("---")
        .nth(1)
        .unwrap_or_default()
        .lines()
        .find_map(|line| {
            line.strip_prefix("updated:")
                .map(str::trim)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

#[test]
fn doc_section_ops_roundtrip_in_temp_vault() {
    let dir = temp_dir("section-ops");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Section ops",
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut create = create;
    create
        .stdin
        .take()
        .unwrap()
        .write_all(b"# Alpha\n\nintro\n\n## Beta\n\nb\n")
        .unwrap();
    let created = create.wait_with_output().unwrap();
    assert!(
        created.status.success(),
        "create: {}",
        String::from_utf8_lossy(&created.stderr)
    );

    let read = nask()
        .current_dir(&dir)
        .args(["doc", "section", "read", "section-ops", "Alpha"])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "read: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let text = String::from_utf8_lossy(&read.stdout);
    assert!(text.contains("# Alpha"), "{text}");
    assert!(text.contains("## Beta"), "{text}");
    let mut version = read_doc_version(&dir, "section-ops");

    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "section",
            "add",
            "section-ops",
            "--expect-version",
            &version,
            "--content",
            "### Gamma\ng\n",
            "Alpha",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    version = read_doc_version(&dir, "section-ops");
    let file = fs::read_to_string(docs_file(&dir, "section-ops")).unwrap();
    assert!(file.contains("## Gamma"), "level normalization: {file}");

    let moved = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "section",
            "move",
            "section-ops",
            "--expect-version",
            &version,
            "--from",
            "Alpha",
            "--from",
            "Gamma",
            "--to",
            "Alpha",
            "--to",
            "Beta",
        ])
        .output()
        .unwrap();
    assert!(
        moved.status.success(),
        "move: {}",
        String::from_utf8_lossy(&moved.stderr)
    );
    version = read_doc_version(&dir, "section-ops");

    let deleted = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "section",
            "delete",
            "section-ops",
            "--expect-version",
            &version,
            "Alpha",
            "Gamma",
        ])
        .output()
        .unwrap();
    assert!(
        deleted.status.success(),
        "delete: {}",
        String::from_utf8_lossy(&deleted.stderr)
    );
    let file = fs::read_to_string(docs_file(&dir, "section-ops")).unwrap();
    assert!(
        !file.contains("Gamma"),
        "deleted section must be gone: {file}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_section_add_rejects_stale_version_before_missing_target() {
    let dir = temp_dir("section-stale-target");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Section stale target",
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut create = create;
    create
        .stdin
        .take()
        .unwrap()
        .write_all(b"# Alpha\n\nintro\n")
        .unwrap();
    let created = create.wait_with_output().unwrap();
    assert!(
        created.status.success(),
        "create: {}",
        String::from_utf8_lossy(&created.stderr)
    );

    let path = docs_file(&dir, "section-stale-target");
    let before = fs::read_to_string(&path).unwrap();
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "section",
            "add",
            "section-stale-target",
            "--expect-version",
            "sha256:stale",
            "--content",
            "# New\n\nx\n",
            "NoSuchSection",
        ])
        .output()
        .unwrap();
    assert!(!add.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&add.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    assert!(stderr.contains("re-read"), "read-again guidance: {stderr}");
    assert!(
        !stderr.contains("section not found"),
        "version validation must precede target validation: {stderr}"
    );
    assert_eq!(before, fs::read_to_string(&path).unwrap());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_section_add_after_missing_section_fails_loudly() {
    let dir = temp_dir("section-add-missing");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Section add missing",
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut create = create;
    create
        .stdin
        .take()
        .unwrap()
        .write_all(b"# Alpha\n\nintro\n\n## History\n\nh\n")
        .unwrap();
    let created = create.wait_with_output().unwrap();
    assert!(
        created.status.success(),
        "create: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let before = fs::read_to_string(docs_file(&dir, "section-add-missing")).unwrap();
    let version = read_doc_version(&dir, "section-add-missing");

    // `--position after` with an unresolvable anchor must fail loudly and
    // leave the doc untouched — not silently append at the end.
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "section",
            "add",
            "section-add-missing",
            "--expect-version",
            &version,
            "--content",
            "# New\n\nx\n",
            "--position",
            "after",
            "NoSuchSection",
        ])
        .output()
        .unwrap();
    assert!(
        !add.status.success(),
        "missing anchor must exit non-zero: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let stderr = String::from_utf8_lossy(&add.stderr);
    assert!(
        stderr.contains("section not found"),
        "loud SectionNotFound: {stderr}"
    );
    assert!(
        stderr.contains("NoSuchSection"),
        "error names the anchor: {stderr}"
    );
    let after = fs::read_to_string(docs_file(&dir, "section-add-missing")).unwrap();
    assert_eq!(before, after, "doc must be untouched on failure");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_table_mutators_require_current_version_and_report_new_version() {
    let dir = temp_dir("table-versioned");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Table versioned",
        "# Report\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n",
    );
    let path = docs_file(&dir, "table-versioned");
    let _before = fs::read_to_string(&path).unwrap();

    // `table insert-row` is a relaxed append class — the tokenless
    // call applies through the in-call CAS-RMW.
    let missing = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "table",
            "insert-row",
            "table-versioned",
            "--row",
            "b",
            "--row",
            "2",
            "Report",
        ])
        .output()
        .unwrap();
    assert!(
        missing.status.success(),
        "a relaxed class applies without a token: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    assert!(
        fs::read_to_string(&path).unwrap().contains("| b | 2 |"),
        "the tokenless row landed"
    );
    let after_tokenless = fs::read_to_string(&path).unwrap();

    let stale = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "table",
            "insert-row",
            "table-versioned",
            "--expect-version",
            "sha256:stale",
            "--row",
            "b",
            "--row",
            "2",
            "NoSuchSection",
        ])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    assert!(
        !stderr.contains("section not found"),
        "target was resolved first: {stderr}"
    );
    assert_eq!(after_tokenless, fs::read_to_string(&path).unwrap());

    let mut version = read_doc_version(&dir, "table-versioned");
    let inserted = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "table",
            "insert-row",
            "table-versioned",
            "--expect-version",
            &version,
            "--row",
            "c",
            "--row",
            "3",
            "Report",
        ])
        .output()
        .unwrap();
    assert!(
        inserted.status.success(),
        "insert row: {}",
        String::from_utf8_lossy(&inserted.stderr)
    );
    let output = String::from_utf8_lossy(&inserted.stdout);
    let new_version = output
        .lines()
        .find_map(|line| line.strip_prefix("version: "))
        .expect("insert row version");
    assert_ne!(new_version, version);
    version = new_version.to_string();

    let column = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "table",
            "insert-column",
            "table-versioned",
            "--expect-version",
            &version,
            "--header",
            "Status",
            "--value",
            "ok",
            "--value",
            "done",
            "--value",
            "again",
            "Report",
        ])
        .output()
        .unwrap();
    assert!(
        column.status.success(),
        "insert column: {}",
        String::from_utf8_lossy(&column.stderr)
    );
    // (the column arm carries THREE rows now — the tokenless row and the
    // supplied one both landed; three values keep the arity check green.)
    assert!(
        String::from_utf8_lossy(&column.stdout).contains("version: sha256:"),
        "column version: {}",
        String::from_utf8_lossy(&column.stdout)
    );
    assert!(fs::read_to_string(&path).unwrap().contains("| Status |"));
    fs::remove_dir_all(&dir).ok();
}

// Element-wrapper version-token contract. Every element
// mutator (item, callout, link, wikilink, codeblock, details, comment,
// frontmatter set/set-json/remove, category set) MUST require a
// non-optional caller `version`; a missing/stale token is rejected
// before any write, and a current token + invalid target still reports
// the target error. Successful writes advance the version; no-op writes
// return the unchanged version.

// ---- doc item add ----------------------------------------------------------

#[test]
fn doc_item_add_rejects_missing_or_stale_version_before_target() {
    let dir = temp_dir("item-versioned");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Item versioned", "# Notes\n\nfirst item\n");
    let path = docs_file(&dir, "item-versioned");
    let _before = fs::read_to_string(&path).unwrap();

    // `item add` is a relaxed append class — the missing token is no
    // longer a rejection; the seam's internal in-call CAS-RMW applies
    // the intent (against the token of the bytes it read). The bad
    // SECTION still rejects (its own validation), so target the real
    // section and let the tokenless call apply.
    let tokenless = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "item",
            "add",
            "item-versioned",
            "--item",
            "tokenless",
            "Notes",
        ])
        .output()
        .unwrap();
    assert!(
        tokenless.status.success(),
        "a relaxed class applies without a token: {}",
        String::from_utf8_lossy(&tokenless.stderr)
    );
    assert!(
        fs::read_to_string(&path).unwrap().contains("tokenless"),
        "the tokenless add landed"
    );
    let after_tokenless = fs::read_to_string(&path).unwrap();

    let stale = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "item",
            "add",
            "item-versioned",
            "--expect-version",
            "sha256:stale",
            "--item",
            "x",
            "NoSuchSection",
        ])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    assert!(
        !stderr.contains("section not found"),
        "target was resolved first: {stderr}"
    );
    assert_eq!(after_tokenless, fs::read_to_string(&path).unwrap());

    let version = read_doc_version(&dir, "item-versioned");
    let invalid_target = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "item",
            "add",
            "item-versioned",
            "--expect-version",
            &version,
            "--item",
            "x",
            "NoSuchSection",
        ])
        .output()
        .unwrap();
    assert!(
        !invalid_target.status.success(),
        "current version + invalid target must fail at target"
    );
    let stderr = String::from_utf8_lossy(&invalid_target.stderr);
    assert!(
        stderr.contains("section") || stderr.contains("not found"),
        "target error surfaces after version: {stderr}"
    );
    assert_eq!(after_tokenless, fs::read_to_string(&path).unwrap());

    let ok = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "item",
            "add",
            "item-versioned",
            "--expect-version",
            &version,
            "--item",
            "appended",
            "Notes",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "valid add: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok.stdout);
    let new_version = stdout
        .lines()
        .find_map(|line| line.strip_prefix("version: "))
        .expect("new version line");
    assert_ne!(new_version, version, "version advances on success");
    fs::remove_dir_all(&dir).ok();
}

// ---- doc callout add -------------------------------------------------------

#[test]
fn doc_callout_add_rejects_missing_or_stale_version_before_target() {
    let dir = temp_dir("callout-versioned");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Callout versioned", "# Notes\n\ntext\n");
    let path = docs_file(&dir, "callout-versioned");
    let _before = fs::read_to_string(&path).unwrap();

    // `callout add` is a relaxed append class — the tokenless
    // call applies through the in-call CAS-RMW.
    let tokenless = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "callout",
            "add",
            "callout-versioned",
            "--kind",
            "NOTE",
            "--text",
            "tokenless",
            "Notes",
        ])
        .output()
        .unwrap();
    assert!(
        tokenless.status.success(),
        "a relaxed class applies without a token: {}",
        String::from_utf8_lossy(&tokenless.stderr)
    );
    assert!(
        fs::read_to_string(&path).unwrap().contains("tokenless"),
        "the tokenless callout landed"
    );
    let after_tokenless = fs::read_to_string(&path).unwrap();

    let stale = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "callout",
            "add",
            "callout-versioned",
            "--expect-version",
            "sha256:stale",
            "--kind",
            "NOTE",
            "--text",
            "t",
            "NoSuchSection",
        ])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    assert!(
        !stderr.contains("section not found"),
        "target was resolved first: {stderr}"
    );
    assert_eq!(after_tokenless, fs::read_to_string(&path).unwrap());

    let version = read_doc_version(&dir, "callout-versioned");
    let ok = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "callout",
            "add",
            "callout-versioned",
            "--expect-version",
            &version,
            "--kind",
            "NOTE",
            "--text",
            "t",
            "Notes",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "valid add: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok.stdout);
    let new_version = stdout
        .lines()
        .find_map(|line| line.strip_prefix("version: "))
        .expect("new version line");
    assert_ne!(new_version, version, "version advances on success");
    fs::remove_dir_all(&dir).ok();
}

// ---- doc link add / edit / remove ------------------------------------------

#[test]
fn doc_link_add_edit_remove_reject_missing_or_stale_version_before_target() {
    let dir = temp_dir("link-versioned");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Link versioned", "# Notes\n");
    let path = docs_file(&dir, "link-versioned");
    let _before = fs::read_to_string(&path).unwrap();

    let missing_add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "link",
            "add",
            "link-versioned",
            "--label",
            "site",
            "--uri",
            "https://example.test",
            "Notes",
        ])
        .output()
        .unwrap();
    // `link add` is a relaxed append class — the tokenless call
    // applies through the in-call CAS-RMW.
    assert!(
        missing_add.status.success(),
        "a relaxed class applies without a token: {}",
        String::from_utf8_lossy(&missing_add.stderr)
    );
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("https://example.test"),
        "the tokenless add landed"
    );
    let after_tokenless = fs::read_to_string(&path).unwrap();

    let stale_add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "link",
            "add",
            "link-versioned",
            "--expect-version",
            "sha256:stale",
            "--label",
            "site",
            "--uri",
            "https://example.test",
            "NoSuchSection",
        ])
        .output()
        .unwrap();
    assert!(!stale_add.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale_add.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    assert_eq!(after_tokenless, fs::read_to_string(&path).unwrap());

    let version = read_doc_version(&dir, "link-versioned");
    let ok_add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "link",
            "add",
            "link-versioned",
            "--expect-version",
            &version,
            "--label",
            "site",
            "--uri",
            "https://example.test",
            "Notes",
        ])
        .output()
        .unwrap();
    assert!(
        ok_add.status.success(),
        "valid add: {}",
        String::from_utf8_lossy(&ok_add.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok_add.stdout);
    let new_version = stdout
        .lines()
        .find_map(|line| line.strip_prefix("version: "))
        .expect("new version line")
        .to_string();
    assert_ne!(new_version, version, "version advances on add");

    let stale_edit = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "link",
            "edit",
            "link-versioned",
            "--expect-version",
            "sha256:stale",
            "--index",
            "1",
            "--label",
            "renamed",
            "Notes",
        ])
        .output()
        .unwrap();
    assert!(!stale_edit.status.success(), "stale edit must fail");
    let stderr = String::from_utf8_lossy(&stale_edit.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");

    let stale_remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "link",
            "remove",
            "link-versioned",
            "--expect-version",
            "sha256:stale",
            "--index",
            "1",
            "Notes",
        ])
        .output()
        .unwrap();
    assert!(!stale_remove.status.success(), "stale remove must fail");
    let stderr = String::from_utf8_lossy(&stale_remove.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    fs::remove_dir_all(&dir).ok();
}

// ---- doc wikilink add / edit / remove ---------------------------------------

#[test]
fn doc_wikilink_add_edit_remove_reject_missing_or_stale_version_before_target() {
    let dir = temp_dir("wikilink-versioned");
    init_ok(&dir);
    // A second doc for a valid wikilink target.
    create_doc_with_body(&dir, "doc", "Target", "# Target\n");
    create_doc_with_body(&dir, "doc", "Wikilink versioned", "# Notes\n");
    let path = docs_file(&dir, "wikilink-versioned");
    let _before = fs::read_to_string(&path).unwrap();

    // `wikilink add` is a relaxed append class — the tokenless
    // call applies through the in-call CAS-RMW.
    let missing = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "wikilink",
            "add",
            "wikilink-versioned",
            "--target",
            "target",
            "Notes",
        ])
        .output()
        .unwrap();
    assert!(
        missing.status.success(),
        "a relaxed class applies without a token: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    assert!(
        fs::read_to_string(&path).unwrap().contains("[[target]]"),
        "the tokenless wikilink landed"
    );
    let after_tokenless = fs::read_to_string(&path).unwrap();

    let stale = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "wikilink",
            "add",
            "wikilink-versioned",
            "--expect-version",
            "sha256:stale",
            "--target",
            "target",
            "NoSuchSection",
        ])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    assert_eq!(after_tokenless, fs::read_to_string(&path).unwrap());

    let version = read_doc_version(&dir, "wikilink-versioned");
    let ok = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "wikilink",
            "add",
            "wikilink-versioned",
            "--expect-version",
            &version,
            "--target",
            "target",
            "Notes",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "valid add: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok.stdout);
    let new_version = stdout
        .lines()
        .find_map(|line| line.strip_prefix("version: "))
        .expect("new version line")
        .to_string();
    assert_ne!(new_version, version, "version advances on success");

    let stale_edit = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "wikilink",
            "edit",
            "wikilink-versioned",
            "--expect-version",
            "sha256:stale",
            "--index",
            "1",
            "--target",
            "target",
            "Notes",
        ])
        .output()
        .unwrap();
    assert!(!stale_edit.status.success(), "stale edit must fail");
    let stderr = String::from_utf8_lossy(&stale_edit.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");

    let stale_remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "wikilink",
            "remove",
            "wikilink-versioned",
            "--expect-version",
            "sha256:stale",
            "--index",
            "1",
            "Notes",
        ])
        .output()
        .unwrap();
    assert!(!stale_remove.status.success(), "stale remove must fail");
    let stderr = String::from_utf8_lossy(&stale_remove.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    fs::remove_dir_all(&dir).ok();
}

// ---- doc codeblock add / edit / remove --------------------------------------

#[test]
fn doc_codeblock_add_edit_remove_reject_missing_or_stale_version() {
    let dir = temp_dir("codeblock-versioned");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Codeblock versioned",
        "# Code\n\n```rust\nlet a = 1;\n```\n",
    );
    let path = docs_file(&dir, "codeblock-versioned");

    // Append-mode `codeblock add` is a relaxed class — the tokenless
    // call applies through the in-call CAS-RMW (matching its sibling
    // `details add` and the MCP face).
    let missing = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "add",
            "codeblock-versioned",
            "--lang",
            "rust",
            "--content",
            "let b = 2;",
        ])
        .output()
        .unwrap();
    assert!(
        missing.status.success(),
        "append-mode add must apply without a token: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    assert!(
        fs::read_to_string(&path).unwrap().contains("let b = 2;"),
        "the tokenless codeblock landed"
    );
    let after_tokenless = fs::read_to_string(&path).unwrap();

    // The index-addressed form stays mandatory.
    let indexed = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "add",
            "codeblock-versioned",
            "--index",
            "1",
            "--lang",
            "rust",
            "--content",
            "let c = 3;",
        ])
        .output()
        .unwrap();
    assert!(!indexed.status.success(), "index-add without a token fails");
    assert!(
        String::from_utf8_lossy(&indexed.stderr).contains("missing version token"),
        "the index-add rejection is the typed required class: {}",
        String::from_utf8_lossy(&indexed.stderr)
    );
    assert_eq!(after_tokenless, fs::read_to_string(&path).unwrap());

    let stale = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "add",
            "codeblock-versioned",
            "--expect-version",
            "sha256:stale",
            "--lang",
            "rust",
            "--content",
            "let b = 2;",
        ])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    assert_eq!(after_tokenless, fs::read_to_string(&path).unwrap());

    let version = read_doc_version(&dir, "codeblock-versioned");
    let ok = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "add",
            "codeblock-versioned",
            "--expect-version",
            &version,
            "--lang",
            "rust",
            "--content",
            "let b = 2;",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "valid add: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok.stdout);
    let new_version = stdout
        .lines()
        .find_map(|line| line.strip_prefix("version: "))
        .expect("new version line")
        .to_string();
    assert_ne!(new_version, version, "version advances on success");

    let stale_edit = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "edit",
            "codeblock-versioned",
            "--expect-version",
            "sha256:stale",
            "1",
            "--content",
            "let c = 3;",
        ])
        .output()
        .unwrap();
    assert!(!stale_edit.status.success(), "stale edit must fail");
    let stderr = String::from_utf8_lossy(&stale_edit.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");

    let stale_remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "remove",
            "codeblock-versioned",
            "--expect-version",
            "sha256:stale",
            "1",
        ])
        .output()
        .unwrap();
    assert!(!stale_remove.status.success(), "stale remove must fail");
    let stderr = String::from_utf8_lossy(&stale_remove.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    fs::remove_dir_all(&dir).ok();
}

// ---- doc details add / edit / remove ----------------------------------------

#[test]
fn doc_details_add_edit_remove_reject_missing_or_stale_version() {
    let dir = temp_dir("details-versioned");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Details versioned", "# Details\n");
    let path = docs_file(&dir, "details-versioned");
    let _before = fs::read_to_string(&path).unwrap();

    // Append-mode `details add` is a relaxed class — the tokenless
    // call applies through the in-call CAS-RMW.
    let missing = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "details",
            "add",
            "details-versioned",
            "--summary",
            "why?",
            "--content",
            "because.",
        ])
        .output()
        .unwrap();
    assert!(
        missing.status.success(),
        "a relaxed class applies without a token: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    assert!(
        fs::read_to_string(&path).unwrap().contains("why?"),
        "the tokenless details add landed"
    );
    let after_tokenless = fs::read_to_string(&path).unwrap();

    let stale = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "details",
            "add",
            "details-versioned",
            "--expect-version",
            "sha256:stale",
            "--summary",
            "why?",
            "--content",
            "because.",
        ])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    assert_eq!(after_tokenless, fs::read_to_string(&path).unwrap());

    let version = read_doc_version(&dir, "details-versioned");
    let ok = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "details",
            "add",
            "details-versioned",
            "--expect-version",
            &version,
            "--summary",
            "why?",
            "--content",
            "because.",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "valid add: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok.stdout);
    let new_version = stdout
        .lines()
        .find_map(|line| line.strip_prefix("version: "))
        .expect("new version line")
        .to_string();
    assert_ne!(new_version, version, "version advances on success");

    let stale_edit = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "details",
            "edit",
            "details-versioned",
            "--expect-version",
            "sha256:stale",
            "--index",
            "1",
            "--summary",
            "renamed",
        ])
        .output()
        .unwrap();
    assert!(!stale_edit.status.success(), "stale edit must fail");
    let stderr = String::from_utf8_lossy(&stale_edit.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");

    let stale_remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "details",
            "remove",
            "details-versioned",
            "--expect-version",
            "sha256:stale",
            "--index",
            "1",
        ])
        .output()
        .unwrap();
    assert!(!stale_remove.status.success(), "stale remove must fail");
    let stderr = String::from_utf8_lossy(&stale_remove.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    fs::remove_dir_all(&dir).ok();
}

// ---- doc comment add -------------------------------------------------------

#[test]
fn doc_comment_add_rejects_missing_or_stale_version() {
    let dir = temp_dir("comment-versioned");
    init_ok(&dir);
    // The body must not pre-claim the comments anchor (a
    // literal `# Comments` H1 collides with the injected `## Comments`
    // section — MD080) — the version contract is what rides here.
    create_doc_with_body(&dir, "doc", "Comment versioned", "# Comment versioned\n");
    let path = docs_file(&dir, "comment-versioned");
    let _before = fs::read_to_string(&path).unwrap();

    // `comment add` is a relaxed append class — the tokenless
    // call applies through the in-call CAS-RMW.
    let missing = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "add", "comment-versioned", "--body", "hi"])
        .output()
        .unwrap();
    assert!(
        missing.status.success(),
        "a relaxed class applies without a token: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    assert!(
        fs::read_to_string(&path).unwrap().contains("c1"),
        "the tokenless comment landed"
    );

    let stale = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "comment-versioned",
            "--expect-version",
            "sha256:stale",
            "--body",
            "hi",
        ])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    let after_tokenless = fs::read_to_string(&path).unwrap();
    assert_eq!(after_tokenless, fs::read_to_string(&path).unwrap());

    let version = read_doc_version(&dir, "comment-versioned");
    let ok = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "comment-versioned",
            "--expect-version",
            &version,
            "--body",
            "hi",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "valid add: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok.stdout);
    let new_version = stdout
        .lines()
        .find_map(|line| line.strip_prefix("version: "))
        .expect("new version line")
        .to_string();
    assert_ne!(new_version, version, "version advances on success");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_comment_add_absorbs_prose_after_the_comments_section() {
    // Under the v2 grammar the section is positional: prose after the
    // managed span (no terminator heading) belongs to the last element's
    // body, so the add succeeds and the prose survives inside it.
    let dir = temp_dir("doc-comments-prose");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Comments prose", "# Comments prose\n");
    let path = docs_file(&dir, "comments-prose");

    let version = read_doc_version(&dir, "comments-prose");
    let first = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "comments-prose",
            "--expect-version",
            &version,
            "--body",
            "a doc comment",
        ])
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "first add: {}",
        String::from_utf8_lossy(&first.stderr)
    );

    let with_prose = format!(
        "{}\nProse after the doc comments block.\n",
        fs::read_to_string(&path).unwrap()
    );
    fs::write(&path, &with_prose).unwrap();
    let before = fs::read(&path).unwrap();
    let version = read_doc_version(&dir, "comments-prose");
    let refused = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "comments-prose",
            "--expect-version",
            &version,
            "--body",
            "second doc comment",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&refused.stdout);
    assert!(refused.status.success(), "the add must succeed: {stdout}");
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("Prose after the doc comments block."),
        "the prose survives inside the section: {}",
        fs::read_to_string(&path).unwrap()
    );
    assert_ne!(fs::read(&path).unwrap(), before, "the section is rewritten");

    // The prose round-trips as part of the first comment's body, so the
    // read-one surface reports it rather than dropping it (the listing is
    // index-only and carries no bodies).
    let shown = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "show", "comments-prose", "c1"])
        .output()
        .unwrap();
    assert!(
        shown.status.success(),
        "show: {}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let shown_text = String::from_utf8_lossy(&shown.stdout);
    assert!(
        shown_text.contains("a doc comment"),
        "the original body is reported: {shown_text}"
    );
    assert!(
        shown_text.contains("Prose after the doc comments block."),
        "the absorbed prose is reported with its element: {shown_text}"
    );
    let _ = before;

    // Control: an ordinary section without stray content still writes.
    let canonical = fs::read_to_string(&path).unwrap();
    fs::write(&path, &canonical).unwrap();
    let version = read_doc_version(&dir, "comments-prose");
    let ok = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "comments-prose",
            "--expect-version",
            &version,
            "--body",
            "second doc comment",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "the canonical section still writes: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---- doc frontmatter set / set-json / remove -------------------------------

#[test]
fn doc_frontmatter_set_set_json_remove_reject_missing_or_stale_version() {
    let dir = temp_dir("frontmatter-versioned");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Frontmatter versioned", "# Body\n");
    let path = docs_file(&dir, "frontmatter-versioned");
    let before = fs::read_to_string(&path).unwrap();

    let missing_set = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "frontmatter-versioned",
            "tag",
            "alpha",
        ])
        .output()
        .unwrap();
    assert!(!missing_set.status.success(), "missing version must fail");
    assert!(
        String::from_utf8_lossy(&missing_set.stderr).contains("--expect-version"),
        "missing version guidance: {}",
        String::from_utf8_lossy(&missing_set.stderr)
    );

    let missing_set_json = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set-json",
            "frontmatter-versioned",
            r#"{"tag":"alpha"}"#,
        ])
        .output()
        .unwrap();
    assert!(
        !missing_set_json.status.success(),
        "missing version must fail"
    );
    assert!(
        String::from_utf8_lossy(&missing_set_json.stderr).contains("--expect-version"),
        "missing version guidance: {}",
        String::from_utf8_lossy(&missing_set_json.stderr)
    );

    let missing_remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "remove",
            "frontmatter-versioned",
            "tag",
        ])
        .output()
        .unwrap();
    assert!(
        !missing_remove.status.success(),
        "missing version must fail"
    );
    assert!(
        String::from_utf8_lossy(&missing_remove.stderr).contains("--expect-version"),
        "missing version guidance: {}",
        String::from_utf8_lossy(&missing_remove.stderr)
    );

    let stale_set = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "frontmatter-versioned",
            "--expect-version",
            "sha256:stale",
            "tag",
            "alpha",
        ])
        .output()
        .unwrap();
    assert!(!stale_set.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale_set.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    assert_eq!(before, fs::read_to_string(&path).unwrap());

    let stale_set_json = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set-json",
            "frontmatter-versioned",
            "--expect-version",
            "sha256:stale",
            r#"{"tag":"alpha"}"#,
        ])
        .output()
        .unwrap();
    assert!(!stale_set_json.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale_set_json.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");

    let stale_remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "remove",
            "frontmatter-versioned",
            "--expect-version",
            "sha256:stale",
            "tag",
        ])
        .output()
        .unwrap();
    assert!(!stale_remove.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale_remove.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");

    let version = read_doc_version(&dir, "frontmatter-versioned");
    let ok_set = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "set",
            "frontmatter-versioned",
            "--expect-version",
            &version,
            "tag",
            "alpha",
        ])
        .output()
        .unwrap();
    assert!(
        ok_set.status.success(),
        "valid set: {}",
        String::from_utf8_lossy(&ok_set.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok_set.stdout);
    let new_version = stdout
        .lines()
        .find_map(|line| line.strip_prefix("version: "))
        .expect("new version line")
        .to_string();
    assert_ne!(new_version, version, "version advances on success");

    let next_version = read_doc_version(&dir, "frontmatter-versioned");
    let ok_remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "frontmatter",
            "remove",
            "frontmatter-versioned",
            "--expect-version",
            &next_version,
            "tag",
        ])
        .output()
        .unwrap();
    assert!(
        ok_remove.status.success(),
        "valid remove: {}",
        String::from_utf8_lossy(&ok_remove.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---- doc category set ------------------------------------------------------

#[test]
fn doc_category_set_rejects_missing_or_stale_version() {
    let dir = temp_dir("category-versioned");
    init_ok(&dir);
    // category set only operates on research-note docs (the
    // `category` frontmatter key is reserved for that type).
    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "research-note",
            "--title",
            "Category versioned",
            "--category",
            "standards",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let path = dir.join("docs/research/standards/category-versioned.md");
    let before = fs::read_to_string(&path).unwrap();

    let missing = nask()
        .current_dir(&dir)
        .args(["doc", "category", "set", "category-versioned", "alpha"])
        .output()
        .unwrap();
    assert!(!missing.status.success(), "missing version must fail");
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("--expect-version"),
        "missing version guidance: {}",
        String::from_utf8_lossy(&missing.stderr)
    );

    let stale = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "category",
            "set",
            "category-versioned",
            "--expect-version",
            "sha256:stale",
            "alpha",
        ])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "stale version must fail");
    let stderr = String::from_utf8_lossy(&stale.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    assert_eq!(before, fs::read_to_string(&path).unwrap());

    let version = read_doc_version(&dir, "category-versioned");
    let ok = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "category",
            "set",
            "category-versioned",
            "--expect-version",
            &version,
            "alpha",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "valid set: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_comment_subcommands_parse_help() {
    for sub in ["add", "list"] {
        let out = nask()
            .args(["doc", "comment", sub, "--help"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "doc comment {sub} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn issue_subcommands_parse_help() {
    for sub in [
        "create", "show", "list", "query", "update", "edit", "delete",
    ] {
        let out = nask().args(["issue", sub, "--help"]).output().unwrap();
        assert!(
            out.status.success(),
            "issue {sub} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn issue_update_status_moves_file_between_subdirs() {
    let dir = temp_dir("issue-move");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Move me"])
        .output()
        .unwrap();
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    assert!(id.starts_with("NASK-"));

    let open_path = issue_file(&dir, &id);
    assert!(open_path.is_file(), "create must land in issues/open/");
    assert!(
        !dir.join("issues")
            .join(open_path.file_name().unwrap())
            .exists(),
        "flat file must not exist"
    );

    let update = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        update.status.success(),
        "update: {}",
        String::from_utf8_lossy(&update.stderr)
    );
    assert!(!open_path.exists(), "file must move out of open/");
    let new_path = issue_file(&dir, &id);
    assert!(new_path.is_file(), "file must land in in_progress/");
    assert!(
        new_path.to_string_lossy().contains("in_progress"),
        "file must land in in_progress/"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_accepts_a_hand_edited_issue_file() {
    // A hand-edited file whose bytes differ from the
    // canonical render must update normally. The token comes from
    // `issue read` (the unified numbered read's raw-bytes seam).
    let dir = temp_dir("issue-hand-edit-seam");
    init_ok(&dir);
    let id = create_issue(&dir, "Hand edit seam");
    let path = issue_file(&dir, &id);
    let raw = fs::read_to_string(&path).unwrap();
    let edited = raw.replace("type: \"task\"", "type: task");
    assert_ne!(raw, edited, "the hand edit must change the bytes");
    fs::write(&path, &edited).unwrap();

    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "hand-edited update must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The canonicalization is loud: the raw-bytes match announces that
    // the file is being rewritten in canonical form.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("bytes differ from the canonical render")
            && stderr.contains("raw-bytes version token matched"),
        "the canonicalization note must be loud: {stderr}"
    );
    // The write canonicalizes the file (the double quotes are dropped).
    let after = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(
        after.contains("title: \"Hand edit seam\""),
        "the file must be re-rendered canonically: {after}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_comment_add_accepts_the_raw_token_of_a_hand_edited_issue_file() {
    // `issue comment add` desugars into the element-edit seam. A
    // hand-edited (un-canonicalized) file's raw token from `issue read`
    // must be accepted — canonical-only binding would stonewall the
    // read→edit loop once the quote-all policy made raw and canonical
    // tokens differ. The write canonicalizes the file.
    let dir = temp_dir("issue-comment-raw-seam");
    init_ok(&dir);
    let id = create_issue(&dir, "Comment raw seam");
    let path = issue_file(&dir, &id);
    let raw = fs::read_to_string(&path).unwrap();
    let edited = raw.replace("type: \"task\"", "type: task");
    assert_ne!(raw, edited, "the hand edit must change the bytes");
    fs::write(&path, &edited).unwrap();

    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "comment",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body",
            "raw token note",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "comment add on a hand-edited file must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let after = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(after.contains("raw token note"), "{after}");
    assert!(
        after.contains("type: \"task\""),
        "the write must canonicalize the file: {after}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_body_file_replaces_the_description_section() {
    // `issue update --body-file` replaces the full `## Description`,
    // mirroring the MCP `issue_update` body arg.
    let dir = temp_dir("issue-body-cli");
    nask().current_dir(&dir).arg("init").output().unwrap();

    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Body CLI", "--body-file", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut create = create;
    create
        .stdin
        .take()
        .unwrap()
        .write_all(b"Original CLI body.")
        .unwrap();
    let created = create.wait_with_output().unwrap();
    assert!(
        created.status.success(),
        "create: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let id = String::from_utf8_lossy(&created.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    assert!(
        id.starts_with("NASK-"),
        "create stdout {:?} stderr {:?} status {:?}",
        String::from_utf8_lossy(&created.stdout),
        String::from_utf8_lossy(&created.stderr),
        created.status
    );

    let body_path = dir.join("replacement.md");
    fs::write(
        &body_path,
        "## Description\n\nCLI replacement body.\n\nSecond para.",
    )
    .unwrap();
    let update = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body-file",
            body_path.to_str().unwrap(),
            "--allow-replace",
        ])
        .output()
        .unwrap();
    assert!(
        update.status.success(),
        "update: {}",
        String::from_utf8_lossy(&update.stderr)
    );

    let text = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(
        text.contains("## Description\n\nCLI replacement body.\n\nSecond para."),
        "replacement body in the Description container: {text}"
    );
    assert_eq!(text.matches("## Description").count(), 1, "{text}");
    assert!(
        !text.contains("Original CLI body."),
        "create body replaced: {text}"
    );
    // Frontmatter is untouched by the body edit.
    assert!(text.contains("type: \"task\""), "type preserved: {text}");
    assert!(
        text.contains("status: \"open\""),
        "status preserved: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_body_file_requires_allow_replace() {
    // The whole-container `--body-file` write refuses without
    // `--allow-replace`: the refusal names the opt-in, nothing is
    // written, and the opt-in lets the replacement proceed.
    let dir = temp_dir("issue-body-optin-cli");
    nask().current_dir(&dir).arg("init").output().unwrap();

    let create = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Opt-in CLI",
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut create = create;
    create
        .stdin
        .take()
        .unwrap()
        .write_all(b"## Context\n\nOriginal CLI sibling.")
        .unwrap();
    let created = create.wait_with_output().unwrap();
    assert!(
        created.status.success(),
        "create: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let id = String::from_utf8_lossy(&created.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    assert!(
        id.starts_with("NASK-"),
        "create stdout {:?}",
        String::from_utf8_lossy(&created.stdout)
    );

    let body_path = dir.join("replacement.md");
    fs::write(&body_path, "Replacement CLI body.").unwrap();
    let before = fs::read(issue_file(&dir, &id)).unwrap();

    let refused = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body-file",
            body_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !refused.status.success(),
        "the unguarded write must refuse: {}",
        String::from_utf8_lossy(&refused.stdout)
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("allow_replace"),
        "the refusal names the opt-in: {stderr}"
    );
    assert_eq!(
        fs::read(issue_file(&dir, &id)).unwrap(),
        before,
        "nothing written by the refusal"
    );

    let updated = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body-file",
            body_path.to_str().unwrap(),
            "--allow-replace",
        ])
        .output()
        .unwrap();
    assert!(
        updated.status.success(),
        "the opted-in write proceeds: {}",
        String::from_utf8_lossy(&updated.stderr)
    );
    let text = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(text.contains("Replacement CLI body."), "{text}");
    assert!(
        !text.contains("Original CLI sibling."),
        "the opted-in replacement destroys the sibling section: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn edit_splice_that_would_demote_the_next_issue_heading_is_refused() {
    // The splice hazard on the CLI transport: a section-scoped `update`
    // payload that drops the range's trailing separator would glue the
    // following heading onto its last line; refused as a structural
    // error naming the separator contract, nothing written, and the
    // separator-carrying payload stays valid.
    let dir = temp_dir("edit-splice-demotion-cli");
    nask().current_dir(&dir).arg("init").output().unwrap();

    let create = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Splice demotion",
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut create = create;
    create
        .stdin
        .take()
        .unwrap()
        .write_all(b"## Context\n\nCONTEXT-MARKER\n\n## Evidence\n\nEVIDENCE-MARKER")
        .unwrap();
    let created = create.wait_with_output().unwrap();
    assert!(
        created.status.success(),
        "create: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let id = String::from_utf8_lossy(&created.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();

    let before = fs::read(issue_file(&dir, &id)).unwrap();
    let version = cli_issue_version(&dir, &id);
    let demoting = serde_json::json!([
        {"kind": "update", "section": ["Context"],
         "text": "## Context\n\nCONTEXT-VIA-CLI-NONL"}
    ]);
    let refused = spawn_batch_edit(&dir, &id, &version, &demoting, true);
    assert!(
        !refused.status.success(),
        "the demoting splice must be refused: {}",
        String::from_utf8_lossy(&refused.stdout)
    );
    let reject_json: serde_json::Value =
        serde_json::from_slice(&refused.stdout).expect("typed rejection JSON");
    assert_eq!(reject_json["applied"], serde_json::json!(false));
    let error = reject_json["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("merges the following heading"),
        "the rejection names the merge: {error}"
    );
    let ops = reject_json["ops"].as_array().expect("ops verdicts");
    assert!(
        ops[0]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("separator"),
        "the verdict names the separator contract: {}",
        ops[0]
    );
    assert_eq!(
        fs::read(issue_file(&dir, &id)).unwrap(),
        before,
        "nothing written by the refusal"
    );

    let valid = serde_json::json!([
        {"kind": "update", "section": ["Context"],
         "text": "## Context\n\nCONTEXT-VIA-CLI\n\n"}
    ]);
    let applied = spawn_batch_edit(&dir, &id, &version, &valid, true);
    assert!(
        applied.status.success(),
        "the separator-carrying payload stays valid: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let text = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(text.contains("## Evidence"), "{text}");
    assert!(text.contains("CONTEXT-VIA-CLI"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_title_regenerates_the_slug_and_clears_slug_mismatch() {
    // A raw-file retitle leaves `SLUG-MISMATCH` (the slug does not
    // derive from the title); the tool retitle regenerates the slug
    // through the create path's rules, moves the file within its status
    // directory, records `title: A -> B` in History, and clears the
    // finding.
    let dir = temp_dir("issue-title-slug");
    nask().current_dir(&dir).arg("init").output().unwrap();
    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Original Title"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    let old_file = issue_file(&dir, &id);
    assert!(
        old_file
            .to_string_lossy()
            .ends_with(&format!("{id}-original-title.md")),
        "create derives the title slug: {old_file:?}"
    );

    // A raw-file retitle (outside the tooling) leaves SLUG-MISMATCH.
    let raw = fs::read_to_string(&old_file).unwrap();
    fs::write(
        &old_file,
        raw.replacen(
            "title: \"Original Title\"",
            "title: \"Raw Edited Title\"",
            1,
        ),
    )
    .unwrap();
    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&lint.stdout);
    assert!(
        output.contains("SLUG-MISMATCH"),
        "the raw retitle leaves the drift finding: {output}"
    );

    // The tool retitle regenerates the slug and moves the file.
    let updated = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--title",
            "Tool Retitled",
        ])
        .output()
        .unwrap();
    assert!(
        updated.status.success(),
        "update: {}",
        String::from_utf8_lossy(&updated.stderr)
    );
    let new_file = issue_file(&dir, &id);
    assert!(
        new_file
            .to_string_lossy()
            .ends_with(&format!("{id}-tool-retitled.md")),
        "the retitle regenerates the slug: {new_file:?}"
    );
    assert!(!old_file.exists(), "the old-slug file is swept");
    let text = fs::read_to_string(&new_file).unwrap();
    assert!(text.contains("title: \"Tool Retitled\""), "{text}");
    assert!(
        text.contains("title: Raw Edited Title -> Tool Retitled"),
        "history records the retitle: {text}"
    );
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&validate.stdout);
    assert!(
        validate.status.success(),
        "the vault validates clean after the sanctioned retitle: {output}"
    );
    assert!(
        !output.contains("SLUG-MISMATCH"),
        "the sanctioned retitle clears the finding: {output}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_title_rejects_line_break_titles_without_writing() {
    // The retitle records `title: A -> B` in `## History`, which the
    // parser accepts only as `- ` list items: a raw break rendered an
    // entry the issue cannot parse, and the write landed before
    // the parse error surfaced, so every later call on the issue failed.
    let dir = temp_dir("title-line-break");
    init_ok(&dir);
    let mut failures = Vec::new();
    for (kind, title) in [
        ("LF", "first line\nsecond line"),
        ("CR", "first line\rsecond line"),
        ("CRLF", "first line\r\nsecond line"),
    ] {
        let id = create_issue(&dir, &format!("Title {kind}"));
        let before = tree_snapshot(&dir.join("issues"));
        let out = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &cli_issue_version(&dir, &id),
                "--title",
                title,
            ])
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr).into_owned();
        let after = tree_snapshot(&dir.join("issues"));
        let rejected = !out.status.success() && error.contains("single line");
        let unchanged = after == before;
        if !rejected || !unchanged {
            failures.push(format!(
                "{kind}: rejected={rejected}, unchanged={unchanged}, stderr={error:?}"
            ));
        }
    }
    fs::remove_dir_all(&dir).ok();
    assert!(
        failures.is_empty(),
        "CLI must reject line-break titles without writing: {failures:#?}"
    );
}

#[test]
fn issue_update_title_disambiguation_does_not_trip_slug_mismatch() {
    // A title collision appends the `-2`, `-3`, … counter to the derived
    // slug — the create path's own output, not title drift — so the slug
    // rule must accept a disambiguated filename after a sanctioned
    // retitle.
    let dir = temp_dir("title-slug-collision");
    init_ok(&dir);
    let retitled = create_issue(&dir, "First Title");
    create_issue(&dir, "Target Slug");
    let updated = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &retitled,
            "--expect-version",
            &cli_issue_version(&dir, &retitled),
            "--title",
            "Target Slug",
        ])
        .output()
        .unwrap();
    assert!(
        updated.status.success(),
        "update: {}",
        String::from_utf8_lossy(&updated.stderr)
    );
    let new_file = issue_file(&dir, &retitled);
    assert!(
        new_file
            .to_string_lossy()
            .ends_with(&format!("{retitled}-target-slug-2.md")),
        "the collision takes the create-path suffix: {new_file:?}"
    );
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&validate.stdout);
    assert!(
        !output.contains("SLUG-MISMATCH"),
        "a disambiguated slug is not title drift: {output}"
    );
    assert!(
        validate.status.success(),
        "the vault validates clean after the colliding retitle: {output}"
    );

    // The acceptance is bounded to the counter the create path emits
    // (`-2` upward, never zero-padded): any other trailing number reads
    // as drift.
    for suffix in ["-1", "-02", "-2x"] {
        let file = issue_file(&dir, &retitled);
        let renamed = file.with_file_name(format!("{retitled}-target-slug{suffix}.md"));
        fs::rename(&file, &renamed).unwrap();
        let lint = nask()
            .current_dir(&dir)
            .args(["vault", "lint"])
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&lint.stdout);
        assert!(
            output.contains("SLUG-MISMATCH"),
            "the suffix {suffix:?} is not a disambiguation: {output}"
        );
        fs::rename(&renamed, &file).unwrap();
    }

    // A raw-file retitle still drifts, disambiguated slug or not.
    let file = issue_file(&dir, &retitled);
    let raw = fs::read_to_string(&file).unwrap();
    fs::write(
        &file,
        raw.replacen("title: \"Target Slug\"", "title: \"Raw Edited\"", 1),
    )
    .unwrap();
    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&lint.stdout);
    assert!(
        output.contains("SLUG-MISMATCH"),
        "a hand-edited title still reads as drift: {output}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_delete_compacts_into_trash_archive() {
    let dir = temp_dir("issue-delete");
    nask().current_dir(&dir).arg("init").output().unwrap();
    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Trash me"])
        .output()
        .unwrap();
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();

    let delete = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "delete",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
        ])
        .output()
        .unwrap();
    assert!(
        delete.status.success(),
        "delete: {}",
        String::from_utf8_lossy(&delete.stderr)
    );
    // Trash compacts: the record lands in the append log, the markdown
    // file is gone.
    assert!(
        !dir.join("issues/.trash").join(format!("{id}.md")).exists(),
        "deleted issue must not stay a markdown file"
    );
    let trash = dir.join("issues/.archive/trash.jsonl");
    assert!(trash.is_file(), "deleted issue must land in trash.jsonl");
    let trash_text = fs::read_to_string(&trash).unwrap();
    let lines: Vec<&str> = trash_text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert_eq!(lines.len(), 1, "one trash line per delete");
    assert!(
        lines[0].contains(&format!("\"id\":\"{id}\"")) || lines[0].contains(&id),
        "trash line must carry the issue id"
    );
    let list = nask()
        .current_dir(&dir)
        .args(["issue", "list"])
        .output()
        .unwrap();
    assert!(
        !String::from_utf8_lossy(&list.stdout).contains(&id),
        "trashed issue must not be listed"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Git issue linking e2e (custom prefix, truncation warning, close capture)
// ---------------------------------------------------------------------------

/// Init a real git repo at `dir` with gix's own init API (no git CLI).
fn cli_init_git_repo(dir: &std::path::Path) -> gix::Repository {
    gix::init(dir).expect("gix init");
    let mut config = fs::OpenOptions::new()
        .append(true)
        .open(dir.join(".git").join("config"))
        .expect("open git config");
    writeln!(
        config,
        "[user]\n\tname = Nask Test\n\temail = test@nask.dev"
    )
    .expect("write user identity");
    gix::open(dir).expect("reopen repo with user config")
}

/// Commit `message` on `refs/heads/main`; returns the full SHA.
fn cli_commit(repo: &gix::Repository, message: &str) -> String {
    let tree_id = repo.empty_tree().id;
    let id = match repo.head_id() {
        Ok(parent) => repo.commit("refs/heads/main", message, tree_id, [parent.detach()]),
        Err(_) => repo.commit(
            "refs/heads/main",
            message,
            tree_id,
            gix::commit::NO_PARENT_IDS,
        ),
    };
    id.expect("commit").detach().to_string()
}

#[test]
fn issue_links_custom_prefix_truncation_and_close_capture_e2e() {
    let dir = temp_dir("git-links-e2e");
    let repo = cli_init_git_repo(&dir);

    let init = nask()
        .current_dir(&dir)
        .args(["init", "--workflow", "fsm"])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    // Custom git_links config: PROJ prefix alongside the NASK default,
    // and a low max_commits to force truncation.
    let nask_yaml = dir.join(".nask").join("nask.yaml");
    let mut text = fs::read_to_string(&nask_yaml).unwrap();
    text.push_str(
        "git_links:\n  prefixes:\n    - \"PROJ-[a-z0-9]+\"\n    - \"NASK-[a-z0-9]+\"\n  max_commits: 2\n",
    );
    fs::write(&nask_yaml, text).unwrap();

    // A real issue whose id a commit will reference (close capture).
    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Links e2e target"])
        .output()
        .unwrap();
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();

    // Commits, oldest → newest: the cap-2 walk only examines the two
    // newest (PROJ-xyz fix + the issue-referencing fix).
    cli_commit(&repo, "chore: scaffolding");
    cli_commit(&repo, "feat: PROJ-xyz add parser");
    cli_commit(&repo, "fix: PROJ-xyz null handling");
    cli_commit(&repo, &format!("fix(core): resolve {id} race"));

    // issue links: custom prefix honored, truncation warning surfaced.
    let links = nask()
        .current_dir(&dir)
        .args(["issue", "links", "PROJ-xyz"])
        .output()
        .unwrap();
    assert!(
        links.status.success(),
        "links: {}",
        String::from_utf8_lossy(&links.stderr)
    );
    let stdout = String::from_utf8_lossy(&links.stdout);
    assert!(
        stdout.contains("PROJ-xyz null handling"),
        "links stdout: {stdout}"
    );
    assert!(
        !stdout.contains("PROJ-xyz add parser"),
        "commit beyond max_commits must not appear: {stdout}"
    );
    let stderr = String::from_utf8_lossy(&links.stderr);
    assert!(
        stderr.contains("truncated"),
        "truncation warning must surface on stderr: {stderr}"
    );

    // issue show --links renders the dynamic section (with the warning).
    let show_links = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id, "--links"])
        .output()
        .unwrap();
    assert!(
        show_links.status.success(),
        "show --links: {}",
        String::from_utf8_lossy(&show_links.stderr)
    );
    assert!(
        String::from_utf8_lossy(&show_links.stdout).contains("Linked commits"),
        "show --links stdout: {}",
        String::from_utf8_lossy(&show_links.stdout)
    );
    assert!(
        String::from_utf8_lossy(&show_links.stderr).contains("truncated"),
        "show --links truncation warning: {}",
        String::from_utf8_lossy(&show_links.stderr)
    );

    // Close captures linked_commits from the dynamic query BEFORE write:
    // the archived record carries them and hydrated show renders them.
    // The default vault enables the FSM, so walk the pipeline first.
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &cli_issue_version(&dir, &id),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(
            step.status.success(),
            "{status}: {}",
            String::from_utf8_lossy(&step.stderr)
        );
    }
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "close: {}",
        String::from_utf8_lossy(&close.stderr)
    );
    let archive = fs::read_to_string(dir.join("issues/.archive/closed.jsonl")).unwrap();
    assert!(
        archive.contains("linked_commits"),
        "archive record must carry linked_commits: {archive}"
    );
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "show: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let rendered = String::from_utf8_lossy(&show.stdout);
    assert!(
        rendered.contains("linked_commits:"),
        "hydrated show must render linked_commits: {rendered}"
    );
    assert!(
        rendered.contains(&format!("resolve {id} race")),
        "hydrated show must render the captured commit: {rendered}"
    );

    fs::remove_dir_all(&dir).ok();
}

/// The non-git vault CLI UX: `issue links` in a plain
/// (non-git) vault must exit 2 with a feature-aware, actionable error —
/// naming the git requirement and the `git init` fix — not the old
/// generic `git error: ...` string. `issue show --links` must not hard
/// fail on the same condition (it renders without the links section).
#[test]
fn issue_links_non_git_vault_is_loud_and_actionable() {
    let dir = temp_dir("git-links-non-git");

    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "non-git probe"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    assert!(
        !id.is_empty(),
        "create stdout: {}",
        String::from_utf8_lossy(&create.stdout)
    );

    let links = nask()
        .current_dir(&dir)
        .args(["issue", "links", &id])
        .output()
        .unwrap();
    assert_eq!(
        links.status.code(),
        Some(2),
        "issue links in a non-git vault must exit 2 (error class), code={:?}",
        links.status.code()
    );
    let stderr = String::from_utf8_lossy(&links.stderr);
    assert!(
        stderr.contains("requires a git repository"),
        "must name the git requirement: {stderr}"
    );
    assert!(
        stderr.contains("git init"),
        "must suggest the `git init` fix: {stderr}"
    );

    fs::remove_dir_all(&dir).ok();
}

/// Case-insensitive key matching: a commit that
/// references the issue in all-lowercase must be found by the
/// canonical-id query (`issue links <CANONICAL>`).
#[test]
fn issue_links_finds_lowercase_commit_reference_by_canonical_id() {
    let dir = temp_dir("git-links-ci");
    let repo = cli_init_git_repo(&dir);

    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "case-insensitive lookup"])
        .output()
        .unwrap();
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();

    cli_commit(
        &repo,
        &format!("fix: resolve {} edge case", id.to_lowercase()),
    );

    let links = nask()
        .current_dir(&dir)
        .args(["issue", "links", &id])
        .output()
        .unwrap();
    assert!(
        links.status.success(),
        "links: {}",
        String::from_utf8_lossy(&links.stderr)
    );
    let stdout = String::from_utf8_lossy(&links.stdout);
    assert!(
        stdout.contains("edge case"),
        "canonical-id query must find the lowercase reference: {stdout}"
    );
    assert!(
        !stdout.contains("(no linked commits)"),
        "links stdout: {stdout}"
    );

    fs::remove_dir_all(&dir).ok();
}

/// `issue show --json --links` includes the dynamic git links in the
/// JSON output (the flag is honored, not silently ignored).
#[test]
fn issue_show_json_links_includes_linked_commits() {
    let dir = temp_dir("git-links-json-show");
    let repo = cli_init_git_repo(&dir);

    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "json links show"])
        .output()
        .unwrap();
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();

    cli_commit(&repo, &format!("fix: resolve {id} race"));

    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id, "--json", "--links"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "show --json --links: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let stdout = String::from_utf8_lossy(&show.stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!("show --json --links must emit JSON, got {e}: {stdout}");
    });
    let commits = value["linked_commits"]
        .as_array()
        .unwrap_or_else(|| panic!("linked_commits array missing: {value}"));
    assert_eq!(commits.len(), 1, "linked_commits: {value}");
    assert!(
        commits[0]["subject"]
            .as_str()
            .is_some_and(|s| s.contains(&id)),
        "commits: {value}"
    );
    assert_eq!(value["links_truncated"], false);

    fs::remove_dir_all(&dir).ok();
}

/// A present-but-malformed `nask.yaml` is loud: `issue links` must
/// fail with a config error, never silently report zero links.
#[test]
fn issue_links_loud_on_malformed_nask_yaml() {
    let dir = temp_dir("git-links-malformed");
    cli_init_git_repo(&dir);

    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    fs::write(
        dir.join(".nask").join("nask.yaml"),
        "{{{{ not: [valid: yaml\n",
    )
    .unwrap();

    let links = nask()
        .current_dir(&dir)
        .args(["issue", "links", "NASK-zz99"])
        .output()
        .unwrap();
    assert_eq!(
        links.status.code(),
        Some(2),
        "malformed nask.yaml must fail loudly, got: {}",
        String::from_utf8_lossy(&links.stdout)
    );
    let stderr = String::from_utf8_lossy(&links.stderr);
    assert!(
        stderr.contains("config error"),
        "stderr must carry the config error: {stderr}"
    );

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Tool-generated related/supersedes links
// ---------------------------------------------------------------------------

/// Create a doc via the CLI; returns the file stem (slug).
fn cli_create_doc(dir: &std::path::Path, doc_type: &str, title: &str) -> String {
    let out = nask()
        .current_dir(dir)
        .args(["doc", "create", "--type", doc_type, "--title", title])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "create {doc_type} {title}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let path = created_line(&out.stdout);
    let stem = path.rsplit('/').next().unwrap_or(&path);
    stem.strip_suffix(".md").unwrap_or(stem).to_string()
}

/// Create an issue via the CLI; returns its id (first token of stdout).
fn cli_create_issue(dir: &std::path::Path, title: &str) -> String {
    let out = nask()
        .current_dir(dir)
        .args(["issue", "create", "--title", title])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "create issue {title}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string()
}

#[test]
fn doc_related_adds_are_archive_aware_and_lint_clean() {
    let dir = temp_dir("doc-related-e2e");
    init_fsm_ok(&dir);
    // A `doc`-type anchor with a body override carrying the required
    // sections (`Summary`, `Context`, `Details`, `Related`) — so the doc
    // is lint-clean and the tool's writes must keep it that way.
    let anchor_body = "# Anchor\n\n## Summary\n\nx\n\n## Context\n\ny\n\n## Details\n\nz\n\n## Related\n\n- [seed](https://example.com/seed)\n";
    let anchor_file = dir.join("anchor-body.md");
    fs::write(&anchor_file, anchor_body).unwrap();
    let created = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Anchor",
            "--body-file",
            &anchor_file.display().to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let path = created_line(&created.stdout);
    let anchor = path
        .rsplit('/')
        .next()
        .unwrap_or(&path)
        .strip_suffix(".md")
        .unwrap_or(&path)
        .to_string();
    let _peer = cli_create_doc(&dir, "plan", "Peer");

    // Baseline: the anchor doc lints clean before any tool write.
    let anchor_path = docs_file(&dir, &anchor);
    let anchor_path = anchor_path
        .strip_prefix(&dir)
        .unwrap_or(&anchor_path)
        .display()
        .to_string();
    let baseline = nask()
        .current_dir(&dir)
        .args(["vault", "lint", &anchor_path])
        .output()
        .unwrap();
    assert!(
        baseline.status.success(),
        "{}",
        String::from_utf8_lossy(&baseline.stdout)
    );

    // Live and closed-archived issues resolve as `[[PREFIX-xxxx]]`;
    // deleted issues are rejected loudly, naming the trash archive.
    let live = create_issue(&dir, "Live issue");
    let archived = create_issue(&dir, "Archived issue");
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &archived,
                "--expect-version",
                &cli_issue_version(&dir, &archived),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(step.status.success(), "{status}");
    }
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &archived,
            "--expect-version",
            &cli_issue_version(&dir, &archived),
            "--close",
            "Shipped",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "{}",
        String::from_utf8_lossy(&close.stderr)
    );
    let deleted = create_issue(&dir, "Deleted issue");
    let delete = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "delete",
            &deleted,
            "--expect-version",
            &cli_issue_version(&dir, &deleted),
        ])
        .output()
        .unwrap();
    assert!(
        delete.status.success(),
        "{}",
        String::from_utf8_lossy(&delete.stderr)
    );

    for (flag, id) in [("live", &live), ("archived", &archived)] {
        let add = nask()
            .current_dir(&dir)
            .args([
                "doc",
                "related",
                "add",
                &anchor,
                "--expect-version",
                &cli_doc_version(&dir, &anchor),
                "--issue",
                id,
            ])
            .output()
            .unwrap();
        assert!(
            add.status.success(),
            "{flag} issue must be accepted: {}",
            String::from_utf8_lossy(&add.stderr)
        );
        let stdout = String::from_utf8_lossy(&add.stdout);
        assert!(stdout.contains(&format!("[[{id}]]")), "{stdout}");
    }
    let add_deleted = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--issue",
            &deleted,
        ])
        .output()
        .unwrap();
    assert!(
        !add_deleted.status.success(),
        "deleted issue must be rejected"
    );
    let err = String::from_utf8_lossy(&add_deleted.stderr);
    assert!(
        err.contains("deleted issue") && err.contains("trash.jsonl"),
        "stderr: {err}"
    );

    // Doc and uri entries land as path/external links; unknown kinds and
    // unresolvable docs are rejected.
    let add_doc = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--doc",
            "docs/planning/peer.md",
        ])
        .output()
        .unwrap();
    assert!(
        add_doc.status.success(),
        "{}",
        String::from_utf8_lossy(&add_doc.stderr)
    );
    let add_uri = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--uri",
            "https://example.com/x",
        ])
        .output()
        .unwrap();
    assert!(
        add_uri.status.success(),
        "{}",
        String::from_utf8_lossy(&add_uri.stderr)
    );
    let add_missing = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--doc",
            "docs/nope.md",
        ])
        .output()
        .unwrap();
    assert!(!add_missing.status.success(), "unresolvable doc must fail");
    let add_none = nask()
        .current_dir(&dir)
        .args(["doc", "related", "add", &anchor])
        .output()
        .unwrap();
    assert!(!add_none.status.success(), "no target flag must fail");

    let list = nask()
        .current_dir(&dir)
        .args(["doc", "related", "list", &anchor])
        .output()
        .unwrap();
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(list_out.contains(&format!("wikilink {live}")), "{list_out}");
    assert!(
        list_out.contains(&format!("wikilink {archived}")),
        "{list_out}"
    );
    // The writer persisted the canonical source-relative destination.
    assert!(
        list_out.contains("link ../planning/peer.md [Peer]"),
        "{list_out}"
    );

    // Tool-generated writes never produce lint failures: the doc that
    // was clean before the writes is clean after them.
    let lint_after = nask()
        .current_dir(&dir)
        .args(["vault", "lint", &path])
        .output()
        .unwrap();
    assert!(
        lint_after.status.success(),
        "tool writes must lint clean: {}",
        String::from_utf8_lossy(&lint_after.stdout)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_related_add_persists_and_remove_finds_it_cli() {
    // A successful
    // `doc related add` MUST leave the entry in the file (read-back via
    // `doc related list` and `doc related remove`), and must NEVER
    // report success when nothing was persisted.
    let dir = temp_dir("doc-related-persist-cli");
    init_ok(&dir);
    let anchor_body = "# Anchor\n\n## Summary\n\nx\n\n## Context\n\ny\n\n## Details\n\nz\n";
    let anchor_file = dir.join("anchor-body.md");
    fs::write(&anchor_file, anchor_body).unwrap();
    let created = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Anchor",
            "--body-file",
            &anchor_file.display().to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let path = created_line(&created.stdout);
    let anchor = path
        .rsplit('/')
        .next()
        .unwrap_or(&path)
        .strip_suffix(".md")
        .unwrap_or(&path)
        .to_string();

    // Add a uri entry; then the entry must be listed and removable.
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--uri",
            "https://example.com/persisted",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let list = nask()
        .current_dir(&dir)
        .args(["doc", "related", "list", &anchor])
        .output()
        .unwrap();
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_out.contains("https://example.com/persisted"),
        "entry must be present after a successful add: {list_out}"
    );
    let remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "remove",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--uri",
            "https://example.com/persisted",
        ])
        .output()
        .unwrap();
    assert!(
        remove.status.success(),
        "{}",
        String::from_utf8_lossy(&remove.stderr)
    );
    assert!(
        String::from_utf8_lossy(&remove.stdout).contains("removed 1"),
        "remove must find the persisted entry: {}",
        String::from_utf8_lossy(&remove.stdout)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_related_add_padded_targets_round_trip_trimmed_cli() {
    // Whitespace-padded `--doc`/`--uri` targets must
    // not fail loudly after a successful write ("entry not present" —
    // the write was verbatim, read-back trims). The entry must persist
    // trimmed, `doc related list` shows the trimmed target, remove
    // finds it, and a retry with the same (padded) input must not
    // duplicate.
    let dir = temp_dir("doc-related-padded-cli");
    init_ok(&dir);
    let anchor = cli_create_doc(&dir, "doc", "Anchor");
    cli_create_doc(&dir, "doc", "Peer B");

    // Padded --uri: success, no EditFailed.
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--uri",
            "  https://example.com/padded  ",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "padded uri add must succeed, not fail loudly: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let list = nask()
        .current_dir(&dir)
        .args(["doc", "related", "list", &anchor])
        .output()
        .unwrap();
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_out.contains("https://example.com/padded")
            && !list_out.contains("  https://example.com/padded"),
        "list must show the trimmed target: {list_out}"
    );

    // Padded --doc.
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--doc",
            "  docs/knowledge/peer-b.md  ",
            "--label",
            "Peer B",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "padded doc add must succeed: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    // Remove finds the trimmed entries.
    let remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "remove",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--uri",
            "https://example.com/padded",
        ])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&remove.stdout).contains("removed 1"),
        "remove must find the trimmed uri entry: {}",
        String::from_utf8_lossy(&remove.stdout)
    );
    let remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "remove",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--doc",
            "docs/knowledge/peer-b.md",
        ])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&remove.stdout).contains("removed 1"),
        "remove must find the trimmed doc entry: {}",
        String::from_utf8_lossy(&remove.stdout)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_related_add_padded_targets_round_trip_trimmed_cli() {
    // The issue-side mirror: padded `--uri`/`--doc` targets on
    // `issue related add` persist trimmed, list shows trimmed, remove
    // finds them — no loud EditFailed after a successful write.
    let dir = temp_dir("issue-related-padded-cli");
    init_ok(&dir);
    let issue = cli_create_issue(&dir, "Anchor issue");
    cli_create_doc(&dir, "doc", "Peer C");

    let add = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "related",
            "add",
            &issue,
            "--expect-version",
            &cli_issue_version(&dir, &issue),
            "--uri",
            "\thttps://example.com/padded-issue\t",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "padded uri add must succeed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let list = nask()
        .current_dir(&dir)
        .args(["issue", "related", "list", &issue])
        .output()
        .unwrap();
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_out.contains("https://example.com/padded-issue"),
        "list must show the trimmed uri: {list_out}"
    );

    let add = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "related",
            "add",
            &issue,
            "--expect-version",
            &cli_issue_version(&dir, &issue),
            "--doc",
            "  docs/knowledge/peer-c.md  ",
            "--label",
            "Peer C",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "padded doc add must succeed: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    let remove = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "related",
            "remove",
            &issue,
            "--expect-version",
            &cli_issue_version(&dir, &issue),
            "--uri",
            "https://example.com/padded-issue",
        ])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&remove.stdout).contains("removed 1"),
        "remove must find the trimmed uri: {}",
        String::from_utf8_lossy(&remove.stdout)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_related_add_padded_issue_target_round_trip_trimmed_cli() {
    // Whitespace-padded `--issue` targets on
    // `doc related add` must behave like the padded `--doc`/`--uri`
    // arms — write succeeds (no misleading "entry not present" after a
    // successful write), list shows the trimmed target, retry with the
    // same padded input does not duplicate, and remove (with the
    // trimmed target) finds the entry.
    let dir = temp_dir("doc-related-padded-issue-cli");
    init_ok(&dir);
    let anchor = cli_create_doc(&dir, "doc", "Anchor");
    let peer = cli_create_issue(&dir, "Peer issue");
    let padded = format!("  {peer}  ");

    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--issue",
            &padded,
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "padded issue add must succeed, not fail loudly: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    let list = nask()
        .current_dir(&dir)
        .args(["doc", "related", "list", &anchor])
        .output()
        .unwrap();
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_out.contains(&format!("wikilink {peer}"))
            && !list_out.contains(&format!("wikilink   {peer}")),
        "list must show the trimmed issue target: {list_out}"
    );

    // Retry with the same padded input: no duplicate (single entry).
    let retry = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--issue",
            &padded,
        ])
        .output()
        .unwrap();
    assert!(
        retry.status.success(),
        "padded retry must succeed (idempotent): {}",
        String::from_utf8_lossy(&retry.stderr)
    );
    let list = nask()
        .current_dir(&dir)
        .args(["doc", "related", "list", &anchor])
        .output()
        .unwrap();
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert_eq!(
        list_out.matches(&format!("wikilink {peer}")).count(),
        1,
        "retry must not duplicate the entry: {list_out}"
    );

    // Remove finds the trimmed entry.
    let remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "remove",
            &anchor,
            "--expect-version",
            &cli_doc_version(&dir, &anchor),
            "--issue",
            &peer,
        ])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&remove.stdout).contains("removed 1"),
        "remove must find the trimmed issue entry: {}",
        String::from_utf8_lossy(&remove.stdout)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_related_add_padded_issue_target_round_trip_trimmed_cli() {
    // The issue-side mirror: whitespace-padded `--issue` targets on
    // `issue related add` succeed, list shows the trimmed target,
    // retry does not duplicate, and remove finds the entry.
    let dir = temp_dir("issue-related-padded-issue-cli");
    init_ok(&dir);
    let peer = cli_create_issue(&dir, "Peer issue");
    let issue = cli_create_issue(&dir, "Anchor issue");
    let padded = format!("\t{peer}\t");

    let add = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "related",
            "add",
            &issue,
            "--expect-version",
            &cli_issue_version(&dir, &issue),
            "--issue",
            &padded,
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "padded issue add must succeed, not fail loudly: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    let list = nask()
        .current_dir(&dir)
        .args(["issue", "related", "list", &issue])
        .output()
        .unwrap();
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_out.contains(&format!("wikilink {peer}")),
        "list must show the trimmed issue target: {list_out}"
    );

    let retry = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "related",
            "add",
            &issue,
            "--expect-version",
            &cli_issue_version(&dir, &issue),
            "--issue",
            &padded,
        ])
        .output()
        .unwrap();
    assert!(
        retry.status.success(),
        "padded retry must succeed (idempotent): {}",
        String::from_utf8_lossy(&retry.stderr)
    );
    let list = nask()
        .current_dir(&dir)
        .args(["issue", "related", "list", &issue])
        .output()
        .unwrap();
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert_eq!(
        list_out.matches(&format!("wikilink {peer}")).count(),
        1,
        "retry must not duplicate the entry: {list_out}"
    );

    let remove = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "related",
            "remove",
            &issue,
            "--expect-version",
            &cli_issue_version(&dir, &issue),
            "--issue",
            &peer,
        ])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&remove.stdout).contains("removed 1"),
        "remove must find the trimmed issue entry: {}",
        String::from_utf8_lossy(&remove.stdout)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_supersedes_writes_both_sides_and_rejects_cycles() {
    let dir = temp_dir("doc-supersedes-e2e");
    init_ok(&dir);
    let a = cli_create_doc(&dir, "plan", "Anchor A");
    let b = cli_create_doc(&dir, "plan", "Anchor B");

    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "supersedes",
            "add",
            &a,
            "--expect-version",
            &cli_doc_version(&dir, &a),
            &b,
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let add_out = String::from_utf8_lossy(&add.stdout);
    assert!(add_out.contains("supersedes edge"), "{add_out}");
    let a_text = fs::read_to_string(docs_file(&dir, &a)).unwrap();
    assert!(
        a_text.contains("supersedes:"),
        "source must carry supersedes: {a_text}"
    );

    // The inverse lands on the target's frontmatter (ID-based).
    let b_text = fs::read_to_string(docs_file(&dir, &b)).unwrap();
    assert!(
        b_text.contains("superseded_by:"),
        "target must carry superseded_by: {b_text}"
    );
    let list_b = nask()
        .current_dir(&dir)
        .args(["doc", "supersedes", "list", &b])
        .output()
        .unwrap();
    assert!(list_b.status.success());

    // Adding the reverse edge closes a cycle: rejected naming the path.
    let cycle = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "supersedes",
            "add",
            &b,
            "--expect-version",
            &cli_doc_version(&dir, &b),
            &a,
        ])
        .output()
        .unwrap();
    assert!(!cycle.status.success(), "cycle must be rejected");
    let err = String::from_utf8_lossy(&cycle.stderr);
    assert!(
        err.contains("supersedes cycle") && err.contains("->"),
        "stderr: {err}"
    );

    // Self-links are rejected; removing the edge cleans both sides.
    let self_link = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "supersedes",
            "add",
            &a,
            "--expect-version",
            &cli_doc_version(&dir, &a),
            &a,
        ])
        .output()
        .unwrap();
    assert!(!self_link.status.success(), "self-link must fail");
    assert!(String::from_utf8_lossy(&self_link.stderr).contains("self-link"));
    let remove = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "supersedes",
            "remove",
            &a,
            "--expect-version",
            &cli_doc_version(&dir, &a),
            &b,
        ])
        .output()
        .unwrap();
    assert!(
        remove.status.success(),
        "{}",
        String::from_utf8_lossy(&remove.stderr)
    );
    let a_text = fs::read_to_string(docs_file(&dir, &a)).unwrap();
    let b_text = fs::read_to_string(docs_file(&dir, &b)).unwrap();
    assert!(
        !a_text.contains("supersedes:\n- "),
        "edge must be gone: {a_text}"
    );
    assert!(
        !b_text.contains("superseded_by:\n- "),
        "inverse must be gone: {b_text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_related_and_supersedes_mirror_the_doc_surface() {
    let dir = temp_dir("issue-links-e2e");
    init_ok(&dir);
    let first = create_issue(&dir, "First issue");
    let second = create_issue(&dir, "Second issue");

    // Self-links are rejected on the issue side too.
    let self_link = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "related",
            "add",
            &first,
            "--expect-version",
            &cli_issue_version(&dir, &first),
            "--issue",
            &first,
        ])
        .output()
        .unwrap();
    assert!(!self_link.status.success(), "self-link must fail");
    assert!(
        String::from_utf8_lossy(&self_link.stderr).contains("self"),
        "{}",
        String::from_utf8_lossy(&self_link.stderr)
    );

    let add = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "related",
            "add",
            &first,
            "--expect-version",
            &cli_issue_version(&dir, &first),
            "--issue",
            &second,
            "--label",
            "twin",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &first)).unwrap();
    assert!(
        file.contains("## Related") && file.contains(&format!("[[{second}|twin]]")),
        "{file}"
    );

    // issue supersedes: both frontmatter sides, then the list.
    let sup = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "supersedes",
            "add",
            &first,
            "--expect-version",
            &cli_issue_version(&dir, &first),
            &second,
        ])
        .output()
        .unwrap();
    assert!(
        sup.status.success(),
        "{}",
        String::from_utf8_lossy(&sup.stderr)
    );
    let first_file = fs::read_to_string(issue_file(&dir, &first)).unwrap();
    let second_file = fs::read_to_string(issue_file(&dir, &second)).unwrap();
    assert!(
        first_file.contains("supersedes:\n- ") && first_file.contains(&second),
        "{first_file}"
    );
    assert!(second_file.contains("superseded_by:"), "{second_file}");
    let listed = nask()
        .current_dir(&dir)
        .args(["issue", "supersedes", "list", &first])
        .output()
        .unwrap();
    assert!(listed.status.success());
    let list_out = String::from_utf8_lossy(&listed.stdout);
    assert!(
        list_out.contains(&second) && list_out.contains("supersedes:"),
        "{list_out}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
fn issue_deps_add_remove_list_round_trip() {
    let dir = temp_dir("issue-deps-e2e");
    init_ok(&dir);
    let blocked = create_issue(&dir, "Blocked work");
    let blocker = create_issue(&dir, "Blocker");

    // Self-edges are rejected before any write.
    let self_edge = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "deps",
            "add",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            &blocked,
        ])
        .output()
        .unwrap();
    assert!(!self_edge.status.success(), "self-edge must fail");
    assert!(
        String::from_utf8_lossy(&self_edge.stderr).contains("self"),
        "{}",
        String::from_utf8_lossy(&self_edge.stderr)
    );

    // Add: the source gains `blocked_by`, the target the inverse
    // `blocks`, and the porcelain prints the detail lines + the token.
    let add = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "deps",
            "add",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            &blocker,
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let add_out = String::from_utf8_lossy(&add.stdout);
    assert!(
        add_out.contains("blocked_by edge") && add_out.contains("version:"),
        "{add_out}"
    );
    let blocked_file = fs::read_to_string(issue_file(&dir, &blocked)).unwrap();
    let blocker_file = fs::read_to_string(issue_file(&dir, &blocker)).unwrap();
    assert!(
        blocked_file.contains("blocked_by:\n- ") && blocked_file.contains(&blocker),
        "{blocked_file}"
    );
    assert!(
        blocker_file.contains("blocks:\n- ") && blocker_file.contains(&blocked),
        "{blocker_file}"
    );

    // List: both directions render the two frontmatter lists.
    let listed = nask()
        .current_dir(&dir)
        .args(["issue", "deps", "list", &blocked])
        .output()
        .unwrap();
    assert!(listed.status.success());
    let list_out = String::from_utf8_lossy(&listed.stdout);
    assert!(
        list_out.contains(&format!("blocked_by: [{blocker}]")) && list_out.contains("blocks: []"),
        "{list_out}"
    );
    let listed_reverse = nask()
        .current_dir(&dir)
        .args(["issue", "deps", "list", &blocker])
        .output()
        .unwrap();
    assert!(listed_reverse.status.success());
    let reverse_out = String::from_utf8_lossy(&listed_reverse.stdout);
    assert!(
        reverse_out.contains(&format!("blocks: [{blocked}]"))
            && reverse_out.contains("blocked_by: []"),
        "{reverse_out}"
    );

    // Remove: both sides clear; a second remove is a no-op.
    let remove = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "deps",
            "remove",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            &blocker,
        ])
        .output()
        .unwrap();
    assert!(
        remove.status.success(),
        "{}",
        String::from_utf8_lossy(&remove.stderr)
    );
    let blocked_file = fs::read_to_string(issue_file(&dir, &blocked)).unwrap();
    let blocker_file = fs::read_to_string(issue_file(&dir, &blocker)).unwrap();
    // The frontmatter list is gone (the History entries recording the
    // add/remove keep the `blocked_by:` text).
    assert!(!blocked_file.contains("blocked_by:\n"), "{blocked_file}");
    assert!(!blocker_file.contains("blocks:\n"), "{blocker_file}");
    let again = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "deps",
            "remove",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            &blocker,
        ])
        .output()
        .unwrap();
    assert!(
        again.status.success(),
        "a no-op remove succeeds: {}",
        String::from_utf8_lossy(&again.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

/// `issue ready` derives readiness from the `blocked_by` edges: an
/// issue with an open blocker is filtered out, and closing the blocker
/// readies it. The `--json` face carries the same filtered set.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[test]
fn issue_ready_lists_only_unblocked_issues() {
    let dir = temp_dir("issue-ready");
    init_ok(&dir);
    let free = create_issue(&dir, "Free work");
    let blocked = create_issue(&dir, "Blocked work");
    let blocker = create_issue(&dir, "Blocker");

    let add = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "deps",
            "add",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            &blocker,
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );

    let listed = nask()
        .current_dir(&dir)
        .args(["issue", "ready"])
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let out = String::from_utf8_lossy(&listed.stdout);
    assert!(out.contains(&free) && out.contains(&blocker), "{out}");
    assert!(
        !out.contains(&blocked),
        "the issue with an open blocker is filtered out: {out}"
    );

    // Closing the blocker readies the blocked issue (the FSM requires
    // the in_progress step before a close); the closed blocker compacts
    // out of the live listing.
    let start = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocker,
            "--expect-version",
            &cli_issue_version(&dir, &blocker),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        start.status.success(),
        "{}",
        String::from_utf8_lossy(&start.stderr)
    );
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocker,
            "--expect-version",
            &cli_issue_version(&dir, &blocker),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "{}",
        String::from_utf8_lossy(&close.stderr)
    );

    let listed = nask()
        .current_dir(&dir)
        .args(["issue", "ready", "--json"])
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let payload: serde_json::Value =
        serde_json::from_slice(&listed.stdout).expect("typed listing JSON");
    let mut ids: Vec<&str> = payload["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id"))
        .collect();
    ids.sort_unstable();
    let mut expected = vec![free.as_str(), blocked.as_str()];
    expected.sort_unstable();
    assert_eq!(ids, expected, "{payload}");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// The opt-in dependency close guard — `deps.close_gating`
// ---------------------------------------------------------------------------

/// Add a `blocked_by` edge through the CLI surface.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
fn add_blocker_edge(dir: &std::path::Path, blocked: &str, blocker: &str) {
    let add = nask()
        .current_dir(dir)
        .args([
            "issue",
            "deps",
            "add",
            blocked,
            "--expect-version",
            &cli_issue_version(dir, blocked),
            blocker,
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "deps add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
}

/// Write `deps.close_gating` through the CLI `config set` (the
/// registry-driven, token-CAS write path).
fn set_close_gating(dir: &std::path::Path, mode: &str) {
    let token = config_token(dir);
    let set = nask()
        .current_dir(dir)
        .args([
            "config",
            "set",
            "deps.close_gating",
            mode,
            "--expect-version",
            &token,
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "config set deps.close_gating {mode}: {}",
        String::from_utf8_lossy(&set.stderr)
    );
}

/// Step an issue onto `status` through the CLI (the FSM needs each step).
fn step_status(dir: &std::path::Path, id: &str, status: &str) {
    let step = nask()
        .current_dir(dir)
        .args([
            "issue",
            "update",
            id,
            "--expect-version",
            &cli_issue_version(dir, id),
            "--status",
            status,
        ])
        .output()
        .unwrap();
    assert!(
        step.status.success(),
        "status {status}: {}",
        String::from_utf8_lossy(&step.stderr)
    );
}

/// `deps.close_gating: block` refuses an explicit close while an open
/// blocker exists — before any write, naming the blocker — and `--force`
/// overrides. The refusal is a usage-class error (exit 2).
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[test]
fn close_gating_block_refuses_and_force_overrides() {
    let dir = temp_dir("close-gating-block");
    init_ok(&dir);
    let blocked = create_issue(&dir, "Blocked work");
    let blocker = create_issue(&dir, "Blocker");
    add_blocker_edge(&dir, &blocked, &blocker);
    step_status(&dir, &blocked, "in_progress");
    set_close_gating(&dir, "block");

    let before = tree_snapshot(&dir);
    let refused = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2), "a refusal is an error");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("cannot close") && stderr.contains(&blocker),
        "the refusal names the open blocker: {stderr}"
    );
    assert!(
        stderr.contains("(open)"),
        "the refusal annotates the blocker status: {stderr}"
    );
    assert_eq!(
        tree_snapshot(&dir),
        before,
        "the refusal writes nothing (before any mutation)"
    );

    let forced = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--close",
            "done",
            "--force",
        ])
        .output()
        .unwrap();
    assert!(
        forced.status.success(),
        "--force closes anyway: {}",
        String::from_utf8_lossy(&forced.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

/// `deps.close_gating: report` closes with the bounded warning naming the
/// open blockers (the write-warning channel on stderr for the human
/// surface).
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[test]
fn close_gating_report_warns_and_closes() {
    let dir = temp_dir("close-gating-report");
    init_ok(&dir);
    let blocked = create_issue(&dir, "Blocked work");
    let blocker = create_issue(&dir, "Blocker");
    add_blocker_edge(&dir, &blocked, &blocker);
    step_status(&dir, &blocked, "in_progress");
    set_close_gating(&dir, "report");

    let closed = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        closed.status.success(),
        "report proceeds: {}",
        String::from_utf8_lossy(&closed.stderr)
    );
    let stderr = String::from_utf8_lossy(&closed.stderr);
    assert!(
        stderr.contains("warning:") && stderr.contains("BLOCKED-OPEN") && stderr.contains(&blocker),
        "the warning names the open blocker: {stderr}"
    );
    assert!(
        stderr.contains("(open)"),
        "the warning annotates the blocker status: {stderr}"
    );
    assert!(
        stderr.contains(".archive/closed.jsonl#") && stderr.contains(&blocked),
        "the warning points at the post-close (archive) location: {stderr}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The guard defaults to `off`: a blocked close sibling configuration
/// keeps today's behaviour (no refusal, no warning).
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[test]
fn close_gating_defaults_off() {
    let dir = temp_dir("close-gating-off");
    init_ok(&dir);
    let blocked = create_issue(&dir, "Blocked work");
    let blocker = create_issue(&dir, "Blocker");
    add_blocker_edge(&dir, &blocked, &blocker);
    step_status(&dir, &blocked, "in_progress");

    let closed = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        closed.status.success(),
        "off keeps closing: {}",
        String::from_utf8_lossy(&closed.stderr)
    );
    let stderr = String::from_utf8_lossy(&closed.stderr);
    assert!(
        !stderr.contains("BLOCKED-OPEN"),
        "off never warns: {stderr}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A wrong-shaped `deps:` block (the bad-indent slip parses the block to
/// null) is loud on both config surfaces and never falls open: `config
/// check` and `vault doctor` report it, and a close is refused instead of
/// proceeding silently unguarded.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[test]
fn close_gating_bad_shape_config_is_loud_and_never_falls_open() {
    let dir = temp_dir("close-gating-shape");
    init_ok(&dir);
    let blocked = create_issue(&dir, "Blocked work");
    let blocker = create_issue(&dir, "Blocker");
    add_blocker_edge(&dir, &blocked, &blocker);
    step_status(&dir, &blocked, "in_progress");

    let config = dir.join(".nask").join("nask.yaml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("deps:\nclose_gating: block\n");
    fs::write(&config, text).unwrap();

    let check = nask()
        .current_dir(&dir)
        .args(["config", "check"])
        .output()
        .unwrap();
    assert_eq!(
        check.status.code(),
        Some(1),
        "a finding is not a clean check"
    );
    let stdout = String::from_utf8_lossy(&check.stdout);
    assert!(
        stdout.contains("deps") && stdout.contains("must be a mapping"),
        "config check names the malformed block: {stdout}"
    );

    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert_eq!(doctor.status.code(), Some(1), "doctor reports the finding");
    let findings = String::from_utf8_lossy(&doctor.stderr);
    assert!(
        findings.contains("deps: must be a mapping"),
        "doctor names the malformed block: {findings}"
    );

    let before = tree_snapshot(&dir);
    let refused = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert_eq!(
        refused.status.code(),
        Some(2),
        "the close refuses rather than proceeding unguarded"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("config error: deps: must be a mapping"),
        "a shape refusal is a config error, not a parse error: {stderr}"
    );
    assert_eq!(
        tree_snapshot(&dir),
        before,
        "the refusal writes nothing (before any mutation)"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A misnamed key inside a well-shaped `deps` block, and a stray top-level
/// `close_gating`, are the unknown-key and misplaced spellings of the same
/// silent fail-open class: both are loud on the config surfaces and the
/// close is refused.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[test]
fn close_gating_misnamed_and_misplaced_keys_are_loud_and_never_fall_open() {
    let dir = temp_dir("close-gating-keys");
    init_ok(&dir);
    let blocked = create_issue(&dir, "Blocked work");
    let blocker = create_issue(&dir, "Blocker");
    add_blocker_edge(&dir, &blocked, &blocker);
    step_status(&dir, &blocked, "in_progress");

    let config = dir.join(".nask").join("nask.yaml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("deps:\n  close_gatting: block\n");
    fs::write(&config, text).unwrap();

    let check = nask()
        .current_dir(&dir)
        .args(["config", "check"])
        .output()
        .unwrap();
    assert_eq!(
        check.status.code(),
        Some(1),
        "a finding is not a clean check"
    );
    let stdout = String::from_utf8_lossy(&check.stdout);
    assert!(
        stdout.contains("close_gatting"),
        "config check names the typo: {stdout}"
    );

    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert_eq!(doctor.status.code(), Some(1), "doctor reports the finding");
    let findings = String::from_utf8_lossy(&doctor.stderr);
    assert!(
        findings.contains("close_gatting"),
        "doctor names the typo: {findings}"
    );

    let before = tree_snapshot(&dir);
    let refused = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert_eq!(
        refused.status.code(),
        Some(2),
        "the close refuses rather than proceeding unguarded"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("close_gatting"), "{stderr}");
    assert_eq!(
        tree_snapshot(&dir),
        before,
        "the refusal writes nothing (before any mutation)"
    );

    // The misindent spelling: `deps` stays a mapping and the opt-in lands
    // at the top level.
    let text = fs::read_to_string(&config).unwrap();
    let stripped: Vec<&str> = text
        .lines()
        .filter(|line| !line.starts_with("deps:") && !line.contains("close_gat"))
        .collect();
    let mut text = stripped.join("\n");
    text.push_str("\ndeps:\n  other: 1\nclose_gating: block\n");
    fs::write(&config, text).unwrap();

    let check = nask()
        .current_dir(&dir)
        .args(["config", "check"])
        .output()
        .unwrap();
    assert_eq!(check.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&check.stdout);
    assert!(
        stdout.contains("unknown top-level key"),
        "config check names the stray: {stdout}"
    );

    let before = tree_snapshot(&dir);
    let refused = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("close_gating"), "{stderr}");
    assert_eq!(tree_snapshot(&dir), before, "the refusal writes nothing");
    fs::remove_dir_all(&dir).ok();
}

/// A misspelled `deps` block name carrying the guard child (`dependencies:`)
/// is the near-miss spelling of the same silent fail-open class: `config
/// check` and `vault doctor` are loud, and the close is refused before any
/// write.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[test]
fn close_gating_misspelled_block_name_is_loud_and_never_falls_open() {
    let dir = temp_dir("close-gating-block-name");
    init_ok(&dir);
    let blocked = create_issue(&dir, "Blocked work");
    let blocker = create_issue(&dir, "Blocker");
    add_blocker_edge(&dir, &blocked, &blocker);
    step_status(&dir, &blocked, "in_progress");

    let config = dir.join(".nask").join("nask.yaml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("dependencies:\n  close_gating: block\n");
    fs::write(&config, text).unwrap();

    let check = nask()
        .current_dir(&dir)
        .args(["config", "check"])
        .output()
        .unwrap();
    assert_eq!(
        check.status.code(),
        Some(1),
        "a misspelled block name is not a clean check"
    );
    let stdout = String::from_utf8_lossy(&check.stdout);
    assert!(
        stdout.contains("close_gating"),
        "config check names the stray guard key: {stdout}"
    );

    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert_eq!(doctor.status.code(), Some(1), "doctor reports the finding");
    let findings = String::from_utf8_lossy(&doctor.stderr);
    assert!(
        findings.contains("close_gating"),
        "doctor names the stray guard key: {findings}"
    );

    let before = tree_snapshot(&dir);
    let refused = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert_eq!(
        refused.status.code(),
        Some(2),
        "the close refuses rather than proceeding unguarded"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("close_gating"), "{stderr}");
    assert_eq!(
        tree_snapshot(&dir),
        before,
        "the refusal writes nothing (before any mutation)"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A guard-shaped key — `closeGating`, the case/separator variants, and a
/// sequence-borne guard child — is loud on both health surfaces and refuses
/// the close before any write, so the spelling rule is position-independent;
/// a declared child of a namespace-closed domain out of position
/// (`conformace: {writes: block}`) is loud by membership.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[test]
fn close_gating_top_level_near_miss_and_misplaced_strict_child_are_loud() {
    let dir = temp_dir("close-gating-top-level");
    init_ok(&dir);
    let blocked = create_issue(&dir, "Blocked work");
    let blocker = create_issue(&dir, "Blocker");
    add_blocker_edge(&dir, &blocked, &blocker);
    step_status(&dir, &blocked, "in_progress");

    let config = dir.join(".nask").join("nask.yaml");
    let base = fs::read_to_string(&config).unwrap();

    for candidate in [
        "closeGating: block\n",
        "clsoe_gating: block\n",
        "closegatinng: block\n",
        "CLOSE_GATING: block\n",
        "CLOSE-GATING: block\n",
        "close_GATING: block\n",
        "CLOSE_gating: block\n",
        "foo:\n  - close_gating: block\n",
        "archive:\n  - close_gating: block\n",
        "archive:\n  archive_statuses:\n    - close_gating: block\n",
    ] {
        fs::write(&config, format!("{base}{candidate}")).unwrap();

        let check = nask()
            .current_dir(&dir)
            .args(["config", "check"])
            .output()
            .unwrap();
        assert_eq!(
            check.status.code(),
            Some(1),
            "{candidate:?}: a finding is not clean"
        );
        assert!(
            String::from_utf8_lossy(&check.stdout).contains("close_gating"),
            "{candidate:?}: config check names the guard spelling"
        );

        let doctor = nask()
            .current_dir(&dir)
            .args(["vault", "doctor"])
            .output()
            .unwrap();
        assert_eq!(
            doctor.status.code(),
            Some(1),
            "{candidate:?}: doctor reports it"
        );
        assert!(
            String::from_utf8_lossy(&doctor.stderr).contains("close_gating"),
            "{candidate:?}: doctor names the guard spelling"
        );

        let before = tree_snapshot(&dir);
        let refused = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &blocked,
                "--expect-version",
                &cli_issue_version(&dir, &blocked),
                "--close",
                "done",
            ])
            .output()
            .unwrap();
        assert_eq!(
            refused.status.code(),
            Some(2),
            "{candidate:?}: the close refuses rather than proceeding unguarded"
        );
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("close_gating"),
            "{candidate:?}: the refusal names the key"
        );
        assert_eq!(
            tree_snapshot(&dir),
            before,
            "{candidate:?}: the refusal writes nothing (before any mutation)"
        );
    }

    fs::write(&config, format!("{base}conformace:\n  writes: block\n")).unwrap();
    let check = nask()
        .current_dir(&dir)
        .args(["config", "check"])
        .output()
        .unwrap();
    assert_eq!(
        check.status.code(),
        Some(1),
        "a closed-domain child out of position is a finding"
    );
    let stdout = String::from_utf8_lossy(&check.stdout);
    assert!(
        stdout.contains("conformance") && stdout.contains("writes"),
        "config check names the misplaced child: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A status write that lands on `closed` is a close entry point: the
/// guard refuses under `block` (before any write), `--force` overrides,
/// and `report` closes with the warning.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[test]
fn close_gating_guards_the_status_closed_write() {
    let dir = temp_dir("close-gating-status");
    init_ok(&dir);
    let blocked = create_issue(&dir, "Blocked work");
    let blocker = create_issue(&dir, "Blocker");
    add_blocker_edge(&dir, &blocked, &blocker);
    step_status(&dir, &blocked, "in_progress");
    set_close_gating(&dir, "block");

    let before = tree_snapshot(&dir);
    let refused = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--status",
            "closed",
        ])
        .output()
        .unwrap();
    assert_eq!(
        refused.status.code(),
        Some(2),
        "a status write to closed is a guarded close"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("cannot close") && stderr.contains(&blocker),
        "{stderr}"
    );
    assert_eq!(
        tree_snapshot(&dir),
        before,
        "the refusal writes nothing (before any mutation)"
    );

    let forced = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--status",
            "closed",
            "--force",
        ])
        .output()
        .unwrap();
    assert!(
        forced.status.success(),
        "--force closes through the status write: {}",
        String::from_utf8_lossy(&forced.stderr)
    );
    let read = nask()
        .current_dir(&dir)
        .args(["issue", "read", &blocked, "--json"])
        .output()
        .unwrap();
    let payload: serde_json::Value = serde_json::from_slice(&read.stdout).expect("issue JSON");
    assert_eq!(payload["status"], "closed", "{payload}");

    // report warns on the status write too.
    let blocked_second = create_issue(&dir, "Second blocked");
    let blocker_second = create_issue(&dir, "Second blocker");
    add_blocker_edge(&dir, &blocked_second, &blocker_second);
    step_status(&dir, &blocked_second, "in_progress");
    set_close_gating(&dir, "report");
    let closed = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked_second,
            "--expect-version",
            &cli_issue_version(&dir, &blocked_second),
            "--status",
            "closed",
        ])
        .output()
        .unwrap();
    assert!(
        closed.status.success(),
        "report proceeds: {}",
        String::from_utf8_lossy(&closed.stderr)
    );
    let stderr = String::from_utf8_lossy(&closed.stderr);
    assert!(
        stderr.contains("warning:")
            && stderr.contains("BLOCKED-OPEN")
            && stderr.contains(&blocker_second),
        "the status write warns like the close: {stderr}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The guard also applies under the full FSM workflow: the refusal runs
/// before the machine's close wall, and `--force` closes from
/// `integrate`.
#[expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]
#[test]
fn close_gating_block_applies_on_the_fsm_workflow() {
    let dir = temp_dir("close-gating-fsm");
    init_fsm_ok(&dir);
    let blocked = create_issue(&dir, "Blocked work");
    let blocker = create_issue(&dir, "Blocker");
    add_blocker_edge(&dir, &blocked, &blocker);
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        step_status(&dir, &blocked, status);
    }
    set_close_gating(&dir, "block");

    let refused = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2), "the FSM vault refuses too");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("cannot close") && stderr.contains(&blocker),
        "{stderr}"
    );

    let forced = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &blocked,
            "--expect-version",
            &cli_issue_version(&dir, &blocked),
            "--close",
            "done",
            "--force",
        ])
        .output()
        .unwrap();
    assert!(
        forced.status.success(),
        "force closes from integrate: {}",
        String::from_utf8_lossy(&forced.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Built-in issue templates — `issue create --template <name>`
// ---------------------------------------------------------------------------

#[test]
fn issue_create_with_template_uses_bundled_template() {
    let dir = temp_dir("issue-template");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Big epic",
            "--type",
            "epic",
            "--template",
            "epic",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("## Goal"), "{file}");
    assert!(file.contains("### Definition of Done"), "{file}");
    assert!(file.contains("### Child Issues"), "{file}");
    assert!(file.contains("type: \"epic\""), "{file}");
    assert!(file.contains("# Big epic"), "title placeholder: {file}");
    // An unknown template errors clearly.
    let missing = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "X", "--template", "nope"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("template not found: nope"),
        "{}",
        String::from_utf8_lossy(&missing.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_splits_user_template_frontmatter() {
    // An issue-side user template carrying a frontmatter block renders
    // body-only — the raw `---` block must never land in the Description
    // (it lints dirty: MD065/MD003/MD022).
    let dir = temp_dir("issue-template-frontmatter");
    init_ok(&dir);
    fs::create_dir_all(dir.join(".nask/templates/issues")).unwrap();
    fs::write(
        dir.join(".nask/templates/issues/task.md"),
        "---\nseverity: \"\"\n---\n\n# {{ title }}\n\n## Custom section\n\n- TBD\n",
    )
    .unwrap();
    let create = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Frontmatter split",
            "--template",
            "task",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    // The body region (after the issue's own frontmatter) carries the
    // rendered template minus the template's frontmatter block.
    let body = file.splitn(3, "---").nth(2).unwrap_or_default();
    assert!(body.contains("## Custom section"), "{file}");
    assert!(
        body.contains("# Frontmatter split"),
        "title placeholder: {file}"
    );
    assert!(
        !body.contains("severity:"),
        "template frontmatter must not leak into the body: {file}"
    );
    assert!(
        !body.contains("---"),
        "raw frontmatter fence must not appear in the body: {file}"
    );
    // The created issue lints clean — no MD065/MD003/MD022.
    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    assert!(
        lint.status.success(),
        "lint: {}{}",
        String::from_utf8_lossy(&lint.stdout),
        String::from_utf8_lossy(&lint.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_type_and_template_cohere() {
    let dir = temp_dir("issue-type-template");
    init_ok(&dir);
    // task: typed frontmatter (type + FSM initial status) plus the task
    // body with acceptance criteria / effort / ## Subtasks.
    let task = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Do the thing",
            "--type",
            "task",
            "--template",
            "task",
        ])
        .output()
        .unwrap();
    assert!(
        task.status.success(),
        "task create: {}",
        String::from_utf8_lossy(&task.stderr)
    );
    let task_id = String::from_utf8_lossy(&task.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let file = fs::read_to_string(issue_file(&dir, &task_id)).unwrap();
    assert!(file.contains("type: \"task\""), "{file}");
    assert!(file.contains("status: \"open\""), "{file}");
    assert!(file.contains("# Do the thing"), "title placeholder: {file}");
    assert!(file.contains("### Acceptance criteria"), "{file}");
    assert!(file.contains("### Effort estimate"), "{file}");
    assert!(file.contains("## Subtasks"), "{file}");
    assert!(
        file.contains("- [ ]"),
        "acceptance + subtask checkboxes: {file}"
    );

    // feature: user story + acceptance criteria.
    let feature = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "New capability",
            "--type",
            "feature",
            "--template",
            "feature",
        ])
        .output()
        .unwrap();
    assert!(
        feature.status.success(),
        "{}",
        String::from_utf8_lossy(&feature.stderr)
    );
    let feature_id = String::from_utf8_lossy(&feature.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let file = fs::read_to_string(issue_file(&dir, &feature_id)).unwrap();
    assert!(file.contains("type: \"feature\""), "{file}");
    assert!(file.contains("### User story"), "{file}");
    assert!(file.contains("## Subtasks"), "{file}");

    // bug: repro / environment / regression assessment.
    let bug = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "It breaks",
            "--type",
            "bug",
            "--template",
            "bug",
        ])
        .output()
        .unwrap();
    assert!(
        bug.status.success(),
        "{}",
        String::from_utf8_lossy(&bug.stderr)
    );
    let bug_id = String::from_utf8_lossy(&bug.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let file = fs::read_to_string(issue_file(&dir, &bug_id)).unwrap();
    assert!(file.contains("type: \"bug\""), "{file}");
    assert!(file.contains("### Steps to reproduce"), "{file}");
    assert!(file.contains("### Environment"), "{file}");
    assert!(file.contains("### Regression assessment"), "{file}");

    // sub-issue: single outcome + required parent doc, linked to the
    // feature (a flat default type).
    let sub = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Small piece",
            "--type",
            "sub-issue",
            "--template",
            "sub-issue",
            "--parent",
            &feature_id,
        ])
        .output()
        .unwrap();
    assert!(
        sub.status.success(),
        "{}",
        String::from_utf8_lossy(&sub.stderr)
    );
    let sub_id = String::from_utf8_lossy(&sub.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let file = fs::read_to_string(issue_file(&dir, &sub_id)).unwrap();
    assert!(file.contains("type: \"sub-issue\""), "{file}");
    assert!(file.contains("## Outcome"), "{file}");
    assert!(file.contains("Required"), "parent-required doc: {file}");
    assert!(
        file.contains(&format!("parent: \"{feature_id}\"")),
        "{file}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn custom_types_all_render_their_templates() {
    let dir = temp_dir("custom-type-templates");
    init_ok(&dir);
    // Custom types are configured in nask.yaml; the vault below declares
    // the Jira-preset extras story/subtask. Their bundled bodies were
    // dropped in favour of the type-adjacent rule, so a declaring vault
    // supplies user shadows — the user-owned template path, no compat
    // shims. The leaf type requires a parent.
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ntypes:\n  epic:\n    done_when_children_done: true\n  story: {}\n  task: {}\n  bug: {}\n  subtask:\n    leaf: true\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/issues")).unwrap();
    fs::write(
        dir.join(".nask/templates/issues/story.md"),
        "# {{ title }}\n\n## User Story\n\nAs a ...\n",
    )
    .unwrap();
    fs::write(
        dir.join(".nask/templates/issues/subtask.md"),
        "# {{ title }}\n\n## Outcome\n\nRequired: parent.\n",
    )
    .unwrap();
    let parent = create_issue(&dir, "Parent task");
    for (issue_type, template, anchor) in [
        ("epic", "epic", "### Definition of Done"),
        ("story", "story", "## User Story"),
        ("task", "task", "### Acceptance criteria"),
        ("bug", "bug", "### Steps to reproduce"),
        ("subtask", "subtask", "## Outcome"),
    ] {
        let mut args = vec![
            "issue",
            "create",
            "--title",
            "Jira work",
            "--type",
            issue_type,
            "--template",
            template,
        ];
        if issue_type == "subtask" {
            args.extend(["--parent", &parent]);
        }
        let create = nask().current_dir(&dir).args(args).output().unwrap();
        assert!(
            create.status.success(),
            "{issue_type}: {}",
            String::from_utf8_lossy(&create.stderr)
        );
        let id = String::from_utf8_lossy(&create.stdout)
            .split_whitespace()
            .next()
            .unwrap()
            .to_string();
        let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
        assert!(file.contains(&format!("type: \"{issue_type}\"")), "{file}");
        assert!(file.contains(anchor), "{issue_type}: {file}");
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_template_named_type_infers_the_type() {
    // `--template epic` without `--type` produces type=epic — the
    // template name IS the intent, no silent fallback to the default
    // type.
    let dir = temp_dir("infer-type-from-template");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Inferred epic",
            "--template",
            "epic",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "template inference: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(
        file.contains("type: \"epic\""),
        "template epic must infer epic: {file}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_explicit_type_wins_over_the_template_name() {
    // Diverging combos are allowed: the explicit --type is the intent.
    let dir = temp_dir("explicit-type-wins");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Explicit wins",
            "--template",
            "epic",
            "--type",
            "bug",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "explicit type: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(
        file.contains("type: \"bug\""),
        "explicit --type must win: {file}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_non_type_template_stays_body_only() {
    // chore/qa-review/security-review are body-only: no inference, the
    // vault default type stands (registered behavior, unchanged).
    let dir = temp_dir("body-only-template");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Chores",
            "--template",
            "chore",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "body-only template: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(
        file.contains("type: \"task\""),
        "no inference for chore: {file}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_type_adjacent_template_errors_loudly() {
    // story/subtask lost their bundled bodies, and the shared resolver
    // rejects the undeclared type-adjacent names with the valid types —
    // never a silent default-type fallback.
    let dir = temp_dir("type-adjacent-loud");
    init_ok(&dir);
    for adjacent in ["story", "subtask"] {
        let out = nask()
            .current_dir(&dir)
            .args(["issue", "create", "--title", "X", "--template", adjacent])
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{adjacent} must be rejected, not silently defaulted"
        );
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(adjacent), "{err}");
        for valid in ["bug", "epic", "feature", "sub-issue", "task"] {
            assert!(
                err.contains(valid),
                "the loud remedy must name valid type {valid}: {err}"
            );
        }
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_template_conflicts_with_body_file() {
    let dir = temp_dir("issue-template-conflict");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "X",
            "--template",
            "task",
            "--body-file",
            "-",
        ])
        .stdin(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert!(!out.status.success(), "template + body-file must conflict");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_adr_frontmatter_has_real_keys_and_validates() {
    let dir = temp_dir("adr-keys");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "adr", "--title", "Adopt ZFS"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = dir.join("docs").join("adr").join("ADR-0001-adopt-zfs.md");
    let file = fs::read_to_string(&doc_path).unwrap();
    // Real frontmatter keys with real defaults carry from day one;
    // placeholder-VALUED keys do not persist: `consulted` / `informed`
    // ship as real empty lists, while a `category: "<category>"`
    // placeholder is dropped at create.
    let frontmatter = file.split("---").nth(1).unwrap_or_default();
    for key in ["consulted:", "informed:"] {
        assert!(
            frontmatter.contains(key),
            "adr frontmatter missing {key}: {file}"
        );
    }
    assert!(
        !frontmatter.contains("category:"),
        "the category placeholder must not persist: {file}"
    );
    // The frontmatter must be parsed into the doc's frontmatter block,
    // never dumped into the body.
    let body = file.split("---").nth(2).unwrap_or_default();
    assert!(
        !body.contains("consulted:") && !body.contains("informed:") && !body.contains("category:"),
        "template frontmatter leaked into the body: {file}"
    );
    // And the result validates cleanly against the default schema.
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "validate: {}",
        String::from_utf8_lossy(&validate.stdout)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Default issue FSM — every vault gets the review-as-state
// machine; `status_fsm: false` opts out (free-form).
// ---------------------------------------------------------------------------

#[test]
fn issue_update_enforces_the_simple_default_on_new_vaults() {
    let dir = temp_dir("simple-default");
    init_ok(&dir);
    let id = create_issue(&dir, "Simple walk");

    // The review-chain statuses are outside the simple workflow.
    let outside = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--status",
            "review",
        ])
        .output()
        .unwrap();
    assert!(!outside.status.success(), "review must be unreachable");
    let err = String::from_utf8_lossy(&outside.stderr);
    assert!(
        err.contains("FSM: cannot transition from open to review"),
        "stderr: {err}"
    );
    assert!(
        err.contains("allowed targets: open, in_progress, blocked, deferred"),
        "stderr: {err}"
    );

    // The four active statuses move freely among themselves.
    for status in ["in_progress", "blocked", "deferred", "open"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &cli_issue_version(&dir, &id),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(
            step.status.success(),
            "{status}: {}",
            String::from_utf8_lossy(&step.stderr)
        );
    }
    // Close from a non-done-adjacent status is walled; in_progress may.
    let denied = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "nope",
        ])
        .output()
        .unwrap();
    assert!(!denied.status.success(), "close from open must fail");
    let err = String::from_utf8_lossy(&denied.stderr);
    assert!(
        err.contains("FSM: cannot close from open") && err.contains("only in_progress may close"),
        "stderr: {err}"
    );
    let step = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(step.status.success());
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "close from in_progress: {}",
        String::from_utf8_lossy(&close.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_close_is_gated_by_the_simple_default() {
    let dir = temp_dir("simple-close");
    init_ok(&dir);
    let id = create_issue(&dir, "Close me");

    // Closing from open is walled: the close names the closeable status.
    let early = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "Done",
        ])
        .output()
        .unwrap();
    assert!(!early.status.success(), "close from open must fail");
    let err = String::from_utf8_lossy(&early.stderr);
    assert!(err.contains("FSM: cannot close from open"), "stderr: {err}");
    assert!(err.contains("only in_progress may close"), "stderr: {err}");

    // Move to the done-adjacent in_progress, then close.
    let step = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        step.status.success(),
        "in_progress: {}",
        String::from_utf8_lossy(&step.stderr)
    );
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "Shipped",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "close from in_progress: {}",
        String::from_utf8_lossy(&close.stderr)
    );
    // Closing compacts: the record lands in the JSONL archive and the
    // markdown file is removed; the issue stays readable.
    assert!(
        !issue_file(&dir, &id).exists(),
        "closed issue must not stay markdown"
    );
    let archive = dir.join("issues/.archive/closed.jsonl");
    assert!(archive.is_file(), "closed issue must land in closed.jsonl");
    let archive_text = fs::read_to_string(&archive).unwrap();
    let lines: Vec<&str> = archive_text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert_eq!(lines.len(), 1, "one archive line per close");
    assert!(
        lines[0].contains(&id),
        "archive line must carry the issue id"
    );
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "closed issue must still resolve: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    assert!(
        String::from_utf8_lossy(&show.stdout).contains("Close me"),
        "show must render the archived document"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_close_is_gated_by_the_explicit_fsm() {
    // `nask init --workflow fsm` pins the full machine: the integrate
    // close wall and the deferred escape hatch are byte-identical to
    // the pre-flip behavior.
    let dir = temp_dir("fsm-close-explicit");
    let init = nask()
        .current_dir(&dir)
        .args(["init", "--workflow", "fsm"])
        .output()
        .unwrap();
    assert!(init.status.success(), "init --workflow fsm");
    let id = create_issue(&dir, "FSM close");
    let early = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "Done",
        ])
        .output()
        .unwrap();
    assert!(!early.status.success(), "close from open must fail");
    let err = String::from_utf8_lossy(&early.stderr);
    assert!(err.contains("FSM: cannot close from open"), "stderr: {err}");
    assert!(err.contains("only integrate may close"), "stderr: {err}");
    assert!(err.contains("escape hatch: deferred"), "stderr: {err}");
    assert!(err.contains("next step is in_progress"), "stderr: {err}");
    // The full pipeline is reachable.
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &cli_issue_version(&dir, &id),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(
            step.status.success(),
            "{status}: {}",
            String::from_utf8_lossy(&step.stderr)
        );
    }
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "Shipped",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "close from integrate: {}",
        String::from_utf8_lossy(&close.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_list_accepts_fsm_status_filters() {
    let dir = temp_dir("fsm-filter");
    let init = nask()
        .current_dir(&dir)
        .args(["init", "--workflow", "fsm"])
        .output()
        .unwrap();
    assert!(init.status.success(), "init --workflow fsm");
    let id = create_issue(&dir, "Filter me");
    for status in ["in_progress", "review"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &cli_issue_version(&dir, &id),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(step.status.success());
    }
    let list = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--status", "review"])
        .output()
        .unwrap();
    assert!(list.status.success());
    assert!(
        String::from_utf8_lossy(&list.stdout).contains(&id),
        "review filter must match: {}",
        String::from_utf8_lossy(&list.stdout)
    );
    fs::remove_dir_all(&dir).ok();
}

/// `issue list --type` filters on the issue type — the shared
/// `IssueListParams` field the CLI gains — and an unknown type is a LOUD
/// error naming the valid types (never a silent empty list).
#[test]
fn issue_list_type_filter_matches_and_rejects_unknown_loudly() {
    let dir = temp_dir("issue-list-type");
    init_ok(&dir);
    let task = create_issue(&dir, "A task");
    let bug_create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "A bug", "--type", "bug"])
        .output()
        .unwrap();
    assert!(
        bug_create.status.success(),
        "bug create: {}",
        String::from_utf8_lossy(&bug_create.stderr)
    );
    let bug = String::from_utf8_lossy(&bug_create.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();

    // The type filter matches exactly the requested type.
    let tasks = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--type", "task"])
        .output()
        .unwrap();
    assert!(
        tasks.status.success(),
        "{}",
        String::from_utf8_lossy(&tasks.stderr)
    );
    let tasks_out = String::from_utf8_lossy(&tasks.stdout);
    assert!(
        tasks_out.contains(&task),
        "task filter must match the task: {tasks_out}"
    );
    assert!(
        !tasks_out.contains(&bug),
        "task filter must not match the bug: {tasks_out}"
    );

    let bugs = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--type", "bug", "--json"])
        .output()
        .unwrap();
    assert!(
        bugs.status.success(),
        "{}",
        String::from_utf8_lossy(&bugs.stderr)
    );
    let bugs_out = String::from_utf8_lossy(&bugs.stdout);
    assert!(bugs_out.contains(&bug), "bug filter must match: {bugs_out}");
    assert!(
        !bugs_out.contains(&task),
        "bug filter must not match the task: {bugs_out}"
    );

    // An unknown type errors loudly, naming the valid types.
    let unknown = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--type", "taask"])
        .output()
        .unwrap();
    assert!(
        !unknown.status.success(),
        "unknown type must be a loud failure: {}",
        String::from_utf8_lossy(&unknown.stdout)
    );
    let err = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        err.contains("taask") && err.contains("task") && err.contains("bug"),
        "the error names the offending type and the valid set: {err}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `issue list --parent` enumerates one parent's live children in a
/// single call: an unknown parent value is an EMPTY result (filter
/// semantics, never an error), a childless parent yields empty, and the
/// filter composes with `--status`. Without the flag the listing is
/// unchanged.
#[test]
fn issue_list_parent_filter_enumerates_children() {
    let dir = temp_dir("issue-list-parent");
    init_ok(&dir);
    let epic = create_issue_typed_with_body(&dir, "epic", "An epic", "Epic body");
    let child = create_issue_with_parent(&dir, "A child", &epic);
    // A leaf-type issue: it may never parent, so it is its own empty case.
    let leaf = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--type",
            "sub-issue",
            "--title",
            "A leaf",
            "--parent",
            &epic,
        ])
        .output()
        .unwrap();
    assert!(
        leaf.status.success(),
        "leaf create: {}",
        String::from_utf8_lossy(&leaf.stderr)
    );
    let leaf_child = String::from_utf8_lossy(&leaf.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let unrelated = create_issue(&dir, "Unrelated");

    // The filter returns exactly the epic's children.
    let children = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--parent", &epic, "--json"])
        .output()
        .unwrap();
    assert!(
        children.status.success(),
        "--parent: {}",
        String::from_utf8_lossy(&children.stderr)
    );
    let json = parse_json(&children);
    let ids: Vec<&str> = json["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id"))
        .collect();
    assert_eq!(ids.len(), 2, "exactly the epic's children: {json}");
    assert!(ids.contains(&child.as_str()), "the child is listed: {json}");
    assert!(
        ids.contains(&leaf_child.as_str()),
        "the leaf child is listed: {json}"
    );
    assert!(
        !ids.contains(&epic.as_str()) && !ids.contains(&unrelated.as_str()),
        "neither the parent nor an unrelated issue is listed: {json}"
    );

    // An unknown parent value is an empty result, not an error.
    let unknown = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--parent", "NASK-zzzz", "--json"])
        .output()
        .unwrap();
    assert!(
        unknown.status.success(),
        "unknown parent must not error: {}",
        String::from_utf8_lossy(&unknown.stderr)
    );
    assert_eq!(
        parse_json(&unknown)["issues"]
            .as_array()
            .expect("issues array")
            .len(),
        0,
        "unknown parent yields an empty list"
    );

    // A childless parent yields an empty result too.
    let childless = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--parent", &child, "--json"])
        .output()
        .unwrap();
    assert!(childless.status.success());
    assert_eq!(
        parse_json(&childless)["issues"]
            .as_array()
            .expect("issues array")
            .len(),
        0,
        "a childless parent yields an empty list"
    );

    // A leaf-type parent can never have children: empty, never an error.
    let leaf_parent = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--parent", &leaf_child, "--json"])
        .output()
        .unwrap();
    assert!(
        leaf_parent.status.success(),
        "a leaf parent must not error: {}",
        String::from_utf8_lossy(&leaf_parent.stderr)
    );
    assert_eq!(
        parse_json(&leaf_parent)["issues"]
            .as_array()
            .expect("issues array")
            .len(),
        0,
        "a leaf-type parent yields an empty list"
    );

    // Composes with --status: the intersection, not either alone.
    let progress = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &child,
            "--expect-version",
            &cli_issue_version(&dir, &child),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(progress.status.success());
    let composed = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "list",
            "--parent",
            &epic,
            "--status",
            "in_progress",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        composed.status.success(),
        "--parent --status: {}",
        String::from_utf8_lossy(&composed.stderr)
    );
    let composed_json = parse_json(&composed);
    let composed_ids: Vec<&str> = composed_json["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|issue| issue["id"].as_str().expect("issue id"))
        .collect();
    assert_eq!(
        composed_ids,
        [child.as_str()],
        "--parent composes with --status (intersection)"
    );

    // Default behaviour is unchanged: no --parent lists every issue.
    let all = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--json"])
        .output()
        .unwrap();
    assert!(all.status.success());
    assert_eq!(
        parse_json(&all)["issues"]
            .as_array()
            .expect("issues array")
            .len(),
        4,
        "no --parent lists the whole corpus"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn keyless_vaults_run_the_simple_default_and_doctor_pins_it() {
    let dir = temp_dir("simple-no-keys");
    init_ok(&dir);
    // A minimal nask.yaml with no status_* keys: the simple workflow is
    // the effective default.
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\n",
    )
    .unwrap();
    let id = create_issue(&dir, "Simple default");

    // Outside the simple set: rejected.
    let outside = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--status",
            "review",
        ])
        .output()
        .unwrap();
    assert!(
        !outside.status.success(),
        "review must be unreachable under the default"
    );
    let err = String::from_utf8_lossy(&outside.stderr);
    assert!(
        err.contains("FSM: cannot transition from open to review"),
        "stderr: {err}"
    );

    // `doctor` reports the ambient default; `doctor --fix` pins it
    // explicitly (one-time, loud).
    let report = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&report.stdout);
    assert!(
        text.contains("workflow: default (simple"),
        "doctor must report the effective default: {text}"
    );
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor --fix: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    let fix_text = String::from_utf8_lossy(&fix.stdout);
    assert!(
        fix_text.contains("workflow: pinned explicit status config"),
        "the pin must be loud: {fix_text}"
    );
    let pinned = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(pinned.contains("status_fsm: true"), "{pinned}");
    assert!(
        pinned.contains("open:open,in_progress,blocked,deferred"),
        "{pinned}"
    );

    // One-time: a second --fix leaves the file byte-identical.
    let second = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(second.status.success());
    assert_eq!(
        fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap(),
        pinned,
        "the pin must be a no-op on re-run"
    );
    assert!(
        String::from_utf8_lossy(&second.stdout).contains("workflow: configured"),
        "the pinned vault reports configured"
    );

    // The pinned simple config keeps the semantics: an in_progress move
    // and close still work.
    let step = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        step.status.success(),
        "pinned simple move: {}",
        String::from_utf8_lossy(&step.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_stays_free_form_with_explicit_status_fsm_false() {
    let dir = temp_dir("fsm-opt-out");
    init_ok(&dir);
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\n",
    )
    .unwrap();
    let id = create_issue(&dir, "Free form");

    // With the explicit opt-out, review (and even close) is a free-form
    // move.
    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--status",
            "review",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "free-form status: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "Done",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "free-form close: {}",
        String::from_utf8_lossy(&close.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_fix_migrates_loose_issue_into_status_subdir() {
    let dir = temp_dir("doctor-migrate");
    nask().current_dir(&dir).arg("init").output().unwrap();
    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Loose issue"])
        .output()
        .unwrap();
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    // Simulate a loose file: directly in issues/, outside any status dir.
    fs::rename(
        issue_file(&dir, &id),
        dir.join("issues").join(format!("{id}.md")),
    )
    .unwrap();

    // doctor detects the misplaced file and reports it (exit 1).
    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(!doctor.status.success(), "doctor must flag the layout");
    let mut report = String::from_utf8_lossy(&doctor.stdout).to_string();
    report.push_str(&String::from_utf8_lossy(&doctor.stderr));
    assert!(
        report.contains("[LAYOUT]") && report.contains("expected issues/open"),
        "doctor must report the misplaced file: {report}"
    );

    // doctor --fix moves the file into its status subdir, with a plain
    // per-file message.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor --fix: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    let fix_out = String::from_utf8_lossy(&fix.stdout);
    assert!(
        fix_out.contains("layout: moved") && fix_out.contains("issues/open/"),
        "doctor --fix must print the move: {fix_out}"
    );
    assert!(
        issue_file(&dir, &id).is_file(),
        "loose file must be moved into issues/open/"
    );
    let clean = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let mut clean_report = String::from_utf8_lossy(&clean.stdout).to_string();
    clean_report.push_str(&String::from_utf8_lossy(&clean.stderr));
    assert!(
        clean.status.success(),
        "doctor must pass after the move: {clean_report}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_reports_and_fixes_scoped_ignore_file_hygiene() {
    // Init writes the three scoped ignore files and never the repository
    // root; doctor reports `[GITIGNORE]` findings and --fix migrates
    // byte-identical legacy root sections.
    let dir = temp_dir("doctor-gitignore");
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::create_dir_all(dir.join("issues")).unwrap();
    init_ok(&dir);

    assert!(dir.join(".nask/.gitignore").is_file());
    assert!(dir.join("docs/.gitignore").is_file());
    assert!(dir.join("issues/.gitignore").is_file());
    assert!(
        !dir.join(".gitignore").exists(),
        "init must never write the repository-root .gitignore"
    );

    // Simulate a legacy vault: the old root sections (byte-identical)
    // plus user content.
    let user = "# user content stays\n";
    let legacy = format!(
        "{user}\n{}\n{}",
        nask_core::resources::VAULT_GITIGNORE_SECTION,
        nask_core::resources::ARCHIVE_GITIGNORE_SECTION
    );
    fs::write(dir.join(".gitignore"), &legacy).unwrap();

    // Plain doctor reports the legacy sections (exit 1) and never touches
    // the user-owned root file.
    let report = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        !report.status.success(),
        "doctor must flag the legacy root sections"
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&report.stdout),
        String::from_utf8_lossy(&report.stderr)
    );
    assert!(
        all.contains("[GITIGNORE]") && all.contains("legacy root section"),
        "doctor must print the [GITIGNORE] finding: {all}"
    );
    assert_eq!(
        fs::read_to_string(dir.join(".gitignore")).unwrap(),
        legacy,
        "plain doctor must never rewrite the root file"
    );

    // `doctor --fix` migrates: byte-identical sections removed, user bytes
    // kept, scoped files intact.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor --fix: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    let fix_out = String::from_utf8_lossy(&fix.stdout);
    assert!(
        fix_out.contains("gitignore: removed legacy root section"),
        "the migration must be loud: {fix_out}"
    );
    let after = fs::read_to_string(dir.join(".gitignore")).unwrap();
    assert!(after.starts_with(user), "user bytes must survive:\n{after}");
    assert!(!after.contains(".nask/*"), "{after}");
    assert!(!after.contains("issues/.archive/trash.jsonl"), "{after}");

    // A clean follow-up doctor is healthy.
    let clean = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let mut clean_report = String::from_utf8_lossy(&clean.stdout).to_string();
    clean_report.push_str(&String::from_utf8_lossy(&clean.stderr));
    assert!(
        clean.status.success(),
        "doctor must pass after the migration: {clean_report}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_fix_never_clobbers_an_unreadable_scoped_gitignore() {
    // A scoped `.gitignore` nask cannot read (invalid UTF-8, permissions)
    // must stay byte-identical — `doctor --fix` skips it and reports the
    // non-fixable finding, never rewriting bytes it could not read.
    let dir = temp_dir("doctor-gitignore-nonutf8");
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::create_dir_all(dir.join("issues")).unwrap();
    init_ok(&dir);
    let docs_ignore = dir.join("docs/.gitignore");
    let user_bytes: &[u8] = b"# caf\xe9 user bytes stay\n";
    fs::write(&docs_ignore, user_bytes).unwrap();

    // Plain doctor flags the file as a non-fixable finding (exit 1).
    let report = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        !report.status.success(),
        "doctor must flag the unreadable file"
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&report.stdout),
        String::from_utf8_lossy(&report.stderr)
    );
    assert!(
        all.contains("[GITIGNORE]") && all.contains("cannot be read"),
        "doctor must report the unreadable scoped file: {all}"
    );

    // `doctor --fix` must NOT rewrite the file and must not claim success.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        !fix.status.success(),
        "doctor --fix must not exit 0 while the file stays unreadable"
    );
    let fix_all = format!(
        "{}{}",
        String::from_utf8_lossy(&fix.stdout),
        String::from_utf8_lossy(&fix.stderr)
    );
    assert!(
        fix_all.contains("gitignore") && fix_all.contains("cannot read"),
        "the skip must be loud: {fix_all}"
    );
    assert_eq!(
        fs::read(&docs_ignore).unwrap(),
        user_bytes,
        "unreadable user bytes must never be rewritten"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_reports_a_marker_edited_legacy_archive_block() {
    // An edit to the legacy section's marker line must still surface as
    // a report-only `[GITIGNORE]` finding (this repo's own root archive
    // block is this case).
    let dir = temp_dir("doctor-marker-edited");
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::create_dir_all(dir.join("issues")).unwrap();
    init_ok(&dir);
    let repo_block = "# Nask issue archive (legacy marker): closed.jsonl stays tracked for\n\
                      # git-diffable history; trash.jsonl is an ephemeral soft-delete log.\n\
                      /issues/.archive/trash.jsonl\n";
    fs::write(dir.join(".gitignore"), repo_block).unwrap();

    let report = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        !report.status.success(),
        "doctor must report the edited remnant"
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&report.stdout),
        String::from_utf8_lossy(&report.stderr)
    );
    assert!(
        all.contains("[GITIGNORE]") && all.contains("edited") && all.contains("archive"),
        "the marker-edited section must be reported: {all}"
    );

    // `--fix` is report-only here: exit 1, bytes untouched.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(!fix.status.success(), "doctor --fix must not claim success");
    assert_eq!(
        fs::read_to_string(dir.join(".gitignore")).unwrap(),
        repo_block
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_fix_scaffolds_only_the_simple_reachable_set() {
    // `doctor --fix` materialises the machine-REACHABLE status dirs that
    // are missing, loudly, and never the FSM-era full 10-name set into a
    // simple vault.
    let dir = temp_dir("doctor-scaffold-simple");
    init_ok(&dir);
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor --fix: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    let out = String::from_utf8_lossy(&fix.stdout);
    for created in ["blocked", "closed", "deferred", "in_progress", "open"] {
        let listing = format!(
            "layout: created {}",
            dir.join("issues").join(created).display()
        );
        assert!(
            out.contains(&listing),
            "the repair must list {created}: {out}"
        );
        assert!(
            dir.join("issues").join(created).join(".gitkeep").is_file(),
            "missing .gitkeep in {created}"
        );
    }
    for not_reachable in ["review", "needs_changes", "fix", "re_review", "integrate"] {
        assert!(
            !dir.join("issues").join(not_reachable).exists(),
            "the simple machine must not scaffold {not_reachable}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_fix_scaffolds_the_fsm_reachable_set() {
    // The explicit FSM's first doctor --fix materialises all ten
    // reachable dirs.
    let dir = temp_dir("doctor-scaffold-fsm");
    init_fsm_ok(&dir);
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor --fix: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    let out = String::from_utf8_lossy(&fix.stdout);
    for created in [
        "blocked",
        "closed",
        "deferred",
        "fix",
        "in_progress",
        "integrate",
        "needs_changes",
        "open",
        "re_review",
        "review",
    ] {
        let listing = format!(
            "layout: created {}",
            dir.join("issues").join(created).display()
        );
        assert!(
            out.contains(&listing),
            "the repair must list {created}: {out}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_fix_never_prunes_existing_status_dirs() {
    // Existing vaults are never pruned: an extra dir from an older
    // FSM-era vault survives the repair, and the loud listing covers only
    // the reachable-missing dirs.
    let dir = temp_dir("doctor-scaffold-no-prune");
    init_ok(&dir);
    fs::create_dir_all(dir.join("issues/review")).unwrap();
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor --fix: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    assert!(
        dir.join("issues/review").is_dir(),
        "an existing status dir must never be pruned"
    );
    // A second --fix is a no-op for the scaffold pass (all dirs exist).
    let second = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let second_out = String::from_utf8_lossy(&second.stdout);
    assert!(
        !second_out.contains("layout: created"),
        "the repair is idempotent: {second_out}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_reports_the_archive_config_line() {
    // The archive config line names the surviving policy only: the block
    // compacts on write and nothing else — no cap, no protection list, no
    // retention bound.
    for (name, init) in [
        ("simple", init_ok as fn(&std::path::Path)),
        ("fsm", init_fsm_ok),
    ] {
        let dir = temp_dir(&format!("doctor-archive-{name}"));
        init(&dir);
        let out = nask()
            .current_dir(&dir)
            .args(["vault", "doctor"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("archive config: ok (format: jsonl, archive_statuses: [closed])"),
            "{name}: the archive line names the surviving policy: {text}"
        );
        for retired in ["protected_statuses", "hard_limit", "retention"] {
            assert!(
                !text.contains(retired),
                "{name}: no surface reports the retired {retired:?}: {text}"
            );
        }
        fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn doctor_fix_migrates_flat_issue_and_repairs_stale_hash_in_one_run() {
    let dir = temp_dir("doctor-migrate-hash");
    init_ok(&dir);
    let id = create_issue_with_body(&dir, "Flat plus stale hash", "Original issue description.");

    // Loose file + a hand-edit (external edits are tolerated — git is
    // the integrity layer).
    let flat = dir.join("issues").join(format!("{id}.md"));
    fs::rename(issue_file(&dir, &id), &flat).unwrap();
    let text = fs::read_to_string(&flat).unwrap();
    let edited = text.replacen(
        "## History\n",
        "Hand-edited after create.\n\n## History\n",
        1,
    );
    assert_ne!(edited, text, "fixture edit must change the text");
    fs::write(&flat, edited).unwrap();

    // A single doctor --fix must move the file AND repair the hash:
    // the repair pass re-resolves paths after the layout move instead
    // of walking pre-move paths (which do not exist).
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor --fix must not abort on the migrated path: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    assert!(
        issue_file(&dir, &id).is_file(),
        "loose file must be moved into issues/open/"
    );
    let after = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        after.status.success(),
        "doctor must be clean after the single --fix run: {}",
        String::from_utf8_lossy(&after.stdout)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_reports_and_fixes_legacy_flat_templates() {
    // Legacy flat `.nask/templates/<name>.md` files are [TEMPLATE]
    // findings; `--fix` moves built-in doc names to
    // `docs/<name>/<name>.md` and built-in issue names to
    // `issues/<name>.md`; a name matching neither registry stays put
    // with a warning.
    let dir = temp_dir("doctor-templates");
    init_ok(&dir);
    fs::write(dir.join(".nask/templates/adr.md"), "ADR body\n").unwrap();
    fs::write(dir.join(".nask/templates/task.md"), "Task body\n").unwrap();
    fs::write(dir.join(".nask/templates/whatever.md"), "W\n").unwrap();

    // doctor reports the flat files (exit 1).
    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(!doctor.status.success(), "doctor must flag flat templates");
    let mut report = String::from_utf8_lossy(&doctor.stdout).to_string();
    report.push_str(&String::from_utf8_lossy(&doctor.stderr));
    assert!(report.contains("[TEMPLATE]"), "{report}");
    assert!(
        report.contains("legacy flat template"),
        "finding must explain the legacy layout: {report}"
    );

    // doctor --fix moves the classifiable files and prints the moves.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let mut fix_out = String::from_utf8_lossy(&fix.stdout).to_string();
    fix_out.push_str(&String::from_utf8_lossy(&fix.stderr));
    assert!(
        fix_out.contains("templates: moved"),
        "doctor --fix must print the moves: {fix_out}"
    );
    assert!(
        dir.join(".nask/templates/docs/adr/adr.md").is_file(),
        "doc-side shadow must move to docs/adr/adr.md"
    );
    assert!(
        dir.join(".nask/templates/issues/task.md").is_file(),
        "issue-side template must move to issues/task.md"
    );
    assert!(
        dir.join(".nask/templates/whatever.md").is_file(),
        "unclassifiable file must stay put"
    );
    // The unclassifiable file keeps doctor warning (leave + warn).
    assert!(
        fix_out.contains("whatever") && !fix.status.success(),
        "unknown-name flat file must still warn: {fix_out}"
    );

    // A clean vault: no flat files, no pairing gaps → doctor passes.
    fs::remove_file(dir.join(".nask/templates/whatever.md")).unwrap();
    let clean = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let mut clean_report = String::from_utf8_lossy(&clean.stdout).to_string();
    clean_report.push_str(&String::from_utf8_lossy(&clean.stderr));
    assert!(
        clean.status.success(),
        "doctor must pass once templates are normalized: {clean_report}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_fix_refuses_overwriting_split_template() {
    // When BOTH layouts exist, doctor --fix must not silently overwrite
    // the split-layout template — the flat file's move is refused, it
    // keeps warning ([TEMPLATE] finding persists), the split template
    // survives, and unconflicted moves still proceed.
    let dir = temp_dir("doctor-flat-conflict");
    init_ok(&dir);
    fs::write(dir.join(".nask/templates/adr.md"), "FLAT BODY\n").unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/adr")).unwrap();
    fs::write(dir.join(".nask/templates/docs/adr/adr.md"), "SPLIT BODY\n").unwrap();
    // Control: an unconflicted flat file still moves.
    fs::write(dir.join(".nask/templates/task.md"), "Task body\n").unwrap();

    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let mut fix_out = String::from_utf8_lossy(&fix.stdout).to_string();
    fix_out.push_str(&String::from_utf8_lossy(&fix.stderr));
    // The unconflicted flat file moved; the conflicted one was refused
    // and keeps its [TEMPLATE] warning (exit stays unhealthy).
    assert!(fix_out.contains("templates: moved"), "{fix_out}");
    assert!(
        fix_out.contains("legacy flat template") && !fix.status.success(),
        "refused flat file must keep warning: {fix_out}"
    );
    assert_eq!(
        fs::read_to_string(dir.join(".nask/templates/adr.md")).unwrap(),
        "FLAT BODY\n",
        "flat file must be left in place"
    );
    assert_eq!(
        fs::read_to_string(dir.join(".nask/templates/docs/adr/adr.md")).unwrap(),
        "SPLIT BODY\n",
        "split template must not be overwritten"
    );
    assert!(
        dir.join(".nask/templates/issues/task.md").is_file(),
        "unconflicted flat file must still move"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_flags_case_colliding_stems() {
    // Portability check: a Linux-created vault can hold two
    // files whose full paths differ only by case — APFS/NTFS cannot
    // distinguish them, so checkout on mac/win breaks (git's
    // `ls-files | sort -f | uniq -di` tripwire precedent). Doctor must
    // flag the collision loudly.
    use std::path::Path;
    let dir = temp_dir("doctor-case-collision");
    init_ok(&dir);
    // Two docs whose stem differs only by case. `doc create` slugifies
    // (lowercase), so write the collision files directly.
    for (rel, title) in [
        ("docs/ADR-0001-notes.md", "Notes One"),
        ("docs/adr-0001-notes.md", "Notes Two"),
    ] {
        let path: std::path::PathBuf = dir.join(rel);
        if let Some(parent) = Path::new(rel).parent() {
            fs::create_dir_all(dir.join(parent)).unwrap();
        }
        fs::write(
            &path,
            format!(
                "---\ntype: adr\ntitle: {title}\n---\n\n# {title}\n\n## Context\n\nc\n\n## Decision\n\nd\n\n## Consequences\n\nc\n"
            ),
        )
        .unwrap();
    }

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success(),
        "case-colliding stems must make doctor unhealthy: {all}"
    );
    assert!(
        all.contains("COLLISION"),
        "doctor must emit a COLLISION finding: {all}"
    );
    assert!(
        all.contains("ADR-0001-notes.md"),
        "collision must name the colliding file: {all}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn doctor_flags_readonly_mutation_target() {
    // A mutation target that is read-only fails mid-write with a
    // confusing OS error instead of a clean preflight warning. Doctor
    // must flag readonly managed files. The probe
    // (`Permissions::readonly`) reads the Unix write bits and the Windows
    // `FILE_ATTRIBUTE_READONLY` flag alike — the probe is
    // platform-neutral; the Unix leg is exercised and a Windows CI
    // leg would validate the same probe. The `#[cfg(unix)]` guards only
    // the mode-bit setup (`PermissionsExt`), not the probe.
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("doctor-readonly-target");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Readonly doc", "# Readonly doc\n\nbody\n");
    let target = docs_file(&dir, "readonly-doc");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o444)).unwrap();
    if !std::fs::metadata(&target).unwrap().permissions().readonly() {
        // Container root ignores mode bits — nothing to assert.
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        fs::remove_dir_all(&dir).ok();
        return;
    }

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success(),
        "readonly mutation target must make doctor unhealthy: {all}"
    );
    assert!(
        all.contains("READONLY"),
        "doctor must emit a READONLY finding: {all}"
    );
    assert!(
        all.contains("readonly-doc.md"),
        "readonly finding must name the file: {all}"
    );
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn doctor_surfaces_unreadable_templates_dir() {
    // The doctor template checks propagate read_dir failures — an
    // unreadable templates directory is a loud Io failure, not a silent
    // skip.
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("doctor-unreadable-templates");
    init_ok(&dir);
    let templates = dir.join(".nask/templates");
    let original = fs::metadata(&templates).unwrap().permissions();
    fs::set_permissions(&templates, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&templates).is_ok() {
        // Root (containers) bypasses permission checks — nothing to
        // assert.
        fs::set_permissions(&templates, original).unwrap();
        fs::remove_dir_all(&dir).ok();
        return;
    }
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "doctor must flag the unreadable templates dir"
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("legacy check failed"), "{all}");
    assert!(all.contains("templates"), "{all}");
    fs::set_permissions(&templates, original).unwrap();
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_warns_on_issue_template_with_frontmatter() {
    // An issue-side user template carrying a frontmatter block is a user
    // error — the block is never rendered (issue frontmatter is
    // tracker-owned) — surfaced as a doctor [TEMPLATE] warning naming
    // the template.
    let dir = temp_dir("doctor-issue-frontmatter");
    init_ok(&dir);
    fs::create_dir_all(dir.join(".nask/templates/issues")).unwrap();
    fs::write(
        dir.join(".nask/templates/issues/epic.md"),
        "---\nseverity: \"\"\n---\n\n# {{ title }}\n",
    )
    .unwrap();
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("[TEMPLATE]"), "{all}");
    assert!(all.contains("frontmatter"), "{all}");
    assert!(all.contains("epic"), "{all}");
    // A body-only issue template is clean.
    fs::remove_file(dir.join(".nask/templates/issues/epic.md")).unwrap();
    fs::write(
        dir.join(".nask/templates/issues/task.md"),
        "# {{ title }}\n",
    )
    .unwrap();
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !all.contains("frontmatter block"),
        "body-only issue template must not warn: {all}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_custom_type_end_to_end() {
    // A new doc type registered via doc_types + a matching template
    // creates docs; without the template, template-driven create is
    // blocked with the loud mandatory-template error; --body-file stays
    // the escape hatch.
    let dir = temp_dir("doc-custom-type");
    init_ok(&dir);
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  incident:\n    fields:\n      title:\n        kind: mandatory\n      severity:\n        kind: mandatory\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/incident")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/incident/incident.md"),
        "---\nseverity: \"high\"\n---\n\n# {{ title }}\n\n## Impact\n\n- TBD\n",
    )
    .unwrap();

    // Template-driven create works; the template frontmatter supplies
    // the mandatory severity.
    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "incident",
            "--title",
            "Server down",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let path = docs_file(&dir, "server-down");
    assert!(path.is_file(), "doc must exist at {path:?}");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("severity: \"high\""), "{text}");
    assert!(text.contains("## Impact"), "{text}");

    // Without the template, create errors loudly and names the fix.
    fs::remove_dir_all(dir.join(".nask/templates/docs/incident")).unwrap();
    let blocked = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "incident",
            "--title",
            "Server down 2",
            "--field",
            "severity=high",
        ])
        .output()
        .unwrap();
    assert!(!blocked.status.success(), "create must be blocked");
    let mut blocked_out = String::from_utf8_lossy(&blocked.stdout).to_string();
    blocked_out.push_str(&String::from_utf8_lossy(&blocked.stderr));
    assert!(blocked_out.contains("has no template"), "{blocked_out}");
    assert!(
        blocked_out.contains("--body-file"),
        "error must name the escape hatch: {blocked_out}"
    );

    // --body-file is the escape hatch: create works without a template.
    let body = dir.join("body.md");
    fs::write(&body, "# Server down 3\n\n## Impact\n\n- TBD\n").unwrap();
    let escaped = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "incident",
            "--title",
            "Server down 3",
            "--field",
            "severity=high",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        escaped.status.success(),
        "body-file escape hatch: {}",
        String::from_utf8_lossy(&escaped.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_help_lists_transport_safe_flags() {
    let out = nask().args(["doc", "create", "--help"]).output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("--type"), "{text}");
    assert!(text.contains("--title"), "{text}");
    assert!(text.contains("--body-file"), "{text}");
}

#[test]
fn issue_create_and_list_round_trip() {
    let dir = temp_dir("issue");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Fix the bug"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let out = String::from_utf8_lossy(&create.stdout);
    let id = out.split_whitespace().next().unwrap_or("");
    assert!(id.starts_with("NASK-"), "id: {out}");

    let list = nask()
        .current_dir(&dir)
        .args(["issue", "list"])
        .output()
        .unwrap();
    assert!(list.status.success());
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(list_out.contains("Fix the bug"), "list: {list_out}");

    let update = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            id,
            "--expect-version",
            cli_issue_version(&dir, id).as_str(),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        update.status.success(),
        "update: {}",
        String::from_utf8_lossy(&update.stderr)
    );

    let list_again = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--status", "in_progress"])
        .output()
        .unwrap();
    let again_out = String::from_utf8_lossy(&list_again.stdout);
    assert!(again_out.contains("Fix the bug"), "filtered: {again_out}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn validate_clean_vault_exits_zero() {
    let dir = temp_dir("validate-clean");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Valid Doc"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "validate: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("All") && text.contains("validated"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn validate_reports_missing_mandatory_field() {
    let dir = temp_dir("validate-broken");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    // An adr without the mandatory `status` field.
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(
        docs_file(&dir, "broken"),
        "---\ntype: adr\ntitle: Broken\n---\nbody\n",
    )
    .unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "validate should fail");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("broken.md"), "missing path in: {all}");
    assert!(all.contains("status"), "missing field name in: {all}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn validate_json_scopes_paths_and_prunes_clean_files() {
    // `validate` supports `paths` scoping and the `--findings-only`
    // prune, mirroring `nask lint [paths]`; `--json` emits the same
    // envelope as the MCP `validate` tool.
    let dir = temp_dir("validate-json");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Good",
        "# Good\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [[good]]\n",
    );
    create_doc_with_body(
        &dir,
        "doc",
        "Linty",
        "# Linty\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- Related docs: [gone](docs/gone.md)\n",
    );

    // Scoped to the linty file: one checked file, findings present.
    // `validate` is the AGGREGATE gate — findings fail it — and
    // `--schema-only` restores the schema-only gate.
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "validate", "docs/knowledge/linty.md", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "the aggregate gate fails on findings: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("validate --json emits JSON");
    assert_eq!(parsed["validated"], 1, "{parsed}");
    assert_eq!(parsed["violations"], serde_json::json!([]), "{parsed}");
    let reports = parsed["findings"].as_array().expect("findings array");
    assert_eq!(reports.len(), 1, "{parsed}");
    assert!(
        reports[0]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["rule"] == "MARKDOWN-LINK"),
        "{parsed}"
    );

    // The same findings under `--schema-only`: reported, but the gate is
    // the schema channel again.
    let out = nask()
        .current_dir(&dir)
        .args([
            "vault",
            "validate",
            "docs/knowledge/linty.md",
            "--json",
            "--schema-only",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "--schema-only restores the schema-only gate: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Scoped to the clean file with --findings-only: the clean report is
    // pruned while the checked count stands.
    let out = nask()
        .current_dir(&dir)
        .args([
            "vault",
            "validate",
            "docs/knowledge/good.md",
            "--json",
            "--findings-only",
        ])
        .output()
        .unwrap();
    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("validate --json emits JSON");
    assert_eq!(parsed["validated"], 1, "{parsed}");
    assert_eq!(parsed["findings"], serde_json::json!([]), "{parsed}");

    // A schema violation still exits 1 and rides the violations channel.
    fs::write(
        docs_file(&dir, "bad-adr"),
        "---\ntype: adr\ntitle: Broken\n---\nbody\n",
    )
    .unwrap();
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "validate", "docs/bad-adr.md", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "violations must exit 1");
    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("validate --json emits JSON");
    assert_eq!(parsed["validated"], 1, "{parsed}");
    assert_eq!(
        parsed["violations"].as_array().map(Vec::len),
        Some(1),
        "{parsed}"
    );
    assert!(
        parsed["violations"][0].as_str().unwrap().contains("status"),
        "{parsed}"
    );

    // --findings-only is JSON-mode only: without --json it is a usage
    // error, never a silent no-op.
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "validate", "--findings-only"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "usage error is exit 2");
    fs::remove_dir_all(&dir).ok();
}

/// The human aggregate report states findings when they exist and
/// agrees with the exit code; `--schema-only` restores the schema-only
/// gate without hiding the report.
#[test]
fn validate_aggregate_gate_states_findings_and_schema_only_restores_it() {
    let dir = temp_dir("validate-aggregate-human");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Linty",
        "# Linty\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- Related docs: [gone](docs/gone.md)\n",
    );

    // A dangling markdown link: no schema violation, one lint finding —
    // the aggregate gate fails and the finding is stated.
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "the aggregate gate must fail on findings: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("MARKDOWN-LINK") && stdout.contains("gone.md"),
        "the human report must state the findings: {stdout}"
    );
    assert!(
        stdout.contains("notes checked") && stdout.contains("1 file(s) with findings"),
        "the summary agrees with the gate: {stdout}"
    );

    // --schema-only: the same report, the schema-only gate.
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "validate", "--schema-only"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "--schema-only restores the schema-only gate: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("MARKDOWN-LINK"),
        "the finding stays reported under --schema-only: {stdout}"
    );

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// `nask vault lint`: markdown rules + embedded blocks + native checks
// ---------------------------------------------------------------------------

#[test]
fn lint_clean_vault_exits_zero() {
    let dir = temp_dir("lint-clean");
    init_ok(&dir);
    // The doc template ships `## Related` placeholder links that dangle
    // until filled (same convention as the doc formats); use a body
    // override so this test exercises lint-on-clean-vault, not the
    // placeholder policy.
    let mut child = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Target",
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"# Target\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [[valid-doc]]\n")
        .unwrap();
    let target = child.wait_with_output().unwrap();
    assert!(
        target.status.success(),
        "target create: {}",
        String::from_utf8_lossy(&target.stderr)
    );
    let mut child = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Valid Doc",
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            b"# Valid Doc\n\n## Summary\n\nClean body without links.\n\n## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\n- [[target]]\n",
        )
        .unwrap();
    let create = child.wait_with_output().unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "lint on clean vault must exit 0: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("clean"), "summary expected in: {text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn lint_reports_heading_skip_with_position() {
    let dir = temp_dir("lint-heading");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Skippy", "# Skippy\n\n### Skipped H2\n");
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "lint must exit 1 on findings");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("MD001"), "rule id in: {all}");
    // The H3 sits on body line 3, after the 7-line frontmatter block
    // (id, type, title, created, updated, + 2 delimiters — content_hash
    // and word_count are gone) plus the canonical blank line after the
    // fence.
    assert!(all.contains("11:1"), "position in: {all}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn lint_reports_broken_mermaid_block_with_rendering_impact() {
    let dir = temp_dir("lint-block");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Diagram",
        "# Diagram\n\n```mermaid\nflorwchart TD\nA-->B\n```\n",
    );
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "lint must exit 1 on block failure");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        all.contains("will not render"),
        "rendering impact in: {all}"
    );
    assert!(all.contains("florwchart"), "the bad token in: {all}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn lint_json_reports_findings_per_file() {
    let dir = temp_dir("lint-json");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Broken",
        "# Broken\n\n```plantuml\n@startuml\nA -> B\n```\n",
    );
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "lint", "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "lint must exit 1 with findings");
    let text = String::from_utf8_lossy(&out.stdout);
    let parsed: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("lint --json must emit JSON: {error}: {text}"));
    // The lint payload rides the same keys as the MCP `validate` result
    // (`validated`/`violations`/`findings`), plus the CLI exit-code
    // counters.
    assert_eq!(parsed["validated"], 1, "{parsed}");
    assert_eq!(parsed["violations"], serde_json::json!([]), "{parsed}");
    let reports = parsed["findings"].as_array().expect("findings array");
    assert_eq!(reports.len(), 1, "{parsed}");
    let file = &reports[0];
    assert!(file["path"].as_str().unwrap().contains("broken.md"));
    let blocks = file["blocks"].as_array().expect("blocks array");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["pass"], false);
    assert!(
        blocks[0]["message"]
            .as_str()
            .unwrap()
            .contains("will not render"),
        "{parsed}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn lint_accepts_a_single_file_path() {
    let dir = temp_dir("lint-file");
    init_ok(&dir);
    // The body must carry the doc type's required sections (conformance
    // manifest); the wikilink resolves to the target doc created first.
    create_doc_with_body(
        &dir,
        "doc",
        "Target",
        "# Target\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [[target]]\n",
    );
    create_doc_with_body(
        &dir,
        "doc",
        "Lone",
        "# Lone\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\n- [[target]]\n",
    );
    let good = nask()
        .current_dir(&dir)
        .args(["vault", "lint", "docs/knowledge/lone.md"])
        .output()
        .unwrap();
    assert!(
        good.status.success(),
        "single clean file: {}",
        String::from_utf8_lossy(&good.stderr)
    );
    // A path outside the vault is an error (exit 2).
    let bad = nask()
        .current_dir(&dir)
        .args(["vault", "lint", "../outside.md"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2), "outside path must be exit 2");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn lint_honors_rumdl_exclude_globs() {
    // `nask lint` honors the vault `.rumdl.toml` `[global]` `exclude`
    // globs for the MARKDOWN rules (rumdl CLI parity — the prek hook
    // excludes the same files), while the nask-native checks still run
    // on excluded files: the research tree stays visible to `nask lint`
    // for vault hygiene. A violating doc OUTSIDE the glob keeps both
    // rule families (exclusion is precise, not greedy).
    //
    // The file glob matches ONE path component: rumdl 0.2.75 moved
    // `exclude` matching to `.gitignore` semantics, where `*` does not
    // cross `/`, so `docs/research/*.md` exempts the direct child below
    // but not the depth-1 fixture. The depth pin guards that semantics
    // change — a dialect that matched across `/` would exempt both.
    let dir = temp_dir("lint-exclude");
    init_ok(&dir);
    // A violating doc OUTSIDE the glob (kept). Its body carries both a
    // markdown violation (h1 -> h3 heading skip, MD001) and a native one
    // (no `## Summary`/`## Context`/`## Details` -> SECTIONS).
    create_doc_with_body(
        &dir,
        "doc",
        "Kept Adr",
        "# Kept Adr\n\n### skipped heading\n",
    );
    fs::create_dir_all(dir.join("docs/research")).unwrap();
    let excluded = dir.join("docs/research/todo.md");
    fs::write(
        &excluded,
        "---\ntype: doc\ntitle: Todo\n---\n\n# Todo\n\n### skipped heading\n",
    )
    .unwrap();
    let nested = dir.join("docs/research/nested/deep.md");
    fs::create_dir_all(nested.parent().unwrap()).unwrap();
    fs::write(
        &nested,
        "---\ntype: doc\ntitle: Deep\n---\n\n# Deep\n\n### skipped heading\n",
    )
    .unwrap();

    // Baseline: without a .rumdl.toml, the research-note file IS fully
    // linted (markdown + native).
    let before = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    let before_all = format!(
        "{}{}",
        String::from_utf8_lossy(&before.stdout),
        String::from_utf8_lossy(&before.stderr)
    );
    assert!(
        before_all.contains("research/todo.md"),
        "baseline must lint the excluded-path file: {before_all}"
    );
    assert!(
        before_all
            .lines()
            .any(|line| line.contains("research/todo.md") && line.contains("MD001")),
        "baseline must report markdown findings on the file: {before_all}"
    );

    // With `exclude`, the research note keeps its NATIVE findings
    // (SECTIONS) but yields NO markdown findings; the outside-glob doc
    // still lints both families.
    fs::write(
        dir.join(".rumdl.toml"),
        "[global]\nexclude = [\"docs/research/*.md\"]\nrespect-gitignore = true\n",
    )
    .unwrap();
    let after = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    assert!(!after.status.success(), "lint must still exit 1 (kept doc)");
    let after_all = format!(
        "{}{}",
        String::from_utf8_lossy(&after.stdout),
        String::from_utf8_lossy(&after.stderr)
    );
    let todo_rows: Vec<&str> = after_all
        .lines()
        .filter(|line| line.contains("research/todo.md"))
        .collect();
    assert!(
        todo_rows.iter().any(|row| row.contains("SECTIONS")),
        "excluded file must keep its native findings: {after_all}"
    );
    assert!(
        todo_rows.iter().all(|row| !row.contains("MD001")),
        "excluded file must yield no markdown findings: {after_all}"
    );
    assert!(
        after_all
            .lines()
            .any(|line| line.contains("kept-adr") && line.contains("MD001")),
        "outside-glob violating doc must still fire markdown rules: {after_all}"
    );
    // The depth-1 file is NOT matched by the single-component file glob,
    // so both rule families run on it.
    let deep_rows: Vec<&str> = after_all
        .lines()
        .filter(|line| line.contains("research/nested/deep.md"))
        .collect();
    assert!(
        deep_rows.iter().any(|row| row.contains("MD001")),
        "a depth-1 file must stay linted under the file glob: {after_all}"
    );
    assert!(
        deep_rows.iter().any(|row| row.contains("SECTIONS")),
        "a depth-1 file keeps its native findings: {after_all}"
    );

    // The explicit-path form sees the same contract: `nask lint
    // <excluded path>` reports the same native findings.
    let explicit = nask()
        .current_dir(&dir)
        .args(["vault", "lint", "docs/research/todo.md"])
        .output()
        .unwrap();
    let explicit_all = format!(
        "{}{}",
        String::from_utf8_lossy(&explicit.stdout),
        String::from_utf8_lossy(&explicit.stderr)
    );
    assert!(
        explicit_all.contains("SECTIONS"),
        "explicit-path lint must surface native findings: {explicit_all}"
    );
    assert!(
        !explicit_all.contains("MD001"),
        "explicit-path lint must not surface excluded markdown findings: {explicit_all}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn lint_exclude_glob_variants_follow_rumdl_semantics() {
    // rumdl's `exclude` semantics: directory patterns expand to
    // contents; `**` crosses directories; a wildcard final component
    // stays as written. The exclusion gates the markdown findings: the
    // excluded fixtures below carry no native violation, so their reports
    // go fully quiet while the outside-glob doc still fires.
    let dir = temp_dir("lint-exclude-variants");
    init_ok(&dir);
    fs::create_dir_all(dir.join("docs/research/graph")).unwrap();
    // All three violate (heading skip), and all carry the doc sections,
    // so only markdown findings exist; each should be suppressed by the
    // relevant glob variant.
    for (rel, title) in [
        ("docs/research/top.md", "Top"),
        ("docs/research/nested/deep.md", "Deep"),
        ("docs/keep.md", "Keep"),
    ] {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            format!(
                "---\ntype: doc\ntitle: {title}\n---\n\n# {title}\n\n### skipped heading\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n"
            ),
        )
        .unwrap();
    }

    // Subdirectory glob `docs/research/**`: excludes both the direct
    // child and the nested file.
    fs::write(
        dir.join(".rumdl.toml"),
        "[global]\nexclude = [\"docs/research/**\"]\n",
    )
    .unwrap();
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    for rel in ["docs/research/top.md", "docs/research/nested/deep.md"] {
        assert!(
            !text.lines().any(
                |line| line.contains(rel) && (line.contains("MD001") || line.contains("MD025"))
            ),
            "{rel} markdown findings must be excluded by docs/research/**: {text}"
        );
    }
    assert!(
        text.lines()
            .any(|line| line.contains("docs/keep.md") && line.contains("MD001")),
        "outside-glob doc must still fire markdown rules: {text}"
    );

    // The single-component FILE glob `docs/research/*.md` matches the
    // direct child only — rumdl 0.2.75 moved `exclude` matching to
    // `.gitignore` semantics, where `*` does not cross `/` — so the
    // nested fixture stays linted. This is the depth pin for those
    // semantics.
    fs::write(
        dir.join(".rumdl.toml"),
        "[global]\nexclude = [\"docs/research/*.md\"]\n",
    )
    .unwrap();
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !text
            .lines()
            .any(|line| line.contains("docs/research/top.md") && line.contains("MD001")),
        "the direct child must stay excluded by docs/research/*.md: {text}"
    );
    assert!(
        text.lines()
            .any(|line| line.contains("docs/research/nested/deep.md") && line.contains("MD001")),
        "a depth-1 file must NOT match a single-component file glob: {text}"
    );

    // The `**` file-glob form restores every depth: both research files
    // are excluded, and the outside-glob doc still fires.
    fs::write(
        dir.join(".rumdl.toml"),
        "[global]\nexclude = [\"docs/research/**/*.md\"]\n",
    )
    .unwrap();
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    for rel in ["docs/research/top.md", "docs/research/nested/deep.md"] {
        assert!(
            !text.lines().any(
                |line| line.contains(rel) && (line.contains("MD001") || line.contains("MD025"))
            ),
            "{rel} markdown findings must be excluded by docs/research/**/*.md: {text}"
        );
    }
    assert!(
        text.lines()
            .any(|line| line.contains("docs/keep.md") && line.contains("MD001")),
        "outside-glob doc must still fire markdown rules: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_edit_surfaces_findings_after_save_without_blocking() {
    let dir = temp_dir("lint-edit");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Editable", "# Editable\n");
    let doc_path = docs_file(&dir, "editable");
    // The editor appends a broken plantuml block and a heading skip.
    let script = editor_script(
        &dir,
        "break.sh",
        "#!/bin/sh\nprintf '\\n\\n### Skipped\\n\\n```plantuml\\n@startuml\\nA\\n```\\n' >> \"$1\"\n",
    );
    let out = nask()
        .current_dir(&dir)
        .env("EDITOR", &script)
        .args(["doc", "edit", "editable"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "save must not be blocked by lint findings: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("will not render"),
        "findings surface on stderr after save: {err}"
    );
    // The edited content is on disk.
    assert!(
        fs::read_to_string(&doc_path).unwrap().contains("plantuml"),
        "the editor's change must persist"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_codeblock_add_surfaces_findings_after_save() {
    let dir = temp_dir("lint-codeblock");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Blocks", "# Blocks\n");
    let version = read_doc_version(&dir, "blocks");
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "add",
            "blocks",
            "--expect-version",
            &version,
            "--lang",
            "mermaid",
            "--content",
            "florwchart TD",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "codeblock add must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("will not render"),
        "findings surface on stderr after save: {err}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_codeblock_add_requires_language_on_the_surface() {
    // The CLI add surface REQUIRES --lang. The help names the MD040 rule
    // and the curated list; omitting the language errors loudly (no
    // text/suggestion default on this surface); providing one works.
    let dir = temp_dir("codeblock-lang");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Blocks", "# Blocks\n");

    let help = nask()
        .args(["doc", "codeblock", "add", "--help"])
        .output()
        .unwrap();
    assert!(
        help.status.success(),
        "help: {}",
        String::from_utf8_lossy(&help.stderr)
    );
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_text.contains("MD040"),
        "help must name the MD040 fence-language rule: {help_text}"
    );
    assert!(
        help_text.contains("makefile"),
        "help must list the valid languages: {help_text}"
    );

    // Without --lang: loud error naming MD040 + the curated list. Pass
    // a valid --version (the same one a caller would have from a prior
    // numbered read) so the lang check is the actual subject under
    // test — clap must not block the lang guard.
    let version = read_doc_version(&dir, "blocks");
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "add",
            "blocks",
            "--expect-version",
            &version,
            "--content",
            "x",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "--lang is required on add");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("MD040"), "error must name MD040: {err}");
    assert!(err.contains("rust"), "error must list languages: {err}");
    assert!(err.contains("makefile"), "error must list languages: {err}");

    // With --lang: works.
    let version = read_doc_version(&dir, "blocks");
    let ok = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "add",
            "blocks",
            "--expect-version",
            &version,
            "--lang",
            "python",
            "--content",
            "print(1)",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "add with lang: {}",
        String::from_utf8_lossy(&ok.stderr)
    );

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// doc toc: the auto table of contents, printed or as JSON.
// ---------------------------------------------------------------------------

#[test]
fn doc_toc_prints_the_rendered_block() {
    let dir = temp_dir("toc-print");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Toccy",
        "# Toccy\n\n## Summary\n\ns\n\n## Context\n\nc\n",
    );
    let out = nask()
        .current_dir(&dir)
        .args(["doc", "toc", "toccy"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("## Table of Contents"), "{text}");
    assert!(text.contains("- [Summary](#summary)"), "{text}");
    assert!(text.contains("- [Context](#context)"), "{text}");
    // Read-only: the doc on disk is untouched.
    let file = fs::read_to_string(docs_file(&dir, "toccy")).unwrap();
    assert!(!file.contains("Table of Contents"), "{file}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_toc_json_lists_entries() {
    let dir = temp_dir("toc-json");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Toccy", "# Toccy\n\n## Alpha\n\na\n");
    let out = nask()
        .current_dir(&dir)
        .args(["doc", "toc", "toccy", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_str(&String::from_utf8_lossy(&out.stdout))
        .expect("toc --json must print valid JSON");
    // The auto `## History` section is a level-2 heading too, so it is
    // listed alongside the authored section.
    assert_eq!(json["entries"].as_array().unwrap().len(), 2, "{json}");
    assert_eq!(json["entries"][0]["title"], "Alpha", "{json}");
    assert_eq!(json["entries"][0]["anchor"], "alpha", "{json}");
    assert_eq!(json["entries"][1]["title"], "History", "{json}");
    assert_eq!(json["present"], false, "{json}");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// doc line: context-anchored line edits.
// ---------------------------------------------------------------------------

#[test]
fn doc_line_insert_replace_remove_roundtrip() {
    let dir = temp_dir("line-roundtrip");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Lined",
        "# Lined\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nfirst\n\nsecond\n\n## Related\n\nrel\n",
    );
    let doc_path = docs_file(&dir, "lined");
    let version = read_doc_version(&dir, "lined");

    // insert after the anchor line (content is positional; `-` reads
    // stdin).
    let inserted = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "insert",
            "lined",
            "--expect-version",
            &version,
            "--anchor",
            "first",
            "mid",
        ])
        .output()
        .unwrap();
    assert!(
        inserted.status.success(),
        "{}",
        String::from_utf8_lossy(&inserted.stderr)
    );
    let file = fs::read_to_string(&doc_path).unwrap();
    assert!(file.contains("first\nmid"), "{file}");
    assert!(file.contains("\n\nsecond"), "{file}");
    let version = read_doc_version(&dir, "lined");

    // insert before via line number.
    let line_no = file.lines().position(|l| l == "second").unwrap() + 1;
    let inserted = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "insert",
            "lined",
            "--expect-version",
            &version,
            "--line",
            &line_no.to_string(),
            "lead",
            "--before",
        ])
        .output()
        .unwrap();
    assert!(
        inserted.status.success(),
        "{}",
        String::from_utf8_lossy(&inserted.stderr)
    );
    let file = fs::read_to_string(&doc_path).unwrap();
    assert!(file.contains("lead\nsecond"), "{file}");
    let version = read_doc_version(&dir, "lined");

    // replace the anchor line.
    let replaced = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "replace",
            "lined",
            "--expect-version",
            &version,
            "--anchor",
            "mid",
            "middle",
        ])
        .output()
        .unwrap();
    assert!(
        replaced.status.success(),
        "{}",
        String::from_utf8_lossy(&replaced.stderr)
    );
    let file = fs::read_to_string(&doc_path).unwrap();
    assert!(file.contains("first\nmiddle"), "{file}");
    let version = read_doc_version(&dir, "lined");

    // remove the anchor line.
    let removed = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "remove",
            "lined",
            "--expect-version",
            &version,
            "--anchor",
            "middle",
        ])
        .output()
        .unwrap();
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    let file = fs::read_to_string(&doc_path).unwrap();
    assert!(!file.contains("middle"), "{file}");
    assert!(file.contains("first"), "{file}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_line_requires_version_token() {
    let dir = temp_dir("line-version-required");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Lined", "# Lined\n\n## Summary\n\nsum\n");

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "line", "remove", "lined", "--anchor", "sum"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "missing --version must fail at parse time"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("--expect-version"),
        "required version guidance: {err}"
    );

    let file = fs::read_to_string(docs_file(&dir, "lined")).unwrap();
    assert!(file.contains("sum"), "parse failure must not write: {file}");
    fs::remove_dir_all(&dir).ok();
}

/// The ANCHORED `line_insert` relaxed class reaches the CLI face — a
/// tokenless anchored insert applies through the internal in-call
/// CAS-RMW (the same op the MCP face applies tokenless); the
/// line-number form stays mandatory; a stale supplied token still
/// rejects on the anchored form.
#[test]
fn doc_line_insert_anchored_tokenless_applies_but_numbered_rejects() {
    let dir = temp_dir("line-anchored-class");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Lined",
        "# Lined\n\n## Summary\n\nsum\n\n## Context\n\nctx\n",
    );
    let doc_path = docs_file(&dir, "lined");

    // The tokenless anchored insert must pass: the class-aware seam
    // applies it instead of the mandatory eager gate rejecting it.
    let tokenless = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "insert",
            "lined",
            "--anchor",
            "ctx",
            "after-ctx",
        ])
        .output()
        .unwrap();
    assert!(
        tokenless.status.success(),
        "tokenless anchored insert must apply: {}",
        String::from_utf8_lossy(&tokenless.stderr)
    );
    let file = fs::read_to_string(&doc_path).unwrap();
    assert!(file.contains("ctx\nafter-ctx"), "{file}");

    // The line-number address is the mandatory class: no token rejects
    // as the typed precondition, nothing written.
    let numbered = nask()
        .current_dir(&dir)
        .args(["doc", "line", "insert", "lined", "--line", "3", "numbered"])
        .output()
        .unwrap();
    assert_eq!(
        numbered.status.code(),
        Some(2),
        "line-number insert without a token must reject: {}",
        String::from_utf8_lossy(&numbered.stderr)
    );
    let err = String::from_utf8_lossy(&numbered.stderr);
    assert!(
        err.contains("missing version token"),
        "the rejection is the typed required class: {err}"
    );
    assert_eq!(
        file,
        fs::read_to_string(&doc_path).unwrap(),
        "the rejected numbered insert wrote nothing"
    );

    // A SUPPLIED stale token on the anchored form is still compared and
    // enforced.
    let stale = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "insert",
            "lined",
            "--expect-version",
            "sha256:stale",
            "--anchor",
            "ctx",
            "stale-write",
        ])
        .output()
        .unwrap();
    assert_eq!(
        stale.status.code(),
        Some(2),
        "stale token must reject: {}",
        String::from_utf8_lossy(&stale.stderr)
    );
    assert!(
        String::from_utf8_lossy(&stale.stderr).contains("stale"),
        "{}",
        String::from_utf8_lossy(&stale.stderr)
    );
    assert_eq!(file, fs::read_to_string(&doc_path).unwrap());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_line_ambiguous_anchor_errors_loudly() {
    let dir = temp_dir("line-ambiguous");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Lined",
        "# Lined\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nnote one\n\nnote two\n\n## Related\n\nrel\n",
    );
    let version = read_doc_version(&dir, "lined");
    // "note" appears on two lines.
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "remove",
            "lined",
            "--expect-version",
            &version,
            "--anchor",
            "note",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "ambiguity must fail the command (error class = 2)"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("ambiguous"), "{err}");
    assert!(err.contains("note one"), "candidates listed: {err}");
    assert!(err.contains("note two"), "candidates listed: {err}");
    // The recovery action names the disambiguation options.
    assert!(err.contains("disambiguate"), "{err}");
    assert!(err.contains("--line N"), "{err}");
    // Nothing changed.
    let file = fs::read_to_string(docs_file(&dir, "lined")).unwrap();
    assert!(file.contains("note one"), "{file}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_line_missing_anchor_errors_loudly() {
    let dir = temp_dir("line-missing");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Lined", "# Lined\n\n## Notes\n\nbody\n");
    let version = read_doc_version(&dir, "lined");
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "replace",
            "lined",
            "--expect-version",
            &version,
            "--anchor",
            "zzz",
            "x",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "not-found must fail the command (error class = 2)"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("matches no line"), "{err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_line_edit_emits_the_edit_outcome_telemetry_event() {
    // The CLI `doc line` faces route through the line_edit_with_op
    // seam, which sits outside the unified::edit emission site — without
    // it the tuning stream would lose the line faces' outcomes. Both
    // `doc line` faces emit the same bounded single-line event on
    // stderr.
    let dir = temp_dir("line-telemetry");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Telemetry",
        "# Telemetry\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\ntarget line\n\n## Related\n\nrel\n",
    );
    let version = read_doc_version(&dir, "telemetry");
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "replace",
            "telemetry",
            "--expect-version",
            &version,
            "--anchor",
            "  ## Details",
            "## Details",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "whitespace-tier edit applies: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("replaced line") && stdout.contains("version: sha256:"),
        "the edit applied and re-versioned: {stdout}"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(r#""event":"editToolOutcome""#),
        "the applied line edit emits the outcome event: {err}"
    );
    assert!(err.contains(r#""match_kind":"whitespace""#), "{err}");
    assert!(err.contains(r#""tool":"edit""#), "{err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_line_missing_anchor_suggests_closest_lines() {
    // A typo'd anchor fails with the scored closest lines and the
    // recovery action printed on stderr; the doc is untouched.
    let dir = temp_dir("line-suggestions");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Lined",
        "# Lined\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nbravo line\n\n## Related\n\nrel\n",
    );
    let version = read_doc_version(&dir, "lined");
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "replace",
            "lined",
            "--expect-version",
            &version,
            "--anchor",
            "brvo line",
            "x",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "must fail (error class = 2)");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("matches no line"), "{err}");
    assert!(err.contains("closest line(s)"), "{err}");
    assert!(err.contains("(similarity"), "scored candidates: {err}");
    assert!(err.contains("pass --line N"), "next action: {err}");
    // The suggested line is the real target.
    let file = fs::read_to_string(docs_file(&dir, "lined")).unwrap();
    let bravo = file.lines().position(|l| l == "bravo line").unwrap() + 1;
    assert!(
        err.contains(&format!("line {bravo}")),
        "numbered candidate on stderr: {err}"
    );
    assert!(file.contains("bravo line"), "nothing written: {file}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_line_missing_anchor_json_emits_structured_suggestion() {
    // Through --json: the typed failure payload (operation + expected region
    // + scored candidates + next action), the same shape the MCP
    // `doc_line_*` tools return on failure.
    let dir = temp_dir("line-suggestions-json");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Lined",
        "# Lined\n\n## Summary\n\nsum\n\n## Details\n\nbravo line\n",
    );
    let version = read_doc_version(&dir, "lined");
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "remove",
            "--json",
            "lined",
            "--expect-version",
            &version,
            "--anchor",
            "brvo line",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "must fail (error class = 2)");
    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("structured suggestion JSON on stdout");
    assert_eq!(value["operation"], "remove");
    assert!(
        value["expected_region"]
            .as_str()
            .unwrap()
            .contains("brvo line"),
        "{value}"
    );
    let file = fs::read_to_string(docs_file(&dir, "lined")).unwrap();
    let bravo = file.lines().position(|l| l == "bravo line").unwrap() + 1;
    assert_eq!(value["candidates"][0]["line"], bravo);
    assert_eq!(value["candidates"][0]["content"], "bravo line");
    let score = value["candidates"][0]["score"].as_f64().expect("score");
    assert!((0.85..=1.0).contains(&score), "score in range: {score}");
    assert!(
        value["next_action"].as_str().unwrap().contains("--line N"),
        "{value}"
    );
    assert!(file.contains("bravo line"), "nothing written: {file}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_line_stale_version_still_wins_over_suggestions() {
    // Precedence at the CLI: a stale token is diagnosed before anchor
    // resolution — no suggestion output runs.
    let dir = temp_dir("line-stale-precedence");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Lined", "# Lined\n\n## Summary\n\nsum\n");
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "remove",
            "lined",
            "--expect-version",
            "sha256:stale",
            "--anchor",
            "zzzzzz",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "stale must fail (error class = 2)"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("stale"), "{err}");
    assert!(
        !err.contains("matches no line") && !err.contains("closest line(s)"),
        "suggestions must not run behind a stale version: {err}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_line_tolerant_replace_surfaces_match_class_and_verify_hint() {
    let dir = temp_dir("line-tolerant");
    init_ok(&dir);
    // A plain markdown doc (no import): the tolerant tier serves
    // prose/code-like content. A second line carries a surviving
    // multiple-consecutive-spaces finding (MD064) so the `verify`
    // re-lint of the result is genuinely non-empty.
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    std::fs::write(
        docs_file(&dir, "drift"),
        "# Drift\n\nintro  line   with   spacing\n\nkeep  spaced   line\n",
    )
    .unwrap();
    let version = read_unified_version(&dir, "docs/drift.md");

    // The anchor drifts from the stored line only in interior
    // whitespace: the tolerant cascade resolves the whitespace tier and
    // the CLI surfaces the classification — the same classifications the
    // MCP `doc_line_*` tools expose.
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "replace",
            "--json",
            "docs/drift.md",
            "--expect-version",
            &version,
            "--anchor",
            "intro line with spacing",
            "intro fixed",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "tolerant replace: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value = parse_json(&out);
    assert_eq!(value["match_kind"], "whitespace");
    assert_eq!(value["similarity"], serde_json::Value::Null);
    assert!(
        value["verify_hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("verify the edit")),
        "verify hint surfaced: {value}"
    );
    assert!(
        value["verify"].is_array() && !value["verify"].as_array().unwrap().is_empty(),
        "HEJ-Robust verify findings returned: {value}"
    );
    let file = fs::read_to_string(docs_file(&dir, "drift")).unwrap();
    assert!(file.contains("intro fixed"), "{file}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_line_exact_replace_prints_no_confidence_fields_in_json() {
    let dir = temp_dir("line-exact-flags");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Exact Line",
        "# Exact Line\n\n## Summary\n\nbody\n\n## Context\n\nctx\n\n## Details\n\ndet\n\n## Related\n\nrel\n",
    );
    let version = read_doc_version(&dir, "exact-line");

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "replace",
            "--json",
            "exact-line",
            "--expect-version",
            &version,
            "--anchor",
            "body",
            "replaced",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value = parse_json(&out);
    assert_eq!(value["match_kind"], "exact");
    assert!(value["similarity"].is_null(), "{value}");
    assert!(value["verify_hint"].is_null(), "{value}");
    assert!(
        value["verify"].is_null(),
        "exact apply serializes no findings (skip-if-empty): {value}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_line_stale_version_precedes_missing_anchor_error() {
    let dir = temp_dir("line-stale-anchor");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Lined", "# Lined\n\n## Summary\n\nsum\n");
    let old_version = read_doc_version(&dir, "lined");
    let path = docs_file(&dir, "lined");
    let current_text = fs::read_to_string(&path)
        .unwrap()
        .replace("sum", "changed externally");
    fs::write(&path, &current_text).unwrap();
    let current_version = read_doc_version(&dir, "lined");

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "line",
            "replace",
            "lined",
            "--expect-version",
            &old_version,
            "--anchor",
            "sum",
            "replacement",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "stale edit must fail (error class = 2)"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("stale"), "{err}");
    assert!(err.contains(&current_version), "{err}");
    assert!(err.contains("re-read"), "{err}");
    assert!(!err.contains("matches no line"), "{err}");
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("changed externally")
    );
    assert!(!fs::read_to_string(&path).unwrap().contains("replacement"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_read_numbered_prints_lines_with_version_and_json() {
    // The numbered read surface — the read side of the versioned edit
    // loop. `doc read --numbered` returns 1-based lines
    // (full-document coordinates) with byte-exact text, terminator
    // marker, section path, protected flag, and the SHA-256 version
    // token; `--range` slices; `--all` reveals the hidden History tail.
    let dir = temp_dir("read-numbered");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Numbered read"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );

    // Text mode: numbered lines plus the version footer.
    let read = nask()
        .current_dir(&dir)
        .args(["doc", "read", "--numbered", "numbered-read"])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "read: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let text = String::from_utf8_lossy(&read.stdout);
    assert!(text.contains("version: sha256:"), "version footer: {text}");
    assert!(text.contains("     1 |---"), "numbered line 1: {text}");

    // JSON mode: the full machine contract (number, text, terminator,
    // section, protected, version) matching the MCP `read` tool.
    let json = nask()
        .current_dir(&dir)
        .args(["doc", "read", "--numbered", "--json", "numbered-read"])
        .output()
        .unwrap();
    assert!(
        json.status.success(),
        "read --json: {}",
        String::from_utf8_lossy(&json.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json output");
    assert_eq!(parsed["mode"], "lines");
    assert_eq!(parsed["title"], "Numbered read");
    assert!(
        parsed["version"].as_str().unwrap().starts_with("sha256:"),
        "version token: {parsed}"
    );
    let lines = parsed["lines"].as_array().expect("lines");
    assert_ne!(lines.as_slice(), [] as [serde_json::Value; 0]);
    assert_eq!(lines[0]["number"], 1);
    assert_eq!(lines[0]["text"], "---");
    assert!(
        lines[0].get("terminator").is_none(),
        "the LF terminator is omitted (absent means LF): {}",
        lines[0]
    );
    assert!(lines[0]["protected"].as_bool().unwrap());
    assert_eq!(lines[0]["section"], serde_json::Value::Null);

    // The auto History tail is hidden by default and revealed by --all,
    // flagged protected.
    assert!(
        !lines.iter().any(|line| line["text"] == "## History"),
        "History hidden by default: {parsed}"
    );
    let all = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "read",
            "--numbered",
            "--all",
            "--json",
            "numbered-read",
        ])
        .output()
        .unwrap();
    let all_parsed: serde_json::Value = serde_json::from_slice(&all.stdout).unwrap();
    let history = all_parsed["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["text"] == "## History");
    assert!(history.is_some(), "History revealed by --all");
    assert_eq!(history.unwrap()["protected"], true);

    // --range slices in full-document coordinates; the response is not
    // capped.
    let range = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "read",
            "--numbered",
            "--json",
            "--range",
            "1",
            "2",
            "numbered-read",
        ])
        .output()
        .unwrap();
    assert!(
        range.status.success(),
        "read --range: {}",
        String::from_utf8_lossy(&range.stderr)
    );
    let ranged: serde_json::Value = serde_json::from_slice(&range.stdout).unwrap();
    // Line 2 is the managed `id:` field — hidden by default, so the
    // range shows only the bounding fence (line 1); `--all` restores
    // the managed field lines.
    assert_eq!(ranged["lines"].as_array().unwrap().len(), 1);
    assert_eq!(ranged["lines"][0]["number"], 1);
    assert_eq!(ranged["range"][0], 1);
    assert_eq!(ranged["range"][1], 2);
    let range_all = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "read",
            "--numbered",
            "--all",
            "--json",
            "--range",
            "1",
            "2",
            "numbered-read",
        ])
        .output()
        .unwrap();
    assert!(
        range_all.status.success(),
        "read --range --all: {}",
        String::from_utf8_lossy(&range_all.stderr)
    );
    let parsed_range_all: serde_json::Value = serde_json::from_slice(&range_all.stdout).unwrap();
    assert_eq!(parsed_range_all["lines"].as_array().unwrap().len(), 2);
    assert!(
        parsed_range_all["lines"][1]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("id: \"NASK-")),
        "managed field revealed by --all: {parsed_range_all}"
    );
    assert_eq!(parsed_range_all["lines"][1]["protected"], true);

    // Out-of-bounds ranges are loud errors naming the line count.
    let oob = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "read",
            "--numbered",
            "--range",
            "1",
            "9999",
            "numbered-read",
        ])
        .output()
        .unwrap();
    assert!(!oob.status.success(), "out-of-bounds must fail");
    let err = String::from_utf8_lossy(&oob.stderr);
    assert!(
        err.contains("out of bounds"),
        "loud error naming the bounds: {err}"
    );

    fs::remove_dir_all(&dir).ok();
}

/// Create a doc via stdin with a body and return its file path.
/// The created file's path: the first line of a `doc create` result. The
/// lines that follow name its key, route and any ambiguity.
fn created_line(stdout: &[u8]) -> String {
    String::from_utf8_lossy(stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn create_doc_via_stdin(dir: &std::path::Path, title: &str, body: &str) -> std::path::PathBuf {
    let create = nask()
        .current_dir(dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            title,
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(body.as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(
        create.status.success(),
        "create {title}: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    dir.join(created_line(&create.stdout))
}

#[test]
fn unified_read_edit_roundtrip_with_batch_json() {
    // The top-level unified read/edit surface. `nask read`
    // resolves any target (doc) and returns the numbered surface with
    // the version token; `nask edit` applies a versioned batch read
    // from JSON (--batch -), with dry-run and typed JSON output.
    let dir = temp_dir("unified-read-edit");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let doc_path = create_doc_via_stdin(
        &dir,
        "Unified Doc",
        "# Unified Doc\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\ntarget line\n\n## Related\n\nrel\n",
    );

    // `nask read` (top-level) resolves the doc by stem and prints the
    // numbered surface with the target kind and version token.
    let read = nask()
        .current_dir(&dir)
        .args(["read", "unified-doc"])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "read: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let text = String::from_utf8_lossy(&read.stdout);
    assert!(text.contains("target: doc"), "target kind: {text}");
    assert!(text.contains("version: sha256:"), "version footer: {text}");
    assert!(text.contains("target line"), "body line present: {text}");

    // JSON mode carries the unified shape (numbered-read flattened with
    // the target kind).
    let json = nask()
        .current_dir(&dir)
        .args(["read", "--json", "unified-doc"])
        .output()
        .unwrap();
    assert!(
        json.status.success(),
        "read --json: {}",
        String::from_utf8_lossy(&json.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(parsed["target"], "doc");
    assert_eq!(parsed["mode"], "lines");
    assert_eq!(parsed["title"], "Unified Doc");
    assert!(parsed["version"].as_str().unwrap().starts_with("sha256:"));
    // The bounded read telemetry rides the CLI JSON read.
    assert_eq!(
        parsed["metrics"]["lines_read"], parsed["lines_shown"],
        "metrics lines_read matches the served count"
    );
    assert_eq!(parsed["metrics"]["lines_total"], parsed["total_lines"]);
    assert_eq!(parsed["metrics"]["truncated"], false);
    assert_eq!(parsed["metrics"]["cache_hit"], false);
    assert_eq!(parsed["metrics"]["outcome"], "ok");
    let lines = parsed["lines"].as_array().unwrap();
    assert_ne!(lines.as_slice(), [] as [serde_json::Value; 0]);

    // Find the "target line" number and build a batch: update line N
    // and insert a new line after it, passed as JSON on stdin.
    let target_line = lines
        .iter()
        .find(|line| line["text"] == "target line")
        .expect("target line in read")
        .clone();
    let line_no = usize::try_from(target_line["number"].as_u64().unwrap()).unwrap();
    let batch = serde_json::json!([
        {"kind": "update", "range": [line_no, line_no], "text": "updated line"},
        {"kind": "insert", "range": [line_no + 1, line_no + 1], "text": "inserted line"}
    ]);

    // Dry-run first: nothing is written.
    let dry = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "unified-doc",
            "--expect-version",
            parsed["version"].as_str().unwrap(),
            "--batch",
            "-",
            "--dry-run",
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(batch.to_string().as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(
        dry.status.success(),
        "edit --dry-run: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_json: serde_json::Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["changed"], true);
    assert_eq!(dry_json["operation_count"], 2);
    assert_eq!(dry_json["kinds"], serde_json::json!(["Update", "Insert"]));
    let file = fs::read_to_string(&doc_path).unwrap();
    assert!(
        file.contains("target line"),
        "dry run must not write: {file}"
    );

    // Real application persists both operations.
    let applied = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "unified-doc",
            "--expect-version",
            parsed["version"].as_str().unwrap(),
            "--batch",
            "-",
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(batch.to_string().as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(
        applied.status.success(),
        "edit: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_json: serde_json::Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(applied_json["dry_run"], false);
    assert_eq!(applied_json["changed"], true);
    assert_eq!(applied_json["target"], "doc");
    // The applied result carries the verification report.
    assert_eq!(applied_json["reparse_ok"], true);
    assert_eq!(applied_json["new_lint_findings"], 0);
    assert_eq!(applied_json["links_broken"], 0);
    assert!(
        applied_json["version"]
            .as_str()
            .unwrap()
            .starts_with("sha256:"),
        "new version reported"
    );
    let file = fs::read_to_string(&doc_path).unwrap();
    assert!(file.contains("updated line"), "update applied: {file}");
    assert!(file.contains("inserted line"), "insert applied: {file}");

    // A stale version is a loud error.
    let stale = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "unified-doc",
            "--expect-version",
            "sha256:0000",
            "--batch",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(batch.to_string().as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(!stale.status.success(), "stale version must fail");
    let err = String::from_utf8_lossy(&stale.stderr);
    assert!(err.contains("stale"), "stale error: {err}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn read_mode_markdown_prints_the_document_verbatim_and_names_the_mode() {
    // `--mode markdown` prints the canonical document verbatim on stdout
    // with no target/version trailers, and the mode list and error string
    // carry the mode.
    let dir = temp_dir("read-markdown");
    init_ok(&dir);
    let doc_path = create_doc_via_stdin(
        &dir,
        "Cooked Doc",
        "# Cooked Doc\n\n## Summary\n\nbody text\n\n## History\n\n- 2026-08-01T10:00:00Z created\n",
    );
    let expected = fs::read_to_string(&doc_path).unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["read", "cooked-doc", "--mode", "markdown"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "read --mode markdown: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text, expected, "the document verbatim, byte-for-byte");
    assert!(!text.contains("target:"), "no target trailer: {text}");
    assert!(!text.contains("version:"), "no version trailer: {text}");

    // JSON mode still carries the typed payload (the cooked shape).
    let json = nask()
        .current_dir(&dir)
        .args(["read", "cooked-doc", "--mode", "markdown", "--json"])
        .output()
        .unwrap();
    assert!(json.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(parsed["view"], "markdown");
    assert_eq!(parsed["content"].as_str().unwrap(), expected);

    // An unknown mode rejects loudly, naming the valid set (which
    // includes markdown).
    let bad = nask()
        .current_dir(&dir)
        .args(["read", "cooked-doc", "--mode", "cooked"])
        .output()
        .unwrap();
    assert!(!bad.status.success(), "an unknown mode must reject");
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        stderr.contains("valid modes") && stderr.contains("markdown"),
        "the mode list carries markdown: {stderr}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn read_mode_version_prints_the_bare_token_and_composes_with_expect_version() {
    // The bare token line on stdout, and the pipe composition
    // `read --mode version | edit --expect-version -`.
    let dir = temp_dir("read-version");
    init_ok(&dir);
    let doc_path = create_doc_via_stdin(&dir, "Token Doc", "# Token Doc\n\n## Summary\n\nbody\n");

    let out = nask()
        .current_dir(&dir)
        .args(["read", "token-doc", "--mode", "version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "read --mode version: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert!(token.starts_with("sha256:"), "bare token: {token:?}");
    assert_eq!(token.lines().count(), 1, "one bare token line");

    // The token matches the map view's token (one canonical version).
    let map = nask()
        .current_dir(&dir)
        .args(["read", "token-doc", "--mode", "map"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&map.stdout).contains(&format!("version: {token}")),
        "the map view serves the same token"
    );

    // Pipe composition: the bare token feeds `--expect-version -`.
    let file = fs::read_to_string(&doc_path).unwrap();
    let line_no = file.lines().position(|line| line == "body").unwrap() + 1;
    let range = line_no.to_string();
    let mut child = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "token-doc",
            "--expect-version",
            "-",
            "--range",
            range.as_str(),
            range.as_str(),
            "--content",
            "body edited",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{token}\n").as_bytes())
        .unwrap();
    let edit = child.wait_with_output().unwrap();
    assert!(
        edit.status.success(),
        "the piped token applies: {}",
        String::from_utf8_lossy(&edit.stderr)
    );
    assert!(
        fs::read_to_string(&doc_path)
            .unwrap()
            .contains("body edited"),
        "the edit landed"
    );

    // The unknown-mode error carries the mode.
    let bad = nask()
        .current_dir(&dir)
        .args(["read", "token-doc", "--mode", "token"])
        .output()
        .unwrap();
    assert!(!bad.status.success(), "an unknown mode must reject");
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        stderr.contains("valid modes") && stderr.contains("version"),
        "the mode list carries version: {stderr}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn unified_slice_section_addresses_slash_bearing_heading_titles() {
    // A heading whose TITLE contains a slash
    // (`## Design/Details`) has map path ["Design/Details"] — one
    // segment — so the plain `--section Design/Details` spelling (which
    // splits into ["Design", "Details"]) can never address it. The
    // escape form doubles the slash: `Design//Details` spells the
    // literal-slash title; the single-slash form stays the two-segment
    // path selector. The MCP face needs no escape — its section arg is
    // already a JSON array of strings.
    let dir = temp_dir("slice-section-slash-title");
    init_ok(&dir);
    create_doc_via_stdin(
        &dir,
        "Sliced",
        "# Sliced\n\n## Design/Details\n\nthe literal-titled section\n\n## Design\n\n### Details\n\nthe two-level section\n",
    );

    let escaped = nask()
        .current_dir(&dir)
        .args([
            "read",
            "sliced",
            "--mode",
            "slice",
            "--section",
            "Sliced/Design//Details",
        ])
        .output()
        .unwrap();
    assert!(
        escaped.status.success(),
        "the doubled-slash escape must address the literal-titled heading: {}",
        String::from_utf8_lossy(&escaped.stderr)
    );
    let text = String::from_utf8_lossy(&escaped.stdout);
    assert!(
        text.contains("the literal-titled section"),
        "slice hits the literal-titled section: {text}"
    );
    assert!(
        !text.contains("the two-level section"),
        "the two-level section is a different address: {text}"
    );

    let split = nask()
        .current_dir(&dir)
        .args([
            "read",
            "sliced",
            "--mode",
            "slice",
            "--section",
            "Sliced/Design/Details",
        ])
        .output()
        .unwrap();
    assert!(
        split.status.success(),
        "the single-slash form stays the two-segment path selector: {}",
        String::from_utf8_lossy(&split.stderr)
    );
    let text = String::from_utf8_lossy(&split.stdout);
    assert!(
        text.contains("the two-level section"),
        "the two segments address the two-level section: {text}"
    );
    assert!(
        !text.contains("the literal-titled section"),
        "the literal-titled section never leaks into the two-level slice: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn unified_edit_section_addresses_slash_bearing_heading_titles() {
    // The edit surface's `--section` selector shares the read slice's
    // split — the same doubled-slash escape applies. A
    // section insert places its content at the section range's start
    // (just before the heading), so the marker's position pins WHICH
    // section the path addressed.
    let dir = temp_dir("edit-section-slash-title");
    init_ok(&dir);
    let doc_path = create_doc_via_stdin(
        &dir,
        "Edited",
        "# Edited\n\n## Summary\n\nsummary text\n\n## Context\n\ncontext text\n\n## Design/Details\n\nold text\n\n## Design\n\n### Details\n\nuntouched text\n\n## Details\n\nspare text\n\n## Related\n\nrelated text\n",
    );
    let insert = |section: &str, marker: &str| {
        let version = read_doc_version(&dir, "edited");
        nask()
            .current_dir(&dir)
            .args([
                "edit",
                "edited",
                "--expect-version",
                &version,
                "--kind",
                "insert",
                "--section",
                section,
                "--content",
                marker,
                "--json",
            ])
            .output()
            .unwrap()
    };

    // The doubled slash escapes the literal `/` in the heading TITLE:
    // the marker lands at the start of the literal-titled section's
    // range — after the Context section's body, just before the escaped
    // heading — never inside the two-level section. The payload carries
    // the trailing separator, so the following heading stays a heading
    // (a payload without it is refused as a structural error).
    let escaped = insert("Edited/Design//Details", "escaped marker\n\n");
    assert!(
        escaped.status.success(),
        "the doubled-slash escape must address the literal-titled heading: {}",
        String::from_utf8_lossy(&escaped.stderr)
    );
    let file = fs::read_to_string(&doc_path).unwrap();
    let marker = file.find("escaped marker").expect("escaped marker written");
    assert!(
        marker > file.find("context text").expect("context body")
            && marker < file.find("## Design/Details").expect("literal title"),
        "escaped marker sits at the start of the literal-titled section: {file}"
    );
    assert!(
        file.contains("escaped marker\n\n## Design/Details"),
        "the literal-titled heading survives the separator-carrying insert: {file}"
    );
    assert!(file.contains("old text"), "the body is intact: {file}");

    // The single-slash form is still the two-segment path selector: its
    // insert lands at the start of the two-level section instead.
    let split = insert("Edited/Design/Details", "plain marker\n\n");
    assert!(
        split.status.success(),
        "the single-slash form stays the two-segment selector: {}",
        String::from_utf8_lossy(&split.stderr)
    );
    let file = fs::read_to_string(&doc_path).unwrap();
    let marker = file.find("plain marker").expect("plain marker written");
    assert!(
        marker > file.find("## Design\n").expect("two-level parent")
            && marker < file.find("### Details").expect("two-level heading"),
        "plain marker sits at the start of the two-level section: {file}"
    );
    assert!(
        file.contains("plain marker\n\n### Details"),
        "the two-level heading survives the separator-carrying insert: {file}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A mixed-validity batch is rejected atomically and the
/// failure carries one structured verdict per operation — typed JSON
/// through `--json`, a per-op table through the human surface — while
/// the target stays byte-identical. A successful batch reports per-op
/// pass verdicts too.
#[test]
fn unified_edit_mixed_batch_reports_per_op_verdicts() {
    let dir = temp_dir("edit-verdicts");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    let doc_path = create_doc_via_stdin(
        &dir,
        "Verdict Doc",
        "# Verdict Doc\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\ntarget line\n\n## Related\n\nrel\n",
    );
    let before = fs::read_to_string(&doc_path).unwrap();

    let read = nask()
        .current_dir(&dir)
        .args(["read", "--json", "verdict-doc"])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
    let version = parsed["version"].as_str().unwrap().to_string();
    let line_no = parsed["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["text"] == "target line")
        .expect("target line")["number"]
        .as_u64()
        .map(usize::try_from)
        .unwrap()
        .unwrap();

    // 2-op batch where op 1 misses every line (out-of-bounds anchor).
    let batch = serde_json::json!([
        {"kind": "update", "range": [line_no, line_no], "text": "updated line"},
        {"kind": "delete", "range": [9999, 9999]}
    ]);

    // --json: the rejection is typed JSON on stdout with a nonzero exit.
    let rejected = spawn_batch_edit(&dir, "verdict-doc", &version, &batch, true);
    assert!(!rejected.status.success(), "mixed batch must not succeed");
    let reject_json: serde_json::Value =
        serde_json::from_slice(&rejected.stdout).expect("rejection must be typed JSON");
    assert_eq!(reject_json["applied"], serde_json::json!(false));
    assert!(
        reject_json["error"].as_str().is_some_and(|e| !e.is_empty()),
        "rejection carries a summary: {reject_json}"
    );
    let ops = reject_json["ops"].as_array().expect("ops verdicts");
    assert_eq!(ops.len(), 2, "one verdict per operation");
    assert_eq!(ops[0]["op"], 0);
    assert_eq!(ops[0]["kind"], "Update");
    assert_eq!(ops[0]["ok"], serde_json::json!(true));
    assert!(ops[0].get("reason").is_none(), "{}", ops[0]);
    assert_eq!(ops[1]["op"], 1);
    assert_eq!(ops[1]["ok"], serde_json::json!(false));
    assert!(
        ops[1]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("9999")),
        "failure names the bad range: {}",
        ops[1]["reason"]
    );
    assert!(
        ops[1]
            .get("suggestion")
            .is_some_and(|s| s.as_str().is_some_and(|s| !s.is_empty())),
        "recovery suggestion present: {}",
        ops[1]
    );

    // Human mode: a per-op table on stderr, nonzero exit.
    let human = spawn_batch_edit(&dir, "verdict-doc", &version, &batch, false);
    assert!(!human.status.success());
    let err = String::from_utf8_lossy(&human.stderr);
    assert!(
        err.contains("op   0 update  ok") || err.contains("op 0"),
        "table: {err}"
    );
    assert!(err.contains("FAILED"), "failed row flagged: {err}");
    assert!(
        err.contains("stale") || err.contains("9999"),
        "reason shown: {err}"
    );

    // The failed batch wrote zero bytes — the target is byte-identical.
    assert_eq!(fs::read_to_string(&doc_path).unwrap(), before);

    // An all-success batch prints per-op pass rows plus the summary.
    let good = serde_json::json!([
        {"kind": "update", "range": [line_no, line_no], "text": "updated line"},
        {"kind": "insert", "range": [line_no + 1, line_no + 1], "text": "inserted line"}
    ]);
    let applied = spawn_batch_edit(&dir, "verdict-doc", &version, &good, false);
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let out = String::from_utf8_lossy(&applied.stdout);
    assert!(
        out.contains("op   0") || out.contains("op 0"),
        "per-op table: {out}"
    );
    assert!(
        out.contains("op   1") || out.contains("op 1"),
        "per-op table: {out}"
    );
    assert!(out.contains("applied"), "summary kept: {out}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn unified_edit_minimizes_update_deltas_and_reports_no_op_writes() {
    // Two updates whose selected ranges
    // overlap apply cleanly because their common prefix/suffix lines are
    // minimized away and the inner deltas land on disjoint bytes; an
    // update whose payload equals its selected text is a no-op write —
    // changed=false, no history entry, version unchanged.
    let dir = temp_dir("unified-edit-delta-min");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let doc_path = create_doc_via_stdin(
        &dir,
        "Delta Doc",
        "# Delta Doc\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nalpha line\nbeta line\ngamma line\n\n## Related\n\nrel\n",
    );

    let read = nask()
        .current_dir(&dir)
        .args(["read", "--json", "delta-doc"])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "read: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
    let version = parsed["version"].as_str().unwrap().to_string();
    let line_number = |text: &str| -> usize {
        parsed["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|line| line["text"] == text)
            .map_or_else(
                || panic!("line {text:?} missing from read"),
                |line| usize::try_from(line["number"].as_u64().unwrap()).unwrap(),
            )
    };
    let alpha = line_number("alpha line");
    let beta = line_number("beta line");
    let gamma = line_number("gamma line");

    // Overlapping selections with disjoint minimized inner deltas.
    let batch = serde_json::json!([
        {"kind": "update", "range": [alpha, beta], "text": "alpha line\nBETA line"},
        {"kind": "update", "range": [beta, gamma], "text": "beta line\nGAMMA line"}
    ]);
    let applied = spawn_batch_edit(&dir, "delta-doc", &version, &batch, true);
    assert!(
        applied.status.success(),
        "disjoint inner deltas must apply: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_json: serde_json::Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(applied_json["changed"], true);
    assert_eq!(applied_json["operation_count"], 2);
    let file = fs::read_to_string(&doc_path).unwrap();
    assert!(file.contains("alpha line"), "{file}");
    assert!(file.contains("BETA line"), "{file}");
    assert!(file.contains("GAMMA line"), "{file}");

    // The empty delta writes nothing and keeps the version.
    let read2 = nask()
        .current_dir(&dir)
        .args(["read", "--json", "delta-doc"])
        .output()
        .unwrap();
    let parsed2: serde_json::Value = serde_json::from_slice(&read2.stdout).unwrap();
    let v2 = parsed2["version"].as_str().unwrap().to_string();
    let gamma_now = parsed2["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["text"] == "GAMMA line")
        .map(|line| usize::try_from(line["number"].as_u64().unwrap()).unwrap())
        .expect("gamma line after edit");
    let noop_batch = serde_json::json!([{ "kind": "update", "range": [gamma_now, gamma_now], "text": "GAMMA line" }]);
    let noop = spawn_batch_edit(&dir, "delta-doc", &v2, &noop_batch, true);
    assert!(
        noop.status.success(),
        "no-op batch: {}",
        String::from_utf8_lossy(&noop.stderr)
    );
    let noop_json: serde_json::Value = serde_json::from_slice(&noop.stdout).unwrap();
    assert_eq!(noop_json["changed"], false);
    assert_eq!(noop_json["version"], serde_json::json!(v2));
    assert_eq!(noop_json["history_entry"], serde_json::Value::Null);
    assert_eq!(
        fs::read_to_string(&doc_path).unwrap(),
        file,
        "a no-op write leaves the doc byte-identical"
    );

    fs::remove_dir_all(&dir).ok();
}

/// Run `nask edit <target> --expect-version <version> --batch -` with `batch`
/// on stdin; `json` toggles `--json`.
fn spawn_batch_edit(
    dir: &std::path::Path,
    target: &str,
    version: &str,
    batch: &serde_json::Value,
    json: bool,
) -> std::process::Output {
    let mut args = vec![
        "edit".to_string(),
        target.to_string(),
        "--expect-version".to_string(),
        version.to_string(),
        "--batch".to_string(),
        "-".to_string(),
    ];
    if json {
        args.push("--json".to_string());
    }
    nask()
        .current_dir(dir)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(batch.to_string().as_bytes())?;
            child.wait_with_output()
        })
        .unwrap()
}

#[test]
fn issue_read_alias_reads_an_issue_numbered() {
    // `nask issue read` is the issue-scoped alias of the unified `read`
    // surface — same numbered output, version token, and JSON shape as
    // `nask read <issue-id>`.
    let dir = temp_dir("issue-read-alias");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    let id = create_issue(&dir, "Readable issue");

    // JSON mode matches the unified read shape with the LiveIssue kind.
    let json = nask()
        .current_dir(&dir)
        .args(["issue", "read", "--json", &id])
        .output()
        .unwrap();
    assert!(
        json.status.success(),
        "issue read --json: {}",
        String::from_utf8_lossy(&json.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(parsed["target"], "issue");
    assert_eq!(parsed["id"], id);
    assert_eq!(parsed["mode"], "lines");
    assert!(parsed["version"].as_str().unwrap().starts_with("sha256:"));

    // Text mode prints the numbered lines plus the target kind.
    let text = nask()
        .current_dir(&dir)
        .args(["issue", "read", &id])
        .output()
        .unwrap();
    assert!(
        text.status.success(),
        "issue read: {}",
        String::from_utf8_lossy(&text.stderr)
    );
    let out = String::from_utf8_lossy(&text.stdout);
    assert!(out.contains("target: issue"), "target kind: {out}");
    assert!(out.contains("version: sha256:"), "version footer: {out}");

    // The top-level `nask read` with the same id resolves identically
    // (the alias is sugar over the same resolver).
    let top = nask()
        .current_dir(&dir)
        .args(["read", "--json", &id])
        .output()
        .unwrap();
    assert!(
        top.status.success(),
        "top-level read: {}",
        String::from_utf8_lossy(&top.stderr)
    );
    let top_parsed: serde_json::Value = serde_json::from_slice(&top.stdout).unwrap();
    assert_eq!(top_parsed["target"], "issue");
    assert_eq!(top_parsed["id"], id);
    assert_eq!(top_parsed["version"], parsed["version"]);

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_details_add_list_edit_remove_roundtrip() {
    let dir = temp_dir("details-roundtrip");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Detailed", "# Detailed\n");
    let doc_path = docs_file(&dir, "detailed");

    // add appends a canonical details block.
    let mut version = read_doc_version(&dir, "detailed");
    let added = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "details",
            "add",
            "detailed",
            "--expect-version",
            &version,
            "--summary",
            "Why?",
            "--content",
            "Because.",
        ])
        .output()
        .unwrap();
    assert!(
        added.status.success(),
        "details add must succeed: {}",
        String::from_utf8_lossy(&added.stderr)
    );
    assert!(
        String::from_utf8_lossy(&added.stdout).contains("added details block 1"),
        "{}",
        String::from_utf8_lossy(&added.stdout)
    );
    let file = fs::read_to_string(&doc_path).unwrap();
    assert!(
        file.contains("<details>\n<summary>Why?</summary>\n\nBecause.\n</details>"),
        "{file}"
    );

    // list reports the block with its summary.
    let listed = nask()
        .current_dir(&dir)
        .args(["doc", "details", "list", "detailed"])
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let out = String::from_utf8_lossy(&listed.stdout);
    assert!(out.contains("Why?"), "list shows the summary: {out}");
    assert!(out.contains('1'), "list shows the index: {out}");

    // edit replaces the summary only.
    version = read_doc_version(&dir, "detailed");
    let edited = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "details",
            "edit",
            "detailed",
            "--expect-version",
            &version,
            "--index",
            "1",
            "--summary",
            "Renamed?",
        ])
        .output()
        .unwrap();
    assert!(
        edited.status.success(),
        "details edit must succeed: {}",
        String::from_utf8_lossy(&edited.stderr)
    );
    let file = fs::read_to_string(&doc_path).unwrap();
    assert!(file.contains("<summary>Renamed?</summary>"), "{file}");
    assert!(file.contains("Because."), "content untouched: {file}");

    // remove drops the block entirely.
    version = read_doc_version(&dir, "detailed");
    let removed = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "details",
            "remove",
            "detailed",
            "--expect-version",
            &version,
            "--index",
            "1",
        ])
        .output()
        .unwrap();
    assert!(
        removed.status.success(),
        "details remove must succeed: {}",
        String::from_utf8_lossy(&removed.stderr)
    );
    let file = fs::read_to_string(&doc_path).unwrap();
    assert!(!file.contains("Renamed?"), "{file}");
    assert!(!file.contains("Because."), "{file}");
    // The tool-managed History tail stays folded as a protected
    // details block (canonical form) — user-block
    // removal is asserted by content, not by absence of `</details>`.
    assert!(file.contains("History ("), "{file}");
    assert!(
        file.contains("auto-generated; use nask history tools"),
        "{file}"
    );

    // list on a doc whose only block is the folded managed tail
    // reports that block — the tail is protected, not removed.
    let listed = nask()
        .current_dir(&dir)
        .args(["doc", "details", "list", "detailed"])
        .output()
        .unwrap();
    let listed_out = String::from_utf8_lossy(&listed.stdout);
    assert!(listed_out.contains("History ("), "{listed_out}");
    assert!(!listed_out.contains("(no details blocks)"), "{listed_out}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_on_fresh_vault_reports_index_missing() {
    let dir = temp_dir("doctor-fresh");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "doctor should report unhealthy");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("index"), "missing index line in: {all}");
    assert!(
        all.contains("not built"),
        "index must not be built yet: {all}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `vault doctor --json` reports the shared check /
/// repair catalogue; `vault doctor fix --json` reports the repairs and
/// the residual healthy state.
#[test]
fn vault_doctor_json_reports_checks_and_repairs() {
    let dir = temp_dir("vault-doctor-json");
    init_ok(&dir);

    let diagnose = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        diagnose.status.code(),
        Some(1),
        "a fresh vault is unhealthy (index missing): {}",
        String::from_utf8_lossy(&diagnose.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&diagnose.stdout).expect("doctor --json emits JSON");
    assert_eq!(parsed["healthy"], false, "{parsed}");
    let checks = parsed["checks"].as_array().expect("checks array");
    assert!(
        checks.iter().any(|check| check["id"] == "index"
            && check["status"] == "finding"
            && check["fixable"] == true),
        "the index check is a fixable finding: {parsed}"
    );
    assert!(
        parsed["repairs"]
            .as_array()
            .expect("repairs array")
            .is_empty(),
        "diagnose writes nothing: {parsed}"
    );

    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--json"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "fix leaves a healthy vault: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&fix.stdout).expect("doctor fix --json emits JSON");
    assert_eq!(parsed["healthy"], true, "{parsed}");
    let repairs = parsed["repairs"].as_array().expect("repairs array");
    assert!(
        repairs.iter().any(|repair| repair["area"] == "index"),
        "the index rebuild is reported: {parsed}"
    );
    assert!(
        repairs.iter().any(|repair| repair["area"] == "workflow"),
        "the workflow pin is reported: {parsed}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `--only` scopes the checks and the repairs
/// together — the focused run does not report or repair other areas.
#[test]
fn vault_doctor_fix_only_scopes_checks_and_repairs() {
    let dir = temp_dir("vault-doctor-only");
    init_ok(&dir);
    // Auto-indexing off: the doc write leaves the index missing/stale, so
    // the focused `index` run has a repair to report.
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nindex:\n  auto: false\n",
    )
    .unwrap();
    // A skeleton doc: a `sections`/conformance finding.
    create_doc_with_body(&dir, "doc", "Skeleton", "# Skeleton\n\nbody\n");

    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--only", "index", "--json"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "the focused index run is healthy: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&fix.stdout).expect("doctor fix --json emits JSON");
    let ids: Vec<&str> = parsed["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .filter_map(|check| check["id"].as_str())
        .collect();
    assert!(
        !ids.contains(&"conformance"),
        "non-selected areas are skipped: {parsed}"
    );
    assert!(
        parsed["repairs"]
            .as_array()
            .expect("repairs")
            .iter()
            .any(|repair| repair["area"] == "index"),
        "the selected repair ran: {parsed}"
    );

    // The conformance finding survives the focused run (it was not
    // selected), so a full diagnose still reports it.
    let diagnose = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "--json"])
        .output()
        .unwrap();
    assert_eq!(diagnose.status.code(), Some(1));
    let parsed: serde_json::Value =
        serde_json::from_slice(&diagnose.stdout).expect("doctor --json emits JSON");
    assert!(
        parsed["checks"]
            .as_array()
            .expect("checks")
            .iter()
            .any(|check| check["id"] == "conformance" && check["status"] == "finding"),
        "the sections finding is untouched: {parsed}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `--dry-run` plans without writing ANY bytes — including the layout
/// scaffolding (`issues/**` + `.gitkeep`). The real fix still
/// scaffolds, and a second real run is a no-op.
#[test]
fn vault_doctor_fix_dry_run_plans_without_writing() {
    let dir = temp_dir("vault-doctor-dry-run");
    init_ok(&dir);
    let yaml_before = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    let before = tree_snapshot(&dir);

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--dry-run"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "every finding on a fresh vault is projected repairable: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("would pin") && all.contains("would rebuild"),
        "the plan states the planned repairs: {all}"
    );
    assert!(
        all.contains("layout: would create"),
        "the layout plan is stated: {all}"
    );
    assert_eq!(
        fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap(),
        yaml_before,
        "a dry run writes no config"
    );
    assert!(
        !dir.join("issues").exists(),
        "a dry run must not materialise the layout scaffolding"
    );
    assert!(
        !dir.join(".nask/index").join("meta.json").exists(),
        "a dry run builds no index"
    );
    assert_eq!(
        tree_snapshot(&dir),
        before,
        "a dry run writes zero bytes anywhere in the vault"
    );

    // The real fix still scaffolds the layout.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "the real fix is healthy: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    assert!(
        dir.join("issues/open/.gitkeep").exists(),
        "the real fix scaffolds the issue layout"
    );
    let after_fix = tree_snapshot(&dir);

    // Idempotency: a second real run performs no content or derived-state
    // writes (the index freshness gate skips a fresh rebuild).
    let second = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "a second fix run is healthy: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_out = format!(
        "{}{}",
        String::from_utf8_lossy(&second.stdout),
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(
        !second_out.contains("layout: created") && !second_out.contains("index: built"),
        "a second fix run repairs nothing: {second_out}"
    );
    assert_eq!(
        tree_snapshot(&dir),
        after_fix,
        "a second fix run writes zero bytes"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `fixable` must mean the same thing in diagnose and dry-run mode —
/// a backfillable SECTIONS finding is fixable in both.
#[test]
fn vault_doctor_fixable_agrees_across_diagnose_and_dry_run() {
    let dir = temp_dir("vault-doctor-fixable");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Skeleton", "# Skeleton\n\nbody\n");

    let diagnose = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "--json"])
        .output()
        .unwrap();
    let parsed: serde_json::Value =
        serde_json::from_slice(&diagnose.stdout).expect("doctor --json emits JSON");
    let conformance = parsed["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["id"] == "conformance")
        .expect("the conformance check is reported");
    assert_eq!(conformance["status"], "finding", "{parsed}");
    assert_eq!(
        conformance["fixable"], true,
        "diagnose must mark a backfillable sections finding fixable: {parsed}"
    );

    let dry = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "the projected run exits healthy: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&dry.stdout).expect("doctor fix --dry-run --json emits JSON");
    let conformance = parsed["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["id"] == "conformance")
        .expect("the conformance check is reported");
    assert_eq!(
        conformance["fixable"], true,
        "dry-run must agree with diagnose: {parsed}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The layout arm of the same rule: a finding whose destination is occupied
/// is a `finding` with `fixable: false` in ALL THREE modes. The diagnose
/// face must not report a third answer for one finding.
#[test]
fn vault_doctor_layout_fixable_agrees_across_every_mode() {
    let dir = temp_dir("vault-doctor-layout-fixable");
    init_ok(&dir);
    let id = "NASK-occ001";
    // The finding: frontmatter `blocked`, sitting in `open/`.
    write_issue_fixture(&dir, "open", id, id, "blocked", "Occupied probe");
    // The occupant at the canonical destination.
    write_issue_fixture(&dir, "blocked", id, id, "blocked", "Occupied probe");

    let layout_check = |parsed: &serde_json::Value| -> serde_json::Value {
        parsed["checks"]
            .as_array()
            .expect("checks")
            .iter()
            .find(|check| check["id"] == "layout")
            .unwrap_or_else(|| panic!("the layout check is reported: {parsed}"))
            .clone()
    };

    let diagnose = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "--json"])
        .output()
        .unwrap();
    let parsed: serde_json::Value =
        serde_json::from_slice(&diagnose.stdout).expect("doctor --json emits JSON");
    let layout = layout_check(&parsed);
    assert_eq!(layout["status"], "finding", "{parsed}");
    assert_eq!(
        layout["fixable"], false,
        "diagnose must not claim the fix repairs an occupied destination: {parsed}"
    );

    let dry = nask()
        .current_dir(&dir)
        .args([
            "vault",
            "doctor",
            "fix",
            "--dry-run",
            "--only",
            "layout",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(dry.status.code(), Some(1));
    let parsed: serde_json::Value =
        serde_json::from_slice(&dry.stdout).expect("doctor fix --dry-run --json emits JSON");
    let layout = layout_check(&parsed);
    assert_eq!(layout["status"], "finding", "{parsed}");
    assert_eq!(
        layout["fixable"], false,
        "the dry run agrees with diagnose: {parsed}"
    );

    let fixed = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--only", "layout", "--json"])
        .output()
        .unwrap();
    assert_eq!(fixed.status.code(), Some(1));
    let parsed: serde_json::Value =
        serde_json::from_slice(&fixed.stdout).expect("doctor fix --json emits JSON");
    let layout = layout_check(&parsed);
    assert_eq!(layout["status"], "finding", "{parsed}");
    assert_eq!(
        layout["fixable"], false,
        "the fix agrees with the two planning faces: {parsed}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// Paths select the document scope; combining them with a vault-level
/// `--only` area is a loud error.
#[test]
fn vault_doctor_fix_paths_scope_is_guarded() {
    let dir = temp_dir("vault-doctor-paths-guard");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Scoped", "# Scoped\n\nbody\n");

    let guarded = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "docs", "--only", "layout"])
        .output()
        .unwrap();
    assert_eq!(
        guarded.status.code(),
        Some(2),
        "paths + a vault-level area is an error: {}",
        String::from_utf8_lossy(&guarded.stdout)
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&guarded.stdout),
        String::from_utf8_lossy(&guarded.stderr)
    );
    assert!(all.contains("vault-level"), "{all}");

    // paths alone select the document scope: only the sections area runs.
    let scoped = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "docs", "--json"])
        .output()
        .unwrap();
    let parsed: serde_json::Value =
        serde_json::from_slice(&scoped.stdout).expect("doctor fix --json emits JSON");
    let areas: Vec<&str> = parsed["repairs"]
        .as_array()
        .expect("repairs")
        .iter()
        .filter_map(|repair| repair["area"].as_str())
        .collect();
    assert!(
        areas.iter().all(|area| *area == "sections"),
        "only document-scoped repairs run: {parsed}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_without_vault_exits_unhealthy() {
    // The escape hatch: this is a discovery-walk test, so no NASK_VAULT
    // pin may be attached — doctor must discover nothing by the cwd
    // up-walk from a vault-free scratch.
    let dir = temp_dir_docs_walk("doctor-novault");
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("vault"), "missing vault line in: {all}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_reports_lint_blocks_mode() {
    let dir = temp_dir("doctor-blocks-mode");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        all.contains("lint blocks: heuristic"),
        "default mode line in: {all}"
    );

    // Strict config flips the reported mode.
    let nask_yaml = dir.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&nask_yaml).unwrap();
    fs::write(&nask_yaml, format!("{existing}lint:\n  blocks: strict\n")).unwrap();
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("lint blocks: strict"), "strict line in: {all}");

    // An unknown value is a loud doctor error and marks the vault
    // unhealthy.
    fs::write(&nask_yaml, format!("{existing}lint:\n  blocks: wat\n")).unwrap();
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "broken lint.blocks config must make doctor unhealthy"
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        all.contains("unknown lint.blocks value"),
        "loud config error in: {all}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_fix_builds_index_and_is_healthy() {
    let dir = temp_dir("doctor-fix");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Hello Doc"])
        .output()
        .unwrap();
    assert!(create.status.success());

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doctor --fix: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("index: built"), "{text}");
    assert!(text.contains("health: ok"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn top_level_query_is_removed_and_explain_folds_into_search() {
    let dir = temp_dir("query-removed");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    // There is no top-level `query` debugger — invoking it is an
    // unrecognised-subcommand error (exit 2).
    let removed = nask()
        .current_dir(&dir)
        .args(["query", "--explain", "type:adr"])
        .output()
        .unwrap();
    assert!(!removed.status.success(), "nask query must not exist");
    assert_eq!(removed.status.code(), Some(2), "usage errors exit 2");
    let stderr = String::from_utf8_lossy(&removed.stderr);
    assert!(
        stderr.contains("unrecognized subcommand") && stderr.contains("query"),
        "removal must be loud: {stderr}"
    );

    // The capability folds into `search --explain`, which parses and
    // explains a DSL expression without touching the index.
    let out = nask()
        .current_dir(&dir)
        .args(["search", "--explain", "type:adr"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "search --explain must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("type:adr"),
        "explain must show the parsed DSL: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn search_returns_expected_hit_and_rebuilds_missing_index() {
    let dir = temp_dir("search-hit");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "adr",
            "--title",
            "Searchable ADR",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );

    let out = nask()
        .current_dir(&dir)
        .arg("search")
        .arg("searchable")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "search: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("ADR-0001-searchable-adr.md"), "{text}");
    assert!(text.contains("Searchable ADR"), "{text}");

    // The combined search spans docs AND issues (SearchScope::All).
    let issue = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Searchable Task"])
        .output()
        .unwrap();
    assert!(
        issue.status.success(),
        "issue create: {}",
        String::from_utf8_lossy(&issue.stderr)
    );
    let out = nask()
        .current_dir(&dir)
        .arg("search")
        .arg("searchable")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("issues/"), "issue hit: {text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn search_doc_type_filter_applies() {
    let dir = temp_dir("search-filter");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    for (doc_type, title) in [("adr", "Adr One"), ("doc", "Doc One")] {
        let create = nask()
            .current_dir(&dir)
            .args([
                "doc",
                "create",
                "--type",
                doc_type,
                "--title",
                title,
                "--body-file",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                child
                    .stdin
                    .as_mut()
                    .ok_or_else(|| std::io::Error::other("no stdin"))?
                    .write_all(b"banana transport")?;
                child.wait_with_output()
            })
            .unwrap();
        assert!(
            create.status.success(),
            "create {title}: {}",
            String::from_utf8_lossy(&create.stderr)
        );
    }

    // DSL query: `type:adr banana` — the full query is ONE string arg.
    let out = nask()
        .current_dir(&dir)
        .args(["search", "type:adr banana"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "search: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("ADR-0001-adr-one.md"), "{text}");
    assert!(!text.contains("doc-one.md"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn search_not_status_returns_complement() {
    // `search 'NOT status:closed'` must compile to a complement query —
    // a MustNot-only BooleanQuery would return zero matches even with an
    // open issue present. The complement must match the open issue and
    // exclude the closed (archived) one.
    let dir = temp_dir("search-not");
    init_ok(&dir);
    let open_id = create_issue(&dir, "Open Task");
    let closed_id = create_issue(&dir, "Closed Task");
    close_via_cli(&dir, &closed_id);

    let out = nask()
        .current_dir(&dir)
        .args(["search", "NOT status:closed"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "search: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(&open_id),
        "the open issue must match the complement: {text}"
    );
    assert!(
        !text.contains(&closed_id),
        "the closed issue must be excluded: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_create_list_show_delete_round_trip() {
    let dir = temp_dir("e2e");

    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    // schema.yaml is never written — schema is compiled into the binary
    // and stays built-in-only.
    assert!(
        !dir.join(".nask/schema.yaml").exists(),
        "schema.yaml must not be written"
    );
    // The minimal nask.yaml has version + prefix.
    assert!(dir.join(".nask/nask.yaml").is_file());
    let nask_yaml = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(nask_yaml.contains("version:"), "nask.yaml missing version");

    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Hello World"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    assert!(
        docs_file(&dir, "hello-world").is_file(),
        "expected docs/hello-world.md"
    );

    let list = nask()
        .current_dir(&dir)
        .args(["doc", "list"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "list: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(list_out.contains("Hello World"), "{list_out}");

    let show = nask()
        .current_dir(&dir)
        .args(["doc", "show", "hello-world"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "show: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    assert!(String::from_utf8_lossy(&show.stdout).contains("# Hello World"));

    let delete = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "delete",
            "hello-world",
            "--expect-version",
            &read_doc_version(&dir, "hello-world"),
        ])
        .output()
        .unwrap();
    assert!(
        delete.status.success(),
        "delete: {}",
        String::from_utf8_lossy(&delete.stderr)
    );
    assert!(!docs_file(&dir, "hello-world").exists());
    let trashed = dir.join("docs/.trash/hello-world.md");
    assert!(trashed.is_file(), "expected {trashed:?}");

    let after = nask()
        .current_dir(&dir)
        .args(["doc", "list"])
        .output()
        .unwrap();
    assert!(after.status.success());
    assert!(!String::from_utf8_lossy(&after.stdout).contains("Hello World"));

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Stdout purity helper (the MCP-server-side stdout-purity regression lives
// with the server binary: crates/nask-mcp/tests/server_stdio_test.rs)
// ---------------------------------------------------------------------------

/// True when `line` looks like a `tracing_subscriber::fmt` log line
///
/// The default fmt layout is `TIMESTAMP  LEVEL target: message`, so a level
/// tag surrounded by spaces, or an ANSI escape prefix, marks log output that
/// must never reach stdout.
fn is_tracing_log_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let has_level = [" INFO ", " WARN ", " ERROR ", " DEBUG ", " TRACE "]
        .iter()
        .any(|level| trimmed.contains(level));
    has_level || trimmed.starts_with('\u{1b}')
}

// ---------------------------------------------------------------------------
// Search stdout purity
// ---------------------------------------------------------------------------

#[test]
fn search_stdout_has_no_log_noise() {
    let dir = temp_dir("search-noiseless");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "MCP test"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );

    let out = nask()
        .current_dir(&dir)
        .arg("search")
        .arg("mcp")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "search: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("docs/knowledge/mcp-test.md"),
        "no results in: {text}"
    );
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        assert!(
            !is_tracing_log_line(line),
            "stdout polluted with log line: {line:?}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_list_table_aligns_with_cjk_and_emoji_titles() {
    let dir = temp_dir("cjk-table");
    init_ok(&dir);
    for title in ["Plain ASCII", "Πολιτεία — رستاخیز 中文 🚀"] {
        let create = nask()
            .current_dir(&dir)
            .args(["doc", "create", "--type", "doc", "--title", title])
            .output()
            .unwrap();
        assert!(
            create.status.success(),
            "create {title}: {}",
            String::from_utf8_lossy(&create.stderr)
        );
    }

    let list = nask()
        .current_dir(&dir)
        .args(["doc", "list"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "list: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let text = String::from_utf8_lossy(&list.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "header + 2 docs: {text}");

    // Char-count/byte-count padding drifts for CJK and emoji titles; the
    // TYPE column must start at the same DISPLAY column in every row.
    let header_width = lines[0].width();
    let header_type_col = lines[0]
        .find("TYPE")
        .map(|byte| lines[0][..byte].width())
        .expect("TYPE header");
    for line in &lines[1..] {
        assert_eq!(line.width(), header_width, "row width drift: {line:?}");
        let type_col = line
            .find("doc")
            .map(|byte| line[..byte].width())
            .expect("type token");
        assert_eq!(
            type_col, header_type_col,
            "type column misaligned: {line:?}"
        );
    }

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Entry-layer regression — a no-frontmatter (unimported) plain
// Markdown file under docs/, read via `doc read --numbered`, must land in
// `Target::PlainMarkdown`: id:null, no managed-section protection (a user
// `## History` is visible and unprotected), no hidden lines, and the title
// falls back to the first body H1 (not the file stem). The CLI routes the
// numbered read through `unified::read` → `target::resolve`; this locks in
// that routing so plain docs are never mislabeled `ImportedDoc`.
#[test]
fn plain_unimported_doc_numbered_read_is_unmanaged() {
    let dir = temp_dir("plain-read-unmanaged-cli");
    init_ok(&dir);
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(
        docs_file(&dir, "plain2"),
        "# Plain\n\nBody paragraph here.\n\n## History\n\n- 2026-08-01T10:00:00Z created\n",
    )
    .unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "read", "--numbered", "--json", "plain2"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "read failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json stdout");
    assert_eq!(value["target"], "plain");
    assert!(value["id"].is_null(), "id must be null, not Some(\"\")");
    assert_eq!(value["doc_type"], serde_json::Value::Null);
    assert_eq!(
        value["title"], "Plain",
        "title = first H1, not the file stem"
    );
    let lines = value["lines"].as_array().expect("lines");
    assert_eq!(lines.len(), 7, "no hidden lines");
    assert!(
        lines.iter().all(|line| line.get("protected").is_none()),
        "user ## History must not be protected (the flag is emitted only when true)"
    );
}

// doc list: per-file resilience + unimported listing
// ---------------------------------------------------------------------------

#[test]
fn doc_list_survives_malformed_doc_and_lists_unimported() {
    let dir = temp_dir("list-resilient");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Good Doc", "hello body");
    fs::write(
        docs_file(&dir, "malformed"),
        "---\ntitle: [unclosed\n---\nbody\n",
    )
    .unwrap();
    fs::write(docs_file(&dir, "legacy"), "# Legacy heading\n\nOld body.\n").unwrap();

    // One malformed doc must not take the listing down (user
    // reproduction: bare parse error, EXIT=1, no file path).
    let list = nask()
        .current_dir(&dir)
        .args(["doc", "list"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "doc list must exit 0 with a malformed doc: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let stdout = String::from_utf8_lossy(&list.stdout);
    let stderr = String::from_utf8_lossy(&list.stderr);
    assert!(stdout.contains("Good Doc"), "good doc listed: {stdout}");
    assert!(
        stdout.contains("Unimported"),
        "unimported section: {stdout}"
    );
    assert!(stdout.contains("legacy.md"), "unimported path: {stdout}");
    assert!(stdout.contains("idx-"), "ephemeral id shown: {stdout}");
    assert!(
        stderr.contains("malformed.md"),
        "per-file error names the bad file: {stderr}"
    );

    // JSON shape: docs + unimported + errors (field names match the MCP
    // tool outputs).
    let json = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        json.status.success(),
        "doc list --json: {}",
        String::from_utf8_lossy(&json.stderr)
    );
    let value = parse_json(&json);
    assert_eq!(value["docs"].as_array().unwrap().len(), 1);
    assert_eq!(value["unimported"].as_array().unwrap().len(), 1);
    assert_eq!(value["errors"].as_array().unwrap().len(), 1);
    assert!(
        value["errors"][0]["path"]
            .as_str()
            .unwrap()
            .contains("malformed.md"),
        "error entry names the file: {value}"
    );
    assert!(
        value["unimported"][0]["id"]
            .as_str()
            .unwrap()
            .starts_with("idx-"),
        "ephemeral id: {value}"
    );

    // A type filter shows typed docs only; unimported docs are hidden,
    // per-file errors are still reported.
    let filtered = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--type", "doc"])
        .output()
        .unwrap();
    let fstdout = String::from_utf8_lossy(&filtered.stdout);
    let fstderr = String::from_utf8_lossy(&filtered.stderr);
    assert!(filtered.status.success());
    assert!(fstdout.contains("Good Doc"), "typed doc listed: {fstdout}");
    assert!(
        !fstdout.contains("Unimported"),
        "filter hides unimported: {fstdout}"
    );
    assert!(
        fstderr.contains("malformed.md"),
        "errors still reported under a filter: {fstderr}"
    );

    // The index path (doc query) stays resilient too: the index build
    // skips the malformed file with a warning naming it, search works.
    let query = nask()
        .current_dir(&dir)
        .args(["doc", "query", ""])
        .output()
        .unwrap();
    assert!(
        query.status.success(),
        "doc query must not fail: {}",
        String::from_utf8_lossy(&query.stderr)
    );
    let qerr = String::from_utf8_lossy(&query.stderr);
    assert!(
        qerr.contains("malformed.md"),
        "index skip names the file: {qerr}"
    );

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// auto-indexing toggle
// ---------------------------------------------------------------------------

#[test]
fn auto_index_off_uses_stale_index_with_warning_and_doctor_reports() {
    let dir = temp_dir("auto-index-off");
    init_ok(&dir);
    // Full-template creates: every required section is present with the
    // template's prose, so `doctor --fix` stays clean (a body-override
    // create now gets its sections backfilled skeleton-only, which
    // doctor reports as empty — the index behavior under test is
    // orthogonal).
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "First Doc"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    // Build the index with a first query.
    let warm = nask()
        .current_dir(&dir)
        .args(["doc", "query", "first"])
        .output()
        .unwrap();
    assert!(
        warm.status.success(),
        "warm query: {}",
        String::from_utf8_lossy(&warm.stderr)
    );

    // Add a second doc, then turn auto-indexing off.
    let second = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Second Doc"])
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "create: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nindex:\n  auto: false\n",
    )
    .unwrap();

    // The stale index is used with a warning: the new doc is not found,
    // but the query does not error (exit 1 = no matches, rg-style).
    let stale = nask()
        .current_dir(&dir)
        .args(["doc", "query", "second"])
        .output()
        .unwrap();
    assert_eq!(
        stale.status.code(),
        Some(1),
        "stale index misses the new doc (no matches, not an error): {}",
        String::from_utf8_lossy(&stale.stdout)
    );
    let err = String::from_utf8_lossy(&stale.stderr);
    assert!(err.contains("stale"), "staleness warning: {err}");
    assert!(
        err.contains("auto-indexing is off"),
        "warning names the toggle: {err}"
    );

    // doctor reports the config state and the stale index.
    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let dout = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        dout.contains("index config: manual"),
        "doctor reports the toggle: {dout}"
    );
    assert!(
        dout.contains("index: stale"),
        "doctor reports staleness: {dout}"
    );

    // doctor --fix rebuilds; the query finds the doc again.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor --fix: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    let fresh = nask()
        .current_dir(&dir)
        .args(["doc", "query", "second"])
        .output()
        .unwrap();
    assert!(
        fresh.status.success(),
        "query after fix: {}",
        String::from_utf8_lossy(&fresh.stderr)
    );
    let fout = String::from_utf8_lossy(&fresh.stdout);
    assert!(fout.contains("Second Doc"), "fresh index finds it: {fout}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn search_rejects_bogus_status_like_issue_list() {
    let dir = temp_dir("search-status");
    init_ok(&dir);

    // DSL: `status:bogus x` — one string arg.
    let bogus_dsl = nask()
        .current_dir(&dir)
        .args(["search", "status:bogus x"])
        .output()
        .unwrap();
    assert_eq!(
        bogus_dsl.status.code(),
        Some(1),
        "no matches exits 1, not an error"
    );

    // Valid status filters still work through the DSL (one string arg).
    let valid = nask()
        .current_dir(&dir)
        .args(["search", "status:open x"])
        .output()
        .unwrap();
    assert_eq!(
        valid.status.code(),
        Some(1),
        "no matches exits 1, not an error: {}",
        String::from_utf8_lossy(&valid.stdout)
    );

    // Unknown flags are rejected by clap (exit 2).
    let bad_flag = nask()
        .current_dir(&dir)
        .args(["search", "x", "--status", "bogus"])
        .output()
        .unwrap();
    assert!(!bad_flag.status.success(), "unknown flag must fail");
    assert_eq!(bad_flag.status.code(), Some(2));

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_does_not_flag_external_edits_anymore() {
    let dir = temp_dir("hash-drift");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Drift me"])
        .output()
        .unwrap();
    assert!(create.status.success());
    let path = docs_file(&dir, "drift-me");

    // Hand-edit the frontmatter title. Git-native integrity means nask
    // stores no content_hash, so doctor reports nothing — the file still
    // parses and validates.
    let text = fs::read_to_string(&path).unwrap();
    let drifted = text.replace("title: \"Drift me\"", "title: \"Drifted\"");
    assert_ne!(drifted, text, "fixture drift must change the text");
    fs::write(&path, drifted).unwrap();

    // doctor reports no [HASH] finding: git-native integrity means an
    // external edit is not policed by a stored hash (the index may
    // legitimately be stale — that is an index rebuild concern, not an
    // integrity finding).
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!all.contains("[HASH]"), "no [HASH] finding may fire: {all}");

    // After an index rebuild, doctor is fully healthy.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor --fix: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    let after = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        after.status.success(),
        "doctor must be clean after fix: {}",
        String::from_utf8_lossy(&after.stdout)
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn validate_passes_after_external_edit() {
    let dir = temp_dir("validate-hash-drift");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Drift me"])
        .output()
        .unwrap();
    assert!(create.status.success());
    let path = docs_file(&dir, "drift-me");

    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("title: Drift me", "title: Drifted")).unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!all.contains("[HASH]"), "no [HASH] finding may fire: {all}");
    assert!(
        out.status.success(),
        "validate must pass after an external edit: {all}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_rejects_empty_close_reason() {
    let dir = temp_dir("close-empty");
    init_ok(&dir);
    let id = create_issue(&dir, "Close me");

    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "",
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "--close '' must fail: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("reason"), "stderr must explain: {err}");
    // The issue stays open.
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(
        file.contains("status: \"open\""),
        "issue must stay open: {file}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_rejects_line_break_close_reasons_without_writing() {
    let dir = temp_dir("close-line-break");
    init_ok(&dir);
    let archive_path = dir.join("issues/.archive/closed.jsonl");
    let mut failures = Vec::new();

    for (kind, reason) in [
        ("LF", "first line\nsecond line"),
        ("CR", "first line\rsecond line"),
        ("CRLF", "first line\r\nsecond line"),
    ] {
        let id = create_issue(&dir, &format!("Close reason {kind}"));
        let issue_path = issue_file(&dir, &id);
        let issue_before = fs::read(&issue_path).unwrap();
        let archive_before = fs::read(&archive_path).ok();
        let version_before = cli_issue_version(&dir, &id);
        let out = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &version_before,
                "--close",
                reason,
            ])
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr).into_owned();
        let issue_after = fs::read(&issue_path).ok();
        let archive_after = fs::read(&archive_path).ok();
        let version_after = cli_issue_version(&dir, &id);
        let rejected = !out.status.success() && error.contains("single line");
        let unchanged = issue_after.as_deref() == Some(issue_before.as_slice())
            && archive_after == archive_before
            && version_after == version_before;
        if !rejected || !unchanged {
            failures.push(format!(
                "{kind}: rejected={rejected}, unchanged={unchanged}, stderr={error:?}"
            ));
        }
    }

    fs::remove_dir_all(&dir).ok();
    assert!(
        failures.is_empty(),
        "CLI must reject line-break close reasons without writing: {failures:#?}"
    );
}

#[test]
fn issue_update_rejects_line_break_labels_without_writing() {
    let dir = temp_dir("label-line-break");
    init_ok(&dir);
    let mut failures = Vec::new();
    // Tolerant: a bad write would land first and the file would no
    // longer parse, so a version read failing is the corruption under
    // test.
    let version = |id: &str| -> String {
        let out = nask()
            .current_dir(&dir)
            .args(["issue", "read", id, "--json"])
            .output()
            .expect("read");
        if !out.status.success() {
            return "<unreadable>".to_string();
        }
        serde_json::from_slice::<serde_json::Value>(&out.stdout)
            .ok()
            .and_then(|json| json["version"].as_str().map(str::to_string))
            .unwrap_or_else(|| "<unreadable>".to_string())
    };

    for (kind, label) in [
        ("LF", "first line\nsecond line"),
        ("CR", "first line\rsecond line"),
        ("CRLF", "first line\r\nsecond line"),
    ] {
        let id = create_issue(&dir, &format!("Label {kind}"));
        let issue_path = issue_file(&dir, &id);
        let issue_before = fs::read(&issue_path).unwrap();
        let version_before = version(&id);
        let out = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &version_before,
                "--label",
                label,
            ])
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr).into_owned();
        let issue_after = fs::read(&issue_path).ok();
        let version_after = version(&id);
        let rejected = !out.status.success() && error.contains("single line");
        let unchanged = issue_after.as_deref() == Some(issue_before.as_slice())
            && version_after == version_before;
        if !rejected || !unchanged {
            failures.push(format!(
                "{kind}: rejected={rejected}, unchanged={unchanged}, stderr={error:?}"
            ));
        }
    }

    fs::remove_dir_all(&dir).ok();
    assert!(
        failures.is_empty(),
        "CLI must reject line-break labels without writing: {failures:#?}"
    );
}

#[test]
fn cli_label_paths_reject_line_breaks_on_create_and_remove() {
    let dir = temp_dir("label-line-break-paths");
    init_ok(&dir);
    let mut failures = Vec::new();

    // Create-time birth label: the issue is born with its labels, so a
    // bad value must be refused before any file is written.
    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Birth label",
            "--label",
            "a\nb",
        ])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr).into_owned();
    let open_dir = dir.join("issues/open");
    let files_after = fs::read_dir(&open_dir).map_or(0, Iterator::count);
    if out.status.success() || !error.contains("single line") || files_after != 0 {
        failures.push(format!(
            "create: rc={:?}, files={files_after}, stderr={error:?}",
            out.status.code()
        ));
    }

    // Remove path: a hand-written frontmatter can carry an
    // escaped-newline label (`- "a\nb"`); removing it rendered
    // `label: -a` plus a stray line and left the file unparseable.
    let id = create_issue(&dir, "Carried label");
    let path = issue_file(&dir, &id);
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("labels: []", "labels:\n- \"a\\nb\"");
    fs::write(&path, &text).unwrap();
    let before = fs::read(&path).unwrap();
    let version_before = cli_issue_version(&dir, &id);
    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &version_before,
            "--remove-label",
            "a\nb",
        ])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr).into_owned();
    let unchanged = fs::read(&path).ok().as_deref() == Some(before.as_slice());
    if out.status.success() || !error.contains("single line") || !unchanged {
        failures.push(format!(
            "remove: rc={:?}, unchanged={unchanged}, stderr={error:?}",
            out.status.code()
        ));
    }

    fs::remove_dir_all(&dir).ok();
    assert!(
        failures.is_empty(),
        "CLI label paths must reject line breaks: {failures:#?}"
    );
}

#[test]
fn body_file_errors_include_the_filename() {
    let dir = temp_dir("body-file-err");
    init_ok(&dir);

    for (sub, title) in [
        (
            vec!["doc", "create", "--type", "doc", "--title", "X"],
            "doc",
        ),
        (vec!["issue", "create", "--title", "X"], "issue"),
    ] {
        let mut args = sub;
        args.extend(["--body-file", "/nope/nope.md"]);
        let out = nask().current_dir(&dir).args(&args).output().unwrap();
        assert!(!out.status.success(), "{title} create must fail");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("/nope/nope.md"),
            "{title}: filename missing from error: {err}"
        );
        assert!(
            err.contains("body file"),
            "{title}: missing body-file context: {err}"
        );
    }

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_on_existing_vault_prints_already_initialized() {
    let dir = temp_dir("init-twice");
    init_ok(&dir);

    let out = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(
        out.status.success(),
        "re-init must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("already initialized"),
        "re-init must say so: {text}"
    );
    assert!(
        !text.contains("initialized nask vault at"),
        "re-init must not claim a fresh init: {text}"
    );

    fs::remove_dir_all(&dir).ok();
}

/// Run `nask init` in `dir` and assert success.
/// Read an issue's current version token via `nask issue read --json` —
/// the canonical source for the issue-side caller token.
fn cli_issue_version(dir: &std::path::Path, id: &str) -> String {
    let out = nask()
        .current_dir(dir)
        .args(["issue", "read", id, "--json"])
        .output()
        .expect("read");
    assert!(
        out.status.success(),
        "issue read for version: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("read json");
    json["version"].as_str().expect("version field").to_string()
}

/// Read a doc's current version token via `nask read --json` — the
/// canonical source for the doc-side caller token. The
/// target resolves through the same target resolver as the top-level
/// `nask read`, so the version field is identical.
fn cli_doc_version(dir: &std::path::Path, id: &str) -> String {
    let out = nask()
        .current_dir(dir)
        .args(["read", id, "--json"])
        .output()
        .expect("read");
    assert!(
        out.status.success(),
        "doc read for version: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("read json");
    json["version"].as_str().expect("version field").to_string()
}

fn init_ok(dir: &std::path::Path) {
    let init = nask().current_dir(dir).arg("init").output().unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
}

/// The on-disk path of `docs/<name>.md`, wherever placement put it: a
/// created doc lands in its type's family directory, while a directly
/// written fixture stays at the docs root. A name that exists nowhere is
/// returned as its docs-root path, so a write-before-create target and a
/// not-exists assertion both keep their meaning.
fn docs_file(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    fn walk(dir: &std::path::Path, target: &str, found: &mut Option<std::path::PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with('.'))
                {
                    continue;
                }
                walk(&path, target, found);
            } else if path.file_name().and_then(|name| name.to_str()) == Some(target)
                && found.is_none()
            {
                *found = Some(path);
            }
        }
    }
    let target = format!("{name}.md");
    let mut found = None;
    walk(&dir.join("docs"), &target, &mut found);
    found.unwrap_or_else(|| dir.join("docs").join(target))
}

/// A byte-exact snapshot of a vault tree: every entry's vault-relative
/// path plus, for files, the exact bytes. Dry-run no-write evidence:
/// comparing two snapshots catches directory creations and empty marker
/// writes, not just content changes.
fn tree_snapshot(root: &std::path::Path) -> Vec<(String, Option<Vec<u8>>)> {
    fn walk(
        root: &std::path::Path,
        dir: &std::path::Path,
        out: &mut Vec<(String, Option<Vec<u8>>)>,
    ) {
        let mut entries: Vec<std::path::PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let relative = path.strip_prefix(root).unwrap().display().to_string();
            if path.is_dir() {
                out.push((relative, None));
                walk(root, &path, out);
            } else {
                out.push((relative, Some(fs::read(&path).unwrap())));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

/// Initialize a scratch vault with the explicit full FSM (the
/// `--workflow fsm` opt-in) — for tests that walk the review pipeline.
fn init_fsm_ok(dir: &std::path::Path) {
    let init = nask()
        .current_dir(dir)
        .args(["init", "--workflow", "fsm"])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "init --workflow fsm: {}",
        String::from_utf8_lossy(&init.stderr)
    );
}

/// Read a doc's current version token for a subsequent line mutation.
fn read_doc_version(dir: &std::path::Path, id: &str) -> String {
    let read = nask()
        .current_dir(dir)
        .args(["doc", "read", "--json", id])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "read {id}: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
    value["version"].as_str().unwrap().to_string()
}

/// Read the version token of any unified target (docs or plain markdown
/// paths) via `nask read --json`.
fn read_unified_version(dir: &std::path::Path, target: &str) -> String {
    let read = nask()
        .current_dir(dir)
        .args(["read", "--json", target])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "read {target}: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
    value["version"].as_str().unwrap().to_string()
}

// ---------------------------------------------------------------------------
// vault info (parity with the MCP vault_info tool)
// ---------------------------------------------------------------------------

#[test]
fn vault_info_reports_root_and_counts() {
    let dir = temp_dir("vault-info-cli");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Counted"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    create_issue(&dir, "Counted too");

    let info = nask()
        .current_dir(&dir)
        .args(["vault", "info"])
        .output()
        .unwrap();
    assert!(
        info.status.success(),
        "vault info: {}",
        String::from_utf8_lossy(&info.stderr)
    );
    let text = String::from_utf8_lossy(&info.stdout);
    assert!(text.contains(&dir.display().to_string()), "root: {text}");
    assert!(text.contains("docs: 1"), "{text}");
    assert!(text.contains("issues: 1"), "{text}");
    assert!(text.contains("blocks_mode: heuristic"), "{text}");
    assert!(text.contains("index_auto: true"), "{text}");
    // The index staleness surface rides the same envelope — a
    // never-built index is stale and carries the shared reindex hint.
    assert!(text.contains("index_stale: true"), "{text}");
    assert!(
        text.contains("index_hint: index: not built (run `nask vault index rebuild` to rebuild)"),
        "{text}"
    );
    // The effective workflow half mirrors the MCP payload — the status
    // machine and the issue type map.
    assert!(text.contains("workflow_fsm: true"), "{text}");
    assert!(
        text.contains("workflow_statuses: open, in_progress, blocked, deferred, closed"),
        "{text}"
    );
    assert!(text.contains("workflow_close_from: in_progress"), "{text}");
    assert!(
        text.contains("issue_types: bug, epic, feature, sub-issue, task"),
        "{text}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// schema (nask.yaml editor schema, CLI-only)
// ---------------------------------------------------------------------------

#[test]
fn schema_print_emits_draft7_json_without_a_vault() {
    // --print is static per the config surface: it must work with no
    // vault (and no .nask/ directory) at all.
    let dir = temp_dir("schema-print");
    fs::create_dir_all(&dir).unwrap();
    let out = nask()
        .current_dir(&dir)
        .args(["config", "schema"])
        .arg("--print")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "schema --print: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let schema: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must be valid JSON");
    assert_eq!(
        schema["$schema"], "http://json-schema.org/draft-07/schema#",
        "Draft 7 header (yaml-language-server + SchemaStore requirement)"
    );
    assert_eq!(schema["type"], "object");
    let properties = schema["properties"].as_object().unwrap();
    for key in [
        "version",
        "prefix",
        "doc_types",
        "disabled_templates",
        "paths",
        "archive",
        "index",
        "conformance",
        "tools",
        "git_links",
        "lint",
        "status_fsm",
        "types",
    ] {
        assert!(properties.contains_key(key), "missing {key} in --print");
    }
    // The doc_types entry is described by SHAPE, never concrete types.
    assert!(
        !schema["properties"]["doc_types"]
            .as_object()
            .unwrap()
            .contains_key("adr")
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn schema_requires_exactly_one_action_flag() {
    let dir = temp_dir("schema-noflag");
    fs::create_dir_all(&dir).unwrap();
    let out = nask()
        .current_dir(&dir)
        .args(["config", "schema"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "no flag must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--print"), "usage must mention --print: {err}");
    assert!(
        err.contains("--install"),
        "usage must mention --install: {err}"
    );

    let both = nask()
        .current_dir(&dir)
        .args(["config", "schema", "--print", "--install"])
        .output()
        .unwrap();
    assert!(!both.status.success(), "--print --install must conflict");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn schema_install_writes_schema_file_and_settings() {
    let dir = temp_dir("schema-install");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args(["config", "schema", "--install"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "schema --install: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        dir.join(".nask/nask-schema.json").is_file(),
        "schema file must be written into .nask/"
    );
    let settings = dir.join(".vscode/settings.json");
    assert!(settings.is_file(), "settings.json must be written");
    let text = fs::read_to_string(&settings).unwrap();
    let settings_json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        settings_json["yaml.schemas"][".nask/nask-schema.json"],
        ".nask/nask.yaml"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(".vscode/settings.json"),
        "install must report the settings path: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn schema_install_merges_existing_settings() {
    let dir = temp_dir("schema-merge");
    init_ok(&dir);
    let settings = dir.join(".vscode/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        &settings,
        r#"{
  "editor.tabSize": 2,
  "yaml.schemas": {
    "/abs/other.json": "*.other.yml"
  }
}
"#,
    )
    .unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["config", "schema", "--install"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "merge install: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let merged: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(merged["editor.tabSize"], 2, "unrelated key preserved");
    assert_eq!(
        merged["yaml.schemas"]["/abs/other.json"], "*.other.yml",
        "existing yaml.schemas mapping preserved"
    );
    assert_eq!(
        merged["yaml.schemas"][".nask/nask-schema.json"],
        ".nask/nask.yaml"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn schema_install_errors_loudly_on_malformed_settings() {
    let dir = temp_dir("schema-bad");
    init_ok(&dir);
    let settings = dir.join(".vscode/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, "{ not json").unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["config", "schema", "--install"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "malformed settings must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("settings.json"),
        "error must name the file: {err}"
    );
    assert!(
        err.contains("parse") || err.contains("expected"),
        "error must describe the JSON problem: {err}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_unknown_type_lists_valid_types() {
    let dir = temp_dir("doc-type-error");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "bogus", "--title", "X"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "unknown type must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unknown doc type: bogus"), "stderr: {err}");
    assert!(err.contains("valid types:"), "stderr: {err}");
    assert!(err.contains("doc"), "error must list `doc`: {err}");
    assert!(err.contains("adr"), "error must list `adr`: {err}");
    // The self-contained message must print once — not as the top-level
    // error and again verbatim under `Caused by:` (the anyhow chain
    // repeats the wrapper's source). The list must render exactly once.
    assert_eq!(
        err.matches("valid types:").count(),
        1,
        "valid-types list must render exactly once: {err}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_accepts_unicode_titles() {
    // Persian letters are alphanumeric — a unicode title must
    // create without the misleading ASCII-only error; the filename falls
    // back to the id form (no ASCII slug derivable).
    let dir = temp_dir("unicode-title");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "مسئله فارسی"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "unicode title must create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    assert!(
        issue_file(&dir, &id).is_file(),
        "id-based file must exist for a non-ASCII title"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_explicit_slug_collision_is_loud() {
    // `--slug` collisions are loud errors — never a silent -2 suffix
    // (the help says the slug must be unique).
    let dir = temp_dir("slug-collision-cli");
    init_ok(&dir);
    let first = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "First",
            "--slug",
            "fixed-slug",
        ])
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let second = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Second",
            "--slug",
            "fixed-slug",
        ])
        .output()
        .unwrap();
    assert!(!second.status.success(), "collision must fail loudly");
    let err = String::from_utf8_lossy(&second.stderr);
    assert!(err.contains("already used"), "stderr: {err}");
    // No -2 suffixed file may exist.
    let files: Vec<String> = fs::read_dir(dir.join("issues/open"))
        .unwrap()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name != ".gitkeep")
        .collect();
    assert_eq!(files.len(), 1, "no silent suffix file: {files:?}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_whitespace_slug_errors_loudly() {
    // `--slug "   "` sanitizes to nothing — a loud error, the same path
    // as `--slug "###"`, never a silent fallback to the title-derived
    // slug.
    let dir = temp_dir("slug-whitespace-cli");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Real title", "--slug", "   "])
        .output()
        .unwrap();
    assert!(!out.status.success(), "whitespace slug must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("slug is empty after sanitization"),
        "stderr: {err}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Label add/remove
// ---------------------------------------------------------------------------

/// Create an issue in `dir`, returning its id.
fn create_issue(dir: &std::path::Path, title: &str) -> String {
    let create = nask()
        .current_dir(dir)
        .args(["issue", "create", "--title", title])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

/// Create an issue linked to `parent`, returning its id.
fn create_issue_with_parent(dir: &std::path::Path, title: &str, parent: &str) -> String {
    let create = nask()
        .current_dir(dir)
        .args(["issue", "create", "--title", title, "--parent", parent])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create with parent: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

#[test]
fn issue_update_labels_are_repeatable_and_removable() {
    let dir = temp_dir("labels");
    init_ok(&dir);
    let id = create_issue(&dir, "Label me");

    // Two labels in ONE call (repeated --label).
    let add = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--label",
            "ui",
            "--label",
            "bug",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("- \"ui\""), "ui label missing: {file}");
    assert!(file.contains("- \"bug\""), "bug label missing: {file}");

    // Removing one label keeps the other; removing a missing label is a
    // loud error naming the label.
    let remove = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--remove-label",
            "ui",
        ])
        .output()
        .unwrap();
    assert!(
        remove.status.success(),
        "remove: {}",
        String::from_utf8_lossy(&remove.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(!file.contains("- \"ui\""), "ui label still present: {file}");
    assert!(file.contains("- \"bug\""), "bug label missing: {file}");

    let remove_missing = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--remove-label",
            "nope",
        ])
        .output()
        .unwrap();
    assert!(
        !remove_missing.status.success(),
        "a missing label must error loudly: {}",
        String::from_utf8_lossy(&remove_missing.stdout)
    );
    let stderr = String::from_utf8_lossy(&remove_missing.stderr);
    assert!(stderr.contains("nope"), "{stderr}");

    // Removing the last label empties the list.
    let remove_all = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--remove-label",
            "bug",
        ])
        .output()
        .unwrap();
    assert!(remove_all.status.success());
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(!file.contains("- bug"), "bug label still present: {file}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_help_lists_remove_label_flag() {
    let out = nask().args(["issue", "update", "--help"]).output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("--remove-label"), "{text}");
    // Repeated flags are documented as repeatable.
    assert!(text.contains("repeatable"), "{text}");
}

#[test]
fn issue_status_help_lists_all_ten_statuses() {
    let statuses = [
        "open",
        "in_progress",
        "review",
        "needs_changes",
        "fix",
        "re_review",
        "integrate",
        "blocked",
        "deferred",
        "closed",
    ];
    for sub in ["list", "update"] {
        let out = nask().args(["issue", sub, "--help"]).output().unwrap();
        assert!(
            out.status.success(),
            "issue {sub} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        for status in statuses {
            assert!(
                text.contains(status),
                "issue {sub} --help missing status {status}: {text}"
            );
        }
    }
}

#[test]
fn issue_create_help_mentions_builtin_templates_without_third_party_names() {
    let out = nask().args(["issue", "create", "--help"]).output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Built-in templates"), "{text}");
    // Third-party tool names must not leak into user-facing help. The
    // names are spelled with escapes so this test file itself stays clean
    // for the shipped-content grep.
    for banned in [
        "n\u{64} templates",
        "docs-\u{77}riting",
        "git-\u{69}ssue",
        "git-\u{62}ug",
    ] {
        assert!(
            !text.contains(banned),
            "help must not name {banned}: {text}"
        );
    }
}

/// Write `dir/docs/<name>` with the given text (creating dirs).
fn write_doc(dir: &std::path::Path, name: &str, text: &str) {
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(dir.join("docs").join(name), text).unwrap();
}

/// Write `dir/issues/<name>` with the given text (creating dirs).
///
/// Writes directly into `issues/` (outside a status subdir) — the
/// value-validation tests use it to plant files doctor must diagnose.
fn write_issue(dir: &std::path::Path, name: &str, text: &str) {
    fs::create_dir_all(dir.join("issues")).unwrap();
    fs::write(dir.join("issues").join(name), text).unwrap();
}

/// The canonical path of an issue file, found by ID prefix
/// across all status directories. For slug-based filenames
/// (`<ID>-<slug>.md`), matches by ID prefix. Falls back to the legacy
/// `issues/open/<ID>.md` path when no matching file exists.
fn issue_file(dir: &std::path::Path, id: &str) -> std::path::PathBuf {
    let issues_dir = dir.join("issues");
    let prefix = format!("{id}-");
    for status in &[
        "open",
        "in_progress",
        "review",
        "needs_changes",
        "fix",
        "re_review",
        "integrate",
        "blocked",
        "deferred",
        "closed",
    ] {
        let status_dir = issues_dir.join(status);
        if let Ok(entries) = std::fs::read_dir(&status_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let _name = name.to_string_lossy();
                if let Some(stem) = entry.path().file_stem().and_then(|s| s.to_str())
                    && (stem == id || stem.starts_with(&prefix))
                {
                    return entry.path();
                }
            }
        }
    }
    // Fallback: legacy exact match (pre-slug vaults)
    issues_dir.join("open").join(format!("{id}.md"))
}

// ---------------------------------------------------------------------------
// Path resolution forms
// ---------------------------------------------------------------------------

#[test]
fn doc_show_accepts_docs_prefixed_path() {
    let dir = temp_dir("show-docs-prefix");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Hello World"])
        .output()
        .unwrap();
    assert!(create.status.success());

    // A `./` path is vault-root-relative: the docs tree is named by its
    // `docs/` path or its bare stem, never by a docs-relative dot form.
    for form in [
        "docs/knowledge/hello-world.md",
        "./docs/knowledge/hello-world.md",
        "hello-world",
        "docs/knowledge/hello-world",
    ] {
        let out = nask()
            .current_dir(&dir)
            .args(["doc", "show", form])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "doc show {form:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("# Hello World"),
            "doc show {form:?} returned wrong content"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// One name, one document: the shared resolver precedence on every surface
// ---------------------------------------------------------------------------

/// Create a doc through the CLI and return its path plus frontmatter id.
fn create_doc_for_resolution(dir: &std::path::Path, title: &str) -> (std::path::PathBuf, String) {
    let out = nask()
        .current_dir(dir)
        .args(["doc", "create", "--type", "doc", "--title", title])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc create {title:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let path = std::path::PathBuf::from(created_line(&out.stdout));
    let text = fs::read_to_string(&path).unwrap();
    let id = text
        .lines()
        .find_map(|line| line.strip_prefix("id: "))
        .map(|value| value.trim().trim_matches('"').to_string())
        .expect("created doc carries an id");
    (path, id)
}

/// A doc whose file stem spells another doc's frontmatter id resolves to
/// the same document on `read` and on `doc show` — the id outranks the
/// stem everywhere.
#[test]
fn read_and_doc_show_agree_when_a_stem_spells_another_docs_id() {
    let dir = temp_dir("resolver-stem-vs-id");
    init_ok(&dir);
    let (id_owner, id) = create_doc_for_resolution(&dir, "Id Alpha");
    let (stem_owner, _) = create_doc_for_resolution(&dir, "Stem Alpha");
    let renamed = docs_file(&dir, &id);
    fs::rename(&stem_owner, &renamed).unwrap();

    let read = nask()
        .current_dir(&dir)
        .args(["read", &id])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "read {id}: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let read_text = String::from_utf8_lossy(&read.stdout);
    assert!(
        read_text.contains("# Id Alpha"),
        "read must serve the id owner: {read_text}"
    );

    let show = nask()
        .current_dir(&dir)
        .args(["doc", "show", &id])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "doc show {id}: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let show_text = String::from_utf8_lossy(&show.stdout);
    assert!(
        show_text.contains("# Id Alpha"),
        "doc show must serve the same document read does: {show_text}"
    );
    assert!(
        !show_text.contains("# Stem Alpha"),
        "doc show must not serve the stem owner: {show_text}"
    );

    // Both surfaces agree on the explicit path too.
    let path_form = format!("docs/{id}.md");
    let show_by_path = nask()
        .current_dir(&dir)
        .args(["doc", "show", &path_form])
        .output()
        .unwrap();
    assert!(show_by_path.status.success());
    assert!(
        String::from_utf8_lossy(&show_by_path.stdout).contains("# Stem Alpha"),
        "an explicit path addresses the stem owner"
    );
    let read_by_path = nask()
        .current_dir(&dir)
        .args(["read", &path_form])
        .output()
        .unwrap();
    assert!(read_by_path.status.success());
    assert!(
        String::from_utf8_lossy(&read_by_path.stdout).contains("# Stem Alpha"),
        "read agrees on the explicit path"
    );
    assert_eq!(id_owner.file_stem().unwrap().to_string_lossy(), "id-alpha");
    fs::remove_dir_all(&dir).ok();
}

/// Two docs sharing a stem fail loudly on every doc-scoped surface, with
/// both candidates named — no surface picks a first match.
#[test]
fn duplicate_stems_fail_loudly_on_every_doc_surface() {
    let dir = temp_dir("resolver-dup-stems");
    init_ok(&dir);
    let (first, first_id) = create_doc_for_resolution(&dir, "Alpha Note");
    let (second, second_id) = create_doc_for_resolution(&dir, "Beta Note");
    fs::create_dir_all(dir.join("docs/sub")).unwrap();
    let moved = dir.join("docs/sub/alpha-note.md");
    fs::rename(&second, &moved).unwrap();

    let surfaces: Vec<Vec<&str>> = vec![
        vec!["read", "alpha-note"],
        vec!["doc", "show", "alpha-note"],
        vec!["doc", "links", "alpha-note"],
        vec![
            "doc",
            "delete",
            "alpha-note",
            "--expect-version",
            "deadbeef",
        ],
        vec!["doc", "rename", "alpha-note", "--new-stem", "renamed"],
        vec![
            "doc",
            "category",
            "set",
            "alpha-note",
            "misc",
            "--expect-version",
            "deadbeef",
        ],
    ];
    for args in surfaces {
        let out = nask().current_dir(&dir).args(&args).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "`nask {}` must not succeed on an ambiguous stem: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(
            stderr.contains("ambiguous"),
            "`nask {}` must report the ambiguity: {stderr}",
            args.join(" ")
        );
        assert!(
            stderr.contains(&first.display().to_string())
                && stderr.contains(&moved.display().to_string()),
            "`nask {}` must name both candidates: {stderr}",
            args.join(" ")
        );
    }

    // Both documents stay addressable by id.
    for id in [&first_id, &second_id] {
        let out = nask()
            .current_dir(&dir)
            .args(["doc", "show", id])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "doc show {id}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fs::remove_dir_all(&dir).ok();
}

/// `--mode markdown` and `--mode version` accept the reference set
/// `--mode full` accepts: the views carry the resolved target instead of
/// re-resolving the caller's raw string.
#[test]
fn read_markdown_and_version_accept_a_bare_md_in_a_subdirectory() {
    let dir = temp_dir("resolver-bare-md");
    init_ok(&dir);
    let (created, _) = create_doc_for_resolution(&dir, "Nested Note");
    fs::create_dir_all(dir.join("docs/sub")).unwrap();
    fs::rename(&created, dir.join("docs/sub/nested-note.md")).unwrap();

    for mode in ["full", "map", "markdown", "version"] {
        let out = nask()
            .current_dir(&dir)
            .args(["read", "nested-note.md", "--mode", mode])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "read --mode {mode} must accept the bare .md form: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_delete_accepts_docs_prefixed_path() {
    let dir = temp_dir("delete-docs-prefix");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Hello World"])
        .output()
        .unwrap();
    assert!(create.status.success());

    let version = read_doc_version(&dir, "hello-world");
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "delete",
            "docs/knowledge/hello-world.md",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc delete: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!docs_file(&dir, "hello-world").exists());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn unified_delete_and_restore_round_trip_doc_and_issue() {
    // The top-level `nask delete` / `nask restore` pair (the MCP
    // `delete`/`restore` tool faces) round-trips both docs and issues
    // losslessly.
    let dir = temp_dir("restore-cli");
    init_ok(&dir);

    // doc: delete → trash → restore (bytes identical).
    create_doc_with_body(&dir, "doc", "Restore Doc", "body text");
    let doc_before = fs::read_to_string(docs_file(&dir, "restore-doc")).unwrap();
    let version = read_doc_version(&dir, "restore-doc");
    let del = nask()
        .current_dir(&dir)
        .args(["delete", "restore-doc", "--expect-version", &version])
        .output()
        .unwrap();
    assert!(
        del.status.success(),
        "delete doc: {}",
        String::from_utf8_lossy(&del.stderr)
    );
    assert!(
        dir.join("docs/.trash/restore-doc.md").exists(),
        "doc lands in docs/.trash"
    );
    assert!(!docs_file(&dir, "restore-doc").exists());
    let res = nask()
        .current_dir(&dir)
        .args(["restore", "restore-doc"])
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "restore doc: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    assert!(docs_file(&dir, "restore-doc").exists());
    let doc_after = fs::read_to_string(docs_file(&dir, "restore-doc")).unwrap();
    assert_eq!(doc_after, doc_before, "doc round-trip is byte-identical");

    // issue: delete → trash.jsonl → restore (content + frontmatter).
    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Restore Issue"])
        .output()
        .unwrap();
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    assert!(id.starts_with("NASK-"));
    let iv = cli_issue_version(&dir, &id);
    let del = nask()
        .current_dir(&dir)
        .args(["delete", &id, "--expect-version", &iv])
        .output()
        .unwrap();
    assert!(
        del.status.success(),
        "delete issue: {}",
        String::from_utf8_lossy(&del.stderr)
    );
    assert!(
        !issue_file(&dir, &id).exists(),
        "issue file gone after delete"
    );
    assert!(
        dir.join("issues/.archive/trash.jsonl").is_file(),
        "issue lands in trash.jsonl"
    );
    let res = nask()
        .current_dir(&dir)
        .args(["restore", &id])
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "restore issue: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    let path = issue_file(&dir, &id);
    assert!(path.is_file(), "issue restored to a live file");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("Restore Issue"));
    assert!(
        text.contains("type: \"task\""),
        "frontmatter preserved: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// Restore no-match must keep the doc-side diagnostic (the
/// trashed-candidates listing) instead of discarding it behind a
/// misleading "issue not found" — the doc side WAS searched and found
/// candidates, and the resolution info (id-addressed restore) lives in
/// that message.
#[test]
fn restore_no_match_keeps_the_doc_side_diagnostic() {
    let dir = temp_dir("restore-nomatch");
    init_ok(&dir);
    // A trashed doc whose candidate the doc side lists, and a target that
    // matches nothing on either side: the CLI must say BOTH sides were
    // searched and carry the doc-side candidate forward.
    create_doc_with_body(&dir, "doc", "Restore Notes", "body text");
    let version = read_doc_version(&dir, "restore-notes");
    let del = nask()
        .current_dir(&dir)
        .args(["delete", "restore-notes", "--expect-version", &version])
        .output()
        .unwrap();
    assert!(
        del.status.success(),
        "delete: {}",
        String::from_utf8_lossy(&del.stderr)
    );

    let res = nask()
        .current_dir(&dir)
        .args(["restore", "no-such-target"])
        .output()
        .unwrap();
    assert!(!res.status.success(), "restore of a no-match target fails");
    let stderr = String::from_utf8_lossy(&res.stderr);
    assert!(
        stderr.contains("no trashed doc or issue matches"),
        "composite names both sides: {stderr}"
    );
    assert!(
        stderr.contains("doc-side:"),
        "doc-side diagnostic preserved: {stderr}"
    );
    assert!(
        stderr.contains("restore-notes"),
        "doc-side candidate preserved: {stderr}"
    );
    assert!(
        !stderr.contains("issue not found"),
        "no misleading issue-only wording: {stderr}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// The CLI deletes require a mandatory `--expect-version` token for the
// current bytes; a stale or empty token is a loud rejection and nothing
// is deleted.
// ---------------------------------------------------------------------------

#[test]
fn doc_delete_requires_current_version_token() {
    let dir = temp_dir("d5-doc-delete");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Doomed Doc", "body text");

    // Tokenless is rejected.
    let tokenless = nask()
        .current_dir(&dir)
        .args(["doc", "delete", "doomed-doc"])
        .output()
        .unwrap();
    assert!(
        !tokenless.status.success(),
        "tokenless doc delete must be rejected"
    );
    let err = String::from_utf8_lossy(&tokenless.stderr);
    assert!(
        err.to_lowercase().contains("version"),
        "error must name the version token: {err}"
    );
    assert!(
        docs_file(&dir, "doomed-doc").exists(),
        "nothing is deleted without a token"
    );

    // A stale token is rejected.
    let stale = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "delete",
            "doomed-doc",
            "--expect-version",
            "deadbeef",
        ])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "a stale token must be rejected");
    assert!(
        docs_file(&dir, "doomed-doc").exists(),
        "nothing is deleted with a stale token"
    );

    // An empty token is rejected.
    let empty = nask()
        .current_dir(&dir)
        .args(["doc", "delete", "doomed-doc", "--expect-version", ""])
        .output()
        .unwrap();
    assert!(!empty.status.success(), "an empty token must be rejected");
    assert!(docs_file(&dir, "doomed-doc").exists());

    // The current token deletes.
    let version = read_doc_version(&dir, "doomed-doc");
    let ok = nask()
        .current_dir(&dir)
        .args(["doc", "delete", "doomed-doc", "--expect-version", &version])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "the current token deletes: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(!docs_file(&dir, "doomed-doc").exists());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_delete_requires_current_version_token() {
    let dir = temp_dir("d5-issue-delete");
    init_ok(&dir);
    let id = create_issue(&dir, "Doomed issue");

    // Tokenless is rejected.
    let tokenless = nask()
        .current_dir(&dir)
        .args(["issue", "delete", &id])
        .output()
        .unwrap();
    assert!(
        !tokenless.status.success(),
        "tokenless issue delete must be rejected"
    );
    let err = String::from_utf8_lossy(&tokenless.stderr);
    assert!(
        err.to_lowercase().contains("version"),
        "error must name the version token: {err}"
    );

    // A stale token is rejected.
    let stale = nask()
        .current_dir(&dir)
        .args(["issue", "delete", &id, "--expect-version", "deadbeef"])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "a stale token must be rejected");

    // The current token deletes.
    let version = cli_issue_version(&dir, &id);
    let ok = nask()
        .current_dir(&dir)
        .args(["issue", "delete", &id, "--expect-version", &version])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "the current token deletes: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let trash = dir.join("issues/.archive/trash.jsonl");
    assert!(trash.is_file(), "deleted issue lands in trash.jsonl");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Issue value validation
// ---------------------------------------------------------------------------

const BOGUS_STATUS_ISSUE: &str = "---\nid: NASK-tst1\ntitle: Bogus status\ntype: task\nstatus: bogus\npriority: PriorityUnassigned\nlabels: []\n---\nbody\n";
const BOGUS_PRIORITY_ISSUE: &str = "---\nid: NASK-tst2\ntitle: Bogus priority\ntype: task\nstatus: open\npriority: Bogus\nlabels: []\n---\nbody\n";

#[test]
fn validate_reports_invalid_issue_status_and_priority_values() {
    let dir = temp_dir("validate-issue-values");
    init_ok(&dir);
    write_issue(&dir, "NASK-tst1.md", BOGUS_STATUS_ISSUE);
    write_issue(&dir, "NASK-tst2.md", BOGUS_PRIORITY_ISSUE);

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "validate must fail on bogus values");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        all.contains("NASK-tst1.md") && all.contains("status"),
        "status violation must name file + field: {all}"
    );
    assert!(
        all.contains("NASK-tst2.md") && all.contains("priority"),
        "priority violation must name file + field: {all}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_reports_invalid_issue_values() {
    let dir = temp_dir("doctor-issue-values");
    init_ok(&dir);
    write_issue(&dir, "NASK-tst1.md", BOGUS_STATUS_ISSUE);

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "doctor must flag bogus values");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("NASK-tst1.md"), "missing file in: {all}");
    assert!(all.contains("status"), "missing status field in: {all}");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Conformance backfill
// ---------------------------------------------------------------------------

#[test]
fn doctor_fix_reports_backfill_failure_when_template_lacks_section() {
    let dir = temp_dir("doctor-backfill-fail");
    init_ok(&dir);
    // A doc type whose template skeleton lacks one of its required
    // sections: `doctor --fix` cannot backfill it, and must say so —
    // never report `conformance: ok` while the finding survives.
    fs::write(
        dir.join(".nask/schema.yaml"),
        "doc_types:\n  report:\n    fields:\n      title:\n        kind: mandatory\n    sections:\n      - name: \"Findings\"\n        kind: required\n      - name: \"Recommendations\"\n        kind: required\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/report")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/report/report.md"),
        "---\ntype: report\n---\n# {{ title }}\n\n## Findings\n\n- <finding>\n",
    )
    .unwrap();

    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "report",
            "--title",
            "Findings report",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = docs_file(&dir, "findings-report");
    let before = fs::read_to_string(&doc_path).unwrap();
    assert!(!before.contains("Recommendations"), "{before}");

    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&fix.stdout),
        String::from_utf8_lossy(&fix.stderr)
    );
    assert!(
        !fix.status.success(),
        "doctor --fix must fail when a backfill cannot complete: {report}"
    );
    assert!(
        !report.contains("conformance: ok"),
        "no false conformance success: {report}"
    );
    assert!(
        report.contains("Recommendations"),
        "diagnostic must name the missing section: {report}"
    );
    assert_eq!(
        fs::read_to_string(&doc_path).unwrap(),
        before,
        "file must be untouched when backfill cannot add the section"
    );

    // The finding must survive: lint still flags the missing section.
    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    let lint_report = format!(
        "{}{}",
        String::from_utf8_lossy(&lint.stdout),
        String::from_utf8_lossy(&lint.stderr)
    );
    assert!(
        !lint.status.success(),
        "lint must still fail after the failed backfill: {lint_report}"
    );
    assert!(
        lint_report.contains("Recommendations"),
        "lint must still name the section: {lint_report}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Doctor --fix keeps non-repaired findings on backfilled paths
// ---------------------------------------------------------------------------

#[test]
fn doctor_fix_keeps_empty_section_finding_when_backfill_succeeds() {
    let dir = temp_dir("doctor-fix-keep-empty");
    init_ok(&dir);
    // Built-in changelog, compound violation: the
    // `## [Unreleased]` section is emptied AND `## Related` is deleted.
    // `doctor --fix` backfills the missing sections, but the empty
    // `[Unreleased]` section survives — the empty-section finding must
    // not be dropped with the backfilled one.
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "changelog", "--title", "CL"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = dir.join(created_line(&create.stdout));
    let text = fs::read_to_string(&doc_path).unwrap();
    let lines: Vec<&str> = text.lines().collect();

    // Empty `## [Unreleased]`: keep only its heading line, drop everything
    // up to the next level-2 heading (`## [x.y.z] - YYYY-MM-DD`).
    let unreleased = lines
        .iter()
        .position(|line| *line == "## [Unreleased]")
        .expect("template must ship ## [Unreleased]");
    let next_h2 = lines[unreleased + 1..]
        .iter()
        .position(|line| line.starts_with("## "))
        .map(|offset| unreleased + 1 + offset)
        .expect("a later level-2 heading must follow");
    let mut kept: Vec<&str> = lines[..=unreleased].to_vec();
    kept.extend_from_slice(&lines[next_h2..]);
    // Delete `## Related` and everything after it (the template tail).
    let related = kept
        .iter()
        .position(|line| *line == "## Related")
        .expect("template must ship ## Related");
    kept.truncate(related);
    fs::write(&doc_path, format!("{}\n", kept.join("\n"))).unwrap();

    // Before --fix: doctor reports both the empty-section warning and the
    // missing required sections.
    let before = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let before_report = format!(
        "{}{}",
        String::from_utf8_lossy(&before.stdout),
        String::from_utf8_lossy(&before.stderr)
    );
    assert!(
        !before.status.success(),
        "doctor must fail before --fix: {before_report}"
    );
    assert!(
        before_report.contains("required section `Unreleased` is empty"),
        "before: empty-section finding: {before_report}"
    );
    assert!(
        before_report.contains("missing required section: `Related`"),
        "before: missing-section finding: {before_report}"
    );

    // --fix backfills the missing sections but must keep reporting the
    // empty `[Unreleased]` section (exit 1, no `conformance: ok`).
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let fix_report = format!(
        "{}{}",
        String::from_utf8_lossy(&fix.stdout),
        String::from_utf8_lossy(&fix.stderr)
    );
    assert!(
        fix_report.contains("backfilled sections in 1 doc(s)"),
        "--fix must backfill: {fix_report}"
    );
    assert!(
        !fix.status.success(),
        "doctor --fix must exit 1 while the empty section survives: {fix_report}"
    );
    assert!(
        !fix_report.contains("conformance: ok"),
        "no false conformance success: {fix_report}"
    );
    assert!(
        fix_report.contains("required section `Unreleased` is empty"),
        "--fix must keep the empty-section finding: {fix_report}"
    );
    assert!(
        fs::read_to_string(&doc_path)
            .unwrap()
            .contains("## Related"),
        "--fix must backfill the Related section into the file"
    );

    // The doc still violates its manifest: doctor and lint exit 1 and
    // name the surviving empty section.
    let after = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let after_report = format!(
        "{}{}",
        String::from_utf8_lossy(&after.stdout),
        String::from_utf8_lossy(&after.stderr)
    );
    assert!(
        !after.status.success(),
        "doctor must still fail after --fix: {after_report}"
    );
    assert!(
        after_report.contains("required section `Unreleased` is empty"),
        "finding must survive on doctor: {after_report}"
    );
    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    let lint_report = format!(
        "{}{}",
        String::from_utf8_lossy(&lint.stdout),
        String::from_utf8_lossy(&lint.stderr)
    );
    assert!(
        !lint.status.success(),
        "lint must still fail after --fix: {lint_report}"
    );
    assert!(
        lint_report.contains("Unreleased"),
        "lint must still flag the empty section: {lint_report}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_fix_keeps_frontmatter_finding_when_backfill_succeeds() {
    let dir = temp_dir("doctor-fix-keep-frontmatter");
    init_ok(&dir);
    // Custom type: a FRONTMATTER type error
    // on the same doc whose missing required section IS backfillable. The
    // backfill must not swallow the FRONTMATTER finding.
    fs::write(
        dir.join(".nask/schema.yaml"),
        "doc_types:\n  report:\n    fields:\n      title:\n        kind: mandatory\n      severity:\n        kind: mandatory\n        field_type: int\n    sections:\n      - name: \"Findings\"\n        kind: required\n      - name: \"Recs\"\n        kind: required\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/report")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/report/report.md"),
        "---\ntype: report\nseverity: 3\n---\n# {{ title }}\n\n## Findings\n\n- <finding>\n\n## Recs\n\n- <recommendation>\n",
    )
    .unwrap();

    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "report", "--title", "Report"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = dir.join(created_line(&create.stdout));

    // Introduce a FRONTMATTER type error (`severity` becomes a list) and
    // delete the `## Recs` section.
    let mut text = fs::read_to_string(&doc_path).unwrap();
    text = text.replace("severity: 3", "severity: [3]");
    let lines: Vec<&str> = text.lines().collect();
    let recs = lines
        .iter()
        .position(|line| *line == "## Recs")
        .expect("template must ship ## Recs");
    text = format!("{}\n", lines[..recs].join("\n"));
    fs::write(&doc_path, text).unwrap();

    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let fix_report = format!(
        "{}{}",
        String::from_utf8_lossy(&fix.stdout),
        String::from_utf8_lossy(&fix.stderr)
    );
    assert!(
        fix_report.contains("backfilled sections in 1 doc(s)"),
        "--fix must backfill: {fix_report}"
    );
    assert!(
        !fix.status.success(),
        "doctor --fix must exit 1 while the FRONTMATTER error survives: {fix_report}"
    );
    assert!(
        !fix_report.contains("conformance: ok"),
        "no false conformance success: {fix_report}"
    );
    assert!(
        fix_report.contains("frontmatter field `severity` must be a int"),
        "--fix must keep the FRONTMATTER finding: {fix_report}"
    );

    // Lint still flags the FRONTMATTER error.
    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    let lint_report = format!(
        "{}{}",
        String::from_utf8_lossy(&lint.stdout),
        String::from_utf8_lossy(&lint.stderr)
    );
    assert!(
        !lint.status.success(),
        "lint must still fail after --fix: {lint_report}"
    );
    assert!(
        lint_report.contains("severity"),
        "lint must still flag severity: {lint_report}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// doctor --fix --skeleton-only: strip template-verbatim prose
// ---------------------------------------------------------------------------

#[test]
fn doctor_fix_skeleton_only_strips_template_prose_and_keeps_headings() {
    let dir = temp_dir("doctor-skeleton-only");
    init_ok(&dir);
    // A blank create renders the full template (placeholder prose included).
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Guide"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = docs_file(&dir, "guide");
    let text = fs::read_to_string(&doc_path).unwrap();
    assert!(
        text.contains("<2-4 sentences"),
        "template prose at create: {text}"
    );

    // Plain --fix must NOT strip existing (blank-create) template prose:
    // create keeps the full template.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.stdout
            .windows(b"conformance: ok".len())
            .any(|w| w == b"conformance: ok"),
        "conformance clean before normalization: {}",
        String::from_utf8_lossy(&fix.stdout)
    );
    let text = fs::read_to_string(&doc_path).unwrap();
    assert!(text.contains("<2-4 sentences"), "--fix alone: {text}");

    // --fix --skeleton-only normalizes sections to skeleton-only:
    // placeholder prose goes, headings stay, user content stays.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--skeleton-only"])
        .output()
        .unwrap();
    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&fix.stdout),
        String::from_utf8_lossy(&fix.stderr)
    );
    assert!(
        report.contains("conformance: skeleton-only:")
            && report.contains("docs/knowledge/guide.md")
            && report.contains("Summary"),
        "per-file evidence line: {report}"
    );
    let text = fs::read_to_string(&doc_path).unwrap();
    assert!(
        !text.contains("<2-4 sentences") && !text.contains("why this note exists"),
        "template prose stripped: {text}"
    );
    assert!(
        text.contains("## Summary") && text.contains("## Context") && text.contains("## Details"),
        "required headings kept: {text}"
    );
    assert!(
        text.contains("## Related"),
        "managed Related section kept: {text}"
    );
    // Idempotent: a second normalization pass writes nothing.
    let second = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--skeleton-only"])
        .output()
        .unwrap();
    let second_report = format!(
        "{}{}",
        String::from_utf8_lossy(&second.stdout),
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(
        !second_report.contains("conformance: skeleton-only:"),
        "second pass is a no-op: {second_report}"
    );
    assert_eq!(fs::read_to_string(&doc_path).unwrap(), text);

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Resilient index build
// ---------------------------------------------------------------------------

#[test]
fn search_works_despite_malformed_doc() {
    let dir = temp_dir("search-broken-doc");
    init_ok(&dir);
    // One malformed doc (frontmatter opens but never closes).
    write_doc(&dir, "bad.md", "---\ntitle: Broken\n");
    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Good Doc",
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(b"zebra migrations")?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );

    let out = nask()
        .current_dir(&dir)
        .arg("search")
        .arg("zebra")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "search must not fail wholesale: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("good-doc.md"), "expected hit in: {text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_fix_builds_index_and_flags_unparseable_files() {
    let dir = temp_dir("doctor-fix-broken");
    init_ok(&dir);
    write_doc(&dir, "bad.md", "---\ntitle: Broken\n");
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Good Doc"])
        .output()
        .unwrap();
    assert!(create.status.success());

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("index: built"), "index must build: {all}");
    assert!(
        all.contains("bad.md"),
        "doctor must flag the skipped file: {all}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Index staleness
// ---------------------------------------------------------------------------

#[test]
fn search_picks_up_new_notes_without_doctor_fix() {
    let dir = temp_dir("search-stale");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Alpha Doc"])
        .output()
        .unwrap();
    assert!(create.status.success());

    // First search builds the index.
    let first = nask()
        .current_dir(&dir)
        .arg("search")
        .arg("alpha")
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "first search: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(String::from_utf8_lossy(&first.stdout).contains("alpha-doc.md"));

    // New doc appears after the index exists — no doctor --fix.
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Beta Doc"])
        .output()
        .unwrap();
    assert!(create.status.success());

    let second = nask()
        .current_dir(&dir)
        .arg("search")
        .arg("beta")
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "second search: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let text = String::from_utf8_lossy(&second.stdout);
    assert!(
        text.contains("beta-doc.md"),
        "new doc must be searchable without doctor --fix: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// search --limit 0
// ---------------------------------------------------------------------------

#[test]
fn search_limit_zero_errors_cleanly_not_panics() {
    let dir = temp_dir("search-limit-zero");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Alpha Doc"])
        .output()
        .unwrap();
    assert!(create.status.success());

    let out = nask()
        .current_dir(&dir)
        .args(["search", "alpha", "--limit", "0"])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "--limit 0 must fail cleanly, not with exit 101"
    );
    assert_ne!(out.status.code(), Some(101), "must not panic");
    assert_eq!(out.status.code(), Some(2), "search errors exit 2");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("limit"),
        "error must mention limit: {stderr}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// init --prefix
// ---------------------------------------------------------------------------

#[test]
fn init_prefix_is_used_for_doc_and_issue_ids() {
    let dir = temp_dir("init-prefix");
    let init = nask()
        .current_dir(&dir)
        .args(["init", "--prefix", "FOO"])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Prefixed Doc"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "doc create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = docs_file(&dir, "prefixed-doc");
    let text = fs::read_to_string(&doc_path).unwrap();
    assert!(
        text.contains("id: \"FOO-"),
        "doc id must use the FOO prefix: {text}"
    );

    let issue = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Prefixed Issue"])
        .output()
        .unwrap();
    assert!(
        issue.status.success(),
        "issue create: {}",
        String::from_utf8_lossy(&issue.stderr)
    );
    let issue_id = String::from_utf8_lossy(&issue.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    assert!(
        issue_id.starts_with("FOO-"),
        "issue id must use the FOO prefix: {issue_id}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Custom types with mandatory fields
// ---------------------------------------------------------------------------

#[test]
fn custom_type_with_mandatory_fields_creates_via_template() {
    let dir = temp_dir("changelog-e2e");
    init_ok(&dir);
    fs::write(
        dir.join(".nask/schema.yaml"),
        "doc_types:\n  changelog:\n    fields:\n      title:\n        kind: mandatory\n      version:\n        kind: mandatory\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join(".nask/templates/docs/changelog")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/changelog/changelog.md"),
        "---\nversion: \"0.0.0\"\n---\n# {{ title }}\n\n## Changelog\n",
    )
    .unwrap();

    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "changelog", "--title", "v1.0.0"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );

    let doc = fs::read_to_string(docs_file(&dir, "v1-0-0")).unwrap();
    assert!(
        doc.contains("version: \"0.0.0\""),
        "template frontmatter must land in doc frontmatter: {doc}"
    );
    assert!(
        !doc.contains("## Changelog\n\n---"),
        "no stray frontmatter in the body: {doc}"
    );

    // The schema gate passes: mandatory `version` is satisfied.
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "validate: {}",
        String::from_utf8_lossy(&validate.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Shell completion
// ---------------------------------------------------------------------------

#[test]
fn completion_generates_nonempty_scripts_for_each_shell() {
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let out = nask().args(["completion", shell]).output().unwrap();
        assert!(
            out.status.success(),
            "completion {shell} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.trim().is_empty(), "completion {shell} was empty");
        assert!(
            text.contains("nask"),
            "completion {shell} must reference nask: {text}"
        );
    }
}

#[test]
fn completion_rejects_unknown_shell() {
    let out = nask().args(["completion", "tcsh"]).output().unwrap();
    assert!(
        !out.status.success(),
        "unknown shell must be rejected: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("tcsh") && err.contains("shell"),
        "error must explain the bad shell: {err}"
    );
}

#[test]
fn completion_help_lists_supported_shells() {
    let out = nask().args(["completion", "--help"]).output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for shell in ["bash", "zsh", "fish", "powershell"] {
        assert!(text.contains(shell), "help must list {shell}: {text}");
    }
}

// ---------------------------------------------------------------------------
// query exit codes
// ---------------------------------------------------------------------------

#[test]
fn search_exit_codes_follow_rg_convention() {
    let dir = temp_dir("query-exit");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Exit Code Doc",
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(b"zebra migrations")?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );

    // 0 = matches found.
    let hit = nask()
        .current_dir(&dir)
        .args(["search", "zebra"])
        .output()
        .unwrap();
    assert_eq!(hit.status.code(), Some(0), "hit must exit 0");

    // 1 = no matches.
    let miss = nask()
        .current_dir(&dir)
        .args(["search", "no-such-term-xyz"])
        .output()
        .unwrap();
    assert_eq!(miss.status.code(), Some(1), "no-match must exit 1");
    assert!(
        String::from_utf8_lossy(&miss.stdout).contains("no matches"),
        "message must be printed without --quiet"
    );

    // --quiet suppresses the message; the exit code still reports.
    let quiet = nask()
        .current_dir(&dir)
        .args(["search", "--quiet", "no-such-term-xyz"])
        .output()
        .unwrap();
    assert_eq!(quiet.status.code(), Some(1), "--quiet keeps exit 1");
    assert_eq!(
        quiet.stdout,
        b"",
        "--quiet must print nothing: {}",
        String::from_utf8_lossy(&quiet.stdout)
    );

    // 2 = error.
    let err = nask()
        .current_dir(&dir)
        .args(["search", "zebra", "--status", "bogus"])
        .output()
        .unwrap();
    assert_eq!(err.status.code(), Some(2), "error must exit 2");

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Structured output --json
// ---------------------------------------------------------------------------

/// Parse a child's stdout as JSON, panicking with context on failure.
fn parse_json(out: &std::process::Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid JSON: {error}\nstdout: {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

/// Create a doc with a body via stdin; asserts success.
fn create_doc_with_body(dir: &std::path::Path, doc_type: &str, title: &str, body: &str) {
    let create = nask()
        .current_dir(dir)
        .args([
            "doc",
            "create",
            "--type",
            doc_type,
            "--title",
            title,
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(body.as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(
        create.status.success(),
        "create {title}: {}",
        String::from_utf8_lossy(&create.stderr)
    );
}

#[test]
fn search_json_output_matches_mcp_field_names() {
    let dir = temp_dir("json-search");
    init_ok(&dir);
    create_doc_with_body(&dir, "adr", "Json Search Doc", "zebra migrations");

    let out = nask()
        .current_dir(&dir)
        .args(["search", "--json", "zebra"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "search --json: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value = parse_json(&out);
    let hits = value
        .get("hits")
        .and_then(serde_json::Value::as_array)
        .unwrap_or_else(|| panic!("hits array expected in {value}"));
    assert_eq!(hits.len(), 1, "{value}");
    // Field names must match the MCP QueryHit structuredContent exactly.
    for field in ["path", "title", "doc_type", "status", "score"] {
        assert!(hits[0].get(field).is_some(), "missing {field} in {hits:?}");
    }
    assert_eq!(hits[0]["title"], "Json Search Doc");
    assert_eq!(hits[0]["doc_type"], "adr");
    assert_eq!(hits[0]["path"], "docs/adr/ADR-0001-json-search-doc.md");

    // No matches: {"hits":[]} and exit 1 (rg-style exit codes still apply).
    let miss = nask()
        .current_dir(&dir)
        .args(["search", "--json", "zzz-nope"])
        .output()
        .unwrap();
    assert_eq!(miss.status.code(), Some(1));
    let miss_value = parse_json(&miss);
    assert_eq!(
        miss_value["hits"].as_array().map(Vec::len),
        Some(0),
        "{miss_value}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_list_and_show_json_match_mcp_field_names() {
    let dir = temp_dir("json-doc");
    init_ok(&dir);
    create_doc_with_body(&dir, "adr", "Json Doc", "hello body");

    let list = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "doc list --json: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let docs = parse_json(&list);
    let arr = docs
        .get("docs")
        .and_then(serde_json::Value::as_array)
        .unwrap_or_else(|| panic!("docs array expected in {docs}"));
    assert_eq!(arr.len(), 1);
    // Field names must match the MCP DocSummary structuredContent exactly.
    for field in ["id", "path", "doc_type", "title", "status"] {
        assert!(arr[0].get(field).is_some(), "missing {field} in {arr:?}");
    }
    assert_eq!(arr[0]["title"], "Json Doc");
    assert_eq!(arr[0]["doc_type"], "adr");

    let show = nask()
        .current_dir(&dir)
        .args(["doc", "show", "ADR-0001-json-doc", "--json"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "doc show --json: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let detail = parse_json(&show);
    // Field names must match the MCP DocDetail structuredContent exactly.
    for field in ["id", "path", "doc_type", "title", "status", "body"] {
        assert!(detail.get(field).is_some(), "missing {field} in {detail}");
    }
    assert!(
        detail["body"]
            .as_str()
            .is_some_and(|body| body.contains("hello body")),
        "body must be included: {detail}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_list_and_show_json_display_h1_title_for_title_less_docs() {
    // The display-title fallback (frontmatter → first H1 → stem) is
    // wired into the plain list table, doc links --json, and MCP
    // doc_links — the JSON list/show surfaces must use it too, so a
    // title-less doc never renders "". The summary/detail title must
    // use the display title; a titled doc is unchanged (the frontmatter
    // title still wins over a different H1).
    let dir = temp_dir("json-titleless");
    init_ok(&dir);
    // Manifest: title optional — a hand-written title-less doc
    // classifies as a nask doc.
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: optional\n",
    )
    .unwrap();
    write_doc(
        &dir,
        "titleless.md",
        "---\nid: NASK-ab1200\ntype: doc\ncreated: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n# Title from body H1 only\n\nSome body.\n",
    );

    // doc list --json: the title-less doc displays its first H1, never "".
    let list = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "doc list --json: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let docs = parse_json(&list);
    let arr = docs
        .get("docs")
        .and_then(serde_json::Value::as_array)
        .unwrap_or_else(|| panic!("docs array expected in {docs}"));
    assert_eq!(arr.len(), 1, "{arr:?}");
    assert_eq!(
        arr[0]["title"], "Title from body H1 only",
        "doc list --json must display the H1-derived title: {arr:?}"
    );

    // doc show --json: same fallback.
    let show = nask()
        .current_dir(&dir)
        .args(["doc", "show", "NASK-ab1200", "--json"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "doc show --json: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let detail = parse_json(&show);
    assert_eq!(
        detail["title"], "Title from body H1 only",
        "doc show --json must display the H1-derived title: {detail}"
    );

    // A titled doc is unchanged: the frontmatter title wins over a
    // different H1 in both surfaces.
    write_doc(
        &dir,
        "titled.md",
        "---\nid: NASK-ab1300\ntype: doc\ntitle: Frontmatter Title\ncreated: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n# H1 That Must Lose\n\nBody.\n",
    );
    let list = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "doc list --json: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let docs = parse_json(&list);
    let arr = docs
        .get("docs")
        .and_then(serde_json::Value::as_array)
        .unwrap_or_else(|| panic!("docs array expected in {docs}"));
    assert_eq!(arr.len(), 2, "{arr:?}");
    let titled = arr
        .iter()
        .find(|doc| doc["id"] == "NASK-ab1300")
        .expect("titled doc listed");
    assert_eq!(
        titled["title"], "Frontmatter Title",
        "frontmatter title still wins: {arr:?}"
    );
    let show = nask()
        .current_dir(&dir)
        .args(["doc", "show", "NASK-ab1300", "--json"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "doc show --json: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let detail = parse_json(&show);
    assert_eq!(
        detail["title"], "Frontmatter Title",
        "doc show --json keeps the frontmatter title: {detail}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_list_create_show_json_match_mcp_field_names() {
    let dir = temp_dir("json-issue");
    init_ok(&dir);
    let id = create_issue(&dir, "Json Issue");

    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Json Issue Two", "--json"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "issue create --json: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let created = parse_json(&create);
    // Field names must match the MCP IssueSummary structuredContent exactly.
    for field in [
        "id",
        "title",
        "status",
        "priority",
        "labels",
        "created_at",
        "updated_at",
    ] {
        assert!(created.get(field).is_some(), "missing {field} in {created}");
    }
    assert_eq!(created["status"], "open");
    assert_eq!(created["labels"].as_array().map(Vec::len), Some(0));

    let list = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "issue list --json: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let issues = parse_json(&list);
    let arr = issues
        .get("issues")
        .and_then(serde_json::Value::as_array)
        .unwrap_or_else(|| panic!("issues array expected in {issues}"));
    assert_eq!(arr.len(), 2, "{arr:?}");
    for field in [
        "id",
        "title",
        "status",
        "priority",
        "labels",
        "created_at",
        "updated_at",
    ] {
        assert!(arr[0].get(field).is_some(), "missing {field} in {arr:?}");
    }

    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id, "--json"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "issue show --json: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let shown = parse_json(&show);
    // IssueSummary fields plus `body` (no MCP counterpart; documented)
    // and `comments` (the threaded section, after `## History`).
    for field in [
        "id",
        "title",
        "status",
        "priority",
        "labels",
        "created_at",
        "updated_at",
        "body",
        "comments",
    ] {
        assert!(shown.get(field).is_some(), "missing {field} in {shown}");
    }
    assert_eq!(shown["id"], id);
    // comments is pinned as an array: empty for a fresh issue, then
    // populated (id + body) after a comment add.
    assert_eq!(
        shown["comments"].as_array().map(Vec::len),
        Some(0),
        "{shown}"
    );
    let add = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "comment",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body",
            "Pinned comment",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "comment add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let shown_after = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id, "--json"])
        .output()
        .unwrap();
    assert!(
        shown_after.status.success(),
        "issue show --json: {}",
        String::from_utf8_lossy(&shown_after.stderr)
    );
    let shown_after_json = parse_json(&shown_after);
    let comments = shown_after_json["comments"]
        .as_array()
        .unwrap_or_else(|| panic!("comments array expected: {shown_after_json}"));
    assert_eq!(comments.len(), 1, "{shown_after_json}");
    assert_eq!(comments[0]["id"], "c1", "{shown_after_json}");
    assert_eq!(comments[0]["body"], "Pinned comment", "{shown_after_json}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_show_prints_issue_markdown() {
    let dir = temp_dir("issue-show");
    init_ok(&dir);
    let id = create_issue(&dir, "Show me");

    let out = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "issue show: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    // A no-body issue shows no empty Description container — the
    // canonical shape carries frontmatter + History.
    assert!(text.contains(&format!("id: \"{id}\"")), "{text}");
    assert!(text.contains("## History"), "{text}");
    assert!(!text.contains("## Description"), "{text}");

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// External editor integration
// ---------------------------------------------------------------------------

/// Write an executable editor script; the script body appends or replaces
/// the file named by its first argument.
fn editor_script(dir: &std::path::Path, name: &str, script: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
    }
    path
}

#[test]
fn issue_edit_applies_editor_changes_and_repairs_hash() {
    let dir = temp_dir("edit-issue");
    init_ok(&dir);
    let id = create_issue_with_body(&dir, "Edit me", "Original issue description.");
    let script = editor_script(
        &dir,
        "editor.sh",
        r###"#!/bin/sh
awk '{
    if ($0 == "## History") {
        print "Edited by the test editor"
        print ""
    }
    print
}' "$1" > "$1.tmp" && mv "$1.tmp" "$1"
"###,
    );

    let out = nask()
        .current_dir(&dir)
        .env("EDITOR", &script)
        .args(["issue", "edit", &id])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "issue edit: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains(&id),
        "edit must name the file: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("Edited by the test editor"), "{file}");
    // The edited file still validates (no stored hash to drift).
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "validate after edit: {}",
        String::from_utf8_lossy(&validate.stdout)
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_edit_is_a_noop_when_editor_does_not_change_the_file() {
    let dir = temp_dir("edit-noop");
    init_ok(&dir);
    let id = create_issue(&dir, "Noop me");
    let path = issue_file(&dir, &id);
    let before = fs::read(&path).unwrap();

    let out = nask()
        .current_dir(&dir)
        .env("EDITOR", "true")
        .args(["issue", "edit", &id])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "noop edit: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("unchanged"),
        "noop must be reported: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let after = fs::read(&path).unwrap();
    assert_eq!(after, before, "noop edit must not rewrite the file");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_edit_without_editor_errors_clearly() {
    let dir = temp_dir("edit-noeditor");
    init_ok(&dir);
    let id = create_issue(&dir, "No editor");

    let out = nask()
        .current_dir(&dir)
        .env_remove("EDITOR")
        .args(["issue", "edit", &id])
        .output()
        .unwrap();
    assert!(!out.status.success(), "missing EDITOR must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("EDITOR"), "stderr must mention EDITOR: {err}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_edit_updates_auto_fields_and_revalidates() {
    let dir = temp_dir("edit-doc");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Edit Doc"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = docs_file(&dir, "edit-doc");

    let script = editor_script(
        &dir,
        "doc-editor.sh",
        "#!/bin/sh\nprintf '\\n\\nMore words here\\n' >> \"$1\"\n",
    );
    let out = nask()
        .current_dir(&dir)
        .env("EDITOR", &script)
        .args(["doc", "edit", "edit-doc"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc edit: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let after = fs::read_to_string(&doc_path).unwrap();
    assert!(after.contains("More words here"), "{after}");
    // The edit landed through the canonical write path (updated set);
    // the obsolete derived keys (content_hash/word_count) are stripped.
    assert!(
        !frontmatter_updated(&after).is_empty(),
        "updated must be refreshed on a real edit"
    );
    assert!(!after.contains("content_hash"), "{after}");
    assert!(!after.contains("word_count"), "{after}");
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "validate after edit: {}",
        String::from_utf8_lossy(&validate.stdout)
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_edit_rejects_changes_that_break_parse_or_schema() {
    let dir = temp_dir("edit-broken");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Fragile"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = docs_file(&dir, "fragile");
    // The editor clobbers the file with text that violates the schema
    // (no frontmatter → no title).
    let script = editor_script(
        &dir,
        "clobber.sh",
        "#!/bin/sh\nprintf 'no frontmatter here\\n' > \"$1\"\n",
    );

    let out = nask()
        .current_dir(&dir)
        .env("EDITOR", &script)
        .args(["doc", "edit", "fragile"])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "broken edit must fail: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("fragile"), "error must name the file: {err}");
    // The broken content stays on disk (the tool does not roll back).
    assert!(
        fs::read_to_string(&doc_path)
            .unwrap()
            .contains("no frontmatter"),
        "the editor's change must remain for the user to fix"
    );

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// NASK_VAULT env override
// ---------------------------------------------------------------------------

#[test]
fn init_with_a_set_but_invalid_nask_vault_fails_loudly() {
    // `init` honours the pinned-vault contract: a set-but-invalid
    // NASK_VAULT is a loud failure, never a silent fallback that
    // initialises the cwd (the `EnvVaultNotFound` path every other
    // vault-requiring command already follows).
    let dir = temp_dir_docs_walk("init-env-vault");
    fs::create_dir_all(&dir).unwrap();
    // A pinned path unrelated to the cwd (a sibling, not the cwd or below
    // it): initialising the cwd cannot satisfy the pin.
    let missing = nask_core::test_support::scratch_path(format!(
        "nask-cli-init-env-missing-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&missing);

    let out = nask()
        .current_dir(&dir)
        .env("NASK_VAULT", &missing)
        .args(["init", "--prefix", "PROBE"])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "a set-but-invalid NASK_VAULT must fail: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        all.contains("NASK_VAULT"),
        "the error names the env var: {all}"
    );
    assert!(
        !dir.join(".nask").exists(),
        "init must not create a vault in the cwd"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_with_a_pinned_broken_vault_refuses_instead_of_initialising_the_cwd() {
    // A pin that resolves to a vault whose configuration is fatal is a
    // found-but-invalid vault, not "no vault here": init must report the
    // configuration error and refuse, never create a second skeleton in
    // the cwd while the pin names a vault that does not open.
    let dir = temp_dir_docs_walk("init-pin-broken");
    fs::create_dir_all(&dir).unwrap();
    let broken = nask_core::test_support::scratch_path(format!(
        "nask-cli-init-pin-broken-vault-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&broken);
    fs::create_dir_all(broken.join(".nask")).unwrap();
    fs::write(
        broken.join(".nask").join("nask.yaml"),
        "version: \"1\"\nprefix: BROKEN\nmanaged_paths:\n  ./README.md: raw\n",
    )
    .unwrap();

    let out = nask()
        .current_dir(&dir)
        .env("NASK_VAULT", &broken)
        .args(["init", "--prefix", "PROBE"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success(),
        "a pinned vault with a fatal config must stop init: {all}"
    );
    assert!(
        all.contains("config error") && all.contains("managed_paths"),
        "init reports the pinned vault's config error: {all}"
    );
    assert!(
        !dir.join(".nask").exists(),
        "init must not create a second vault in the cwd"
    );

    fs::remove_dir_all(&dir).ok();
    fs::remove_dir_all(&broken).ok();
}

#[cfg(unix)]
#[test]
fn init_accepts_a_symlink_pin_resolving_to_the_cwd() {
    // The pinned-vault guard compares canonical containment, not lexical
    // spelling: a pin spelled through a symlink that resolves to the cwd
    // names the vault init here creates, so init falls through instead of
    // refusing. Discovery resolves the same pin once the vault exists.
    let real = temp_dir_docs_walk("init-pin-symlink");
    let sub = real.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let link = nask_core::test_support::scratch_path(format!(
        "nask-cli-init-pin-link-{}",
        std::process::id()
    ));
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let pinned = link.join("sub");

    let out = nask()
        .current_dir(&sub)
        .env("NASK_VAULT", &pinned)
        .args(["init", "--prefix", "PROBE"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "a symlink pin naming the cwd must init: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(sub.join(".nask").exists(), "init created the cwd vault");

    // The pin now resolves: discovery from it lands on the created vault.
    let out = nask()
        .current_dir(&sub)
        .env("NASK_VAULT", &pinned)
        .args(["vault", "info"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "the symlink pin must resolve after init: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    fs::remove_file(&link).ok();
    fs::remove_dir_all(&real).ok();
}

#[test]
fn init_with_a_dotdot_pin_resolving_outside_the_cwd_stays_fatal() {
    // The containment check decides by canonical form: `<sub>/../outside`
    // starts with `<sub>` lexically, but resolves beside it — initialising
    // the cwd leaves the pin naming no vault, so the guard must refuse
    // and leave the cwd untouched.
    let real = temp_dir_docs_walk("init-pin-dotdot-escape");
    let sub = real.join("sub");
    let outside = real.join("outside");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let escaped = sub.join("..").join("outside");

    let out = nask()
        .current_dir(&sub)
        .env("NASK_VAULT", &escaped)
        .args(["init", "--prefix", "PROBE"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success(),
        "a `..` escape must stay fatal: {all}"
    );
    assert!(
        all.contains("NASK_VAULT"),
        "the error names the env var: {all}"
    );
    assert!(
        !sub.join(".nask").exists(),
        "the refused pin must not initialise the cwd"
    );

    fs::remove_dir_all(&real).ok();
}

#[test]
fn nask_vault_env_overrides_cwd_discovery() {
    // Both scratch dirs use the escape hatch: this is a discovery-walk
    // test — every subprocess either pins NASK_VAULT explicitly or
    // removes it, so the cwd walk must be what decides.
    let vault_dir = temp_dir_docs_walk("env-vault");
    init_ok(&vault_dir);
    let other = temp_dir_docs_walk("env-other");
    fs::create_dir_all(&other).unwrap();

    // Running from a directory with no vault, NASK_VAULT pins the vault.
    let out = nask()
        .current_dir(&other)
        .env("NASK_VAULT", &vault_dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(&vault_dir.display().to_string()),
        "doctor must report the NASK_VAULT vault: {text}"
    );

    // Without the env var the same directory has no vault.
    let out = nask()
        .current_dir(&other)
        .env_remove("NASK_VAULT")
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "no vault outside NASK_VAULT");

    // A set-but-invalid NASK_VAULT is a loud error, not a silent fallback.
    let out = nask()
        .current_dir(&other)
        .env("NASK_VAULT", other.join("does-not-exist"))
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        all.contains("NASK_VAULT"),
        "error must mention the env var: {all}"
    );

    fs::remove_dir_all(&vault_dir).ok();
    fs::remove_dir_all(&other).ok();
}

// ---------------------------------------------------------------------------
// issue list --limit
// ---------------------------------------------------------------------------

#[test]
fn issue_list_limit_caps_returned_rows() {
    let dir = temp_dir("list-limit");
    init_ok(&dir);
    for title in ["One", "Two", "Three"] {
        create_issue(&dir, title);
    }

    let capped = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--limit", "2"])
        .output()
        .unwrap();
    assert!(
        capped.status.success(),
        "list --limit: {}",
        String::from_utf8_lossy(&capped.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&capped.stdout).lines().count(),
        2,
        "limit 2 must return 2 rows"
    );

    let zero = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--limit", "0"])
        .output()
        .unwrap();
    assert!(!zero.status.success(), "--limit 0 must fail cleanly");
    let err = String::from_utf8_lossy(&zero.stderr);
    assert!(err.contains("limit"), "error must mention limit: {err}");

    let all = nask()
        .current_dir(&dir)
        .args(["issue", "list"])
        .output()
        .unwrap();
    assert!(all.status.success());
    assert_eq!(
        String::from_utf8_lossy(&all.stdout).lines().count(),
        3,
        "no --limit lists everything"
    );

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// issue list filters and sorting
// ---------------------------------------------------------------------------

#[test]
fn issue_list_filters_by_label_and_status() {
    let dir = temp_dir("list-filters");
    init_ok(&dir);
    let ui_id = create_issue(&dir, "UI bug");
    let add_ui = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &ui_id,
            "--expect-version",
            &cli_issue_version(&dir, &ui_id),
            "--label",
            "ui",
            "--label",
            "bug",
        ])
        .output()
        .unwrap();
    assert!(add_ui.status.success());
    let core_id = create_issue(&dir, "Core bug");
    let add_core = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &core_id,
            "--expect-version",
            &cli_issue_version(&dir, &core_id),
            "--label",
            "bug",
        ])
        .output()
        .unwrap();
    assert!(add_core.status.success());
    create_issue(&dir, "Docs doc"); // no labels

    let ui = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--label", "ui"])
        .output()
        .unwrap();
    assert!(ui.status.success());
    let ui_out = String::from_utf8_lossy(&ui.stdout);
    assert!(ui_out.contains("UI bug"), "{ui_out}");
    assert!(!ui_out.contains("Core bug"), "{ui_out}");
    assert!(!ui_out.contains("Docs doc"), "{ui_out}");

    // Repeated --label matches ANY label.
    let any = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--label", "ui", "--label", "nope"])
        .output()
        .unwrap();
    let any_out = String::from_utf8_lossy(&any.stdout);
    assert!(any_out.contains("UI bug"), "{any_out}");
    assert!(!any_out.contains("Docs doc"), "{any_out}");

    // Combined with --status.
    let progress = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &ui_id,
            "--expect-version",
            &cli_issue_version(&dir, &ui_id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(progress.status.success());
    let combo = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--label", "bug", "--status", "in_progress"])
        .output()
        .unwrap();
    let combo_out = String::from_utf8_lossy(&combo.stdout);
    assert!(combo_out.contains("UI bug"), "{combo_out}");
    assert!(!combo_out.contains("Core bug"), "{combo_out}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_list_sorts_by_column_and_reverse() {
    let dir = temp_dir("list-sort");
    init_ok(&dir);
    // Hand-written issues with deterministic timestamps and priorities so
    // the sort orders are exact (created_at has second precision).
    write_issue(
        &dir,
        "NASK-aaaa.md",
        "---\nid: NASK-aaaa\ntitle: Alpha\ntype: task\nstatus: open\npriority: High\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n## Description\n\nAlpha body\n\n## History\n",
    );
    write_issue(
        &dir,
        "NASK-zzzz.md",
        "---\nid: NASK-zzzz\ntitle: Zulu\ntype: task\nstatus: closed\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-02T00:00:00Z\nupdated_at: 2026-08-03T00:00:00Z\n---\n## Description\n\nZulu body\n\n## History\n",
    );
    let first_before_second = |out: &[u8], first: &str, second: &str| {
        let text = String::from_utf8_lossy(out);
        text.find(first).expect(first) < text.find(second).expect(second)
    };

    // Default sort: severity — undeclared in this vault, so every issue
    // is unassigned and the priority tiebreak decides: Alpha (High)
    // before Zulu (unassigned).
    let def = nask()
        .current_dir(&dir)
        .args(["issue", "list"])
        .output()
        .unwrap();
    assert!(
        first_before_second(&def.stdout, "Alpha", "Zulu"),
        "default priority sort: {}",
        String::from_utf8_lossy(&def.stdout)
    );

    // --sort priority --reverse: lowest first → Zulu before Alpha.
    let pr = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--sort", "priority", "--reverse"])
        .output()
        .unwrap();
    assert!(
        first_before_second(&pr.stdout, "Zulu", "Alpha"),
        "priority reverse: {}",
        String::from_utf8_lossy(&pr.stdout)
    );

    // --sort id: alphabetical → Alpha before Zulu.
    let by_id = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--sort", "id"])
        .output()
        .unwrap();
    assert!(first_before_second(&by_id.stdout, "Alpha", "Zulu"));

    // --sort created --reverse: newest created first → Zulu before Alpha.
    let cr = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--sort", "created", "--reverse"])
        .output()
        .unwrap();
    assert!(
        first_before_second(&cr.stdout, "Zulu", "Alpha"),
        "created reverse: {}",
        String::from_utf8_lossy(&cr.stdout)
    );

    // --sort status: alphabetical → closed (Zulu) before open (Alpha).
    let st = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--sort", "status"])
        .output()
        .unwrap();
    assert!(
        first_before_second(&st.stdout, "Zulu", "Alpha"),
        "status sort: {}",
        String::from_utf8_lossy(&st.stdout)
    );

    // --sort updated --reverse: newest updated first → Zulu (08-03).
    let up = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--sort", "updated", "--reverse"])
        .output()
        .unwrap();
    assert!(
        first_before_second(&up.stdout, "Zulu", "Alpha"),
        "updated reverse: {}",
        String::from_utf8_lossy(&up.stdout)
    );

    // Unknown sort column → clean error naming the column.
    let bogus = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--sort", "bogus"])
        .output()
        .unwrap();
    assert!(!bogus.status.success(), "bogus sort must fail");
    let err = String::from_utf8_lossy(&bogus.stderr);
    assert!(err.contains("bogus") && err.contains("sort"), "{err}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn declared_severity_is_filterable_sortable_and_rebuilds_cleanly() {
    // The declared-field end-to-end proof on a fixture vault: the DSL
    // filter, the explicit sort, the default sort, and a clean forced
    // rebuild. Both classification fields are declared: `severity` and
    // `priority` (the core-fixed named set restated in the vault).
    let dir = temp_dir("declared-severity");
    init_ok(&dir);
    let nask_yaml = dir.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&nask_yaml).unwrap();
    config.push_str(
        "issue_fields:\n  severity:\n    kind: optional\n    enum_values: [Blocker, Critical, Major, Minor, SeverityUnassigned]\n  priority:\n    kind: optional\n    enum_values: [High, Medium, Low, PriorityUnassigned]\n",
    );
    fs::write(&nask_yaml, config).unwrap();

    let issue = |id: &str, title: &str, priority: &str, severity: &str| {
        format!(
            "---\nid: {id}\ntitle: {title}\ntype: bug\nstatus: open\npriority: {priority}\n{severity}labels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n## Description\n\n{title} body\n\n## History\n"
        )
    };
    write_issue(
        &dir,
        "NASK-aaaa.md",
        &issue(
            "NASK-aaaa",
            "Blocker bug",
            "PriorityUnassigned",
            "severity: Blocker\n",
        ),
    );
    write_issue(
        &dir,
        "NASK-bbbb.md",
        &issue("NASK-bbbb", "Major bug high", "High", "severity: Major\n"),
    );
    write_issue(
        &dir,
        "NASK-cccc.md",
        &issue("NASK-cccc", "Major bug low", "Low", "severity: Major\n"),
    );
    write_issue(
        &dir,
        "NASK-dddd.md",
        &issue("NASK-dddd", "Unassigned bug", "High", ""),
    );

    // The DSL filter returns exactly the declared-value set.
    let query = nask()
        .current_dir(&dir)
        .args(["issue", "query", "severity:Major", "--json"])
        .output()
        .unwrap();
    assert!(
        query.status.success(),
        "severity:Major query: {}",
        String::from_utf8_lossy(&query.stderr)
    );
    let hits: serde_json::Value = serde_json::from_slice(&query.stdout).unwrap();
    let mut paths: Vec<&str> = hits["hits"]
        .as_array()
        .expect("hits array")
        .iter()
        .map(|hit| hit["path"].as_str().expect("hit path"))
        .collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        ["issues/NASK-bbbb.md", "issues/NASK-cccc.md"],
        "{hits}"
    );

    // An out-of-set value is a loud error naming the declared set.
    let bogus = nask()
        .current_dir(&dir)
        .args(["issue", "query", "severity:Catastrophic"])
        .output()
        .unwrap();
    assert!(!bogus.status.success(), "an out-of-set value must fail");
    let err = String::from_utf8_lossy(&bogus.stderr);
    assert!(
        err.contains("Blocker") && err.contains("Catastrophic"),
        "{err}"
    );

    // The declared `priority` filters by its named value (the rank the
    // declaration assigns, not a stored number).
    let priority_query = nask()
        .current_dir(&dir)
        .args(["issue", "query", "priority:High", "--json"])
        .output()
        .unwrap();
    assert!(
        priority_query.status.success(),
        "priority:High query: {}",
        String::from_utf8_lossy(&priority_query.stderr)
    );
    let priority_hits: serde_json::Value = serde_json::from_slice(&priority_query.stdout).unwrap();
    let mut priority_paths: Vec<&str> = priority_hits["hits"]
        .as_array()
        .expect("hits array")
        .iter()
        .map(|hit| hit["path"].as_str().expect("hit path"))
        .collect();
    priority_paths.sort_unstable();
    assert_eq!(
        priority_paths,
        ["issues/NASK-bbbb.md", "issues/NASK-dddd.md"],
        "{priority_hits}"
    );

    // `--sort severity` orders impact-descending, tie-breaking on
    // priority: Blocker, then Major (High before Low), then the
    // unassigned issue. The observed order is derived from the output
    // text — each id's index position, sorted — so a wrong order fails
    // instead of echoing the candidate array back. (The id, not the
    // title: a title word can collide with the printed priority value.)
    let ordered = |args: &[&str]| -> Vec<&'static str> {
        let out = nask().current_dir(&dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        let mut positions: Vec<(usize, &'static str)> =
            ["NASK-aaaa", "NASK-bbbb", "NASK-cccc", "NASK-dddd"]
                .into_iter()
                .map(|id| {
                    (
                        text.find(id)
                            .unwrap_or_else(|| panic!("{id} missing from output: {text}")),
                        id,
                    )
                })
                .collect();
        positions.sort_unstable_by_key(|(position, _)| *position);
        positions.into_iter().map(|(_, id)| id).collect()
    };
    let by_severity = ordered(&["issue", "list", "--sort", "severity"]);
    assert_eq!(
        by_severity,
        ["NASK-aaaa", "NASK-bbbb", "NASK-cccc", "NASK-dddd"]
    );
    // The default sort is the same severity-descending order.
    let default_order = ordered(&["issue", "list"]);
    assert_eq!(default_order, by_severity);

    // A forced rebuild is clean and reports no staleness.
    let rebuild = nask()
        .current_dir(&dir)
        .args(["vault", "index", "rebuild"])
        .output()
        .unwrap();
    assert!(
        rebuild.status.success(),
        "rebuild: {}",
        String::from_utf8_lossy(&rebuild.stderr)
    );
    let rebuild_err = String::from_utf8_lossy(&rebuild.stderr);
    assert!(!rebuild_err.contains("stale"), "{rebuild_err}");

    // After the rebuild the filter still returns the same set.
    let after = nask()
        .current_dir(&dir)
        .args(["issue", "query", "severity:Major", "--json"])
        .output()
        .unwrap();
    assert!(after.status.success());
    let after_hits: serde_json::Value = serde_json::from_slice(&after.stdout).unwrap();
    assert_eq!(
        after_hits["hits"].as_array().unwrap().len(),
        2,
        "{after_hits}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn declared_issue_field_name_colliding_with_a_builtin_dsl_token_is_rejected_loudly() {
    // `compile_field` resolves a declared enum field before every
    // built-in field family, so declaring a name the query DSL already
    // owns would silently repurpose the operator (`links:` would
    // rank-match the declared set instead of matching wikilink targets).
    // Every built-in DSL token name — canonical spelling and documented
    // alias spelling alike — is therefore not overridable: the vault
    // fails loudly at parse. The control is a non-colliding name.
    let dir = temp_dir("dsl-token-collision");
    init_ok(&dir);
    let nask_yaml = dir.join(".nask/nask.yaml");
    let header = fs::read_to_string(&nask_yaml).unwrap();

    fs::write(
        &nask_yaml,
        format!(
            "{header}issue_fields:\n  severity:\n    kind: optional\n    enum_values: [Blocker, Major]\n"
        ),
    )
    .unwrap();
    let control = nask()
        .current_dir(&dir)
        .args(["issue", "list"])
        .output()
        .unwrap();
    assert!(
        control.status.success(),
        "a non-colliding declared name must still parse: {}",
        String::from_utf8_lossy(&control.stderr)
    );

    // Canonical spellings and their documented alias spellings
    // (`query-dsl.md`'s field table) fence the same operator families.
    for name in [
        "tags",
        "path",
        "heading",
        "section",
        "links",
        "code",
        "codeblock",
        "doc_type",
        "tag",
        "label",
        "file",
        "link",
        "lang",
        "language",
        "content",
    ] {
        fs::write(
            &nask_yaml,
            format!(
                "{header}issue_fields:\n  {name}:\n    kind: optional\n    enum_values: [alpha, beta]\n"
            ),
        )
        .unwrap();
        let out = nask()
            .current_dir(&dir)
            .args(["issue", "list"])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "declaring `{name}` must fail with the config-error exit code: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains(&format!("issue_fields: {name} is not overridable"))
                && err.contains("the built-in query DSL owns this field name"),
            "the error must name `{name}` and the DSL rejection class: {err}"
        );
    }

    // Names the frozen core owns keep the frozen-core rejection, which
    // fires first — the two classes must not blur. `labels` also spells
    // a DSL alias and `body` a DSL canonical name; both stay core
    // rejections.
    for name in ["labels", "body"] {
        fs::write(
            &nask_yaml,
            format!(
                "{header}issue_fields:\n  {name}:\n    kind: optional\n    enum_values: [alpha, beta]\n"
            ),
        )
        .unwrap();
        let out = nask()
            .current_dir(&dir)
            .args(["issue", "list"])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "declaring `{name}` must fail with the config-error exit code: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains(&format!("issue_fields: {name} is not overridable"))
                && err.contains("the tracker owns the fixed issue core"),
            "`{name}` must be rejected as frozen core, not as a DSL token: {err}"
        );
    }

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_same_title_burst_across_processes_succeeds() {
    let dir = temp_dir("issue-burst-processes");
    init_ok(&dir);
    let mut ids = std::collections::HashSet::new();
    for _ in 0..40 {
        let out = nask()
            .current_dir(&dir)
            .args(["issue", "create", "--title", "Process burst"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "same-title process burst create failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let id = String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_string();
        assert!(
            ids.insert(id.clone()),
            "duplicate id from process burst: {id}"
        );
    }
    assert_eq!(ids.len(), 40);
    for id in ids {
        let out = nask()
            .current_dir(&dir)
            .args(["issue", "show", &id])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "created issue {id} must remain readable: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Subtask checklists
// ---------------------------------------------------------------------------

/// Create an issue with a body file in `dir`, returning its id.
fn create_issue_with_body(dir: &std::path::Path, title: &str, body: &str) -> String {
    let body_path = dir.join(format!("{}.body.md", title.replace(' ', "-")));
    fs::write(&body_path, body).unwrap();
    let create = nask()
        .current_dir(dir)
        .args(["issue", "create", "--title", title, "--body-file"])
        .arg(&body_path)
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

#[test]
fn issue_subtask_commands_parse_help() {
    let out = nask()
        .args(["issue", "subtask", "--help"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "issue subtask --help: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("list") && text.contains("set"), "{text}");

    for sub in ["list", "set"] {
        let out = nask()
            .args(["issue", "subtask", sub, "--help"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "issue subtask {sub} --help: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let set_help = nask()
        .args(["issue", "subtask", "set", "--help"])
        .output()
        .unwrap();
    let set_text = String::from_utf8_lossy(&set_help.stdout);
    assert!(
        set_text.contains("--done") && set_text.contains("--undone"),
        "{set_text}"
    );
    assert!(set_text.contains("--reason"), "{set_text}");
    // --done is the default: documented.
    assert!(set_text.contains("default"), "{set_text}");
}

#[test]
fn issue_subtask_set_list_round_trip_with_history() {
    let dir = temp_dir("subtask-roundtrip");
    init_ok(&dir);
    let id = create_issue(&dir, "Checklist me");

    // First set creates the `## Subtasks` section (empty-text item).
    let set = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--done",
            "--reason",
            "done as part of X",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "set: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    assert!(
        String::from_utf8_lossy(&set.stdout).contains("subtask 1 done"),
        "set output: {}",
        String::from_utf8_lossy(&set.stdout)
    );

    let list = nask()
        .current_dir(&dir)
        .args(["issue", "subtask", "list", &id])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "list: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let list_text = String::from_utf8_lossy(&list.stdout);
    assert!(list_text.contains("[x]"), "list shows checked: {list_text}");
    assert!(list_text.contains('1'), "list shows the index: {list_text}");

    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("## Subtasks"), "section created: {file}");
    assert!(file.contains("- [x]"), "item checked: {file}");
    assert!(file.contains("subtask 1 done"), "history entry: {file}");

    // Undo: un-check records an `undone` history entry.
    let undo = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--undone",
        ])
        .output()
        .unwrap();
    assert!(
        undo.status.success(),
        "undo: {}",
        String::from_utf8_lossy(&undo.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("- [ ]"), "item unchecked: {file}");
    assert!(file.contains("subtask 1 undone"), "undo history: {file}");

    // Out-of-range index errors cleanly with the count.
    let bogus = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "5",
            "--done",
        ])
        .output()
        .unwrap();
    assert!(!bogus.status.success(), "index 5 of 1 must fail");
    let err = String::from_utf8_lossy(&bogus.stderr);
    assert!(
        err.contains("out of range") && err.contains("1 subtask"),
        "stderr: {err}"
    );

    // --done and --undone together are rejected.
    let both = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--done",
            "--undone",
        ])
        .output()
        .unwrap();
    assert!(!both.status.success(), "both flags must fail");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_subtask_set_echoes_matched_text_and_list_shows_items() {
    let dir = temp_dir("subtask-text");
    init_ok(&dir);
    let id = create_issue_with_body(
        &dir,
        "Text echo",
        "## Subtasks\n\n- [ ] Fix the bug\n- [x] Ship it\n- [ ] Write docs\n",
    );

    let set = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--done",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "set: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    let out = String::from_utf8_lossy(&set.stdout);
    assert!(
        out.contains("Fix the bug"),
        "matched-text echo must name the item: {out}"
    );

    let list = nask()
        .current_dir(&dir)
        .args(["issue", "subtask", "list", &id])
        .output()
        .unwrap();
    assert!(list.status.success());
    let text = String::from_utf8_lossy(&list.stdout);
    assert!(text.contains("[x] Fix the bug"), "{text}");
    assert!(text.contains("[x] Ship it"), "{text}");
    assert!(text.contains("[ ] Write docs"), "{text}");

    // A no-op set (already done) is a no-op: no extra history entry.
    let before = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    let again = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--done",
        ])
        .output()
        .unwrap();
    assert!(again.status.success());
    let after = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert_eq!(before, after, "no-op set must not touch the file");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_subtask_set_rejects_empty_reason() {
    let dir = temp_dir("subtask-reason");
    init_ok(&dir);
    let id = create_issue(&dir, "Reason me");
    let set = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--done",
            "--reason",
            "  ",
        ])
        .output()
        .unwrap();
    assert!(!set.status.success(), "empty reason must fail");
    let err = String::from_utf8_lossy(&set.stderr);
    assert!(err.contains("reason must not be empty"), "stderr: {err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_subtask_list_without_section_is_clean() {
    let dir = temp_dir("subtask-nosection");
    init_ok(&dir);
    let id = create_issue(&dir, "No checklist");
    let list = nask()
        .current_dir(&dir)
        .args(["issue", "subtask", "list", &id])
        .output()
        .unwrap();
    assert!(list.status.success(), "list without section exits 0");
    let out = String::from_utf8_lossy(&list.stdout);
    assert!(
        out.contains("no subtasks") || out.contains("no ## Subtasks"),
        "{out}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_subtask_ops_work_after_status_move() {
    let dir = temp_dir("subtask-move");
    init_ok(&dir);
    let id = create_issue_with_body(&dir, "Moving", "## Subtasks\n\n- [ ] a\n- [ ] b\n");

    // Move the issue to in_progress (file moves to issues/in_progress/).
    let move_step = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        move_step.status.success(),
        "move: {}",
        String::from_utf8_lossy(&move_step.stderr)
    );
    assert!(
        issue_file(&dir, &id)
            .to_string_lossy()
            .contains("in_progress"),
        "issue must live in in_progress/"
    );

    // Subtask ops resolve regardless of the containing status subdir.
    let set = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--done",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "set after move: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("- [x] a"), "checked in place: {file}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_close_requires_force_with_unchecked_subtasks() {
    let dir = temp_dir("subtask-close");
    init_fsm_ok(&dir);
    let id = create_issue_with_body(
        &dir,
        "Close blocked",
        "## Subtasks\n\n- [ ] open item\n- [x] done item\n",
    );

    // Walk the FSM pipeline to integrate, the gated close exit.
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &cli_issue_version(&dir, &id),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(
            step.status.success(),
            "{status}: {}",
            String::from_utf8_lossy(&step.stderr)
        );
    }

    // Closing with an unchecked subtask errors cleanly...
    let blocked = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "Shipped anyway",
        ])
        .output()
        .unwrap();
    assert!(!blocked.status.success(), "close must be blocked");
    let err = String::from_utf8_lossy(&blocked.stderr);
    assert!(
        err.contains("1 subtask(s) unchecked") && err.contains("--force"),
        "stderr: {err}"
    );
    assert!(
        issue_file(&dir, &id).is_file(),
        "issue must not be closed (file should still exist)"
    );
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("## Subtasks"), "subtasks preserved: {file}");

    // ...and --force closes anyway (no auto-close, no silent close).
    let forced = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "Shipped anyway",
            "--force",
        ])
        .output()
        .unwrap();
    assert!(
        forced.status.success(),
        "force close: {}",
        String::from_utf8_lossy(&forced.stderr)
    );
    // The --force close archives the issue: no markdown file, one record
    // in the append log.
    assert!(
        !issue_file(&dir, &id).exists(),
        "closed issue must not stay markdown"
    );
    let archive = dir.join("issues/.archive/closed.jsonl");
    assert!(archive.is_file(), "issue must be archived with --force");
    let archive_text = fs::read_to_string(&archive).unwrap();
    let line = archive_text
        .lines()
        .find(|l| l.contains(&id))
        .expect("archive line for the forced close");
    assert!(line.contains("Shipped anyway"), "record: {line}");
    assert!(line.contains("\"status\":\"closed\""), "record: {line}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_show_and_list_show_subtask_rollup() {
    let dir = temp_dir("subtask-rollup");
    init_ok(&dir);
    let id = create_issue_with_body(&dir, "Rollup", "## Subtasks\n\n- [x] a\n- [ ] b\n- [x] c\n");
    create_issue(&dir, "Plain issue");

    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id])
        .output()
        .unwrap();
    assert!(show.status.success());
    let show_text = String::from_utf8_lossy(&show.stdout);
    assert!(
        show_text.contains("2/3 subtasks"),
        "show rollup: {show_text}"
    );

    let list = nask()
        .current_dir(&dir)
        .args(["issue", "list"])
        .output()
        .unwrap();
    assert!(list.status.success());
    let list_text = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_text.contains("2/3 subtasks"),
        "list rollup: {list_text}"
    );
    // Issues without a checklist get no rollup suffix.
    assert!(
        list_text
            .lines()
            .any(|l| l.contains("Plain issue") && !l.contains("subtask")),
        "{list_text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_flags_closed_issue_with_unchecked_subtasks_and_fix_reports() {
    let dir = temp_dir("subtask-doctor");
    init_fsm_ok(&dir);
    let id = create_issue_with_body(&dir, "Dr doctored", "## Subtasks\n\n- [ ] a\n");
    // Walk the FSM pipeline to integrate, then close with --force (the
    // unchecked item blocks the plain close).
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &cli_issue_version(&dir, &id),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(
            step.status.success(),
            "{status}: {}",
            String::from_utf8_lossy(&step.stderr)
        );
    }
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "done",
            "--force",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "force close: {}",
        String::from_utf8_lossy(&close.stderr)
    );
    assert!(
        close.status.success(),
        "force close: {}",
        String::from_utf8_lossy(&close.stderr)
    );
    // The closed issue is archived with the unchecked subtask in its
    // record.
    let archive = dir.join("issues/.archive/closed.jsonl");
    assert!(archive.is_file(), "closed issue must be archived");
    assert!(!issue_file(&dir, &id).exists());
    let archive_text = fs::read_to_string(&archive).unwrap();
    let line = archive_text
        .lines()
        .find(|l| l.contains(&id))
        .expect("archive line for the closed issue");
    assert!(
        line.contains("- [ ] a"),
        "record keeps the unchecked subtask: {line}"
    );

    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(!doctor.status.success(), "doctor must flag the invariant");
    let out = format!(
        "{}{}",
        String::from_utf8_lossy(&doctor.stdout),
        String::from_utf8_lossy(&doctor.stderr)
    );
    assert!(out.contains("[SUBTASKS]"), "flagged: {out}");
    assert!(out.contains("unchecked"), "{out}");

    // --fix reports but does NOT auto-close (no repair of the invariant).
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let fix_out = format!(
        "{}{}",
        String::from_utf8_lossy(&fix.stdout),
        String::from_utf8_lossy(&fix.stderr)
    );
    assert!(
        fix_out.contains("[SUBTASKS]"),
        "fix still reports: {fix_out}"
    );
    let after_text = fs::read_to_string(&archive).unwrap();
    let after_line = after_text
        .lines()
        .find(|l| l.contains(&id))
        .expect("archive line after fix");
    assert!(
        after_line.contains("- [ ] a"),
        "doctor --fix must not auto-close or rewrite: {after_line}"
    );
    assert!(
        !fix.status.success(),
        "fix leaves the invariant flagged (exit 1)"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_subtask_round_trip_stays_valid() {
    let dir = temp_dir("subtask-hash");
    init_ok(&dir);
    let id = create_issue_with_body(&dir, "Hash me", "## Subtasks\n\n- [ ] a\n- [ ] b\n");
    let set = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--done",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "set: {}",
        String::from_utf8_lossy(&set.stderr)
    );

    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "validate after subtask op: {}",
        String::from_utf8_lossy(&validate.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Issue types + hierarchy
// ---------------------------------------------------------------------------

#[test]
fn init_writes_the_builtin_default_types_and_schema_marks_type_mandatory() {
    let dir = temp_dir("init-types");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    let yaml = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    // Minimal init writes only version + prefix (no types: block — the
    // default type map is the built-in default, compiled into the binary).
    assert!(yaml.contains("version: \"1\""), "missing version in {yaml}");
    assert!(yaml.contains("prefix: NASK"), "missing prefix in {yaml}");
    // No archive block — defaults are compiled in.
    assert!(
        !yaml.contains("archive:"),
        "archive block must not be in minimal init"
    );
    // schema.yaml is never written — schema stays built-in-only.
    let schema_path = dir.join(".nask/schema.yaml");
    assert!(!schema_path.exists(), "schema.yaml must not be written");
    // But the built-in schema works: `nask doc create --type adr` succeeds
    // and the mandatory `status` field is enforced by validation.
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "adr", "--title", "Test ADR"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create adr: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    // Write a broken adr without status and validate it's caught.
    fs::write(
        docs_file(&dir, "broken-adr"),
        "---\ntype: adr\ntitle: Broken\n---\n\nbody\n",
    )
    .unwrap();
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(
        !validate.status.success(),
        "validate should fail for broken adr"
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&validate.stdout),
        String::from_utf8_lossy(&validate.stderr)
    );
    assert!(all.contains("status"), "missing field name in: {all}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_has_no_preset_surface_and_the_default_map_has_the_epic_rollup() {
    // `--hierarchy` and the bundled GitHub/Jira presets are gone; the
    // binary's default type map is task/bug/feature/sub-issue + the epic
    // rollup.
    let help = nask().args(["init", "--help"]).output().unwrap();
    assert!(help.status.success());
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(
        !text.contains("--hierarchy"),
        "init help must not carry --hierarchy: {text}"
    );
    assert!(
        !text.to_lowercase().contains("github") && !text.to_lowercase().contains("jira"),
        "init help must not name the retired presets: {text}"
    );
    assert!(
        text.contains("--workflow"),
        "init help must carry the workflow choice: {text}"
    );
    // The binary embeds no preset vocabulary: the removed preset
    // header strings must be absent.
    let exe = fs::read(env!("CARGO_BIN_EXE_nask")).unwrap();
    for needle in [
        "GitHub-style issue hierarchy preset",
        "Jira-style issue hierarchy preset",
    ] {
        assert!(
            !exe.windows(needle.len())
                .any(|window| window == needle.as_bytes()),
            "the binary must not carry the retired preset string {needle:?}"
        );
    }

    // The default map on a scratch vault: epic is a creatable rollup;
    // story is not a type; sub-issue stays the leaf (needs a parent).
    let dir = temp_dir("default-type-map");
    init_ok(&dir);
    let epic = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Rollup", "--type", "epic"])
        .output()
        .unwrap();
    assert!(
        epic.status.success(),
        "epic must be a default type: {}",
        String::from_utf8_lossy(&epic.stderr)
    );
    let story = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Story", "--type", "story"])
        .output()
        .unwrap();
    assert!(!story.status.success(), "story must not be a default type");
    let err = String::from_utf8_lossy(&story.stderr);
    assert!(
        err.contains("unknown issue type: story"),
        "unknown type must be loud: {err}"
    );
    let leaf = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Leaf", "--type", "sub-issue"])
        .output()
        .unwrap();
    assert!(!leaf.status.success(), "leaf without a parent must fail");
    let err = String::from_utf8_lossy(&leaf.stderr);
    assert!(
        err.contains("requires a parent"),
        "the leaf validation must mirror create: {err}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_write_full_documents_override_keys() {
    // `nask init --write-full` emits the new keys as COMMENTED examples
    // — the written config activates no overrides.
    let dir = temp_dir("init-write-full-overrides");
    let init = nask()
        .current_dir(&dir)
        .args(["init", "--write-full"])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "init --write-full: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let yaml = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(yaml.contains("doc_types:"), "doc_types missing: {yaml}");
    assert!(
        yaml.contains("disabled_templates:"),
        "disabled_templates missing: {yaml}"
    );
    // Both keys appear only in comments: any line carrying the key is
    // commented out, so the written config is a no-op delta.
    for line in yaml.lines() {
        let stripped = line.trim_start();
        if stripped.starts_with("doc_types:") || stripped.starts_with("disabled_templates:") {
            assert!(
                line.starts_with('#'),
                "override key must be commented: {line:?}"
            );
        }
    }
    // The example manifests are discoverable for copy-paste editing.
    assert!(yaml.contains("kind: mandatory"), "{yaml}");
    assert!(yaml.contains("Summary"), "{yaml}");
    // The doc_types comment documents new-type registration: an unknown
    // name REGISTERS A NEW DOC TYPE with the mandatory matching template
    // and the --body-file escape hatch.
    assert!(
        yaml.contains("REGISTERS A NEW DOC TYPE"),
        "doc_types comment must describe new-type registration: {yaml}"
    );
    assert!(
        yaml.contains(".nask/templates/docs/<type>/<type>.md"),
        "doc_types comment must name the mandatory template path: {yaml}"
    );
    assert!(
        yaml.contains("--body-file"),
        "doc_types comment must name the escape hatch: {yaml}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_clean_with_valid_overrides() {
    // Doctor stays healthy when the config carries valid doc_types
    // overrides + disabled_templates.
    let dir = temp_dir("doctor-overrides");
    init_ok(&dir);
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n    sections:\n      - name: \"Summary\"\n        kind: required\ndisabled_templates:\n  - decision-log\n",
    )
    .unwrap();

    // doctor --fix builds the index (the "index: not built" state exits
    // 1 by convention), then a plain run is clean.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor --fix: {}",
        String::from_utf8_lossy(&fix.stderr)
    );

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doctor: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // 49 = the bundled doc types + the shape-free `raw` caliber.
    assert!(all.contains("schema: ok (49 doc types)"), "{all}");
    assert!(!all.contains("broken"), "{all}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_reports_manifest_without_template() {
    // A doc_types name the built-in schema does not declare REGISTERS a
    // new doc type — doctor does not report a broken schema. The
    // [TEMPLATE] pairing check flags the missing matching template
    // (warn) and doctor exits 1 until the gap is closed; adding the
    // template clears the finding.
    let dir = temp_dir("doctor-manifest-no-template");
    init_ok(&dir);
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  incident:\n    fields:\n      title:\n        kind: mandatory\n",
    )
    .unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("schema: ok"), "{all}");
    assert!(all.contains("[TEMPLATE]"), "{all}");
    assert!(all.contains("incident"), "{all}");
    assert!(
        !out.status.success(),
        "doctor must exit 1 while the template gap is open"
    );

    // Pairing the template clears the finding.
    fs::create_dir_all(dir.join(".nask/templates/docs/incident")).unwrap();
    fs::write(
        dir.join(".nask/templates/docs/incident/incident.md"),
        "# {{ title }}\n",
    )
    .unwrap();
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor --fix must pass once the type is paired: {}",
        String::from_utf8_lossy(&fix.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_type_flag_sets_type_and_list_shows_it() {
    let dir = temp_dir("issue-type");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Bug hunt", "--type", "bug"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create --type bug: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("type: \"bug\""), "{file}");

    // The default type (task) is written when --type is omitted.
    let default = create_issue(&dir, "Plain");
    let file = fs::read_to_string(issue_file(&dir, &default)).unwrap();
    assert!(file.contains("type: \"task\""), "{file}");

    let list = nask()
        .current_dir(&dir)
        .args(["issue", "list"])
        .output()
        .unwrap();
    assert!(list.status.success());
    let list_text = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_text.contains("bug - Bug hunt"),
        "list must show the type: {list_text}"
    );
    assert!(
        list_text.contains("task - Plain"),
        "list must show task for the default: {list_text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_unknown_type_errors_listing_valid_types() {
    let dir = temp_dir("issue-bad-type");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "X", "--type", "bogus"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "unknown type must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unknown issue type"), "{err}");
    for valid in ["task", "bug", "feature", "sub-issue"] {
        assert!(err.contains(valid), "error must list {valid}: {err}");
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_with_parent_links_and_list_shows_hierarchy() {
    let dir = temp_dir("issue-parent");
    init_ok(&dir);
    let parent = create_issue(&dir, "Big epic");
    let child = nask()
        .current_dir(&dir)
        .args([
            "issue", "create", "--title", "Sub work", "--parent", &parent,
        ])
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "create --parent: {}",
        String::from_utf8_lossy(&child.stderr)
    );
    let child_id = String::from_utf8_lossy(&child.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let file = fs::read_to_string(issue_file(&dir, &child_id)).unwrap();
    assert!(file.contains(&format!("parent: \"{parent}\"")), "{file}");

    let list = nask()
        .current_dir(&dir)
        .args(["issue", "list"])
        .output()
        .unwrap();
    let list_text = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_text.contains(&format!("(parent: {parent})")),
        "child row must show its parent: {list_text}"
    );
    assert!(list_text.contains("Sub work"), "child visible: {list_text}");

    // A missing parent id errors.
    let missing = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "X", "--parent", "NASK-nope"])
        .output()
        .unwrap();
    assert!(!missing.status.success(), "missing parent must fail");
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("parent issue not found"),
        "{}",
        String::from_utf8_lossy(&missing.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_rejects_leaf_type_parent() {
    let dir = temp_dir("issue-leaf-parent");
    init_ok(&dir);
    // Leaf types need a parent themselves, so the leaf is created under a
    // plain task.
    let parent = create_issue(&dir, "Parent");
    let leaf = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Leaf",
            "--type",
            "sub-issue",
            "--parent",
            &parent,
        ])
        .output()
        .unwrap();
    assert!(
        leaf.status.success(),
        "{}",
        String::from_utf8_lossy(&leaf.stderr)
    );
    let leaf_id = String::from_utf8_lossy(&leaf.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();

    let out = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "X", "--parent", &leaf_id])
        .output()
        .unwrap();
    assert!(!out.status.success(), "leaf parent must be rejected");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("leaf type"), "{err}");
    assert!(err.contains("sub-issue"), "{err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_parent_reparents_clears_and_composes() {
    // `issue update --parent`: hierarchy reparenting after create (nd
    // parity). `--parent ""` clears; the flag composes with the other
    // update flags in ONE versioned write and leaves status untouched.
    let dir = temp_dir("issue-reparent");
    init_ok(&dir);

    // The epic-type creation path (rollup parent), plus a second epic.
    let create_epic = |title: &str| {
        let out = nask()
            .current_dir(&dir)
            .args(["issue", "create", "--title", title, "--type", "epic"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "epic create: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .next()
            .unwrap()
            .to_string()
    };
    let epic = create_epic("Epic");
    let other = create_epic("Other epic");
    let child = create_issue(&dir, "Child");

    // Reparent + priority + label in one versioned call.
    let update = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &child,
            "--expect-version",
            &cli_issue_version(&dir, &child),
            "--parent",
            &epic,
            "--priority",
            "Medium",
            "--label",
            "urgent",
        ])
        .output()
        .unwrap();
    assert!(
        update.status.success(),
        "reparent: {}",
        String::from_utf8_lossy(&update.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &child)).unwrap();
    assert!(file.contains(&format!("parent: \"{epic}\"")), "{file}");
    assert!(file.contains("priority: \"Medium\""), "{file}");
    assert!(file.contains("urgent"), "{file}");
    assert!(
        file.contains(&format!("parent: none -> {epic} (reparent)")),
        "history entry: {file}"
    );
    assert!(
        file.contains("status: \"open\""),
        "reparent must not touch status: {file}"
    );

    // Move under the other epic.
    let update = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &child,
            "--expect-version",
            &cli_issue_version(&dir, &child),
            "--parent",
            &other,
        ])
        .output()
        .unwrap();
    assert!(
        update.status.success(),
        "move: {}",
        String::from_utf8_lossy(&update.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &child)).unwrap();
    assert!(file.contains(&format!("parent: \"{other}\"")), "{file}");
    assert!(
        file.contains(&format!("parent: {epic} -> {other} (reparent)")),
        "history entry: {file}"
    );

    // `--parent ""` clears the edge: no frontmatter line remains.
    let update = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &child,
            "--expect-version",
            &cli_issue_version(&dir, &child),
            "--parent",
            "",
        ])
        .output()
        .unwrap();
    assert!(
        update.status.success(),
        "clear: {}",
        String::from_utf8_lossy(&update.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &child)).unwrap();
    assert!(
        !file.contains("\nparent: "),
        "cleared frontmatter edge must be gone: {file}"
    );
    assert!(
        file.contains(&format!("parent: {other} -> none (reparent)")),
        "clear history entry: {file}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_parent_rejects_bad_edges_and_help_lists_flag() {
    // The reparent validations mirror `issue create --parent` (missing
    // parent, leaf-type parent) plus self-parent and cycle safety.
    let dir = temp_dir("issue-reparent-rejects");
    init_ok(&dir);
    let a = create_issue(&dir, "A");
    let b = create_issue_with_parent(&dir, "B", &a);
    let leaf = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Leaf",
            "--type",
            "sub-issue",
            "--parent",
            &a,
        ])
        .output()
        .unwrap();
    assert!(
        leaf.status.success(),
        "{}",
        String::from_utf8_lossy(&leaf.stderr)
    );
    let leaf_id = String::from_utf8_lossy(&leaf.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();

    let reparent = |id: &str, parent: &str| {
        nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                id,
                "--expect-version",
                &cli_issue_version(&dir, id),
                "--parent",
                parent,
            ])
            .output()
            .unwrap()
    };

    // A missing parent id errors.
    let out = reparent(&a, "NASK-nope");
    assert!(!out.status.success(), "missing parent must fail");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("parent issue not found"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A leaf-type issue cannot be a parent.
    let out = reparent(&a, &leaf_id);
    assert!(!out.status.success(), "leaf parent must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("leaf type"), "{err}");
    assert!(err.contains("sub-issue"), "{err}");

    // An issue cannot be its own parent.
    let out = reparent(&a, &a);
    assert!(!out.status.success(), "self-parent must fail");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("own parent"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // B is already a child of A: A -> B would close the cycle.
    let out = reparent(&a, &b);
    assert!(!out.status.success(), "cycle must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cycle"), "{err}");
    assert!(err.contains(&a) && err.contains(&b), "{err}");

    // Every rejection left the issue file untouched.
    let file = fs::read_to_string(issue_file(&dir, &a)).unwrap();
    assert!(
        !file.contains("\nparent: "),
        "failed reparents must not write: {file}"
    );

    // The flag is documented on the update help.
    let help = nask().args(["issue", "update", "--help"]).output().unwrap();
    assert!(help.status.success());
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("--parent"), "{text}");

    // A leaf-type issue's parent may not be CLEARED (leaf types require
    // a parent); the error names the type and the remedy.
    let out = reparent(&leaf_id, "");
    assert!(!out.status.success(), "leaf clear must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cannot clear"), "{err}");
    assert!(err.contains("sub-issue"), "{err}");
    assert!(err.contains("--parent <ID>"), "{err}");

    // Reparenting the leaf AWAY stays legal: the new parent governs.
    let out = reparent(&leaf_id, &b);
    assert!(
        out.status.success(),
        "leaf reparent: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let leaf_file = fs::read_to_string(issue_file(&dir, &leaf_id)).unwrap();
    assert!(
        leaf_file.contains(&format!("parent: \"{b}\"")),
        "{leaf_file}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_parent_canonicalizes_aliases_and_rejects_trash() {
    // Alias id forms resolve to the canonical live id before every check
    // and before the persisted edge; trashed issues are not valid
    // parents.
    let dir = temp_dir("issue-reparent-canonical");
    init_ok(&dir);
    let epic = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Epic", "--type", "epic"])
        .output()
        .unwrap();
    assert!(
        epic.status.success(),
        "{}",
        String::from_utf8_lossy(&epic.stderr)
    );
    let epic_id = String::from_utf8_lossy(&epic.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let a = create_issue(&dir, "A");
    let b = create_issue_with_parent(&dir, "B", &a);

    let reparent = |id: &str, parent: &str| {
        nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                id,
                "--expect-version",
                &cli_issue_version(&dir, id),
                "--parent",
                parent,
            ])
            .output()
            .unwrap()
    };

    // A `.md` alias persists the canonical id, not the alias.
    let out = reparent(&a, &format!("{epic_id}.md"));
    assert!(
        out.status.success(),
        "alias reparent: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &a)).unwrap();
    assert!(file.contains(&format!("parent: \"{epic_id}\"\n")), "{file}");
    assert!(
        !file.contains(&format!("parent: \"{epic_id}.md\"")),
        "{file}"
    );

    // A `.md` self-alias is rejected by the canonical self compare.
    let out = reparent(&a, &format!("{a}.md"));
    assert!(!out.status.success(), "alias self-parent must fail");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("own parent"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A `.md` alias closing the A -> B -> A cycle is detected; the path
    // names canonical ids only.
    let out = reparent(&a, &format!("{b}.md"));
    assert!(!out.status.success(), "alias cycle must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cycle"), "{err}");
    assert!(err.contains(&a) && err.contains(&b), "{err}");
    assert!(!err.contains(".md"), "canonical ids in the path: {err}");

    // A soft-deleted (trashed) issue is not a valid parent.
    let trashable = create_issue(&dir, "Trashable");
    let delete = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "delete",
            &trashable,
            "--expect-version",
            &cli_issue_version(&dir, &trashable),
        ])
        .output()
        .unwrap();
    assert!(
        delete.status.success(),
        "delete: {}",
        String::from_utf8_lossy(&delete.stderr)
    );
    let out = reparent(&a, &trashable);
    assert!(!out.status.success(), "trashed parent must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("trashed"), "{err}");
    assert!(!err.contains("parent issue not found"), "{err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_type_revalidates_status_with_allowed_targets() {
    let dir = temp_dir("issue-type-move");
    init_ok(&dir);
    // A custom machine: `epic` cannot hold `open` (initial in_progress).
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: true\nstatus_custom: review\nstatus_sequence: open,in_progress,review,closed\nstatus_exit_rules: 'review:closed,open'\ntypes:\n  task: {}\n  epic:\n    initial: in_progress\n    sequence: in_progress,review,closed\n    exit_rules: 'review:closed'\n    done_when_children_done: true\n",
    )
    .unwrap();
    let id = create_issue(&dir, "Move me");

    // open is not reachable in epic's machine: reject with allowed targets.
    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--type",
            "epic",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "unreachable status must be rejected");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("type change rejected"), "{err}");
    assert!(err.contains("in_progress"), "allowed targets: {err}");
    assert!(err.contains("closed"), "allowed targets: {err}");
    // The issue is untouched.
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("type: \"task\""), "{file}");
    assert!(file.contains("status: \"open\""), "{file}");

    // Move to in_progress first, then the type change succeeds.
    let step = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        step.status.success(),
        "{}",
        String::from_utf8_lossy(&step.stderr)
    );
    let change = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--type",
            "epic",
        ])
        .output()
        .unwrap();
    assert!(
        change.status.success(),
        "{}",
        String::from_utf8_lossy(&change.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("type: \"epic\""), "{file}");
    assert!(file.contains("type: task -> epic"), "history: {file}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_show_and_list_show_hierarchy_rollup() {
    let dir = temp_dir("issue-rollup");
    init_fsm_ok(&dir);
    let epic = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Big epic", "--type", "epic"])
        .output()
        .unwrap();
    assert!(
        epic.status.success(),
        "{}",
        String::from_utf8_lossy(&epic.stderr)
    );
    let epic_id = String::from_utf8_lossy(&epic.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let story = create_issue_with_parent(&dir, "Story one", &epic_id);
    create_issue_with_parent(&dir, "Story two", &epic_id);

    // Close one child via the FSM pipeline (story inherits the default
    // machine: walk to integrate, then close).
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &story,
                "--expect-version",
                &cli_issue_version(&dir, &story),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(
            step.status.success(),
            "{status}: {}",
            String::from_utf8_lossy(&step.stderr)
        );
    }
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &story,
            "--expect-version",
            &cli_issue_version(&dir, &story),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "{}",
        String::from_utf8_lossy(&close.stderr)
    );

    // issue show prints the rollup (1/2 children closed).
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &epic_id])
        .output()
        .unwrap();
    assert!(show.status.success());
    let show_text = String::from_utf8_lossy(&show.stdout);
    assert!(
        show_text.contains("children: 2 (1/2 closed)"),
        "show rollup: {show_text}"
    );

    // issue list appends the progress to the epic row.
    let list = nask()
        .current_dir(&dir)
        .args(["issue", "list"])
        .output()
        .unwrap();
    let list_text = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_text.contains("1/2 children closed"),
        "list rollup: {list_text}"
    );
    assert!(
        list_text.contains(&format!("(parent: {epic_id})")),
        "children rows show parent: {list_text}"
    );

    // issue list --json carries the hierarchy fields.
    let json = nask()
        .current_dir(&dir)
        .args(["issue", "list", "--json"])
        .output()
        .unwrap();
    let parsed = parse_json(&json);
    let issues = parsed["issues"].as_array().expect("issues array");
    let epic_json = issues
        .iter()
        .find(|issue| issue["id"] == epic_id)
        .expect("epic in json");
    assert_eq!(epic_json["type"], "epic");
    assert_eq!(epic_json["child_count"], 2);
    assert_eq!(epic_json["progress"]["done"], 1);
    assert_eq!(epic_json["progress"]["total"], 2);
    let story_json = issues.iter().find(|issue| issue["id"] == story);
    // The closed story is archived: it leaves the display list but still
    // resolves by id with its hierarchy intact.
    assert!(
        story_json.is_none(),
        "archived issues stay out of the display list"
    );
    let story_show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &story])
        .output()
        .unwrap();
    assert!(
        story_show.status.success(),
        "archived issue resolves via show"
    );
    assert!(
        String::from_utf8_lossy(&story_show.stdout).contains(&format!("parent: \"{epic_id}\"")),
        "archived record keeps its parent"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_reports_typless_issue_as_loud_parse_error() {
    let dir = temp_dir("doctor-type");
    init_ok(&dir);
    // A hand-written issue without the mandatory `type` field.
    fs::create_dir_all(dir.join("issues/open")).unwrap();
    fs::write(
        dir.join("issues/open/NASK-legacy.md"),
        "---\nid: NASK-legacy\ntitle: Legacy\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n\n## Description\n\nOld.\n",
    )
    .unwrap();

    // doctor reports the file with a parse error naming the file and the
    // field — no [TYPE] finding, no defaulting.
    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        !doctor.status.success(),
        "doctor must fail on the type-less issue"
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&doctor.stdout),
        String::from_utf8_lossy(&doctor.stderr)
    );
    assert!(
        all.contains("issues/open/NASK-legacy.md"),
        "parse error must name the file: {all}"
    );
    assert!(
        all.contains("missing mandatory field: type"),
        "parse error must name the field: {all}"
    );
    assert!(!all.contains("--fix defaults"), "{all}");

    // Reads are loud too: the issue cannot be listed or shown.
    let list = nask()
        .current_dir(&dir)
        .args(["issue", "list"])
        .output()
        .unwrap();
    assert!(!list.status.success(), "issue list must fail loudly");
    assert!(
        String::from_utf8_lossy(&list.stderr).contains("missing mandatory field: type"),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );

    // doctor --fix does NOT repair it (no type defaulting): the file is
    // untouched and doctor stays unhealthy.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        !fix.status.success(),
        "doctor --fix must not repair a missing type"
    );
    let file = fs::read_to_string(dir.join("issues/open/NASK-legacy.md")).unwrap();
    assert!(!file.contains("type:"), "no type may be injected: {file}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_flags_leaf_type_with_children_and_closed_epic_with_open_children() {
    let dir = temp_dir("doctor-hierarchy");
    init_fsm_ok(&dir);

    // A subtask (leaf) that somehow has a child — flagged. Leaf types
    // need a parent themselves, so the subtask is created under a plain
    // task and the invalid child link is hand-written (simulating a
    // hand-edit doctor must catch).
    let task_parent = create_issue(&dir, "Parent of leaf");
    let subtask = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Leaf with child",
            "--type",
            "sub-issue",
            "--parent",
            &task_parent,
        ])
        .output()
        .unwrap();
    assert!(subtask.status.success());
    let subtask_id = String::from_utf8_lossy(&subtask.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let child = create_issue(&dir, "Child of leaf");
    let child_path = issue_file(&dir, &child);
    let child_text = fs::read_to_string(&child_path).unwrap();
    let with_parent = child_text.replacen(
        "type: \"task\"",
        &format!("type: \"task\"\nparent: \"{subtask_id}\""),
        1,
    );
    fs::write(&child_path, with_parent).unwrap();

    // A closed epic with an open child — flagged (no auto-transitions).
    let epic = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Epic", "--type", "epic"])
        .output()
        .unwrap();
    let epic_id = String::from_utf8_lossy(&epic.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let story = create_issue_with_parent(&dir, "Open story", &epic_id);
    // Walk the story through the FSM to integrate and close it.
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &story,
                "--expect-version",
                &cli_issue_version(&dir, &story),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(step.status.success(), "{status}");
    }
    nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &story,
            "--expect-version",
            &cli_issue_version(&dir, &story),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    // Close the epic via its own pipeline (epic inherits the default
    // machine too).
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &epic_id,
                "--expect-version",
                &cli_issue_version(&dir, &epic_id),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(step.status.success(), "epic {status}");
    }
    nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &epic_id,
            "--expect-version",
            &cli_issue_version(&dir, &epic_id),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    // An extra open child appears AFTER the epic closed.
    create_issue_with_parent(&dir, "Late story", &epic_id);

    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        !doctor.status.success(),
        "doctor must flag hierarchy issues"
    );
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&doctor.stdout),
        String::from_utf8_lossy(&doctor.stderr)
    );
    assert!(
        all.contains("leaf type 'sub-issue' has 1 child"),
        "leaf finding: {all}"
    );
    assert!(
        all.contains("closed with 1 open child"),
        "closed-epic finding: {all}"
    );

    // doctor --fix reports but never auto-transitions.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let fix_out = format!(
        "{}{}",
        String::from_utf8_lossy(&fix.stdout),
        String::from_utf8_lossy(&fix.stderr)
    );
    assert!(
        fix_out.contains("leaf type 'sub-issue' has 1 child"),
        "fix still reports: {fix_out}"
    );
    // The epic stays closed (archived); the subtask keeps its child.
    let archive = dir.join("issues/.archive/closed.jsonl");
    let archive_text = fs::read_to_string(&archive).unwrap();
    let epic_line = archive_text
        .lines()
        .find(|l| l.contains(&epic_id))
        .expect("archive line for the closed epic");
    assert!(epic_line.contains("\"status\":\"closed\""), "{epic_line}");
    let child_file = fs::read_to_string(issue_file(&dir, &child)).unwrap();
    assert!(
        child_file.contains(&format!("parent: \"{subtask_id}\"")),
        "{child_file}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// doc codeblock
// ---------------------------------------------------------------------------

#[test]
fn doc_codeblock_subcommands_parse_help() {
    for sub in ["list", "add", "edit", "remove"] {
        let out = nask()
            .args(["doc", "codeblock", sub, "--help"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "doc codeblock {sub} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn doc_codeblock_add_with_section_targets_the_section() {
    // `doc codeblock add --section` lands the block at the end of the
    // named section (clamped against the managed tail), not the document
    // end.
    let dir = temp_dir("codeblock-section");
    init_ok(&dir);

    let body = "# Root\n\nIntro.\n\n## Alpha\n\nalpha text\n\n## Beta\n\nbeta text\n";
    create_doc_with_body(&dir, "doc", "Section Blocks", body);

    let version = read_doc_version(&dir, "section-blocks");
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "add",
            "section-blocks",
            "--expect-version",
            &version,
            "--section",
            "Alpha",
            "--lang",
            "rust",
            "--content",
            "fn main() {}",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "add --section: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let out = String::from_utf8_lossy(&add.stdout);
    assert!(
        out.contains("into section [\"Alpha\"]"),
        "the porcelain line names the section: {out}"
    );
    let file = fs::read_to_string(docs_file(&dir, "section-blocks")).unwrap();
    assert!(
        file.contains("## Alpha\n\nalpha text\n\n```rust\nfn main() {}\n```\n\n## Beta"),
        "the block lands at the end of Alpha:\n{file}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_codeblock_list_add_edit_remove_roundtrip() {
    let dir = temp_dir("codeblocks");
    init_ok(&dir);

    // A doc whose body carries two fenced blocks (rust + mermaid).
    let body = "# Codeblocks\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n```mermaid\ngraph LR\n    A --> B\n```\n";
    create_doc_with_body(&dir, "doc", "Codeblocks", body);

    // list shows both blocks with languages and line ranges. Line numbers
    // are document-relative (frontmatter included): the rust block spans
    // 5 lines (fence, 3 content lines, closing fence), the mermaid block
    // 4 lines, two lines after the rust block (blank + fence).
    let file = fs::read_to_string(docs_file(&dir, "codeblocks")).unwrap();
    let rust_line = 1 + file[..file.find("```rust").expect("rust fence")]
        .matches('\n')
        .count();
    let listed = nask()
        .current_dir(&dir)
        .args(["doc", "codeblock", "list", "codeblocks"])
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "list: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let table = String::from_utf8_lossy(&listed.stdout);
    assert!(table.contains("rust"), "table: {table}");
    assert!(table.contains("mermaid"), "table: {table}");
    assert!(
        table.contains(&format!("{}-{}", rust_line, rust_line + 4)),
        "rust block lines: {table}"
    );
    assert!(
        table.contains(&format!("{}-{}", rust_line + 6, rust_line + 9)),
        "mermaid block lines: {table}"
    );

    // add appends a python block (content via stdin).
    let version = read_doc_version(&dir, "codeblocks");
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "add",
            "codeblocks",
            "--expect-version",
            &version,
            "--lang",
            "python",
            "--content",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(b"print(1)\n")?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(
        add.status.success(),
        "add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let text = fs::read_to_string(docs_file(&dir, "codeblocks")).unwrap();
    assert!(text.contains("```python\nprint(1)\n```"), "{text}");

    // The doc still validates after the write (schema channel —
    // `--schema-only`: the fixture doc carries no full section set, and
    // the aggregate gate would fail it on SECTIONS).
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate", "--schema-only"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "validate: {}",
        String::from_utf8_lossy(&validate.stderr)
    );

    // edit 1 --lang text changes only the language; the content is
    // byte-identical.
    let version = read_doc_version(&dir, "codeblocks");
    let edited = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "edit",
            "codeblocks",
            "--expect-version",
            &version,
            "1",
            "--lang",
            "text",
        ])
        .output()
        .unwrap();
    assert!(
        edited.status.success(),
        "edit: {}",
        String::from_utf8_lossy(&edited.stderr)
    );
    let text = fs::read_to_string(docs_file(&dir, "codeblocks")).unwrap();
    assert!(
        text.contains("```text\nfn main() {\n    println!(\"hi\");\n}\n```"),
        "lang-only edit keeps content byte-identical: {text}"
    );
    assert!(text.contains("```python"), "{text}");

    // remove 2 drops the mermaid block (was index 2 before the add; the
    // add appended at the end, so the mermaid block is still index 2).
    let version = read_doc_version(&dir, "codeblocks");
    let removed = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "remove",
            "codeblocks",
            "--expect-version",
            &version,
            "2",
        ])
        .output()
        .unwrap();
    assert!(
        removed.status.success(),
        "remove: {}",
        String::from_utf8_lossy(&removed.stderr)
    );
    let text = fs::read_to_string(docs_file(&dir, "codeblocks")).unwrap();
    assert!(!text.contains("mermaid"), "{text}");
    assert!(text.contains("```text"), "{text}");
    assert!(text.contains("```python"), "{text}");

    // invalid language errors listing the valid set.
    let bad = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "add",
            "codeblocks",
            "--lang",
            "cobol",
            "--content",
            "x",
        ])
        .output()
        .unwrap();
    assert!(!bad.status.success(), "cobol must be rejected");
    let err = String::from_utf8_lossy(&bad.stderr);
    // Parse-time validation now (possible values) — still loud with the
    // full curated list.
    assert!(err.contains("possible values"), "{err}");
    assert!(err.contains("rust"), "valid list: {err}");
    assert!(err.contains("makefile"), "valid list: {err}");

    // content with a closing-fence line errors naming the content line.
    let version = read_doc_version(&dir, "codeblocks");
    let fence = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "add",
            "codeblocks",
            "--expect-version",
            &version,
            "--lang",
            "text",
            "--content",
            "a\n```\nb",
        ])
        .output()
        .unwrap();
    assert!(!fence.status.success(), "closing fence must be rejected");
    let err = String::from_utf8_lossy(&fence.stderr);
    assert!(err.contains("line 2"), "{err}");

    // out-of-range index errors with the count.
    let version = read_doc_version(&dir, "codeblocks");
    let oob = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "edit",
            "codeblocks",
            "--expect-version",
            &version,
            "9",
            "--lang",
            "text",
        ])
        .output()
        .unwrap();
    assert!(!oob.status.success(), "index 9 must be rejected");
    let err = String::from_utf8_lossy(&oob.stderr);
    assert!(err.contains("have 2"), "{err}");

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Doc comments: threaded append-only ## Comments
// ---------------------------------------------------------------------------

#[test]
fn doc_comment_add_list_round_trip_with_reply() {
    let dir = temp_dir("doc-comments");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Commented",
        "# Commented\n\n## Details\n\nstuff\n",
    );

    let version = read_doc_version(&dir, "commented");
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "commented",
            "--expect-version",
            &version,
            "--body",
            "First question",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let out = String::from_utf8_lossy(&add.stdout);
    assert!(out.contains("comment c1 added by cli-tester"), "{out}");

    let version = read_doc_version(&dir, "commented");
    let reply = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "commented",
            "--expect-version",
            &version,
            "--body",
            "Good answer",
            "--reply-to",
            "c1",
        ])
        .output()
        .unwrap();
    assert!(
        reply.status.success(),
        "reply: {}",
        String::from_utf8_lossy(&reply.stderr)
    );
    let out = String::from_utf8_lossy(&reply.stdout);
    assert!(out.contains("comment c1-r1 (reply to c1)"), "{out}");

    // The stored section is the canonical anchored-markdown shape: the
    // element headings, the attribution line carrying the author from the
    // chain, and the reply as a level-4 element.
    let file = fs::read_to_string(docs_file(&dir, "commented")).unwrap();
    assert!(file.contains("## Comments"), "{file}");
    assert!(file.contains("### comment-c1"), "{file}");
    assert!(
        file.contains("cli-tester,"),
        "author from the chain: {file}"
    );
    assert!(file.contains("#### comment-c1-r1"), "{file}");
    assert!(file.contains("First question"), "{file}");
    assert!(file.contains("Good answer"), "{file}");
    // ## History (auto) sits before ## Comments (fixed at end, after
    // History).
    let history_idx = file.find("## History").expect("auto history");
    let comments_idx = file.find("## Comments").expect("comments");
    assert!(
        history_idx < comments_idx,
        "History before Comments: {file}"
    );
    assert!(
        file.contains("- 2026-08-06T18:17:53Z updated") || file.contains("updated"),
        "updated history entry: {file}"
    );

    // Threaded listing.
    let list = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "list", "commented"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "list: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let text = String::from_utf8_lossy(&list.stdout);
    assert!(text.contains("c1 cli-tester"), "{text}");
    assert!(text.contains("c1-r1 cli-tester"), "{text}");
    // The listing is index-only: bodies are NOT carried — `comment show`
    // reads one back.
    assert!(!text.contains("First question"), "{text}");
    assert!(
        text.contains("showing 2 of 2 comment(s)"),
        "the window line states the count: {text}"
    );

    let show = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "show", "commented", "c1"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "show: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let shown = String::from_utf8_lossy(&show.stdout);
    assert!(shown.contains("First question"), "{shown}");
    assert!(shown.contains("Good answer"), "{shown}");

    // Comments survive a validate (schema + hash intact). `--schema-only`:
    // the fixture doc carries no full section set, and the aggregate gate
    // would fail it on SECTIONS.
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate", "--schema-only"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "validate: {}",
        String::from_utf8_lossy(&validate.stdout)
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_comment_add_resolves_author_through_the_chain() {
    let dir = temp_dir("doc-comments-author");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Authored", "# Authored\n");

    // NASK_ACTOR wins.
    let version = read_doc_version(&dir, "authored");
    let add = nask()
        .current_dir(&dir)
        .env("NASK_ACTOR", "env-actor")
        .args([
            "doc",
            "comment",
            "add",
            "authored",
            "--expect-version",
            &version,
            "--body",
            "env",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let file = fs::read_to_string(docs_file(&dir, "authored")).unwrap();
    assert!(file.contains("env-actor,"), "author from the chain: {file}");

    // Unset NASK_ACTOR → the vault `author:` config. The subprocess is
    // isolated from any machine git identity, so nothing else resolves.
    let version = read_doc_version(&dir, "authored");
    let add = nask()
        .current_dir(&dir)
        .env_remove("NASK_ACTOR")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .args([
            "doc",
            "comment",
            "add",
            "authored",
            "--expect-version",
            &version,
            "--body",
            "cfg",
        ])
        .output()
        .unwrap();
    assert!(
        !add.status.success(),
        "without any identity the chain must error loudly: {}",
        String::from_utf8_lossy(&add.stdout)
    );
    let err = String::from_utf8_lossy(&add.stderr);
    assert!(err.contains("no author identity"), "{err}");

    // With a vault `author:` in nask.yaml, the config stage resolves.
    let nask_yaml = dir.join(".nask/nask.yaml");
    fs::write(
        &nask_yaml,
        format!(
            "{}\nauthor: \"Config Author\"\n",
            fs::read_to_string(&nask_yaml).unwrap()
        ),
    )
    .unwrap();
    let version = read_doc_version(&dir, "authored");
    let add = nask()
        .current_dir(&dir)
        .env_remove("NASK_ACTOR")
        .args([
            "doc",
            "comment",
            "add",
            "authored",
            "--expect-version",
            &version,
            "--body",
            "cfg",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "config author: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let file = fs::read_to_string(docs_file(&dir, "authored")).unwrap();
    assert!(
        file.contains("Config Author,"),
        "author from the chain: {file}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_subtask_set_actor_uses_the_author_chain() {
    let dir = temp_dir("subtask-actor");
    init_ok(&dir);
    let id = create_issue_with_body(&dir, "Actor check", "## Subtasks\n\n- [ ] a\n");

    // NASK_ACTOR drives the history entry.
    let set = nask()
        .current_dir(&dir)
        .env("NASK_ACTOR", "chain-actor")
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--done",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "set: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(
        file.contains("subtask 1 done by chain-actor"),
        "actor from the chain: {file}"
    );

    // Unset NASK_ACTOR → the git identity in the vault root.
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(git.status.success());
    for (key, value) in [
        ("user.name", "Git Person"),
        ("user.email", "git@example.com"),
    ] {
        let out = std::process::Command::new("git")
            .args(["config", key, value])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    let set = nask()
        .current_dir(&dir)
        .env_remove("NASK_ACTOR")
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--undone",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "set with git identity: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(
        file.contains("subtask 1 undone by Git Person <git@example.com>"),
        "git identity actor: {file}"
    );

    // No identity anywhere → loud error, never the OS user. The local
    // git identity is removed first, and the subprocess is isolated from
    // any machine-global git config.
    for key in ["user.name", "user.email"] {
        let out = std::process::Command::new("git")
            .args(["config", "--unset-all", key])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "unset {key}");
    }
    let set = nask()
        .current_dir(&dir)
        .env_remove("NASK_ACTOR")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--done",
        ])
        .output()
        .unwrap();
    assert!(!set.status.success(), "no identity must fail loudly");
    let err = String::from_utf8_lossy(&set.stderr);
    assert!(err.contains("no author identity"), "{err}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_rejects_leaf_type_without_parent() {
    let dir = temp_dir("issue-leaf-parent-required");
    init_ok(&dir);

    // sub-issue (the default leaf) without --parent must fail cleanly.
    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Orphan",
            "--type",
            "sub-issue",
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "leaf-type create without parent must fail"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("sub-issue requires a parent"), "{err}");
    assert!(err.contains("--parent"), "{err}");

    // With --parent the same create succeeds.
    let parent = create_issue(&dir, "Parent task");
    let ok = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Proper sub-issue",
            "--type",
            "sub-issue",
            "--parent",
            &parent,
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_flags_parentless_leaf_issues() {
    let dir = temp_dir("doctor-parentless-leaf");
    init_ok(&dir); // The default map: sub-issue is the leaf type.

    // The create path now rejects parentless leaves, so the invalid state
    // is hand-written (simulating a hand-edit doctor must catch).
    fs::create_dir_all(dir.join("issues/open")).unwrap();
    fs::write(
        dir.join("issues/open/NASK-orphan.md"),
        "---\nid: NASK-orphan\ntitle: Orphan sub-issue\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T00:00:00Z\nupdated_at: 2026-08-01T00:00:00Z\n---\n\n## Description\n\nNo parent.\n",
    )
    .unwrap();
    // Patch the type in after writing (frontmatter order is not
    // significant, but keep the file canonical otherwise).
    let path = dir.join("issues/open/NASK-orphan.md");
    let text = fs::read_to_string(&path).unwrap();
    let with_type = text.replacen("id: NASK-orphan", "id: NASK-orphan\ntype: sub-issue", 1);
    fs::write(&path, with_type).unwrap();

    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(!doctor.status.success(), "doctor must flag the invariant");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&doctor.stdout),
        String::from_utf8_lossy(&doctor.stderr)
    );
    assert!(all.contains("[HIERARCHY]"), "{all}");
    assert!(all.contains("leaf type 'sub-issue' has no parent"), "{all}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_rejects_leaf_type_change_with_children() {
    let dir = temp_dir("issue-leaf-change");
    init_ok(&dir);
    let parent = create_issue(&dir, "Parent");
    create_issue_with_parent(&dir, "Child", &parent);

    // Changing a parent to a leaf type must be rejected even though the
    // status is reachable.
    let out = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &parent,
            "--expect-version",
            &cli_issue_version(&dir, &parent),
            "--type",
            "sub-issue",
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "leaf type change with children must be rejected"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cannot change type to sub-issue"), "{err}");
    assert!(err.contains("1 child(ren)"), "{err}");
    // The issue is untouched.
    let file = fs::read_to_string(issue_file(&dir, &parent)).unwrap();
    assert!(file.contains("type: \"task\""), "{file}");
    assert!(file.contains("status: \"open\""), "{file}");

    // A childless issue may still move to the leaf type.
    let childless = create_issue(&dir, "Childless");
    let ok = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &childless,
            "--expect-version",
            &cli_issue_version(&dir, &childless),
            "--type",
            "sub-issue",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &childless)).unwrap();
    assert!(file.contains("type: \"sub-issue\""), "{file}");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Hybrid hydration: `issue edit` on an archived issue materializes it
// to markdown first; a real change refreshes the derived fields; a no-op
// edit keeps the file (the issue is active again).
// ---------------------------------------------------------------------------

/// Walk an issue through the default FSM to closed via the CLI.
fn close_via_cli(dir: &std::path::Path, id: &str) {
    // The simple default closes from in_progress.
    let step = nask()
        .current_dir(dir)
        .args([
            "issue",
            "update",
            id,
            "--expect-version",
            &cli_issue_version(dir, id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        step.status.success(),
        "status walk in_progress: {}",
        String::from_utf8_lossy(&step.stderr)
    );
    let close = nask()
        .current_dir(dir)
        .args([
            "issue",
            "update",
            id,
            "--expect-version",
            &cli_issue_version(dir, id),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "close: {}",
        String::from_utf8_lossy(&close.stderr)
    );
}

#[test]
fn issue_edit_on_archived_closed_materializes_and_keeps_file() {
    let dir = temp_dir("edit-archived");
    init_ok(&dir);
    let id = create_issue(&dir, "Archived edit");
    close_via_cli(&dir, &id);

    // The close compacted the issue away.
    let closed_file = issue_file(&dir, &id);
    assert!(!closed_file.is_file(), "close must archive the issue");

    // show resolves the archived record without creating a file.
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id])
        .output()
        .unwrap();
    assert!(show.status.success());
    assert!(!closed_file.is_file(), "show must not materialize");

    // A no-op edit (EDITOR=true) materializes the file and keeps it: an
    // edited issue is by definition active again.
    let edit = nask()
        .current_dir(&dir)
        .env("EDITOR", "true")
        .args(["issue", "edit", &id])
        .output()
        .unwrap();
    assert!(
        edit.status.success(),
        "edit on archived issue must materialize: {}",
        String::from_utf8_lossy(&edit.stderr)
    );
    // Re-find the materialized file (it moved from open/ to closed/).
    let materialized = issue_file(&dir, &id);
    assert!(
        materialized.is_file(),
        "edit must materialize to issues/closed/"
    );
    let text = fs::read_to_string(&materialized).unwrap();
    assert!(
        text.contains("status: \"closed\""),
        "status must be preserved"
    );
    // Body preservation (the issue body is empty): no empty Description
    // container persists — the canonical tail remains.
    assert!(
        text.contains("## History"),
        "issue content preserved: {text}"
    );
    assert!(!text.contains("## Description"), "{text}");

    // Editing again (still a no-op) prints unchanged and keeps the file.
    let again = nask()
        .current_dir(&dir)
        .env("EDITOR", "true")
        .args(["issue", "edit", &id])
        .output()
        .unwrap();
    assert!(again.status.success());
    let stdout = String::from_utf8_lossy(&again.stdout);
    assert!(stdout.contains("unchanged"), "no-op edit: {stdout}");
    assert!(
        materialized.is_file(),
        "no-op edit keeps the materialized file"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_edit_on_archived_real_change_strips_stale_hash_and_bumps_updated_at() {
    let dir = temp_dir("edit-archived-change");
    init_ok(&dir);
    let id = create_issue_with_body(&dir, "Archived edit change", "Original issue description.");
    close_via_cli(&dir, &id);
    let closed_file = issue_file(&dir, &id);
    assert!(!closed_file.is_file());

    // Keep the edit in Description, ahead of the managed History details.
    let script = editor_script(
        &dir,
        "append.sh",
        r#"#!/bin/sh
awk '{
    if ($0 == "<details>") {
        print "An added doc from the editor."
        print ""
    }
    print
}' "$1" > "$1.tmp" && mv "$1.tmp" "$1"
"#,
    );
    let edit = nask()
        .current_dir(&dir)
        .env("EDITOR", &script)
        .args(["issue", "edit", &id])
        .output()
        .unwrap();
    assert!(
        edit.status.success(),
        "edit must succeed: {}",
        String::from_utf8_lossy(&edit.stderr)
    );
    // Re-find the materialized file (it moved from open/ to closed/).
    let materialized = issue_file(&dir, &id);
    assert!(materialized.is_file(), "edit must materialize the issue");

    // The change persisted, and the derived state was refreshed: the
    // obsolete content_hash/word_count keys are stripped (strip-on-write)
    // and `updated_at` is bumped.
    let text = fs::read_to_string(&materialized).unwrap();
    assert!(
        text.contains("An added doc from the editor."),
        "the editor's change must persist"
    );
    assert!(!text.contains("content_hash"), "{text}");
    assert!(!text.contains("word_count"), "{text}");
    assert!(
        text.lines()
            .any(|line| line.starts_with("updated_at: \"2026-")),
        "updated_at must be refreshed on a real edit"
    );

    // The issue is active again (file-backed) and shows the new body.
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id])
        .output()
        .unwrap();
    let show_out = String::from_utf8_lossy(&show.stdout);
    assert!(
        show_out.contains("An added doc from the editor."),
        "show must render the edited body: {show_out}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// EDITOR handling: arg splitting + auto-wait for GUI editors
// ---------------------------------------------------------------------------

#[test]
fn doc_edit_editor_with_args_splits_and_runs() {
    let dir = temp_dir("edit-args");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Args", "# Args\n");
    // EDITOR="<script> --flag": the flag must be passed to the script
    // (shell-like whitespace splitting). The script fails unless it
    // received --flag, so a missing split surfaces as a non-zero editor
    // exit.
    let script = editor_script(
        &dir,
        "arg-editor.sh",
        "#!/bin/sh\nif [ \"$1\" = \"--flag\" ]; then echo \"args-split\" >> \"$2\"; exit 0; fi\nexit 1\n",
    );
    let out = nask()
        .current_dir(&dir)
        .env("EDITOR", format!("{} --flag", script.display()))
        .args(["doc", "edit", "args"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "EDITOR with args must run: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        fs::read_to_string(docs_file(&dir, "args"))
            .unwrap()
            .contains("args-split"),
        "the editor's change must persist"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_edit_code_shim_auto_waits_and_detects_delayed_change() {
    let dir = temp_dir("edit-code-wait");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Wait", "# Wait\n");
    // A fake `code`: spawns the real "edit" (a background append after a
    // 200ms delay) and returns immediately — exactly how the VS Code CLI
    // behaves without --wait. nask must append `--wait` so it blocks
    // until the edit lands; without the auto-wait the file is read too
    // early and the edit is reported as "unchanged".
    let shim = editor_script(
        &dir,
        "code-shim.sh",
        "#!/bin/sh\npath=\"\"\nwait_flag=0\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    --wait|-w) wait_flag=1 ;;\n    *) path=\"$arg\" ;;\n  esac\ndone\n( sleep 0.2; printf '\\nuser edit\\n' >> \"$path\" ) &\nif [ \"$wait_flag\" = 1 ]; then wait; fi\nexit 0\n",
    );
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::copy(&shim, bin_dir.join("code")).unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    let out = nask()
        .current_dir(&dir)
        .env("EDITOR", "code")
        .env("PATH", format!("{}:{path}", bin_dir.display()))
        .args(["doc", "edit", "wait"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "edit with code must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("unchanged"),
        "the delayed edit must be detected (--wait was appended): {stdout}"
    );
    assert!(
        fs::read_to_string(docs_file(&dir, "wait"))
            .unwrap()
            .contains("user edit"),
        "the delayed edit must persist"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// doc import + doctor [SCHEMA] not-a-nask-doc finding
// ---------------------------------------------------------------------------

#[test]
fn doctor_reports_foreign_docs_and_import_converts_them() {
    let dir = temp_dir("doctor-import");
    init_ok(&dir);
    // A foreign doc without frontmatter under docs/.
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(
        docs_file(&dir, "legacy"),
        "# Legacy\n\nPlain content, no frontmatter.\n",
    )
    .unwrap();

    // doctor --fix builds the index but must NOT auto-convert: the
    // [SCHEMA] finding keeps the run unhealthy.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        !fix.status.success(),
        "a foreign doc must keep doctor unhealthy"
    );
    let err = String::from_utf8_lossy(&fix.stderr);
    assert!(err.contains("[SCHEMA]"), "finding class: {err}");
    assert!(err.contains("not-a-nask-doc"), "finding name: {err}");
    assert!(err.contains("legacy.md"), "path listed: {err}");

    // Explicit opt-in conversion: `nask doc import`.
    let import = nask()
        .current_dir(&dir)
        .args(["doc", "import", "legacy.md"])
        .output()
        .unwrap();
    assert!(
        import.status.success(),
        "import must succeed: {}",
        String::from_utf8_lossy(&import.stderr)
    );
    let text = fs::read_to_string(docs_file(&dir, "legacy")).unwrap();
    assert!(text.contains("updated:"), "import must add the auto fields");
    assert!(!text.contains("content_hash"), "{text}");
    assert!(text.contains("Plain content"), "body preserved");

    // After import, doctor stops flagging the file [SCHEMA]: the doc is
    // a nask doc. `doctor --fix` backfills the required sections
    // skeleton-only (headings, no prose) — the empty headings are
    // reported as empty-section warnings, honest debt to fill.
    let fix2 = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let err2 = String::from_utf8_lossy(&fix2.stderr);
    assert!(
        !err2.contains("[SCHEMA]") && !err2.contains("not-a-nask-doc"),
        "no schema findings after import: {err2}"
    );
    assert!(
        err2.contains("required section `Summary` is empty"),
        "backfilled headings are empty-section warnings: {err2}"
    );
    let text = fs::read_to_string(docs_file(&dir, "legacy")).unwrap();
    assert!(text.contains("## Summary"), "headings backfilled: {text}");
    assert!(
        !text.contains("<2-4 sentences"),
        "skeleton-only: no template prose inserted: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_advises_repair_for_schema_drift_and_import_for_foreign_docs() {
    // The [SCHEMA] hint must match what `nask doc import` can actually
    // do: a schema-drifted but hash-consistent doc no-ops on import
    // forever (AlreadyNote) — only a frontmatter edit fixes it, so the
    // doctor hint must advise the repair; a genuinely foreign doc keeps
    // the import hint.
    let dir = temp_dir("doctor-drift-advice");
    init_ok(&dir);
    fs::create_dir_all(dir.join("docs")).unwrap();
    // Drifted: nask-shaped, field-complete (id/created/updated present —
    // the no-op path decides by field presence) but `adr` without its
    // mandatory `status` — the exact class that
    // `nask doc import` no-ops on forever (AlreadyNote); only a
    // frontmatter edit fixes it. The stale content_hash/word_count keys
    // do not affect the decision.
    fs::write(
        docs_file(&dir, "drifted"),
        "---\ntype: adr\ntitle: Drifted\nid: NASK-drft01\n\
         created: 2026-08-08T00:00:00Z\nupdated: 2026-08-08T00:00:00Z\n\
         content_hash: sha256:0b45133d6f89528b77a33d8e07008c24c3af6cb7904e4b0205f59230b8b975ca\n\
         word_count: 3\n---\n\n# Drifted\n\nBody.\n",
    )
    .unwrap();
    // Foreign: no frontmatter — `nask doc import` converts it.
    fs::write(docs_file(&dir, "foreign"), "# Foreign\n\nNo frontmatter.\n").unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "both docs must keep doctor unhealthy"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    let drifted = err
        .lines()
        .find(|line| line.contains("drifted.md"))
        .unwrap_or_else(|| panic!("drifted doc reported: {err}"));
    assert!(
        drifted.contains("repair the frontmatter"),
        "schema drift must advise frontmatter repair: {drifted}"
    );
    assert!(!drifted.contains("doc import"), "{drifted}");
    let foreign = err
        .lines()
        .find(|line| line.contains("foreign.md"))
        .unwrap_or_else(|| panic!("foreign doc reported: {err}"));
    assert!(
        foreign.contains("run `nask doc import` to convert"),
        "foreign docs keep the import hint: {foreign}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_import_dry_run_reports_without_writing() {
    let dir = temp_dir("import-dry-run");
    init_ok(&dir);
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(docs_file(&dir, "legacy"), "# Legacy\n\nBody.\n").unwrap();
    let before = fs::read(docs_file(&dir, "legacy")).unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "import", "legacy.md", "--dry-run"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "dry-run must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("dry-run") && stdout.contains("legacy.md"),
        "dry-run reports the pending import: {stdout}"
    );
    assert_eq!(
        fs::read(docs_file(&dir, "legacy")).unwrap(),
        before,
        "dry-run must not modify the file"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_import_already_doc_is_noop_and_bad_files_error() {
    let dir = temp_dir("import-noop-cli");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Existing", "# Existing\n");

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "import", "knowledge/existing.md"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("already a doc"),
        "re-import of a nask doc is a no-op"
    );

    // A missing file errors clearly.
    let missing = nask()
        .current_dir(&dir)
        .args(["doc", "import", "nope.md"])
        .output()
        .unwrap();
    assert!(!missing.status.success(), "missing file must error");
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("nope.md"),
        "error names the file"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_import_requires_at_least_one_path() {
    let dir = temp_dir("import-no-path");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args(["doc", "import"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "import without a path must fail");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("PATH"),
        "the error should identify the required path: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// doc import: no section backfill by default; --skeleton-only backfills
// bare headings (no template prose) + verbose per-file report
// ---------------------------------------------------------------------------

#[test]
fn doc_import_default_preserves_body_and_flag_backfills_sections() {
    let dir = temp_dir("import-backfill-cli");
    init_ok(&dir);
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(
        docs_file(&dir, "typed"),
        "---\ntype: doc\ntitle: Typed\n---\n\n# Typed\n\nContent.\n",
    )
    .unwrap();

    // Default: no sections added; the report is verbose (type + detail).
    // The typed file has `type:` set but is missing auto fields, so
    // the import takes the overwrite path and requires a caller version.
    // Read the file first to obtain the version token.
    let typed_version = cli_doc_version(&dir, "typed.md");
    let plain = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "import",
            "typed.md",
            "--expect-version",
            &typed_version,
        ])
        .output()
        .unwrap();
    assert!(
        plain.status.success(),
        "import: {}",
        String::from_utf8_lossy(&plain.stderr)
    );
    let out = String::from_utf8_lossy(&plain.stdout);
    assert!(out.contains("type: doc"), "report carries the type: {out}");
    assert!(
        out.contains("frontmatter added:"),
        "per-file detail present: {out}"
    );
    assert!(out.contains("imported 1 file(s)"), "summary line: {out}");
    let text = fs::read_to_string(docs_file(&dir, "typed")).unwrap();
    assert!(
        !text.contains("## Summary"),
        "no backfill by default: {text}"
    );

    // With --skeleton-only the missing required sections are backfilled
    // as bare headings and named in the report. Re-read the version
    // because the previous import already wrote the file.
    let typed_version_after = cli_doc_version(&dir, "typed.md");
    let with_flag = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "import",
            "knowledge/typed.md",
            "--skeleton-only",
            "--expect-version",
            &typed_version_after,
        ])
        .output()
        .unwrap();
    assert!(with_flag.status.success());
    let out = String::from_utf8_lossy(&with_flag.stdout);
    assert!(
        out.contains("sections added:") && out.contains("Summary"),
        "report names the added sections: {out}"
    );
    let text = fs::read_to_string(docs_file(&dir, "typed")).unwrap();
    assert!(text.contains("## Summary"), "backfilled: {text}");
    assert!(text.contains("## Related"), "backfilled: {text}");
    assert!(
        !text.contains("<2-4 sentences") && !text.contains("why this note exists"),
        "skeleton-only never inserts template placeholder prose: {text}"
    );

    // --raw imports as the shape-free caliber: no sections, no prose.
    fs::write(
        docs_file(&dir, "shape-free"),
        "# Shape free\n\nArbitrary text.\n",
    )
    .unwrap();
    let raw = nask()
        .current_dir(&dir)
        .args(["doc", "import", "shape-free.md", "--raw"])
        .output()
        .unwrap();
    assert!(
        raw.status.success(),
        "raw import: {}",
        String::from_utf8_lossy(&raw.stderr)
    );
    let out = String::from_utf8_lossy(&raw.stdout);
    assert!(out.contains("type: raw"), "report carries raw: {out}");
    let raw_text = fs::read_to_string(docs_file(&dir, "shape-free")).unwrap();
    assert!(raw_text.contains("type: \"raw\""), "{raw_text}");
    assert!(
        !raw_text.contains("## Summary"),
        "raw is shape-free: {raw_text}"
    );
    assert!(raw_text.contains("Arbitrary text."), "{raw_text}");

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// doc category get/set
// ---------------------------------------------------------------------------

#[test]
fn doc_category_set_moves_a_self_referencing_note_and_rewrites_its_link() {
    // The checked category arm must succeed when the moved document is in
    // its own rewrite set: the final write carries the rewritten body and
    // the token of the bytes the batch wrote, not the caller's.
    let dir = temp_dir("doc-category-self-ref");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "research-note",
            "--title",
            "Self Note",
            "--category",
            "standards",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let source = dir.join("docs/research/standards/self-note.md");
    let text = fs::read_to_string(&source).unwrap();
    fs::write(
        &source,
        format!("{text}- [[docs/research/standards/self-note]]\n"),
    )
    .unwrap();

    let version = cli_doc_version(&dir, "self-note");
    let set = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "category",
            "set",
            "self-note",
            "--expect-version",
            &version,
            "projects",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "a self-referencing category move must exit 0: {}",
        String::from_utf8_lossy(&set.stderr)
    );

    let moved = dir.join("docs/research/projects/self-note.md");
    assert!(moved.is_file(), "the document moved");
    assert!(!source.exists(), "no copy is left at the source");
    let moved_text = fs::read_to_string(&moved).unwrap();
    assert!(
        moved_text.contains("[[docs/research/projects/self-note]]"),
        "the self reference moved with the document: {moved_text}"
    );

    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint", "docs"])
        .output()
        .unwrap();
    assert!(
        lint.status.success(),
        "the move leaves the vault lint-clean: {}{}",
        String::from_utf8_lossy(&lint.stdout),
        String::from_utf8_lossy(&lint.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

/// Create a research note at `docs/research/tooling/span-target.md` and
/// return the vault-relative path the category matrix moves.
fn create_category_matrix_target(dir: &std::path::Path) -> std::path::PathBuf {
    let create = nask()
        .current_dir(dir)
        .args([
            "doc",
            "create",
            "--type",
            "research-note",
            "--title",
            "Span Target",
            "--category",
            "tooling",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create the moved note: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    dir.join("docs/research/tooling/span-target.md")
}

/// A docs-tree doc whose managed comment thread carries `reference`.
fn create_comment_span_linker(dir: &std::path::Path, title: &str, reference: &str) {
    let create = nask()
        .current_dir(dir)
        .args(["doc", "create", "--type", "doc", "--title", title])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create the linker: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let stem = title.to_lowercase().replace(' ', "-");
    let comment = nask()
        .current_dir(dir)
        .args(["doc", "comment", "add", &stem, "--body", reference])
        .output()
        .unwrap();
    assert!(
        comment.status.success(),
        "add the comment: {}",
        String::from_utf8_lossy(&comment.stderr)
    );
}

/// Run `doc category set` for the matrix target and return
/// `(exit code, stdout, stderr)`.
fn run_category_move(dir: &std::path::Path) -> (Option<i32>, String, String) {
    let version = cli_doc_version(dir, "span-target");
    let out = nask()
        .current_dir(dir)
        .args([
            "doc",
            "category",
            "set",
            "span-target",
            "projects",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn doc_category_set_reports_the_reference_states_non_exclusively() {
    // The category move reports the same account the rename does: touched
    // files, parse and lint state, and the inbound files that still name
    // its previous path. Table-driven over the reachable states.
    struct Row {
        name: &'static str,
        build: fn(&std::path::Path),
        resolved: usize,
        unresolved: usize,
        exit: i32,
    }
    let rows = [
        Row {
            name: "protected-only",
            build: |dir| {
                create_category_matrix_target(dir);
                create_comment_span_linker(
                    dir,
                    "Span Only Linker",
                    "See [[docs/research/tooling/span-target]] for details.",
                );
            },
            resolved: 0,
            unresolved: 1,
            exit: 2,
        },
        Row {
            name: "mixed doc",
            build: |dir| {
                create_category_matrix_target(dir);
                create_doc_with_body(
                    dir,
                    "doc",
                    "Planned Linker",
                    "# Planned Linker\n\n- [Span Target](docs/research/tooling/span-target.md)\n",
                );
                create_comment_span_linker(
                    dir,
                    "Span Only Linker",
                    "See [[docs/research/tooling/span-target]] for details.",
                );
            },
            resolved: 1,
            unresolved: 1,
            exit: 2,
        },
        Row {
            name: "id-only",
            build: |dir| {
                let note = create_category_matrix_target(dir);
                let text = fs::read_to_string(&note).unwrap();
                let id = text
                    .lines()
                    .find_map(|line| line.strip_prefix("id: "))
                    .map(|id| id.trim().trim_matches('"').to_string())
                    .expect("the note carries an id");
                create_doc_with_body(
                    dir,
                    "doc",
                    "Id Linker",
                    &format!("# Id Linker\n\n- [[{id}]]\n"),
                );
            },
            resolved: 0,
            unresolved: 0,
            exit: 0,
        },
    ];
    for row in rows {
        let dir = temp_dir(&format!(
            "doc-category-matrix-{}",
            row.name.replace(' ', "-")
        ));
        init_ok(&dir);
        (row.build)(&dir);

        let (code, stdout, stderr) = run_category_move(&dir);

        assert_eq!(
            code,
            Some(row.exit),
            "{}: stdout {stdout} stderr {stderr}",
            row.name
        );
        let expected = format!(
            "files: {} resolved, {} unresolved",
            row.resolved, row.unresolved
        );
        assert!(
            stdout.contains(&expected),
            "{}: the report line reads {expected:?}: {stdout}",
            row.name
        );
        // The observable invariant: a clean account exits 0, and an
        // incomplete verification never does.
        let incomplete = stdout.contains("verification: incomplete");
        assert_eq!(
            code == Some(0),
            row.unresolved == 0 && !incomplete,
            "{}: all_resolved mirrors the account: {stdout}",
            row.name
        );
        assert!(
            dir.join("docs/research/projects/span-target.md").is_file(),
            "{}: the move landed",
            row.name
        );
        if row.unresolved > 0 {
            assert!(
                stderr.contains("the move committed")
                    && stderr.contains("docs/knowledge/span-only-linker.md"),
                "{}: the notice states the committed move and names the file: {stderr}",
                row.name
            );
        }
        fs::remove_dir_all(&dir).ok();
    }
}

/// A research note at `docs/research/tooling/forward-note.md` whose
/// `## Related` list carries a source-relative link to `neighbour.md`
/// beside it, and whose managed `## Comments` section carries a copy of the
/// same destination.
fn create_forward_linked_note(dir: &std::path::Path) {
    fs::create_dir_all(dir.join("docs/research/tooling")).unwrap();
    fs::write(
        dir.join("docs/research/tooling/neighbour.md"),
        "---\nid: NASK-nbr901\ntype: doc\ntitle: Neighbour\ncreated: 2026-01-01T00:00:00Z\n\
         updated: 2026-01-01T00:00:00Z\n---\n\n# Neighbour\n",
    )
    .unwrap();
    let comment = nask_core::comment::comment_add(
        "",
        "[Neighbour copy](neighbour.md)",
        "cli-tester",
        "2026-01-01T00:00:00Z",
        None,
    )
    .unwrap()
    .text;
    fs::write(
        dir.join("docs/research/tooling/forward-note.md"),
        format!(
            "---\nid: NASK-fwd901\ntype: research-note\ntitle: Forward Note\n\
             category: tooling\ncreated: 2026-01-01T00:00:00Z\n\
             updated: 2026-01-01T00:00:00Z\n---\n\n\
             ## Forward Note\n\n### Summary\n\ns\n\n### Research Questions\n\nq\n\n\
             ### Methodology\n\nm\n\n### Findings\n\nf\n\n### Recommendations\n\nr\n\n\
             ### Trade-offs\n\nt\n\n### Open Questions\n\no\n\n### Sources\n\nsrc\n\n\
             ## Related\n\n- [Neighbour](neighbour.md)\n\n{comment}"
        ),
    )
    .unwrap();
}

#[test]
fn doc_category_set_reports_the_moved_document_unresolved_with_the_exact_notice() {
    // A category move re-anchors the moved body's own forward links in the
    // same write, and a destination the managed `## Comments` span keeps
    // verbatim leaves the MOVED DOCUMENT itself unresolved — at its
    // destination. The notice is direction-neutral and names it; the exit
    // code is non-zero.
    let dir = temp_dir("doc-category-forward-reanchor");
    init_ok(&dir);
    create_forward_linked_note(&dir);
    let version = cli_doc_version(&dir, "forward-note");

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "category",
            "set",
            "forward-note",
            "projects",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let landed = dir.join("docs/research/projects/forward-note.md");

    assert_eq!(
        out.status.code(),
        Some(2),
        "a failed link check is non-zero: stdout {stdout} stderr {stderr}"
    );
    assert!(
        stdout.contains("files: 0 resolved, 1 unresolved"),
        "the moved document is counted once, downwards: {stdout}"
    );
    let expected = format!(
        "the move committed: the document is at {}; these files still carry a reference the move \
         could not rewrite: docs/research/projects/forward-note.md",
        landed.display()
    );
    assert!(
        stderr.contains(&expected),
        "the notice is exact and direction-neutral: {stderr}"
    );
    let text = fs::read_to_string(&landed).unwrap();
    assert!(
        text.contains("- [Neighbour](../tooling/neighbour.md)"),
        "the writable forward link is re-anchored from the destination: {text}"
    );
    assert!(
        text.contains("[Neighbour copy](neighbour.md)"),
        "the managed comment copy stays byte-identical: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_category_set_leaves_a_protected_reference_byte_identical() {
    // The report names the file; the file itself is not touched: a
    // managed comment span is verbatim content the move may never rewrite.
    let dir = temp_dir("doc-category-protected-bytes");
    init_ok(&dir);
    create_category_matrix_target(&dir);
    create_comment_span_linker(
        &dir,
        "Span Only Linker",
        "See [[docs/research/tooling/span-target]] for details.",
    );
    let linker = docs_file(&dir, "span-only-linker");
    let before = fs::read(&linker).unwrap();

    let (code, stdout, _stderr) = run_category_move(&dir);

    assert_eq!(code, Some(2), "the report fails the link check: {stdout}");
    assert_eq!(
        fs::read(&linker).unwrap(),
        before,
        "the managed span stays byte-identical"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The `id:` a created doc carries, read from its file.
fn cli_doc_id(dir: &std::path::Path, rel: &str) -> String {
    let path = dir.join(rel);
    let path = if path.is_file() {
        path
    } else {
        let stem = rel
            .rsplit('/')
            .next()
            .unwrap_or(rel)
            .trim_end_matches(".md");
        docs_file(dir, stem)
    };
    let text = fs::read_to_string(&path).unwrap();
    text.lines()
        .find_map(|line| line.strip_prefix("id: "))
        .map(|id| id.trim().trim_matches('"').to_string())
        .expect("the doc carries an id")
}

/// Add `reference` as a managed comment to an existing doc through the CLI.
fn add_doc_comment(dir: &std::path::Path, stem: &str, reference: &str) {
    let comment = nask()
        .current_dir(dir)
        .args(["doc", "comment", "add", stem, "--body", reference])
        .output()
        .unwrap();
    assert!(
        comment.status.success(),
        "add the comment: {}",
        String::from_utf8_lossy(&comment.stderr)
    );
}

#[test]
fn doc_category_set_preserves_the_references_the_move_leaves_valid() {
    // Written form first: on a category move the stem never changes and
    // the moved document's own relative spelling keeps naming it, so a
    // reference whose post-move form is byte-identical is preserved —
    // inside a managed span or not. The account carries no unresolved
    // file and the command exits 0.
    struct Row {
        name: &'static str,
        build: fn(&std::path::Path) -> Option<std::path::PathBuf>,
        resolved: usize,
        unresolved: usize,
        probe: Option<(&'static str, &'static str)>,
        links: Option<&'static str>,
    }
    let rows = [
        Row {
            name: "stem in a managed span",
            build: |dir| {
                create_category_matrix_target(dir);
                create_comment_span_linker(dir, "Span Only Linker", "See [[span-target]] here.");
                Some(docs_file(dir, "span-only-linker"))
            },
            resolved: 0,
            unresolved: 0,
            probe: None,
            links: Some("docs/knowledge/span-only-linker.md"),
        },
        Row {
            name: "id in a managed span",
            build: |dir| {
                let note = create_category_matrix_target(dir);
                let id = cli_doc_id(dir, "docs/research/tooling/span-target.md");
                assert!(note.is_file(), "the note exists");
                create_comment_span_linker(dir, "Span Only Linker", &format!("See [[{id}]] here."));
                Some(docs_file(dir, "span-only-linker"))
            },
            resolved: 0,
            unresolved: 0,
            probe: None,
            links: Some("docs/knowledge/span-only-linker.md"),
        },
        Row {
            name: "external URL in a managed span",
            build: |dir| {
                create_category_matrix_target(dir);
                create_comment_span_linker(
                    dir,
                    "Span Only Linker",
                    "[Example](https://example.com/span-target)",
                );
                Some(docs_file(dir, "span-only-linker"))
            },
            resolved: 0,
            unresolved: 0,
            probe: None,
            links: None,
        },
        Row {
            name: "body path link and a span stem link",
            build: |dir| {
                create_category_matrix_target(dir);
                create_doc_with_body(
                    dir,
                    "doc",
                    "Mixed Linker",
                    "# Mixed Linker\n\n- [[docs/research/tooling/span-target]]\n",
                );
                add_doc_comment(dir, "mixed-linker", "See [[span-target]] here.");
                None
            },
            resolved: 1,
            unresolved: 0,
            probe: Some(("docs/knowledge/mixed-linker.md", "[[span-target]]")),
            links: Some("docs/knowledge/mixed-linker.md"),
        },
        Row {
            name: "self stem in the moved document's own span",
            build: |dir| {
                create_category_matrix_target(dir);
                add_doc_comment(dir, "span-target", "See [[span-target]] for details.");
                None
            },
            resolved: 0,
            unresolved: 0,
            probe: Some((
                "docs/research/projects/span-target.md",
                "See [[span-target]] for details.",
            )),
            links: None,
        },
        Row {
            name: "span reference already in its post-move written form",
            build: |dir| {
                create_category_matrix_target(dir);
                add_doc_comment(dir, "span-target", "[Self](./span-target.md)");
                None
            },
            resolved: 0,
            unresolved: 0,
            probe: Some((
                "docs/research/projects/span-target.md",
                "[Self](./span-target.md)",
            )),
            links: None,
        },
    ];
    for row in rows {
        let dir = temp_dir(&format!(
            "doc-category-written-form-{}",
            row.name.replace(' ', "-")
        ));
        init_ok(&dir);
        let snapshot = (row.build)(&dir).map(|path| (path.clone(), fs::read(&path).unwrap()));

        let (code, stdout, stderr) = run_category_move(&dir);

        assert_eq!(code, Some(0), "{}: {stdout}{stderr}", row.name);
        let expected = format!(
            "files: {} resolved, {} unresolved",
            row.resolved, row.unresolved
        );
        assert!(
            stdout.contains(&expected),
            "{}: the report line reads {expected:?}: {stdout}",
            row.name
        );
        assert_eq!(
            code == Some(0),
            row.unresolved == 0 && !stdout.contains("verification: incomplete"),
            "{}: all_resolved mirrors the account: {stdout}",
            row.name
        );
        assert!(
            !stderr.contains("the move committed"),
            "{}: a clean account carries no notice: {stderr}",
            row.name
        );
        if let Some((path, before)) = snapshot {
            assert_eq!(
                fs::read(&path).unwrap(),
                before,
                "{}: {} stays byte-identical",
                row.name,
                path.display()
            );
        }
        let moved = dir.join("docs/research/projects/span-target.md");
        assert!(moved.is_file(), "{}: the move landed", row.name);
        if let Some((rel, probe)) = row.probe {
            let text = fs::read_to_string(dir.join(rel)).unwrap();
            assert!(
                text.contains(probe),
                "{}: {rel} carries {probe:?}: {text}",
                row.name
            );
        }
        if let Some(rel) = row.links {
            let links = nask()
                .current_dir(&dir)
                .args(["doc", "links", rel])
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&links.stdout);
            let link_err = String::from_utf8_lossy(&links.stderr);
            assert!(
                text.contains("dangling: (none)"),
                "{}: the untouched reference does not dangle: {text}{link_err}",
                row.name
            );
        }
        fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn doc_rename_protects_only_the_references_it_invalidates() {
    // The rename side of the same rule: the stem and the path change, so a
    // non-id span reference is protected and the report names it — at the
    // destination when the travelled document is the moved one. The id and
    // the external URL are not counted at all.
    struct Row {
        name: &'static str,
        build: fn(&std::path::Path),
        resolved: usize,
        unresolved: usize,
        named: Option<&'static str>,
    }
    let rows = [
        Row {
            name: "id in a managed span",
            build: |dir| {
                create_doc_with_body(dir, "doc", "Anchor", "# Anchor\n\nbody\n");
                let id = cli_doc_id(dir, "docs/knowledge/anchor.md");
                create_doc_with_body(dir, "doc", "Span Linker", "# Span Linker\n\nbody\n");
                add_doc_comment(dir, "span-linker", &format!("See [[{id}]] for details."));
            },
            resolved: 0,
            unresolved: 0,
            named: None,
        },
        Row {
            name: "external URL in a managed span",
            build: |dir| {
                create_doc_with_body(dir, "doc", "Anchor", "# Anchor\n\nbody\n");
                create_doc_with_body(dir, "doc", "Span Linker", "# Span Linker\n\nbody\n");
                add_doc_comment(dir, "span-linker", "[Example](https://example.com/anchor)");
            },
            resolved: 0,
            unresolved: 0,
            named: None,
        },
        Row {
            name: "self stem in the moved document's own span",
            build: |dir| {
                create_doc_with_body(dir, "doc", "Anchor", "# Anchor\n\nbody\n");
                add_doc_comment(dir, "anchor", "See [[anchor]] here.");
            },
            resolved: 0,
            unresolved: 1,
            named: Some("docs/anchor-new.md"),
        },
    ];
    for row in rows {
        let dir = temp_dir(&format!(
            "doc-rename-written-form-{}",
            row.name.replace(' ', "-")
        ));
        init_ok(&dir);
        (row.build)(&dir);
        let version = cli_doc_version(&dir, "anchor.md");

        let out = nask()
            .current_dir(&dir)
            .args([
                "doc",
                "rename",
                "anchor.md",
                "--new-stem",
                "anchor-new",
                "--expect-version",
                &version,
            ])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);

        let expected = format!(
            "files: {} resolved, {} unresolved",
            row.resolved, row.unresolved
        );
        assert!(
            stdout.contains(&expected),
            "{}: the report line reads {expected:?}: {stdout}",
            row.name
        );
        assert_eq!(
            out.status.code(),
            Some(if row.unresolved == 0 { 0 } else { 2 }),
            "{}: the exit code encodes all_resolved: {stdout}{stderr}",
            row.name
        );
        match row.named {
            Some(named) => assert!(
                stderr.contains("the rename committed") && stderr.contains(named),
                "{}: the notice names {named}: {stderr}",
                row.name
            ),
            None => assert!(
                !stderr.contains("the rename committed"),
                "{}: a clean account carries no notice: {stderr}",
                row.name
            ),
        }
        assert!(docs_file(&dir, "anchor-new").is_file(), "{}", row.name);
        fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn doc_category_get_and_set_move_the_file() {
    let dir = temp_dir("doc-category-cli");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "research-note",
            "--title",
            "Categorized",
            "--category",
            "standards",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );

    // get prints the category (the SHA-256 version token is appended as
    // a footer so a human or scraper can pipe it into a subsequent
    // mutating call).
    let get = nask()
        .current_dir(&dir)
        .args(["doc", "category", "get", "categorized"])
        .output()
        .unwrap();
    assert!(get.status.success());
    let stdout = String::from_utf8_lossy(&get.stdout);
    let trimmed = stdout.trim_end();
    let (body, version_line) = trimmed.rsplit_once('\n').unwrap_or((trimmed, ""));
    assert_eq!(body, "standards", "get prints the category");
    assert!(
        version_line.starts_with("version: sha256:"),
        "get must end with version footer: {stdout}"
    );
    assert!(
        dir.join("docs/research/standards/categorized.md").is_file(),
        "doc lives in its category subdir"
    );

    // set moves the file and reports moved-from/moved-to.
    let version = read_doc_version(&dir, "categorized");
    let set = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "category",
            "set",
            "categorized",
            "--expect-version",
            &version,
            "projects",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "set: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    let stdout = String::from_utf8_lossy(&set.stdout);
    assert!(
        stdout.contains("moved") && stdout.contains("standards") && stdout.contains("projects"),
        "reports the move: {stdout}"
    );
    assert!(
        !dir.join("docs/research/standards/categorized.md").exists(),
        "old path gone"
    );
    let moved = dir.join("docs/research/projects/categorized.md");
    assert!(moved.is_file(), "moved into the new category subdir");
    let text = fs::read_to_string(&moved).unwrap();
    assert!(
        text.contains("category: \"projects\""),
        "frontmatter updated: {text}"
    );
    assert!(text.contains("updated:"), "auto fields refreshed");
    assert!(!text.contains("content_hash"), "{text}");

    // Setting the same category again is a no-op.
    let version = read_doc_version(&dir, "categorized");
    let noop = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "category",
            "set",
            "categorized",
            "--expect-version",
            &version,
            "projects",
        ])
        .output()
        .unwrap();
    assert!(noop.status.success());
    assert!(
        String::from_utf8_lossy(&noop.stdout).contains("unchanged"),
        "no-op: {}",
        String::from_utf8_lossy(&noop.stdout)
    );

    // An unsafe category is a loud error.
    let version = read_doc_version(&dir, "categorized");
    let bad = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "category",
            "set",
            "categorized",
            "--expect-version",
            &version,
            "../escape",
        ])
        .output()
        .unwrap();
    assert!(!bad.status.success(), "traversal category must fail");
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("invalid category"),
        "loud error: {}",
        String::from_utf8_lossy(&bad.stderr)
    );

    // Category operations on a non-research-note doc error loudly.
    create_doc_with_body(&dir, "doc", "Plain", "# Plain\n");
    let wrong = nask()
        .current_dir(&dir)
        .args(["doc", "category", "get", "plain"])
        .output()
        .unwrap();
    assert!(!wrong.status.success());
    assert!(
        String::from_utf8_lossy(&wrong.stderr).contains("research-note"),
        "research-note-only: {}",
        String::from_utf8_lossy(&wrong.stderr)
    );

    fs::remove_dir_all(&dir).ok();
}
// ---------------------------------------------------------------------------
// doc import: partial/unknown frontmatter fallback
// ---------------------------------------------------------------------------

#[test]
fn doc_import_falls_back_for_partial_and_unknown_frontmatter() {
    let dir = temp_dir("import-fallback-cli");
    init_ok(&dir);
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(
        docs_file(&dir, "unknown"),
        "---\ntype: foobar\ntitle: Strange\n---\n\n# Strange\n\nBody.\n",
    )
    .unwrap();
    fs::write(
        docs_file(&dir, "research-note"),
        "---\ntype: research-note\ntitle: No Category\n---\n\n# No Category\n\nBody.\n",
    )
    .unwrap();

    let unknown_version = cli_doc_version(&dir, "unknown.md");
    let note_version = cli_doc_version(&dir, "research-note.md");
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "import",
            "unknown.md",
            "research-note.md",
            "--expect-version",
            &unknown_version,
            "--expect-version",
            &note_version,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "partial/unknown frontmatter must import: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    // The verbose report shows the fallback type and the preserved keys.
    assert!(
        stdout.contains("type: doc"),
        "fallback type in report: {stdout}"
    );
    assert!(
        stdout.contains("original_type"),
        "original type key reported: {stdout}"
    );
    assert!(
        stdout.contains("category"),
        "default category key reported: {stdout}"
    );
    assert!(stdout.contains("imported 2 file(s)"), "summary: {stdout}");

    let unknown = fs::read_to_string(docs_file(&dir, "unknown")).unwrap();
    assert!(
        unknown.contains("original_type: \"foobar\""),
        "preserved: {unknown}"
    );
    let note = fs::read_to_string(docs_file(&dir, "research-note")).unwrap();
    assert!(
        note.contains("category: \"projects\""),
        "default category: {note}"
    );

    // Conformance: schema/FRONTMATTER clean after import. SECTIONS
    // findings are the documented acceptable finding until
    // --skeleton-only backfills them (no sections were added here);
    // `--schema-only` asserts exactly that gate — the
    // aggregate gate would fail on the SECTIONS findings.
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate", "--schema-only"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "schema validation passes after fallback import: {}",
        String::from_utf8_lossy(&validate.stderr)
    );

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// doc rename: the CLI/MCP boundary requires a caller `--expect-version`
// token. The core seam validates the token against the current doc,
// rewrites every inbound
// wikilink/markdown_link atomically (per-file versioned writes that
// abort the rename on any stale inbound file), then renames the
// target doc to the new stem.
// ---------------------------------------------------------------------------

#[test]
fn doc_rename_rejects_missing_version() {
    let dir = temp_dir("doc-rename-cli-missing");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Lonely", "# Lonely\n\nbody\n");

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "rename", "lonely.md", "--new-stem", "renamed"])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "rename without --version must fail: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("version"),
        "missing-version error must mention version: {stderr}"
    );
    assert!(
        docs_file(&dir, "lonely").is_file(),
        "no rename must happen on missing version"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_rename_rejects_stale_version_before_rename() {
    let dir = temp_dir("doc-rename-cli-stale");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Stale Renamable",
        "# Stale Renamable\n\nbody\n",
    );
    let pre_version = cli_doc_version(&dir, "stale-renamable.md");

    // External edit invalidates the captured version.
    let path = docs_file(&dir, "stale-renamable");
    let external = fs::read_to_string(&path)
        .unwrap()
        .replace("body", "external edit");
    fs::write(&path, &external).unwrap();

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "stale-renamable.md",
            "--new-stem",
            "renamed",
            "--expect-version",
            &pre_version,
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "rename with stale version must fail: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("stale"), "{stderr}");
    assert!(stderr.contains("re-read"), "{stderr}");
    assert!(path.is_file(), "no rename must happen on stale version");
    let on_disk = fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains("external edit"), "{on_disk}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_rename_succeeds_and_rewrites_inbound_wikilinks() {
    let dir = temp_dir("doc-rename-cli-success");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Anchor", "# Anchor\n\nbody\n");
    let anchor_version = cli_doc_version(&dir, "anchor.md");

    // Inbound files that link to the anchor via wikilink stem.
    for title in ["Source A", "Source B"] {
        let body = format!("# {title}\n\nlinks to [[anchor]]\n");
        create_doc_with_body(&dir, "doc", title, &body);
    }

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "anchor.md",
            "--new-stem",
            "renamed-anchor",
            "--expect-version",
            &anchor_version,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "rename must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("renamed-anchor.md"),
        "rename reports the new path: {stdout}"
    );
    assert!(
        docs_file(&dir, "renamed-anchor").is_file(),
        "new path must exist"
    );
    assert!(
        !dir.join("docs/knowledge/anchor.md").is_file(),
        "old path must be gone"
    );

    // Every inbound link was rewritten to the new stem.
    for stem in ["source-a", "source-b"] {
        let text = fs::read_to_string(dir.join(format!("docs/knowledge/{stem}.md"))).unwrap();
        assert!(
            text.contains("[[renamed-anchor]]"),
            "inbound link must rewrite to the new stem: {text}"
        );
        assert!(
            !text.contains("[[anchor]]"),
            "old stem must be gone from inbound: {text}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_rename_prints_verification_report() {
    // The CLI rename outcome is a verification report — it
    // names every touched file and reports reparse/lint/link/version so
    // the agent always sees the bookkeeping edit "compiled".
    let dir = temp_dir("doc-rename-cli-report");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Anchor", "# Anchor\n\nbody\n");
    let anchor_version = cli_doc_version(&dir, "anchor.md");
    for title in ["Source A", "Source B"] {
        let body = format!("# {title}\n\nlinks to [[anchor]]\n");
        create_doc_with_body(&dir, "doc", title, &body);
    }

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "anchor.md",
            "--new-stem",
            "renamed-anchor",
            "--expect-version",
            &anchor_version,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "rename must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("renamed -> ") && stdout.contains("renamed-anchor.md"),
        "rename reports the new path: {stdout}"
    );
    assert!(
        stdout.contains("touched: 3 files"),
        "report names the doc + both inbound files: {stdout}"
    );
    assert!(
        stdout.contains("reparse: ok"),
        "report shows the re-parse result: {stdout}"
    );
    assert!(
        stdout.contains("files: 2 resolved, 0 unresolved"),
        "report shows the link verification: {stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line == "markdown lint: 0 new findings"),
        "report shows the lint verification under its markdown lint label: {stdout}"
    );
    assert!(
        stdout.contains("version: sha256:"),
        "report carries the new version token: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_rename_counts_a_managed_comment_reference_unresolved() {
    // A reference inside a managed comment span is verbatim content the
    // move may not rewrite, and the graph masks the span. The report must
    // still name the file and fail — the rename exits non-zero rather than
    // claiming a clean move.
    let dir = temp_dir("doc-rename-cli-masked-comment");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Anchor", "# Anchor\n\nbody\n");
    create_doc_with_body(&dir, "doc", "Span Linker", "# Span Linker\n\nbody\n");
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "span-linker",
            "--body",
            "See [[anchor]] for details.",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "comment add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let version = cli_doc_version(&dir, "anchor.md");

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "anchor.md",
            "--new-stem",
            "anchor-new",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "a stale protected reference must fail the report: {stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("files: 0 resolved, 1 unresolved"),
        "the report counts the file: {stdout}"
    );
    assert!(
        stderr.contains("the rename committed") && stderr.contains("docs/knowledge/span-linker.md"),
        "the notice names the file whose comment still points at the old stem: {stderr}"
    );
    let span = fs::read_to_string(docs_file(&dir, "span-linker")).unwrap();
    assert!(
        span.contains("See [[anchor]] for details."),
        "the managed comment stays verbatim: {span}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn doc_rename_reports_a_partial_move_when_the_landing_fails_after_the_rewrites() {
    // The inbound batch commits before the move. A move that then cannot
    // land is a partial effect: the CLI must report the state it left, the
    // completed phase, and the retry token — never a bare error.
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("doc-rename-cli-partial-landing");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Anchor", "# Anchor\n\nbody\n");
    let register = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "raw",
            "--title",
            "Agent guide",
            "--path",
            "AGENTS.md",
        ])
        .output()
        .unwrap();
    assert!(
        register.status.success(),
        "register: {}",
        String::from_utf8_lossy(&register.stderr)
    );
    let agents = dir.join("AGENTS.md");
    let text = fs::read_to_string(&agents).unwrap();
    fs::write(&agents, format!("{text}\nSee [[anchor]]\n")).unwrap();
    let version = cli_doc_version(&dir, "anchor.md");
    let docs = dir.join("docs");
    let mode = |bits: u32| {
        let mut permissions = fs::metadata(&docs).unwrap().permissions();
        permissions.set_mode(bits);
        fs::set_permissions(&docs, permissions).unwrap();
    };
    mode(0o555);

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "anchor.md",
            "--new-stem",
            "anchor-new",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();
    mode(0o755);

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("move: partial"),
        "the partial state is named: {stdout}"
    );
    assert!(
        stdout.contains("completed: inbound_rewrites"),
        "the completed phase is carried: {stdout}"
    );
    assert!(
        stdout.contains("version: sha256:"),
        "the retry token is carried: {stdout}"
    );
    assert!(
        stderr.contains("the move did not complete") && stderr.contains("retry version: sha256:"),
        "the notice states the partial effect and the retry token: {stderr}"
    );
    assert!(
        docs_file(&dir, "anchor").is_file(),
        "the document never moved"
    );
    let agents = fs::read_to_string(&agents).unwrap();
    assert!(
        agents.contains("[[anchor-new]]"),
        "the inbound rewrite committed before the failure: {agents}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// Every directory under `issues/`, deepest last, as `(path, old mode)`.
fn issue_directories(dir: &std::path::Path) -> Vec<(std::path::PathBuf, u32)> {
    use std::os::unix::fs::PermissionsExt;
    fn walk(root: &std::path::Path, out: &mut Vec<(std::path::PathBuf, u32)>) {
        for entry in fs::read_dir(root).expect("issues directory reads") {
            let path = entry.expect("issues entry").path();
            if path.is_dir() {
                walk(&path, out);
                out.push((
                    path.clone(),
                    fs::metadata(&path)
                        .expect("dir metadata")
                        .permissions()
                        .mode(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(&dir.join("issues"), &mut out);
    out
}

#[test]
fn a_partial_move_renders_a_wrapped_io_cause_with_one_prefix() {
    // The batch's issue-keyed write is the failure: its directory is
    // read-only, so the checked write reports an I/O cause that is itself
    // already rendered as `io error: ...`. The CLI must print that cause
    // ONCE — `io error: io error:` is the defect this pins.
    let dir = temp_dir("doc-rename-cli-partial-io-prefix");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Anchor", "# Anchor\n\nbody\n");
    create_doc_with_body(&dir, "doc", "Doc Linker", "# Doc Linker\n\n[[anchor]]\n");
    let issue = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Issue linker",
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(b"See [[anchor]]")?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(
        issue.status.success(),
        "issue create: {}",
        String::from_utf8_lossy(&issue.stderr)
    );
    let version = cli_doc_version(&dir, "anchor.md");

    let directories = issue_directories(&dir);
    assert!(
        !directories.is_empty(),
        "the issues tree carries directories"
    );
    let readonly = |path: &std::path::Path, mode: u32| {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path).expect("metadata").permissions();
        permissions.set_mode(mode);
        fs::set_permissions(path, permissions).expect("set mode");
    };
    for (path, _) in &directories {
        readonly(path, 0o555);
    }

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "anchor.md",
            "--new-stem",
            "anchor-new",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();
    for (path, mode) in &directories {
        readonly(path, *mode);
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("move: partial"),
        "the partial state is named: {stdout}"
    );
    let error_line = stdout
        .lines()
        .find(|line| line.starts_with("error: "))
        .unwrap_or_else(|| panic!("the porcelain carries the cause: {stdout}"));
    assert_eq!(
        error_line.matches("io error:").count(),
        1,
        "the cause is rendered once: {error_line}"
    );
    assert_eq!(
        stderr.matches("io error:").count(),
        1,
        "the notice renders the cause once: {stderr}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_zero_effect_category_failure_is_an_ordinary_rejection_on_the_cli() {
    // Nothing was written before the landing failed, so the typed partial
    // channel must not appear: the porcelain reports the ordinary error.
    let dir = temp_dir("doc-category-cli-zero-effect");
    init_ok(&dir);
    create_doc_with_body(&dir, "research-note", "Note", "# Note\n\nbody\n");
    fs::write(dir.join("docs/research/tooling"), "occupied\n").unwrap();
    let version = cli_doc_version(&dir, "note");

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "category",
            "set",
            "note",
            "tooling",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(
        !stdout.contains("move: partial"),
        "a zero-effect failure is no partial move: {stdout}"
    );
    assert!(
        !stderr.contains("the move did not complete"),
        "the notice is the ordinary error: {stderr}"
    );
    assert!(
        dir.join("docs/research/projects/note.md").is_file(),
        "the document never moved"
    );
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn a_zero_effect_rename_failure_is_an_ordinary_rejection_on_the_cli() {
    use std::os::unix::fs::PermissionsExt;

    // With no inbound files and a read-only docs directory, the move cannot
    // land and nothing was written: an ordinary rejection, not a partial.
    let dir = temp_dir("doc-rename-cli-zero-effect");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Anchor", "# Anchor\n\nbody\n");
    let version = cli_doc_version(&dir, "anchor.md");
    let docs = dir.join("docs");
    let mode = fs::metadata(&docs).unwrap().permissions().mode();
    let mut permissions = fs::metadata(&docs).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&docs, permissions).unwrap();

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "anchor.md",
            "--new-stem",
            "anchor-new",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();
    let mut permissions = fs::metadata(&docs).unwrap().permissions();
    permissions.set_mode(mode);
    fs::set_permissions(&docs, permissions).unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(
        !stdout.contains("move: partial"),
        "a zero-effect failure is no partial move: {stdout}"
    );
    assert!(
        !stderr.contains("the move did not complete"),
        "the notice is the ordinary error: {stderr}"
    );
    assert!(
        docs_file(&dir, "anchor").is_file(),
        "the document never moved"
    );
    assert!(
        !docs_file(&dir, "anchor-new").exists(),
        "no destination exists"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_degraded_noop_rename_names_the_reason_and_claims_no_commit() {
    // The report cannot verify because the vault graph cannot be built (an
    // unrelated non-UTF-8 Markdown file). The no-op changed nothing, so the
    // notice must name the reason and must not claim a commit or a stale
    // file it never checked.
    let dir = temp_dir("doc-rename-cli-degraded-noop");
    init_ok(&dir);
    create_doc_with_body(&dir, "changelog", "Target", "# Target\n\nbody\n");
    fs::write(docs_file(&dir, "broken"), [0x23, 0x20, 0xff, 0xfe]).unwrap();
    let version = cli_doc_version(&dir, "target.md");

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "docs/target.md",
            "--new-stem",
            "target",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "an unverifiable report stays non-zero: {stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("files: 0 resolved, 0 unresolved")
            && stdout.contains("verification: incomplete"),
        "unverified is not unresolved: {stdout}\n{stderr}"
    );
    assert!(
        stderr.contains("made no change") && stderr.contains("could not be completed"),
        "the notice names the no-op and the reason: {stderr}"
    );
    assert!(
        !stderr.contains("committed") && !stderr.contains("still carry a reference"),
        "the notice claims no commit and no stale file: {stderr}"
    );
    assert!(
        docs_file(&dir, "target").is_file(),
        "the no-op leaves the document where it was"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_category_set_reports_a_partial_move_when_the_destination_cannot_be_created() {
    // The category arm rewrites the inbound files before it creates the
    // destination directory and moves. A failing directory creation leaves
    // the rewrites committed: the CLI must report the partial effect and
    // the retry token.
    let dir = temp_dir("doc-category-cli-partial");
    init_ok(&dir);
    create_doc_with_body(&dir, "research-note", "Note", "# Note\n\nbody\n");
    create_doc_with_body(
        &dir,
        "doc",
        "Linker",
        "# Linker\n\n- [[docs/research/projects/note]]\n",
    );
    fs::write(dir.join("docs/research/tooling"), "occupied\n").unwrap();
    let version = cli_doc_version(&dir, "note");

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "category",
            "set",
            "note",
            "tooling",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(
        stdout.contains("move: partial")
            && stdout.contains("completed: inbound_rewrites")
            && stdout.contains("inbound rewrites: 1 of 1")
            && stdout.contains("version: sha256:"),
        "the porcelain carries the partial state, the phases, the batch progress and the \
         retry token: {stdout}"
    );
    assert!(
        stderr.contains("the move did not complete")
            && stderr.contains("completed: inbound_rewrites")
            && stderr.contains("retry version: sha256:"),
        "the notice states the partial effect, the phase, and the retry token: {stderr}"
    );
    assert!(
        dir.join("docs/research/projects/note.md").is_file(),
        "the document never moved"
    );
    let linker = fs::read_to_string(docs_file(&dir, "linker")).unwrap();
    assert!(
        linker.contains("[[docs/research/tooling/note]]"),
        "the inbound rewrite committed before the failure: {linker}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_rename_rewrites_the_moved_documents_own_link() {
    // The report is a truthfulness surface: a rename that leaves the moved
    // document's own reference dangling may not print a clean link line
    // while `vault lint` flags the same file.
    let dir = temp_dir("doc-rename-cli-self-link");
    init_ok(&dir);
    // The template's conformant sections keep the lint claim about the LINK
    // alone: append the self-reference to the document's Related list.
    let selfy = cli_create_doc(&dir, "changelog", "Selfy Doc");
    let path = docs_file(&dir, &selfy);
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{text}- [[{selfy}]]\n")).unwrap();
    let version = cli_doc_version(&dir, &format!("{selfy}.md"));

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            &format!("{selfy}.md"),
            "--new-stem",
            "selfy-doc2",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "rename must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("files: 0 resolved, 0 unresolved"),
        "the report claims no broken inbound link: {stdout}"
    );

    let moved = fs::read_to_string(docs_file(&dir, "selfy-doc2")).unwrap();
    assert!(
        moved.contains("[[selfy-doc2]]"),
        "the moved body carries the rewritten self-link: {moved}"
    );

    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint", "docs"])
        .output()
        .unwrap();
    assert!(
        lint.status.success(),
        "the rename leaves the vault lint-clean: {}{}",
        String::from_utf8_lossy(&lint.stdout),
        String::from_utf8_lossy(&lint.stderr)
    );

    let links = nask()
        .current_dir(&dir)
        .args(["doc", "links", "docs/selfy-doc2.md"])
        .output()
        .unwrap();
    let link_text = String::from_utf8_lossy(&links.stdout);
    assert!(
        !link_text.contains("dangling: [[selfy-doc]]"),
        "no dangling reference may remain: {link_text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_rename_rejects_unsafe_new_stem() {
    let dir = temp_dir("doc-rename-cli-unsafe");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Lonely", "# Lonely\n\nbody\n");
    let version = cli_doc_version(&dir, "lonely.md");

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "lonely.md",
            "--new-stem",
            "Unsafe Stem!",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "unsafe stem must fail: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The dedicated caller-input variant: the error
    // message carries "invalid new stem", not "stale snapshot version"
    // (which is reserved for caller-token vs current-doc mismatches).
    assert!(
        stderr.contains("invalid new stem"),
        "unsafe stem must surface the InvalidStem variant: {stderr}"
    );
    assert!(
        !stderr.contains("stale snapshot version"),
        "unsafe stem must NOT surface the StaleVersion variant: {stderr}"
    );
    assert!(
        docs_file(&dir, "lonely").is_file(),
        "no rename on unsafe stem"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// doc_rename integration regressions: the inbound-link rewriter
// must preserve whitespace inside wikilink targets and markdown link
// labels/URIs, and a stale inbound file must abort the rename with no
// partial moves. The core regressions cover the seam; these tests prove
// the CLI/MCP boundary wires the seam correctly.
// ---------------------------------------------------------------------------

#[test]
fn doc_rename_preserves_whitespace_in_inbound_links() {
    // The rewriter must preserve the original byte layout when wikilink
    // targets and markdown-link labels/URIs contain internal whitespace —
    // only the trimmed target/URI substring is replaced.
    let dir = temp_dir("doc-rename-cli-ws");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Anchor", "# Anchor\n\nbody\n");
    let anchor_version = cli_doc_version(&dir, "anchor.md");

    // Inbound file with whitespace in every position the previous
    // byte-offset arithmetic got wrong.
    let inbound_body = "\
# Inbound

links to [[  anchor  ]] and [[  anchor  |  display  ]].

markdown links: [  hello  ](  anchor.md  ) and [  hi  ](  anchor.md  \"a title\").
";
    create_doc_with_body(&dir, "doc", "Inbound", inbound_body);

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "anchor.md",
            "--new-stem",
            "renamed-anchor",
            "--expect-version",
            &anchor_version,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "rename must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let inbound_text = fs::read_to_string(docs_file(&dir, "inbound")).unwrap();
    assert!(
        inbound_text.contains("[[  renamed-anchor  ]]"),
        "whitespace inside wikilink target preserved: {inbound_text}"
    );
    assert!(
        inbound_text.contains("[[  renamed-anchor  |  display  ]]"),
        "whitespace around wikilink alias preserved: {inbound_text}"
    );
    assert!(
        inbound_text.contains("[  hello  ](  ../renamed-anchor.md  )"),
        "whitespace inside markdown label and URI preserved: {inbound_text}"
    );
    assert!(
        inbound_text.contains("[  hi  ](  ../renamed-anchor.md  \"a title\")"),
        "whitespace + title preserved: {inbound_text}"
    );
    assert!(
        !inbound_text.contains("[[anchor]]"),
        "old stem must be gone: {inbound_text}"
    );
    assert!(
        !inbound_text.contains("](anchor.md)"),
        "old URI form must be gone: {inbound_text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_rename_aborts_when_inbound_file_is_externally_mutated() {
    // An external mutation of an inbound file between the version
    // snapshot and the per-file checked write must abort the rename. The
    // target doc stays at its original path; no partial moves occur.
    //
    // The CLI calls `doc::doc_rename_checked` which captures per-inbound
    // versions at read time and re-validates them at write time via
    // `write_doc_body_checked`. To exercise the abort path at the CLI
    // boundary we mutate the inbound file's bytes (preserving its
    // backlink so the graph still sees it) between the anchor-version
    // capture and the rename invocation. The seam's internal read of
    // the inbound file captures the post-mutation version; the inbound
    // token the seam computes is the current version — so a direct
    // mutation BEFORE the seam runs does NOT trigger the abort
    // (the seam uses the post-mutation version).
    //
    // The abort path is deterministically exercised by the core
    // regression `doc_rename_aborts_when_inbound_file_is_externally_mutated`,
    // which constructs the rewrite plan with a stale token. At the
    // CLI boundary we assert the error surface contract: when an
    // external mutation invalidates the anchor's captured version,
    // the CLI surfaces the stale-version error and the doc stays
    // at its original path. (The inbound-file race is reachable only
    // inside the seam; the core regression is the focused test.)
    let dir = temp_dir("doc-rename-cli-abort");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Anchor", "# Anchor\n\nbody\n");
    let anchor_version = cli_doc_version(&dir, "anchor.md");

    // External mutation of the anchor doc invalidates the captured
    // anchor version. The seam's outer preflight validates the
    // caller token against the current anchor bytes and aborts.
    let anchor_path = docs_file(&dir, "anchor");
    let original = fs::read_to_string(&anchor_path).unwrap();
    fs::write(&anchor_path, original.replace("body", "external edit")).unwrap();

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "anchor.md",
            "--new-stem",
            "renamed-anchor",
            "--expect-version",
            &anchor_version,
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "rename with stale anchor version must fail: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("stale"),
        "stale-version error must mention stale: {stderr}"
    );
    assert!(
        stderr.contains("re-read"),
        "stale-version error must mention re-read: {stderr}"
    );
    assert!(
        anchor_path.is_file(),
        "no rename must happen on stale anchor version"
    );
    assert!(
        !docs_file(&dir, "renamed-anchor").is_file(),
        "new path must NOT exist on abort"
    );
    fs::remove_dir_all(&dir).ok();
}

/// Seed `count` plain `doc` files whose `## Related` list references
/// `[[anchor]]` by stem. Written directly: the fixture needs a vault large
/// enough for an inbound rewrite to race an external writer, and driving
/// the create surface a hundred times over would dominate the suite.
fn seed_inbound_linkers(dir: &std::path::Path, count: usize) {
    let docs = dir.join("docs");
    for index in 0..count {
        let stem = format!("linker-{index:03}");
        let title = format!("Linker {index:03}");
        let text = format!(
            "---\nid: {stem}\ntype: doc\ntitle: {title}\n\
             created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
             # {title}\n\n## Summary\n\nsummary\n\n## Related\n\n- [[anchor]]\n"
        );
        fs::write(docs.join(format!("{stem}.md")), text).unwrap();
    }
}

/// Rewrite a planned inbound file's reference to a missing target the
/// moment the rename lands its destination — an external writer racing the
/// post-commit verification. Returns once the destination appears or the
/// deadline passes.
fn break_a_planned_linker_when_the_destination_appears(
    destination: std::path::PathBuf,
    linker: std::path::PathBuf,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if destination.try_exists().unwrap_or(false) {
                if let Ok(text) = fs::read_to_string(&linker) {
                    let broken = text.replace("[[anchor-new]]", "[[no-such-doc]]");
                    if broken != text {
                        let _ = fs::write(&linker, broken);
                    }
                }
                return;
            }
        }
    })
}

#[test]
fn doc_rename_reports_a_committed_rename_that_left_a_reference_unresolved() {
    // The report is a truthfulness surface in both directions: a rename
    // whose post-commit verification finds an unresolved reference has
    // already committed. The CLI must state the commit, name the new path
    // and the unresolved file, exit 2 — and never report a failure to
    // apply a mutation that happened.
    for attempt in 0..3 {
        let dir = temp_dir(&format!("doc-rename-committed-{attempt}"));
        init_ok(&dir);
        create_doc_with_body(&dir, "doc", "Anchor", "# Anchor\n\nbody\n");
        seed_inbound_linkers(&dir, 120);
        let anchor_version = cli_doc_version(&dir, "anchor.md");
        let watcher = break_a_planned_linker_when_the_destination_appears(
            docs_file(&dir, "anchor-new"),
            docs_file(&dir, "linker-000"),
        );

        let out = nask()
            .current_dir(&dir)
            .args([
                "doc",
                "rename",
                "anchor.md",
                "--new-stem",
                "anchor-new",
                "--expect-version",
                &anchor_version,
            ])
            .output()
            .unwrap();
        watcher.join().ok();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);

        if !stdout.contains("1 unresolved") {
            // The would-be racing writer lost the race; the vault is spent
            // because the rename committed cleanly, so retry in a fresh one
            // rather than asserting on a clean run.
            fs::remove_dir_all(&dir).ok();
            assert!(
                attempt < 2,
                "the fixture never produced a post-commit contract violation: {stdout}{stderr}"
            );
            continue;
        }

        assert_eq!(
            out.status.code(),
            Some(2),
            "a committed rename with an unresolved reference exits 2: {stdout}{stderr}"
        );
        assert!(
            stdout.contains("files: 119 resolved, 1 unresolved"),
            "the report shows the real link result: {stdout}"
        );
        assert!(
            stderr.contains("the rename committed"),
            "the message states the commit: {stderr}"
        );
        assert!(
            stderr.contains("anchor-new.md"),
            "the message names the new path: {stderr}"
        );
        assert!(
            stderr.contains("docs/linker-000.md"),
            "the message names the unresolved file: {stderr}"
        );
        assert!(
            !stderr.contains("\"applied\""),
            "a committed mutation is never reported through the rejection envelope: {stderr}"
        );
        assert!(
            docs_file(&dir, "anchor-new").is_file(),
            "the rename stays committed"
        );
        assert!(!docs_file(&dir, "anchor").exists(), "the old path is gone");
        fs::remove_dir_all(&dir).ok();
        return;
    }
}

#[test]
fn doctor_reports_malformed_foreign_docs_without_rewriting_them() {
    let dir = temp_dir("doctor-malformed-foreign");
    init_ok(&dir);
    let path = docs_file(&dir, "malformed");
    let original = "---\ntitle: [broken\n---\n\nBody.\n";
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, original).unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("[SCHEMA]"), "schema finding missing: {all}");
    assert!(
        all.contains("not-a-nask-doc"),
        "finding name missing: {all}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    fs::remove_dir_all(&dir).ok();
}

/// Doctor's docs scan / `--fix` keeps `docs/templates/` OUT of its
/// scope — template/source material must never be rewritten by `--fix`.
/// The three content walks (graph, index, doc listing) cover the vault
/// proper, not the fixer's scope; surfacing templates to doctor would be
/// a one-line change in `doctor_doc_paths`.
/// Regression: without the filter, `--fix` backfills the skeleton and
/// rewrites this file (section backfill + managed History + `updated`).
#[test]
fn doctor_fix_leaves_docs_templates_untouched() {
    let dir = temp_dir("doctor-template-scope");
    init_ok(&dir);
    // A parseable template skeleton `doctor --fix` would backfill if it
    // were in scope.
    let path = dir.join("docs/templates/skeleton.md");
    let original = "---\nid: \"NASK-tmpl01\"\ntype: \"doc\"\ntitle: \"Skeleton\"\ncreated: \"2026-09-14T00:00:00Z\"\nupdated: \"2026-09-14T00:00:00Z\"\n---\n\n# Skeleton\n";
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, original).unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original,
        "doctor --fix must not rewrite docs/templates source material: {all}"
    );
    assert!(
        !all.contains("[SECTIONS]") && !all.contains("skeleton.md"),
        "templates stay outside doctor's docs scan: {all}"
    );
    assert!(
        all.contains("documents: 0"),
        "the template is not a doctor document: {all}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_reports_schema_invalid_foreign_frontmatter() {
    let dir = temp_dir("doctor-schema-invalid-foreign");
    init_ok(&dir);
    let path = docs_file(&dir, "foreign");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        "---\nid: NASK-foreign\ntype:\n  - doc\ntitle: Foreign\ncreated: now\nupdated: now\ncontent_hash: sha256:stale\nword_count: 1\n---\n\nBody.\n",
    )
    .unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        all.contains("[SCHEMA]") && all.contains("not-a-nask-doc"),
        "schema-invalid foreign docs need a finding: {all}"
    );
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("type:\n  - doc")
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Nested doc/issue query
// ---------------------------------------------------------------------------

/// Create a typed issue with a body via stdin; asserts success and
/// returns the issue id.
fn create_issue_typed_with_body(
    dir: &std::path::Path,
    issue_type: &str,
    title: &str,
    body: &str,
) -> String {
    let create = nask()
        .current_dir(dir)
        .args([
            "issue",
            "create",
            "--type",
            issue_type,
            "--title",
            title,
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(body.as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(
        create.status.success(),
        "create {title}: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

#[test]
fn doc_query_returns_only_docs() {
    let dir = temp_dir("doc-query-scope");
    init_ok(&dir);
    create_doc_with_body(&dir, "adr", "Doc Alpha", "marmalade transport");
    create_issue_typed_with_body(&dir, "task", "Issue Alpha", "marmalade transport");

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "query", "marmalade"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc query: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("ADR-0001-doc-alpha.md"), "{text}");
    assert!(
        !text.contains("issues/open/"),
        "docs scope must exclude issues: {text}"
    );

    // The top-level search still spans both.
    let both = nask()
        .current_dir(&dir)
        .arg("search")
        .arg("marmalade")
        .output()
        .unwrap();
    let both_text = String::from_utf8_lossy(&both.stdout);
    assert!(both_text.contains("doc-alpha.md"), "{both_text}");
    assert!(both_text.contains("Issue Alpha"), "{both_text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_query_matches_non_ascii_content() {
    // Multi-byte UTF-8 query text matches non-ASCII content — a lexer
    // pushing raw bytes as chars would tokenize 'café' as 'cafÃ©' and
    // silently match nothing.
    let dir = temp_dir("doc-query-non-ascii");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Café Doc", "marmalade café transport");

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "query", "café"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc query café: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Café Doc"), "bare term must match: {text}");

    let title_out = nask()
        .current_dir(&dir)
        .args(["doc", "query", "title:\"Café Doc\""])
        .output()
        .unwrap();
    assert!(
        title_out.status.success(),
        "doc query title: {}",
        String::from_utf8_lossy(&title_out.stderr)
    );
    let title_text = String::from_utf8_lossy(&title_out.stdout);
    assert!(
        title_text.contains("Café Doc"),
        "quoted field value must match: {title_text}"
    );

    let explain = nask()
        .current_dir(&dir)
        .args(["search", "--explain", "title:\"Café Doc\""])
        .output()
        .unwrap();
    assert!(
        explain.status.success(),
        "search --explain: {}",
        String::from_utf8_lossy(&explain.stderr)
    );
    let explain_text = String::from_utf8_lossy(&explain.stdout);
    assert!(
        explain_text.contains("Café Doc") && !explain_text.contains("CafÃ©"),
        "explain must render the term without mojibake: {explain_text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_query_returns_only_issues() {
    let dir = temp_dir("issue-query-scope");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Doc Alpha", "quince transport");
    create_issue_typed_with_body(&dir, "task", "Issue Alpha", "quince transport");

    let out = nask()
        .current_dir(&dir)
        .args(["issue", "query", "quince"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "issue query: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    // Issue files use hash ids (issues/open/<id>.md), so the hit is
    // matched by title; the doc must be absent entirely.
    assert!(text.contains("Issue Alpha"), "{text}");
    assert!(
        !text.contains("Doc Alpha"),
        "issues scope must exclude docs: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_query_filters_by_type_and_status() {
    let dir = temp_dir("issue-query-filters");
    init_ok(&dir);
    create_issue_typed_with_body(&dir, "bug", "Bug Alpha", "elderberry");
    create_issue_typed_with_body(&dir, "task", "Task Alpha", "elderberry");

    // DSL: `type:bug elderberry` — the full query is ONE string arg.
    let bugs = nask()
        .current_dir(&dir)
        .args(["issue", "query", "type:bug elderberry"])
        .output()
        .unwrap();
    assert!(
        bugs.status.success(),
        "issue query: {}",
        String::from_utf8_lossy(&bugs.stderr)
    );
    let bugs_text = String::from_utf8_lossy(&bugs.stdout);
    assert!(bugs_text.contains("Bug Alpha"), "{bugs_text}");
    assert!(!bugs_text.contains("Task Alpha"), "{bugs_text}");

    // DSL: `status:in_progress elderberry` — one string arg.
    let status_filtered = nask()
        .current_dir(&dir)
        .args(["issue", "query", "status:in_progress elderberry"])
        .output()
        .unwrap();
    assert_eq!(
        status_filtered.status.code(),
        Some(1),
        "no match must exit 1: {}",
        String::from_utf8_lossy(&status_filtered.stdout)
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn nested_query_json_and_exit_codes() {
    let dir = temp_dir("nested-query-exit");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Doc Alpha", "persimmon");

    // doc query --json: hits present -> 0; shape matches QueryResult.
    let hit = nask()
        .current_dir(&dir)
        .args(["doc", "query", "--json", "persimmon"])
        .output()
        .unwrap();
    assert_eq!(hit.status.code(), Some(0), "hit must exit 0");
    let json = parse_json(&hit);
    assert_eq!(json["hits"].as_array().map(Vec::len), Some(1));
    assert_eq!(json["hits"][0]["title"], "Doc Alpha");
    assert_eq!(json["hits"][0]["doc_type"], "doc");

    // No match -> 1 with "(no matches)" (no --quiet on the nested form).
    let miss = nask()
        .current_dir(&dir)
        .args(["doc", "query", "no-such-term-xyz"])
        .output()
        .unwrap();
    assert_eq!(miss.status.code(), Some(1), "no-match must exit 1");
    assert!(
        String::from_utf8_lossy(&miss.stdout).contains("no matches"),
        "nested query prints the no-match message"
    );

    // No match with --json -> 1 and an empty hits array.
    let miss_json = nask()
        .current_dir(&dir)
        .args(["doc", "query", "--json", "no-such-term-xyz"])
        .output()
        .unwrap();
    assert_eq!(miss_json.status.code(), Some(1));
    assert_eq!(
        parse_json(&miss_json)["hits"].as_array().map(Vec::len),
        Some(0)
    );

    // Bogus status on issue query -> 2 (clean error, like `query`).
    let err = nask()
        .current_dir(&dir)
        .args(["issue", "query", "--status", "bogus", "persimmon"])
        .output()
        .unwrap();
    assert_eq!(err.status.code(), Some(2), "error must exit 2");

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// doc links: wikilink graph view
// ---------------------------------------------------------------------------

#[test]
fn doc_links_reports_forward_backlinks_orphan_dangling() {
    let dir = temp_dir("doc-links-graph");
    init_ok(&dir);
    // alpha -> bravo (resolved) and ghost-target (dangling); delta -> alpha
    // (so alpha has a backlink); charlie has no links at all (orphan).
    create_doc_with_body(&dir, "doc", "Alpha", "see [[bravo]] and [[ghost-target]]");
    create_doc_with_body(&dir, "doc", "Bravo", "plain");
    create_doc_with_body(&dir, "doc", "Charlie", "plain");
    create_doc_with_body(&dir, "doc", "Delta", "links [[alpha]]");

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "links", "alpha"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "linked doc exits 0");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("forward:"), "{text}");
    assert!(
        text.contains("docs/knowledge/bravo.md"),
        "forward link: {text}"
    );
    assert!(text.contains("backlinks:"), "{text}");
    assert!(text.contains("docs/knowledge/delta.md"), "backlink: {text}");
    assert!(text.contains("dangling:"), "{text}");
    assert!(text.contains("ghost-target"), "dangling link: {text}");
    assert!(text.contains("orphans: false"), "{text}");

    // The orphan doc exits 1 (no links) and reports itself as an orphan.
    let orphan = nask()
        .current_dir(&dir)
        .args(["doc", "links", "charlie"])
        .output()
        .unwrap();
    assert_eq!(orphan.status.code(), Some(1), "orphan exits 1");
    let orphan_text = String::from_utf8_lossy(&orphan.stdout);
    assert!(orphan_text.contains("orphans: true"), "{orphan_text}");
    assert!(orphan_text.contains("no links"), "{orphan_text}");

    // The linked doc's backlink view is symmetric.
    let bravo = nask()
        .current_dir(&dir)
        .args(["doc", "links", "bravo"])
        .output()
        .unwrap();
    assert_eq!(bravo.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&bravo.stdout).contains("docs/knowledge/alpha.md"),
        "bravo's backlink must be alpha: {}",
        String::from_utf8_lossy(&bravo.stdout)
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_links_json_shape() {
    let dir = temp_dir("doc-links-json");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Alpha", "see [[bravo]] and [[ghost-target]]");
    create_doc_with_body(&dir, "doc", "Bravo", "plain");

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "links", "--json", "alpha"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let json = parse_json(&out);
    assert!(
        json["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("NASK-")),
        "doc id: {json}"
    );
    assert_eq!(json["title"], "Alpha");
    assert_eq!(
        json["forward"],
        serde_json::json!(["docs/knowledge/bravo.md"])
    );
    assert_eq!(json["backlinks"], serde_json::json!([]));
    assert_eq!(json["orphans"], serde_json::json!(false));
    assert_eq!(json["dangling"], serde_json::json!(["ghost-target"]));

    // Orphan: full JSON still emitted, exit 1.
    create_doc_with_body(&dir, "doc", "Charlie", "plain");
    let orphan = nask()
        .current_dir(&dir)
        .args(["doc", "links", "--json", "charlie"])
        .output()
        .unwrap();
    assert_eq!(orphan.status.code(), Some(1));
    assert_eq!(parse_json(&orphan)["orphans"], serde_json::json!(true));

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_links_missing_doc_exits_1() {
    let dir = temp_dir("doc-links-missing");
    init_ok(&dir);

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "links", "no-such-doc-xyz"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "missing doc exits 1");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Issue comments: threaded ## Comments on issues, 1:1 parity
// with doc comments (same thread shape, author chain, ids c1/c1-r1)
// ---------------------------------------------------------------------------

#[test]
fn issue_comment_subcommands_parse_help() {
    for sub in ["add", "list"] {
        let out = nask()
            .args(["issue", "comment", sub, "--help"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "issue comment {sub} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn issue_comment_add_list_round_trip_with_reply() {
    let dir = temp_dir("issue-comments");
    init_ok(&dir);
    let id = create_issue_with_body(&dir, "Commented issue", "Stuff here.\n");

    let add = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "comment",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body",
            "First question",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let out = String::from_utf8_lossy(&add.stdout);
    assert!(out.contains("comment c1 added by cli-tester"), "{out}");

    let reply = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "comment",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body",
            "Good answer",
            "--reply-to",
            "c1",
        ])
        .output()
        .unwrap();
    assert!(
        reply.status.success(),
        "reply: {}",
        String::from_utf8_lossy(&reply.stderr)
    );
    let out = String::from_utf8_lossy(&reply.stdout);
    assert!(out.contains("comment c1-r1 (reply to c1)"), "{out}");

    // The stored section is the canonical anchored-markdown shape, after
    // History: element headings, the attribution line carrying the author
    // from the chain, and the reply as a level-4 element.
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("## Comments"), "{file}");
    assert!(file.contains("### comment-c1"), "{file}");
    assert!(
        file.contains("cli-tester,"),
        "author from the chain: {file}"
    );
    assert!(file.contains("#### comment-c1-r1"), "{file}");
    assert!(file.contains("First question"), "{file}");
    assert!(file.contains("Good answer"), "{file}");
    let history_idx = file.find("## History").expect("auto history");
    let comments_idx = file.find("## Comments").expect("comments");
    assert!(
        history_idx < comments_idx,
        "History before Comments: {file}"
    );
    assert!(
        file.contains("comment added: c1"),
        "comment history entry: {file}"
    );

    // `issue show` renders the section (live file).
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id])
        .output()
        .unwrap();
    assert!(show.status.success(), "show must render the issue");
    let text = String::from_utf8_lossy(&show.stdout);
    assert!(text.contains("## Comments"), "{text}");
    assert!(text.contains("First question"), "{text}");

    // Threaded listing.
    let list = nask()
        .current_dir(&dir)
        .args(["issue", "comment", "list", &id])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "list: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let text = String::from_utf8_lossy(&list.stdout);
    assert!(text.contains("c1 cli-tester"), "{text}");
    assert!(text.contains("c1-r1 cli-tester"), "{text}");
    // Index-only listing: bodies read back through `comment show`.
    assert!(!text.contains("First question"), "{text}");
    assert!(
        text.contains("showing 2 of 2 comment(s)"),
        "the window line states the count: {text}"
    );

    let show = nask()
        .current_dir(&dir)
        .args(["issue", "comment", "show", &id, "c1"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "show: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let shown = String::from_utf8_lossy(&show.stdout);
    assert!(shown.contains("First question"), "{shown}");
    assert!(shown.contains("Good answer"), "{shown}");

    // Comments survive validate (schema + hash intact) and lint stays
    // clean (COMMENTS/HISTORY rules on issue files).
    let validate = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "validate: {}",
        String::from_utf8_lossy(&validate.stdout)
    );
    let lint_out = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    assert!(
        lint_out.status.success(),
        "lint: {}",
        String::from_utf8_lossy(&lint_out.stderr)
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_comment_add_resolves_author_through_the_chain() {
    let dir = temp_dir("issue-comments-author");
    init_ok(&dir);
    let id = create_issue(&dir, "Authored issue");

    // NASK_ACTOR wins.
    let add = nask()
        .current_dir(&dir)
        .env("NASK_ACTOR", "env-actor")
        .args([
            "issue",
            "comment",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body",
            "env",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("env-actor,"), "author from the chain: {file}");

    // Unset NASK_ACTOR → the vault `author:` config. The subprocess is
    // isolated from any machine git identity, so nothing else resolves.
    let add = nask()
        .current_dir(&dir)
        .env_remove("NASK_ACTOR")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .args([
            "issue",
            "comment",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body",
            "cfg",
        ])
        .output()
        .unwrap();
    assert!(
        !add.status.success(),
        "without any identity the chain must error loudly: {}",
        String::from_utf8_lossy(&add.stdout)
    );
    let err = String::from_utf8_lossy(&add.stderr);
    assert!(err.contains("no author identity"), "{err}");

    // With a vault `author:` in nask.yaml, the config stage resolves.
    let nask_yaml = dir.join(".nask/nask.yaml");
    fs::write(
        &nask_yaml,
        format!(
            "{}\nauthor: \"Config Author\"\n",
            fs::read_to_string(&nask_yaml).unwrap()
        ),
    )
    .unwrap();
    let add = nask()
        .current_dir(&dir)
        .env_remove("NASK_ACTOR")
        .args([
            "issue",
            "comment",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body",
            "cfg",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "config author: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(
        file.contains("Config Author,"),
        "author from the chain: {file}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_comments_round_trip_through_close_and_reopen() {
    let dir = temp_dir("issue-comments-archive");
    init_fsm_ok(&dir);
    let id = create_issue_with_body(&dir, "Archived comment", "Body.\n");

    let add = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "comment",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body",
            "persist me",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "add: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    // Walk the FSM pipeline to integrate, then close (compaction).
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &cli_issue_version(&dir, &id),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(
            step.status.success(),
            "{status}: {}",
            String::from_utf8_lossy(&step.stderr)
        );
    }
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "close: {}",
        String::from_utf8_lossy(&close.stderr)
    );

    // The JSONL record carries the structured comments field.
    let archive = dir.join("issues/.archive/closed.jsonl");
    let archive_text = fs::read_to_string(&archive).unwrap();
    let line = archive_text
        .lines()
        .find(|l| l.contains(&id))
        .expect("archive line for the closed issue");
    assert!(line.contains("\"comments\":["), "record: {line}");
    assert!(line.contains("persist me"), "record: {line}");

    // `issue show` hydrates the archived record and renders the comment.
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "show: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let text = String::from_utf8_lossy(&show.stdout);
    assert!(text.contains("## Comments"), "{text}");
    assert!(text.contains("persist me"), "{text}");

    // Reopen materializes markdown and keeps the comment.
    let reopen = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--reopen",
        ])
        .output()
        .unwrap();
    assert!(
        reopen.status.success(),
        "reopen: {}",
        String::from_utf8_lossy(&reopen.stderr)
    );
    let file = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(file.contains("## Comments"), "{file}");
    assert!(file.contains("persist me"), "{file}");
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&show.stdout);
    assert!(text.contains("persist me"), "{text}");

    // issue comment list works on the re-opened issue too: the index
    // carries the id; the body reads back through `comment show`.
    let list = nask()
        .current_dir(&dir)
        .args(["issue", "comment", "list", &id])
        .output()
        .unwrap();
    assert!(list.status.success());
    assert!(
        String::from_utf8_lossy(&list.stdout).contains("c1 "),
        "{}",
        String::from_utf8_lossy(&list.stdout)
    );
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "comment", "show", &id, "c1"])
        .output()
        .unwrap();
    assert!(show.status.success());
    assert!(
        String::from_utf8_lossy(&show.stdout).contains("persist me"),
        "{}",
        String::from_utf8_lossy(&show.stdout)
    );

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Archived-issue direct JSON mutation: comment add and
// subtask set on a compacted issue edit the JSONL record in place — no
// markdown file materializes, no markdown round-trip.
// ---------------------------------------------------------------------------

#[test]
fn issue_comment_add_on_archived_issue_mutates_json_directly() {
    let dir = temp_dir("archived-comment");
    init_fsm_ok(&dir);
    let id = create_issue_with_body(&dir, "Archived direct comment", "Body.\n");

    // Walk the FSM pipeline to integrate, then close (compaction).
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &cli_issue_version(&dir, &id),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(step.status.success(), "{status}");
    }
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "{}",
        String::from_utf8_lossy(&close.stderr)
    );

    // Comment add on the archived issue: direct JSON mutation.
    let add = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "comment",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body",
            "direct",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );

    // No markdown file materialized.
    assert!(
        !issue_file(&dir, &id).exists(),
        "direct mutation must not materialize markdown"
    );
    // The JSONL record gained a second line — a comment_add delta, not a
    // full snapshot.
    let text = fs::read_to_string(dir.join("issues/.archive/closed.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 2, "corrected record appended: {text}");
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"comment_add""#),
        "comment mutation must append a delta record: {line}"
    );
    // comment list still reads the folded comment from the archive: the
    // index carries the id; the body reads back through `comment show`.
    let list = nask()
        .current_dir(&dir)
        .args(["issue", "comment", "list", &id])
        .output()
        .unwrap();
    assert!(list.status.success());
    assert!(
        String::from_utf8_lossy(&list.stdout).contains("c1 "),
        "{}",
        String::from_utf8_lossy(&list.stdout)
    );
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "comment", "show", &id, "c1"])
        .output()
        .unwrap();
    assert!(show.status.success());
    assert!(
        String::from_utf8_lossy(&show.stdout).contains("direct"),
        "{}",
        String::from_utf8_lossy(&show.stdout)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_subtask_set_on_archived_issue_mutates_json_directly() {
    let dir = temp_dir("archived-subtask");
    init_fsm_ok(&dir);
    // The body carries the checklist so the issue closes with two items
    // (index 1 alone would create a one-item section).
    let id = create_issue_with_body(
        &dir,
        "Archived subtask",
        "Body.\n\n## Subtasks\n\n- [ ] one\n- [ ] two\n",
    );

    // Check the second item, then close (force: the first stays open).
    let set = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "2",
            "--done",
            "--reason",
            "first",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &cli_issue_version(&dir, &id),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(step.status.success(), "{status}");
    }
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "done",
            "--force",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "{}",
        String::from_utf8_lossy(&close.stderr)
    );

    // Subtask set on the archived issue: direct JSON mutation — item 1
    // is still undone at close, so the set flips it in the record.
    let done = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--done",
            "--reason",
            "verified",
        ])
        .output()
        .unwrap();
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
    assert!(
        !issue_file(&dir, &id).exists(),
        "direct mutation must not materialize markdown"
    );
    let text = fs::read_to_string(dir.join("issues/.archive/closed.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 2, "corrected record appended: {text}");
    // The corrected record is a delta line, not a full snapshot.
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(r#""kind":"delta""#) && line.contains(r#""action":"subtask_set""#),
        "subtask mutation must append a delta record: {line}"
    );
    // The folded effective record (via `show`, which renders the archived
    // document read through the delta fold) carries the flipped body
    // marker and the recorded history entry — identical to the corrected
    // snapshot behavior.
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "{}",
        String::from_utf8_lossy(&show.stderr)
    );
    let shown = String::from_utf8_lossy(&show.stdout);
    assert!(
        shown.contains("- [x] one"),
        "folded body marker must render through show: {shown}"
    );
    // The version token after the mutation resolves the folded record.
    assert_ne!(cli_issue_version(&dir, &id), "");
    fs::remove_dir_all(&dir).ok();
}

/// `issue subtask set` on an ARCHIVED issue mutates the archive record
/// directly — the caller-supplied version token must be validated BEFORE
/// that write, exactly like the `issue comment add`
/// archived path. A stale token is a loud error and never appends a
/// corrected record.
#[test]
fn issue_subtask_set_on_archived_issue_rejects_stale_version() {
    let dir = temp_dir("archived-subtask-stale");
    init_fsm_ok(&dir);
    let id = create_issue_with_body(
        &dir,
        "Archived subtask stale",
        "Body.\n\n## Subtasks\n\n- [ ] one\n- [ ] two\n",
    );

    // Check item 2, then walk the FSM to integrate and close with force
    // (item 1 stays unchecked — plain close is blocked).
    let set = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "2",
            "--done",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );
    for status in ["in_progress", "review", "fix", "re_review", "integrate"] {
        let step = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "update",
                &id,
                "--expect-version",
                &cli_issue_version(&dir, &id),
                "--status",
                status,
            ])
            .output()
            .unwrap();
        assert!(step.status.success(), "{status}");
    }
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--close",
            "done",
            "--force",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "{}",
        String::from_utf8_lossy(&close.stderr)
    );
    let archive = dir.join("issues/.archive/closed.jsonl");
    let before = fs::read_to_string(&archive).unwrap();

    // Stale token on the archived issue: must fail loudly, and the
    // archive log must stay byte-identical (no corrected record).
    let stale = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            "sha256:stale",
            "1",
            "--done",
        ])
        .output()
        .unwrap();
    assert!(
        !stale.status.success(),
        "stale version must fail on the archived path"
    );
    let stderr = String::from_utf8_lossy(&stale.stderr);
    assert!(stderr.contains("stale"), "stale guidance: {stderr}");
    assert!(stderr.contains("re-read"), "re-read guidance: {stderr}");
    assert_eq!(
        fs::read_to_string(&archive).unwrap(),
        before,
        "no corrected record may be appended on a stale token"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A successful apply returns the read-back-verified new version —
/// every issue/link-side mutating command prints a
/// `version:` token equal to the token a subsequent read returns, so
/// the read→edit→read loop can continue without a blind re-read of the
/// doc body. Covers issue update, comment add, subtask set, related
/// add, supersedes add, and the doc-side related/supersedes mirrors.
#[test]
fn issue_and_link_mutators_print_version_token() {
    let dir = temp_dir("issue-version-print");
    init_ok(&dir);
    let id = create_issue_with_body(
        &dir,
        "Versioned issue",
        "Body.\n\n## Subtasks\n\n- [ ] one\n",
    );
    // A second issue: the live target both supersedes adds must resolve
    // to (supersedes targets are validated — unknown ids are rejected).
    let other = create_issue_with_body(&dir, "Superseded issue", "Body.\n");
    let _doc_path = create_doc_via_stdin(&dir, "Versioned doc", "Body.\n");
    let doc_id = "versioned-doc";

    // issue update (status transition, live path).
    let update = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        update.status.success(),
        "{}",
        String::from_utf8_lossy(&update.stderr)
    );
    let out = String::from_utf8_lossy(&update.stdout);
    let printed = printed_version_token(&out);
    let after = &cli_issue_version(&dir, &id);
    assert_eq!(printed, Some(after.as_str()), "issue update prints: {out}");

    // issue comment add.
    let comment = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "comment",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--body",
            "version check",
        ])
        .output()
        .unwrap();
    assert!(
        comment.status.success(),
        "{}",
        String::from_utf8_lossy(&comment.stderr)
    );
    let out = String::from_utf8_lossy(&comment.stdout);
    assert_eq!(
        printed_version_token(&out),
        Some(cli_issue_version(&dir, &id).as_str()),
        "issue comment add prints: {out}"
    );

    // issue subtask set.
    let subtask = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "subtask",
            "set",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "1",
            "--done",
        ])
        .output()
        .unwrap();
    assert!(
        subtask.status.success(),
        "{}",
        String::from_utf8_lossy(&subtask.stderr)
    );
    let out = String::from_utf8_lossy(&subtask.stdout);
    assert_eq!(
        printed_version_token(&out),
        Some(cli_issue_version(&dir, &id).as_str()),
        "issue subtask set prints: {out}"
    );

    // issue related add.
    let related = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "related",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--issue",
            &other,
        ])
        .output()
        .unwrap();
    assert!(
        related.status.success(),
        "{}",
        String::from_utf8_lossy(&related.stderr)
    );
    let out = String::from_utf8_lossy(&related.stdout);
    assert_eq!(
        printed_version_token(&out),
        Some(cli_issue_version(&dir, &id).as_str()),
        "issue related add prints: {out}"
    );

    // issue supersedes add.
    let supersedes = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "supersedes",
            "add",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            &other,
        ])
        .output()
        .unwrap();
    assert!(
        supersedes.status.success(),
        "{}",
        String::from_utf8_lossy(&supersedes.stderr)
    );
    let out = String::from_utf8_lossy(&supersedes.stdout);
    assert_eq!(
        printed_version_token(&out),
        Some(cli_issue_version(&dir, &id).as_str()),
        "issue supersedes add prints: {out}"
    );

    // doc related add (the doc-side mirror of the same links results).
    let doc_related = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            doc_id,
            "--expect-version",
            &cli_doc_version(&dir, doc_id),
            "--issue",
            &id,
        ])
        .output()
        .unwrap();
    assert!(
        doc_related.status.success(),
        "{}",
        String::from_utf8_lossy(&doc_related.stderr)
    );
    let out = String::from_utf8_lossy(&doc_related.stdout);
    assert_eq!(
        printed_version_token(&out),
        Some(cli_doc_version(&dir, doc_id).as_str()),
        "doc related add prints: {out}"
    );

    // doc supersedes add.
    let doc_supersedes = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "supersedes",
            "add",
            doc_id,
            "--expect-version",
            &cli_doc_version(&dir, doc_id),
            &other,
        ])
        .output()
        .unwrap();
    assert!(
        doc_supersedes.status.success(),
        "{}",
        String::from_utf8_lossy(&doc_supersedes.stderr)
    );
    let out = String::from_utf8_lossy(&doc_supersedes.stdout);
    assert_eq!(
        printed_version_token(&out),
        Some(cli_doc_version(&dir, doc_id).as_str()),
        "doc supersedes add prints: {out}"
    );

    fs::remove_dir_all(&dir).ok();
}

/// Extract the `version:` token from a command's stdout (the read-back
/// line the mutating commands print).
fn printed_version_token(out: &str) -> Option<&str> {
    out.lines()
        .find_map(|line| line.strip_prefix("version: "))
        .map(str::trim)
}

// ---------------------------------------------------------------------------
// EPIPE hardening: a consumer that closes the pipe early
// (`doc show <big> | head`) must exit 141 (128 + SIGPIPE) — never panic
// with exit 101 and a backtrace.
// ---------------------------------------------------------------------------

/// Run `args` with stdout's read end dropped immediately (the pipe is
/// closed from the consumer side before/while the child writes), and
/// return the child's exit code plus stderr.
fn run_with_closed_stdout(dir: &std::path::Path, args: &[&str]) -> (Option<i32>, String) {
    let mut child = nask()
        .current_dir(dir)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Drop the read end: the child's stdout writes now hit a closed pipe
    // (EPIPE once the 64 KiB pipe buffer fills or immediately).
    drop(child.stdout.take());
    let status = child.wait().unwrap();
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        err.read_to_string(&mut stderr).unwrap();
    }
    (status.code(), stderr)
}

#[test]
fn doc_show_into_closed_pipe_exits_141_not_panic() {
    // Output larger than the pipe buffer — the child must
    // hit EPIPE deterministically, exit 141, and print no panic.
    let dir = temp_dir("epipe-doc");
    init_ok(&dir);
    let big = format!("## Context\n\n{}\n", "x".repeat(200_000));
    create_doc_with_body(&dir, "doc", "Big Doc", &big);

    let (code, stderr) = run_with_closed_stdout(&dir, &["doc", "show", "big-doc"]);
    assert_eq!(
        code,
        Some(141),
        "broken pipe must exit 141 (128+SIGPIPE): stderr: {stderr}"
    );
    assert!(
        !stderr.contains("panicked"),
        "no panic backtrace on EPIPE: {stderr}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn completion_into_closed_pipe_exits_141_not_panic() {
    // `completion zsh | head -1` — clap_complete panics
    // internally on write failure; the hook must map it to exit 141.
    let (code, stderr) = run_with_closed_stdout(std::path::Path::new("."), &["completion", "zsh"]);
    assert_eq!(
        code,
        Some(141),
        "completion EPIPE must exit 141: stderr: {stderr}"
    );
    assert!(
        !stderr.contains("panicked"),
        "no panic backtrace on EPIPE: {stderr}"
    );
}

// ---------------------------------------------------------------------------
// auto-section guards: destructive ops that would
// destroy the `## History` log or the `## Comments` thread are rejected
// loudly, and the doc stays byte-identical.
// ---------------------------------------------------------------------------

#[test]
fn doc_section_delete_history_and_comments_rejected_doc_untouched() {
    let dir = temp_dir("section-guard");
    init_ok(&dir);
    // ADR docs root at `## {{ title }}` (H2), so the auto `## History`
    // tail is a top-level section — the exact shape the audit used.
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "adr", "--title", "Guard ADR"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = std::path::PathBuf::from(created_line(&create.stdout));
    let doc_id = doc_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("")
        .to_string();
    let before = fs::read_to_string(&doc_path).unwrap();
    assert!(before.contains("## History"), "auto History: {before}");
    let mut version = read_doc_version(&dir, &doc_id);

    let del = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "section",
            "delete",
            &doc_id,
            "--expect-version",
            &version,
            "History",
        ])
        .output()
        .unwrap();
    assert!(!del.status.success(), "History delete must be rejected");
    let stderr = String::from_utf8_lossy(&del.stderr);
    assert!(stderr.contains("History"), "names the section: {stderr}");
    assert!(
        stderr.contains("must stay the last section"),
        "mirrors the section_add guard: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&doc_path).unwrap(),
        before,
        "doc byte-identical after the rejected delete"
    );

    // The Comments thread: add a comment, then try to delete the
    // section — rejected, doc untouched.
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            &doc_id,
            "--expect-version",
            &version,
            "--body",
            "hello",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "comment add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let before_comments = fs::read_to_string(&doc_path).unwrap();
    assert!(before_comments.contains("## Comments"), "{before_comments}");
    version = read_doc_version(&dir, &doc_id);
    let del_comments = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "section",
            "delete",
            &doc_id,
            "--expect-version",
            &version,
            "Comments",
        ])
        .output()
        .unwrap();
    assert!(
        !del_comments.status.success(),
        "Comments delete must be rejected"
    );
    let stderr = String::from_utf8_lossy(&del_comments.stderr);
    assert!(stderr.contains("Comments"), "names the section: {stderr}");
    assert_eq!(
        fs::read_to_string(&doc_path).unwrap(),
        before_comments,
        "doc byte-identical after the rejected delete"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_codeblock_remove_and_edit_reject_the_comments_block() {
    let dir = temp_dir("codeblock-guard");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "adr", "--title", "Block Guard"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let doc_path = std::path::PathBuf::from(created_line(&create.stdout));
    let doc_id = doc_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("")
        .to_string();
    let version = read_doc_version(&dir, &doc_id);
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            &doc_id,
            "--expect-version",
            &version,
            "--body",
            "thread\n\n```yaml\nkey: value\n```",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "comment add: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    // The comment body's fence is comment content inside the managed
    // `## Comments` span; `codeblock list` shows it like any other block,
    // so the guard is what protects it.
    let list = nask()
        .current_dir(&dir)
        .args(["doc", "codeblock", "list", &doc_id])
        .output()
        .unwrap();
    let list_text = String::from_utf8_lossy(&list.stdout);
    let index = list_text
        .lines()
        .find(|line| line.contains("yaml"))
        .and_then(|line| line.split_whitespace().next())
        .unwrap_or("")
        .to_string();
    assert!(!index.is_empty(), "comments block listed: {list_text}");

    let before = fs::read_to_string(&doc_path).unwrap();
    let version = read_doc_version(&dir, &doc_id);
    let rm = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "remove",
            &doc_id,
            "--expect-version",
            &version,
            &index,
        ])
        .output()
        .unwrap();
    assert!(
        !rm.status.success(),
        "remove of the comments block must fail"
    );
    let stderr = String::from_utf8_lossy(&rm.stderr);
    assert!(stderr.contains("Comments"), "names the section: {stderr}");
    assert!(
        stderr.contains("comment"),
        "says the thread is protected: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&doc_path).unwrap(),
        before,
        "doc byte-identical after the rejected remove"
    );

    let version = read_doc_version(&dir, &doc_id);
    let edit = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "codeblock",
            "edit",
            &doc_id,
            "--expect-version",
            &version,
            &index,
            "--content",
            "corrupt",
        ])
        .output()
        .unwrap();
    assert!(
        !edit.status.success(),
        "edit of the comments block must fail"
    );
    assert_eq!(
        fs::read_to_string(&doc_path).unwrap(),
        before,
        "doc byte-identical after the rejected edit"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// `issue create --body-file` with a `## Description` body:
// the heading must not be duplicated, and the file lints clean by
// construction.
// ---------------------------------------------------------------------------

#[test]
fn issue_create_body_file_with_description_heading_is_not_duplicated() {
    let dir = temp_dir("issue-body-dedup");
    init_ok(&dir);
    let body_file = dir.join("body.md");
    fs::write(&body_file, "## Description\n\nSome work here.\n").unwrap();

    let create = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Body dedup",
            "--body-file",
            body_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    let issue_path = issue_file(&dir, &id);
    let file = fs::read_to_string(&issue_path).unwrap();
    assert_eq!(
        file.matches("## Description").count(),
        1,
        "single heading by construction: {file}"
    );

    // Lint-clean by construction: no MD024 duplicate-heading finding.
    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint", issue_path.to_str().unwrap()])
        .output()
        .unwrap();
    let lint_text = format!(
        "{}{}",
        String::from_utf8_lossy(&lint.stdout),
        String::from_utf8_lossy(&lint.stderr)
    );
    assert!(
        !lint_text.contains("MD024") && !lint_text.contains("MD080"),
        "no duplicate-heading findings: {lint_text}"
    );
    assert!(
        lint.status.success(),
        "the tool's own output lints clean: {lint_text}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// lossy round-trip: a hand-added issue frontmatter field
// survives an issue update through the CLI.
// ---------------------------------------------------------------------------

#[test]
fn issue_hand_added_frontmatter_field_survives_update() {
    let dir = temp_dir("issue-extra-cli");
    init_ok(&dir);
    let id = create_issue_with_body(&dir, "Extra field", "Body");
    // The hand-added field must ride through the canonical writer (a raw
    // `replacen + fs::write` path produces bytes that the renderer would
    // re-emit
    // differently, which the new version check correctly rejects as
    // stale). Compute the pre-write version, write the issue, then
    // re-read the version before issuing the CLI update.
    let vault = nask_core::vault::Vault::discover(&dir).unwrap();
    let pre = nask_core::issue::read_issue(&vault, &id).unwrap().version();
    let mut issue = nask_core::issue::read_issue(&vault, &id).unwrap();
    issue.extra.insert(
        serde_yaml::Value::String("my_custom_field".into()),
        serde_yaml::Value::String("keep-me".into()),
    );
    nask_core::issue::write_issue_checked(&vault, &issue, &pre).unwrap();
    let version = &cli_issue_version(&dir, &id);

    let update = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            id.as_str(),
            "--expect-version",
            version.as_str(),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        update.status.success(),
        "update: {}",
        String::from_utf8_lossy(&update.stderr)
    );
    let after = fs::read_to_string(issue_file(&dir, &id)).unwrap();
    assert!(
        after.contains("my_custom_field: \"keep-me\""),
        "hand-added field must survive the update: {after}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// `doc create --field key=value` + `issue create/update --field`:
// repeatable flag, first-`=` split, reserved-key rejection,
// declared-mandatory enforcement
// ---------------------------------------------------------------------------

#[test]
fn doc_create_field_flag_sets_frontmatter_and_passes_through() {
    let dir = temp_dir("doc-field");
    let init = nask().current_dir(&dir).args(["init"]).output().unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );

    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Fielded",
            "--field",
            "owner=alice",
            "--field",
            "sprint=12",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let text = fs::read_to_string(docs_file(&dir, "fielded")).unwrap();
    assert!(text.contains("owner: \"alice\""), "{text}");
    assert!(text.contains("sprint: 12"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_field_flag_reserved_key_rejected() {
    let dir = temp_dir("doc-field-reserved");
    nask().current_dir(&dir).args(["init"]).output().unwrap();
    let create = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Fielded",
            "--field",
            "title=hijacked",
        ])
        .output()
        .unwrap();
    assert!(
        !create.status.success(),
        "reserved key must fail the create"
    );
    let stderr = String::from_utf8_lossy(&create.stderr);
    assert!(stderr.contains("reserved"), "{stderr}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_field_flag_missing_equals_is_loud() {
    let dir = temp_dir("doc-field-eq");
    nask().current_dir(&dir).args(["init"]).output().unwrap();
    let create = nask()
        .current_dir(&dir)
        .args([
            "doc", "create", "--type", "doc", "--title", "Fielded", "--field", "owner",
        ])
        .output()
        .unwrap();
    assert!(!create.status.success(), "missing = must fail");
    let stderr = String::from_utf8_lossy(&create.stderr);
    assert!(stderr.contains("KEY=VALUE"), "{stderr}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn create_field_lossy_render_is_refused_loudly_and_writes_nothing() {
    // A `--field` value whose canonical render is lossy but still parses
    // (a nested non-scalar key) must be refused loudly before any byte
    // lands — the doc and issue create routes alike.
    let dir = temp_dir("field-lossy-render");
    let init = nask().current_dir(&dir).args(["init"]).output().unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let vault = nask_core::vault::Vault::discover(&dir).unwrap();
    let docs_before = nask_core::index::markdown_files(&vault, &dir.join("docs")).unwrap();
    let issues_before = nask_core::index::markdown_files(&vault, &dir.join("issues")).unwrap();

    for args in [
        vec![
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Lossy",
            "--field",
            "y=[{? [c, d]: w}]",
        ],
        vec![
            "issue",
            "create",
            "--title",
            "Lossy",
            "--field",
            "y=[{? [c, d]: w}]",
        ],
    ] {
        let create = nask().current_dir(&dir).args(&args).output().unwrap();
        assert!(
            !create.status.success(),
            "{args:?} must be refused: {}",
            String::from_utf8_lossy(&create.stdout)
        );
        let stderr = String::from_utf8_lossy(&create.stderr);
        assert!(
            stderr.contains("the canonical render is lossy"),
            "{args:?}: {stderr}"
        );
    }
    assert_eq!(
        nask_core::index::markdown_files(&vault, &dir.join("docs")).unwrap(),
        docs_before,
        "zero bytes: a refused doc create leaves the docs tree unchanged"
    );
    assert_eq!(
        nask_core::index::markdown_files(&vault, &dir.join("issues")).unwrap(),
        issues_before,
        "zero bytes: a refused issue create leaves the issues tree unchanged"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_field_flag_enforces_declared_mandatory() {
    let dir = temp_dir("issue-field");
    nask().current_dir(&dir).args(["init"]).output().unwrap();
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nissue_fields:\n  sprint:\n    kind: mandatory\n    field_type: int\n",
    )
    .unwrap();

    // Without the declared mandatory field → loud error listing it.
    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Ship it"])
        .output()
        .unwrap();
    assert!(
        !create.status.success(),
        "missing mandatory field must fail"
    );
    let stderr = String::from_utf8_lossy(&create.stderr);
    assert!(
        stderr.contains("missing mandatory field(s): sprint"),
        "{stderr}"
    );

    // With --field sprint=12 → creates; the frontmatter carries it.
    let create = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Ship it",
            "--field",
            "sprint=12",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create with --field: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let issue_dir = fs::read_dir(dir.join("issues/open")).unwrap();
    let file = issue_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&format!("{id}-")))
        })
        .expect("issue file");
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("sprint: 12"), "{text}");

    // A reserved key via --field is rejected loudly (transport-neutral
    // message).
    let create = nask()
        .current_dir(&dir)
        .args([
            "issue", "create", "--title", "Ship it", "--field", "title=x",
        ])
        .output()
        .unwrap();
    assert!(!create.status.success(), "reserved key must fail");
    let stderr = String::from_utf8_lossy(&create.stderr);
    assert!(stderr.contains("tracker-owned"), "{stderr}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_priority_and_label_flags_set_birth_state() {
    // `--priority` + repeatable `--label` are birth-state flags — the
    // file is born with the values and History carries no synthetic
    // update entries. Both transports must land identical on-disk state.
    let dir = temp_dir("issue-create-birth");
    nask().current_dir(&dir).args(["init"]).output().unwrap();

    let create = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Flaky suite",
            "--priority",
            "Low",
            "--label",
            "ci",
            "--label",
            "flaky",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create with --priority/--label: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let issue_dir = fs::read_dir(dir.join("issues/open")).unwrap();
    let file = issue_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&format!("{id}-")))
        })
        .expect("issue file");
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("priority: \"Low\""), "{text}");
    assert!(text.contains("flaky"), "{text}");
    assert!(
        !text.contains("priority: \"PriorityUnassigned\" -> \"Low\""),
        "{text}"
    );
    assert!(!text.contains("label: +"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_priority_out_of_set_is_loud() {
    let dir = temp_dir("issue-create-priority-set");
    nask().current_dir(&dir).args(["init"]).output().unwrap();
    // The retired numeric shape and a string outside the named set are
    // both loud flag rejections naming the set.
    for value in ["5", "Bogus"] {
        let create = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "create",
                "--title",
                "Bad priority",
                "--priority",
                value,
            ])
            .output()
            .unwrap();
        assert!(!create.status.success(), "priority {value} must fail");
        let stderr = String::from_utf8_lossy(&create.stderr);
        assert!(
            stderr.contains("High, Medium, Low, PriorityUnassigned"),
            "{value}: {stderr}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_create_tracker_owned_field_names_typed_params() {
    // The fields map stays closed to the tracker-owned keys; the
    // rejection names the typed priority/label parameters and never the
    // CLI flag (transport-neutral).
    let dir = temp_dir("issue-create-field-typed");
    nask().current_dir(&dir).args(["init"]).output().unwrap();
    for pair in ["labels=ci", "priority=High"] {
        let create = nask()
            .current_dir(&dir)
            .args(["issue", "create", "--title", "Hijacked", "--field", pair])
            .output()
            .unwrap();
        assert!(!create.status.success(), "{pair} must fail");
        let stderr = String::from_utf8_lossy(&create.stderr);
        assert!(stderr.contains("tracker-owned"), "{stderr}");
        assert!(
            stderr.contains("typed priority/label parameters"),
            "{pair}: {stderr}"
        );
        assert!(!stderr.contains("--field"), "{stderr}");
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_field_flag_sets_extra() {
    let dir = temp_dir("issue-update-field");
    nask().current_dir(&dir).args(["init"]).output().unwrap();
    let id = create_issue(&dir, "Tracked");
    let update = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--field",
            "triage_marker=keep",
        ])
        .output()
        .unwrap();
    assert!(
        update.status.success(),
        "update: {}",
        String::from_utf8_lossy(&update.stderr)
    );
    let issue_dir = fs::read_dir(dir.join("issues/open")).unwrap();
    let file = issue_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&format!("{id}-")))
        })
        .expect("issue file");
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("triage_marker: \"keep\""), "{text}");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Read-side version-token contract.
//
// Every read-side CLI tool that returns a doc or issue body MUST carry
// the SHA-256 version token. Read is a snapshot: callers MUST NOT supply
// a version on read. These tests prove
// the contract for `nask doc show --json`, `nask issue read --json`,
// the body-content read tools (`doc toc`, `doc section read`,
// `doc table rows`, `doc link list`, `doc wikilink list`,
// `doc codeblock list`, `doc details list`, `doc comment list`,
// `doc frontmatter get`, `doc category get`), and the end-to-end
// read → version → mutate loop through the CLI.
// ---------------------------------------------------------------------------

/// `nask doc show --json` carries the SHA-256 version token matching
/// `edit_batch::version_for(to_markdown())` of the on-disk file.
#[test]
fn doc_show_json_carries_sha256_version_token() {
    let dir = temp_dir("doc-show-version");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Show version", "# Show version\n\nbody\n");

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "show", "--json", "show-version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc show --json: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let version = parsed["version"]
        .as_str()
        .expect("doc_show --json must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");
    let on_disk = std::fs::read_to_string(docs_file(&dir, "show-version")).unwrap();
    let expected = nask_core::edit_batch::version_for(&on_disk);
    assert_eq!(version, expected, "version must match on-disk bytes");
    fs::remove_dir_all(&dir).ok();
}

/// `doc show --json` carries the structured `comments` array in the same
/// `DocComment` shape `issue show --json` serves — the doc read surface
/// must not lag the issue side for scripts reading comments.
#[test]
fn doc_show_json_carries_the_structured_comments_array() {
    let dir = temp_dir("doc-show-comments");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Commented JSON",
        "# Commented JSON\n\n## Details\n\nstuff\n",
    );
    for body in ["First", "Second"] {
        let add = nask()
            .current_dir(&dir)
            .args(["doc", "comment", "add", "commented-json", "--body", body])
            .output()
            .unwrap();
        assert!(
            add.status.success(),
            "add: {}",
            String::from_utf8_lossy(&add.stderr)
        );
    }
    let reply = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "commented-json",
            "--body",
            "A reply",
            "--reply-to",
            "c1",
        ])
        .output()
        .unwrap();
    assert!(
        reply.status.success(),
        "reply: {}",
        String::from_utf8_lossy(&reply.stderr)
    );

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "show", "commented-json", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc show --json: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let comments = parsed["comments"].as_array().expect("comments array");
    assert_eq!(comments.len(), 2, "{parsed}");
    assert_eq!(comments[0]["id"], "c1", "{parsed}");
    assert_eq!(comments[0]["body"], "First", "{parsed}");
    assert_eq!(comments[0]["replies"][0]["id"], "c1-r1", "{parsed}");
    assert_eq!(comments[0]["replies"][0]["body"], "A reply", "{parsed}");
    assert_eq!(comments[1]["id"], "c2", "{parsed}");
    assert_eq!(comments[1]["body"], "Second", "{parsed}");

    // Parity: the issue side serves the same `DocComment` shape.
    let id = create_issue(&dir, "Comment host");
    let add = nask()
        .current_dir(&dir)
        .args(["issue", "comment", "add", &id, "--body", "Issue note"])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "issue add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", "--json", &id])
        .output()
        .unwrap();
    assert!(show.status.success());
    let issue_json: serde_json::Value = serde_json::from_slice(&show.stdout).expect("json");
    let issue_comments = issue_json["comments"].as_array().expect("issue comments");
    assert_eq!(issue_comments[0]["body"], "Issue note", "{issue_json}");
    // Same key set as a doc comment without replies (`replies` is omitted
    // when empty on both sides).
    let doc_keys: Vec<&String> = comments[1]
        .as_object()
        .expect("doc comment object")
        .keys()
        .collect();
    let issue_keys: Vec<&String> = issue_comments[0]
        .as_object()
        .expect("issue comment object")
        .keys()
        .collect();
    assert_eq!(
        doc_keys, issue_keys,
        "doc show --json comments must carry the issue side's DocComment shape"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask issue read --json` carries the SHA-256 version token
/// matching `Issue::version()` for a freshly created issue (the
/// canonical issue-side caller token).
#[test]
fn issue_read_json_carries_sha256_version_token() {
    let dir = temp_dir("issue-read-version");
    init_ok(&dir);
    let id = create_issue(&dir, "Read me for version");

    let out = nask()
        .current_dir(&dir)
        .args(["issue", "read", "--json", &id])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "issue read --json: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let version = parsed["version"]
        .as_str()
        .expect("issue_read --json must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");
    fs::remove_dir_all(&dir).ok();
}

/// `nask issue show --json` carries the SHA-256 version token — the
/// `show` face must not lag the `read`/`list --json`/create surfaces
/// `show --json` is built from the same
/// [`IssueSummary`] DTO as the MCP issue tools, so the caller token the
/// agent needs to mutate the issue is present on every JSON read face.
#[test]
fn issue_show_json_carries_sha256_version_token() {
    let dir = temp_dir("issue-show-version");
    init_ok(&dir);
    let id = create_issue(&dir, "Show me for version");

    let out = nask()
        .current_dir(&dir)
        .args(["issue", "show", "--json", &id])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "issue show --json: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let version = parsed["version"]
        .as_str()
        .expect("issue_show --json must carry version")
        .to_string();
    assert!(version.starts_with("sha256:"), "{parsed}");
    // The show token matches the read token (the same on-disk render),
    // and both are prefixed sha256: like every other JSON read surface.
    let read = nask()
        .current_dir(&dir)
        .args(["issue", "read", "--json", &id])
        .output()
        .unwrap();
    let read_json: serde_json::Value = serde_json::from_slice(&read.stdout).expect("json");
    assert_eq!(
        version,
        read_json["version"].as_str().unwrap(),
        "show/read must carry the identical version token"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask doc show` text mode appends the SHA-256 version token as a
/// footer line (humans and scrapers can pipe the token into a subsequent
/// mutating call).
#[test]
fn doc_show_text_appends_sha256_version_footer() {
    let dir = temp_dir("doc-show-text-version");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Footer version", "# Footer version\n\nbody\n");

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "show", "footer-version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc show: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().expect("output must not be empty");
    assert!(
        last.starts_with("version: sha256:"),
        "doc show text mode must end with version footer: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// End-to-end CLI: read → version → mutate succeeds; read → version
/// → mutate with the ORIGINAL version after an external change
/// fails with the actionable `StaleVersion` guidance.
#[test]
fn read_version_then_mutate_succeeds_and_stale_fails_via_cli() {
    let dir = temp_dir("read-version-mutate-cli");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Round trip CLI",
        "# Round trip CLI\n\n## Summary\n\nfirst summary\n\n## Context\n\nctx\n\n## Details\n\ndet\n\n## Related\n\nrel\n",
    );

    // Step 1: read → version.
    let read = nask()
        .current_dir(&dir)
        .args(["read", "--json", "round-trip-cli"])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "read --json: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).expect("json");
    let token = parsed["version"].as_str().expect("version").to_string();

    // Step 2: mutate with the read token succeeds.
    let mutate = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "round-trip-cli",
            "--expect-version",
            &token,
            "--range",
            "13",
            "13",
            "--content",
            "rewritten summary\n",
        ])
        .output()
        .unwrap();
    assert!(
        mutate.status.success(),
        "mutate with read token: {}",
        String::from_utf8_lossy(&mutate.stderr)
    );

    // Step 3: capture the new token (read after the mutation) so we
    // can produce an external change.
    let read2 = nask()
        .current_dir(&dir)
        .args(["read", "--json", "round-trip-cli"])
        .output()
        .unwrap();
    let parsed2: serde_json::Value = serde_json::from_slice(&read2.stdout).expect("json");
    let stale_token = parsed2["version"].as_str().expect("version").to_string();

    // Step 4: external edit while the caller holds the stale token.
    let path = docs_file(&dir, "round-trip-cli");
    let on_disk = std::fs::read_to_string(&path).unwrap();
    let external = on_disk.replace("rewritten summary", "external edit");
    std::fs::write(&path, &external).unwrap();

    // Step 5: mutate with the now-stale token fails loudly.
    let stale = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "round-trip-cli",
            "--expect-version",
            &stale_token,
            "--range",
            "13",
            "13",
            "--content",
            "another rewrite\n",
        ])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "mutate with stale token must fail");
    let stderr = String::from_utf8_lossy(&stale.stderr);
    assert!(
        stderr.contains("stale"),
        "stale-error must be loud: {stderr}"
    );
    assert!(
        stderr.contains("re-read"),
        "stale-error must guide the caller to re-read: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        external,
        "external edit must stay on disk (no partial write)"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask doc toc` text mode appends the SHA-256 version token as a
/// footer line. The CLI read-side uses text mode + a version footer for
/// tools that have no `--json`.
#[test]
fn doc_toc_text_appends_sha256_version_footer() {
    let dir = temp_dir("doc-toc-version");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Toc version",
        "# Toc version\n\n## Alpha\n\nfirst\n\n## Beta\n\nsecond\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "toc", "toc-version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc toc: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().expect("output must not be empty");
    assert!(
        last.starts_with("version: sha256:"),
        "doc toc text mode must end with version footer: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask doc section read` text mode appends the SHA-256 version
/// token as a footer line.
#[test]
fn doc_section_read_text_appends_sha256_version_footer() {
    let dir = temp_dir("doc-section-read-version");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Section version",
        "# Section version\n\n## Alpha\n\nfirst\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "section",
            "read",
            "section-version",
            "Section version",
            "Alpha",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc section read: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().expect("output must not be empty");
    assert!(
        last.starts_with("version: sha256:"),
        "doc section read text mode must end with version footer: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask doc table rows` text mode appends the SHA-256 version
/// token as a footer line.
#[test]
fn doc_table_rows_text_appends_sha256_version_footer() {
    let dir = temp_dir("doc-table-rows-version");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Table version",
        "# Table version\n\n## Data\n\n| H1 | H2 |\n| --- | --- |\n| a | b |\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "table",
            "rows",
            "table-version",
            "Table version",
            "Data",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc table rows: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().expect("output must not be empty");
    assert!(
        last.starts_with("version: sha256:"),
        "doc table rows text mode must end with version footer: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask doc link list` text mode appends the SHA-256 version
/// token as a footer line.
#[test]
fn doc_link_list_text_appends_sha256_version_footer() {
    let dir = temp_dir("doc-link-list-version");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Link list version",
        "# Link list version\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\n[d](/d.md)\n\n## Related\n\nr\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "link",
            "list",
            "link-list-version",
            "Link list version",
            "Details",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc link list: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().expect("output must not be empty");
    assert!(
        last.starts_with("version: sha256:"),
        "doc link list text mode must end with version footer: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask doc wikilink list` text mode appends the SHA-256 version
/// token as a footer line.
#[test]
fn doc_wikilink_list_text_appends_sha256_version_footer() {
    let dir = temp_dir("doc-wikilink-list-version");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Wikilink list version",
        "# Wikilink list version\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\n[[target]]\n\n## Related\n\nr\n",
    );
    create_doc_with_body(&dir, "doc", "Target", "# Target\n");

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "wikilink",
            "list",
            "wikilink-list-version",
            "Wikilink list version",
            "Details",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc wikilink list: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().expect("output must not be empty");
    assert!(
        last.starts_with("version: sha256:"),
        "doc wikilink list text mode must end with version footer: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask doc codeblock list` text mode appends the SHA-256 version
/// token as a footer line.
#[test]
fn doc_codeblock_list_text_appends_sha256_version_footer() {
    let dir = temp_dir("doc-codeblock-list-version");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Codeblock list version",
        "# Codeblock list version\n\n```rust\nfn main(){}\n```\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "codeblock", "list", "codeblock-list-version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc codeblock list: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().expect("output must not be empty");
    assert!(
        last.starts_with("version: sha256:"),
        "doc codeblock list text mode must end with version footer: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask doc details list` text mode appends the SHA-256 version
/// token as a footer line.
#[test]
fn doc_details_list_text_appends_sha256_version_footer() {
    let dir = temp_dir("doc-details-list-version");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Details list version",
        "# Details list version\n\n<details><summary>s</summary>\n\nbody\n\n</details>\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Related\n\nr\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "details", "list", "details-list-version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc details list: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().expect("output must not be empty");
    assert!(
        last.starts_with("version: sha256:"),
        "doc details list text mode must end with version footer: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask doc comment list` text mode appends the SHA-256 version
/// token as a footer line.
#[test]
fn doc_comment_list_text_appends_sha256_version_footer() {
    let dir = temp_dir("doc-comment-list-version");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Comment list version",
        "# Comment list version\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n\n## Comments\n\n```yaml\n- id: c1\n  author: alice\n  at: 2026-01-01T00:00:00Z\n  body: hello\n```\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "list", "comment-list-version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc comment list: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().expect("output must not be empty");
    assert!(
        last.starts_with("version: sha256:"),
        "doc comment list text mode must end with version footer: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask doc frontmatter get` text mode appends the SHA-256 version
/// token as a footer line.
#[test]
fn doc_frontmatter_get_text_appends_sha256_version_footer() {
    let dir = temp_dir("doc-frontmatter-get-version");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "FM get version",
        "# FM get version\n\n## Summary\n\ns\n\n## Context\n\nc\n\n## Details\n\nd\n\n## Related\n\nr\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "frontmatter", "get", "fm-get-version", "title"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc frontmatter get: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().expect("output must not be empty");
    assert!(
        last.starts_with("version: sha256:"),
        "doc frontmatter get text mode must end with version footer: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `nask doc category get` text mode appends the SHA-256 version
/// token as a footer line.
#[test]
fn doc_category_get_text_appends_sha256_version_footer() {
    let dir = temp_dir("doc-category-get-version");
    init_ok(&dir);
    nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "research-note",
            "--title",
            "Cat version",
            "--category",
            "standards",
        ])
        .output()
        .unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["doc", "category", "get", "cat-version"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "doc category get: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().expect("output must not be empty");
    assert!(
        last.starts_with("version: sha256:"),
        "doc category get text mode must end with version footer: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// Hermetic no-sibling proof: a copy of the `nask` binary ALONE in a
/// private directory — no `nask-mcp` beside it — with PATH neutralised,
/// running `nask mcp`, must serve a full JSON-RPC handshake over stdio
/// and exit cleanly on stdin EOF. The server ships inside the binary;
/// nothing is exec'd or looked up on disk.
#[test]
fn mcp_runs_without_the_sibling_binary() {
    // Copy (never hard-link): a hard link would share the source inode,
    // and a concurrent open-for-write window on that inode from the
    // build/parallel scheduling made an earlier test's exec fail with
    // ETXTBSY — a flaky "Text file busy" unrelated to the behavior
    // under test. A private copy is the hermetic no-sibling layout.
    //
    // The copy lands under target/tmp, NOT /tmp:
    // on this environment's /tmp overlayfs (Docker Desktop linuxkit),
    // a file written and closed microseconds earlier can still refuse
    // exec with ETXTBSY — instrumented `/proc` scans at the failure
    // showed NO holder of any fd mode on the copy path, i.e. the
    // write-access block is stale overlayfs accounting on the freshly
    // written upper inode (the known post-write-exec class), not a
    // live writer. The write-then-exec handoff on the target fs (where
    // cargo execs built binaries all day) has no such history.
    let dir = target_tmp_dir("mcp-no-sibling");
    let copy = dir.join("nask");
    fs::copy(env!("CARGO_BIN_EXE_nask"), &copy).expect("copy nask binary");

    // A vault for the server to serve: vault-carrying scratch stays OFF
    // target/tmp (the up-walk discovery would resolve the workspace's
    // own vault first).
    let vault = temp_dir("mcp-no-sibling-vault");
    init_ok(&vault);

    // Bounded retry (defense-in-depth, never a substitute): 4 attempts,
    // ≤200ms total backoff, ONLY around this one spawn call — if the
    // exec still fails, the invariant under test fails loudly below.
    let mut attempts = 0;
    let mut child = loop {
        attempts += 1;
        match Command::new(&copy)
            .arg("mcp")
            .current_dir(&vault)
            // Empty PATH gives execvp nothing searchable and this
            // private dir holds no nask-mcp either — the server must
            // still be right there, in process.
            .env("PATH", "")
            .env_remove("NASK_VAULT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => break child,
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempts < 4 => {
                std::thread::sleep(std::time::Duration::from_millis(25 * attempts));
            }
            Err(e) => panic!("exec copy: {e}"),
        }
    };

    // A child that fails before reading any frame leaves the write
    // observing EPIPE; the assertions below are the contract and must
    // decide the outcome.
    let _ = child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2026-07-28\",\"capabilities\":{},\"clientInfo\":{\"name\":\"t\",\"version\":\"0\"}}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n",
        );
    drop(child.stdin.take());

    let mut stdout = String::new();
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut stdout)
        .expect("read stdout");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .expect("stderr")
        .read_to_string(&mut stderr)
        .expect("read stderr");
    let status = child.wait().unwrap();

    assert!(
        status.success(),
        "`nask mcp` must serve in process with no sibling and no PATH, \
         and exit cleanly on stdin EOF, got {status:?}; stderr: {stderr}"
    );

    // Stdout purity: every line must parse as JSON — any log noise on
    // the protocol stream breaks clients (SEP-2577).
    let frames: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            serde_json::from_str(l)
                .unwrap_or_else(|e| panic!("stdout polluted with non-JSON ({e}): {l:?}"))
        })
        .collect();
    let init = frames
        .iter()
        .find(|f| f.get("id").and_then(serde_json::Value::as_i64) == Some(1))
        .expect("no initialize response frame");
    assert!(init.get("error").is_none(), "initialize errored: {init}");
    let tools = frames
        .iter()
        .find(|f| f.get("id").and_then(serde_json::Value::as_i64) == Some(2))
        .expect("no tools/list response frame");
    let tool_count = tools
        .pointer("/result/tools")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    assert!(tool_count > 0, "tools/list served no tools: {tools}");

    fs::remove_dir_all(&dir).ok();
}

/// Spawn `nask mcp` end-to-end — the server runs in process inside the
/// child, so this is the automated check that the subcommand serves
/// JSON-RPC over inherited stdio and exits cleanly on stdin EOF.
#[test]
fn mcp_serves_jsonrpc_over_inherited_stdio() {
    let dir = temp_dir("mcp-stdio");
    init_ok(&dir);

    let mut child = Command::new(env!("CARGO_BIN_EXE_nask"))
        .arg("mcp")
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nask mcp");

    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2026-07-28\",\"capabilities\":{},\"clientInfo\":{\"name\":\"t\",\"version\":\"0\"}}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n",
        )
        .expect("write requests");

    // Close stdin so the server sees EOF and exits; without this
    // `read_to_string` below blocks forever.
    drop(child.stdin.take());

    let mut stdout = String::new();
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut stdout)
        .expect("read stdout");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .expect("stderr")
        .read_to_string(&mut stderr)
        .expect("read stderr");

    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "the server must exit cleanly on stdin EOF, got {status:?}; stderr: {stderr}"
    );

    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(
        !lines.is_empty(),
        "no JSON-RPC responses reached inherited stdout; stderr: {stderr}"
    );

    // Stdout purity: every line must parse as JSON — any log noise on the
    // protocol stream breaks clients (SEP-2577).
    let frames: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| {
            serde_json::from_str(l)
                .unwrap_or_else(|e| panic!("stdout polluted with non-JSON ({e}): {l:?}"))
        })
        .collect();

    let init = frames
        .iter()
        .find(|f| f.get("id").and_then(serde_json::Value::as_i64) == Some(1))
        .expect("no initialize response frame");
    assert!(init.get("error").is_none(), "initialize errored: {init}");
    assert!(
        init.pointer("/result/serverInfo/name").is_some(),
        "initialize response missing result.serverInfo: {init}"
    );

    let tools = frames
        .iter()
        .find(|f| f.get("id").and_then(serde_json::Value::as_i64) == Some(2))
        .expect("no tools/list response frame");
    let tool_count = tools
        .pointer("/result/tools")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    assert!(
        tool_count > 0,
        "tools/list served no tools through `nask mcp`: {tools}"
    );

    fs::remove_dir_all(&dir).ok();
}

// ---- gating-name normalization ----

/// `tools:` referencing a retired tool name stays FATAL at startup for
/// normal subcommands, but `doctor --fix` reaches its own normalizer:
/// stale names are substituted with their capability successor and the
/// vault loads cleanly afterward.
#[test]
fn doctor_fix_normalizes_stale_gating_names() {
    let dir = temp_dir("doctor-gating-normalize");
    init_ok(&dir);
    let yaml = dir.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&yaml).unwrap();
    fs::write(
        &yaml,
        format!(
            "{existing}\ntools:\n  deny: [doc_frontmatter_set, doc_line_insert, doc_line_replace, doc_line_remove, doc_query, issue_query, doc_codeblock_list, doc_related_list, issue_subtask_list, doc_read, doc_toc, doc_section_read, doc_table_rows, doc_links, doc_category_get, doc_frontmatter_get, doc_frontmatter_list, doc_list, issue_list, issue_subtask_set, list_elements]\n"
        ),
    )
    .unwrap();

    // Normal verbs are still refused at startup (fatal posture kept).
    let refused = nask()
        .current_dir(&dir)
        .args(["doc", "list"])
        .output()
        .unwrap();
    assert!(
        !refused.status.success(),
        "stale tool names must stay fatal outside doctor: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("doc_frontmatter_set"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );

    // doctor --fix repairs the config: the retired line-trio names
    // normalize to the surviving line ops, the query pair routes to the
    // `search` tool, the list family routes to `elements`, the read
    // family routes to `read`, and the listing pair + subtask toggle
    // route to `list` / `issue_update`.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let fix_out = String::from_utf8_lossy(&fix.stdout);
    for retired in [
        "doc_frontmatter_set",
        "doc_line_insert",
        "doc_line_replace",
        "doc_line_remove",
        "doc_query",
        "issue_query",
        "doc_codeblock_list",
        "doc_related_list",
        "issue_subtask_list",
        "doc_read",
        "doc_toc",
        "doc_section_read",
        "doc_table_rows",
        "doc_links",
        "doc_category_get",
        "doc_frontmatter_get",
        "doc_frontmatter_list",
        "doc_list",
        "issue_list",
        "issue_subtask_set",
        "list_elements",
    ] {
        assert!(
            fix_out.contains(retired),
            "fix must report the {retired} substitution: {fix_out}"
        );
    }
    assert!(
        fix_out.contains("edit")
            && fix_out.contains("search")
            && fix_out.contains("elements")
            && fix_out.contains("read")
            && fix_out.contains("issue_update"),
        "fix names the successor tools: {fix_out}"
    );
    let rewritten = fs::read_to_string(&yaml).unwrap();
    assert!(
        rewritten.contains("prefix:"),
        "the rest of the config stays intact: {rewritten}"
    );
    // Every substituted successor is present (multiple retired names
    // may map to the same successor).
    assert!(
        rewritten.contains("edit")
            && rewritten.contains("search")
            && rewritten.contains("elements")
            && rewritten.contains("read")
            && rewritten.contains("issue_update"),
        "the successors are in the config: {rewritten}"
    );
    assert!(
        !rewritten.contains("doc_frontmatter_set")
            && !rewritten.contains("doc_line_insert")
            && !rewritten.contains("doc_line_replace")
            && !rewritten.contains("doc_line_remove")
            && !rewritten.contains("doc_query")
            && !rewritten.contains("issue_query")
            && !rewritten.contains("doc_read")
            && !rewritten.contains("doc_toc")
            && !rewritten.contains("doc_section_read")
            && !rewritten.contains("doc_table_rows")
            && !rewritten.contains("doc_links")
            && !rewritten.contains("doc_category_get")
            && !rewritten.contains("doc_frontmatter_get")
            && !rewritten.contains("doc_frontmatter_list")
            && !rewritten.contains("list_elements"),
        "stale names gone from config: {rewritten}"
    );

    // The vault loads normally again.
    let ok = nask()
        .current_dir(&dir)
        .args(["doc", "list"])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "post-fix load: {}",
        String::from_utf8_lossy(&ok.stderr)
    );

    fs::remove_dir_all(&dir).ok();
}

/// Without `--fix`, doctor REPORTS the stale names as findings and exits
/// unhealthy; genuinely unknown names keep failing even under doctor.
#[test]
fn doctor_reports_stale_gating_names_without_fixing() {
    let dir = temp_dir("doctor-gating-report");
    init_ok(&dir);
    let yaml = dir.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&yaml).unwrap();
    fs::write(
        &yaml,
        format!("{existing}\ntools:\n  deny: [doc_category_set]\n"),
    )
    .unwrap();

    let report = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    assert!(
        !report.status.success(),
        "stale names mark the vault unhealthy"
    );
    let out = format!(
        "{}{}",
        String::from_utf8_lossy(&report.stdout),
        String::from_utf8_lossy(&report.stderr)
    );
    assert!(out.contains("doc_category_set"), "{out}");
    assert!(
        out.contains("vault doctor fix"),
        "the remedy path is named: {out}"
    );
    // The config itself is untouched without --fix.
    assert!(
        fs::read_to_string(&yaml)
            .unwrap()
            .contains("doc_category_set")
    );

    // A truly unknown name is NOT retired: even doctor cannot proceed.
    fs::write(
        &yaml,
        format!("{existing}\ntools:\n  deny: [totally_bogus_tool]\n"),
    )
    .unwrap();
    let bogus = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        !bogus.status.success(),
        "non-retired unknown names remain fatal: {}",
        String::from_utf8_lossy(&bogus.stderr)
    );

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Tool-gating ENFORCEMENT: gated commands reject, not just hide
// ---------------------------------------------------------------------------

/// Gating is a real CLI boundary — a gated leaf is hidden from
/// `--help` AND rejected at the parsed command path with a loud, actionable
/// message (exit 2) before it can execute. The ungated surface keeps working.
#[test]
fn gated_leaf_is_rejected_at_parse_time_not_only_hidden() {
    let dir = temp_dir("gating-enforced");
    init_ok(&dir);
    let yaml = dir.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&yaml).unwrap();
    fs::write(
        &yaml,
        format!("{existing}\ntools:\n  deny: [read, doc_create]\n"),
    )
    .unwrap();

    // Concealment half still holds: gated leaves stay out of --help.
    let help = nask().current_dir(&dir).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(
        !help_text
            .lines()
            .any(|line| line.split_whitespace().next() == Some("read")),
        "`read` must stay hidden from help: {help_text}"
    );

    // Enforcement half: invoking a gated nested leaf fails loudly and
    // never executes — no file is created.
    let denied = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Nope"])
        .output()
        .unwrap();
    assert_eq!(
        denied.status.code(),
        Some(2),
        "a gated command exits 2: {}",
        String::from_utf8_lossy(&denied.stderr)
    );
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(stderr.contains("doc create"), "names the path: {stderr}");
    assert!(
        stderr.contains("disabled by the vault's tools config"),
        "names the gate: {stderr}"
    );
    assert!(
        !docs_file(&dir, "nope").exists(),
        "a rejected gated command never executes"
    );

    // The same rejection holds for a top-level gated leaf.
    let denied = nask()
        .current_dir(&dir)
        .args(["read", "whatever"])
        .output()
        .unwrap();
    assert_eq!(denied.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("disabled by the vault's tools config"),
        "{}",
        String::from_utf8_lossy(&denied.stderr)
    );

    // The ungated surface still runs.
    let ok = nask()
        .current_dir(&dir)
        .args(["vault", "info"])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "ungated commands keep working: {}",
        String::from_utf8_lossy(&ok.stderr)
    );

    fs::remove_dir_all(&dir).ok();
}

/// The `doctor` repair path stays reachable under any gating state —
/// the root-token exemption holds while gating enforces.
#[test]
fn doctor_stays_reachable_under_gating() {
    let dir = temp_dir("gating-doctor-exempt");
    init_ok(&dir);
    let yaml = dir.join(".nask/nask.yaml");
    let existing = fs::read_to_string(&yaml).unwrap();
    fs::write(&yaml, format!("{existing}\ntools:\n  preset: safe\n")).unwrap();

    // `preset: safe` gates destructive commands (here: doc_create)...
    let denied = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Nope"])
        .output()
        .unwrap();
    assert_eq!(denied.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("disabled by the vault's tools config")
    );

    // ...but the repair path runs (exempt by root command token). Doctor
    // may exit 1 on findings (a fresh vault's index is not built); the
    // assertion is that it EXECUTED rather than being gated out.
    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&doctor.stdout),
        String::from_utf8_lossy(&doctor.stderr)
    );
    assert!(
        !combined.contains("disabled by the vault's tools config"),
        "doctor must not be gated: {combined}"
    );
    assert!(
        combined.contains("tools gating:"),
        "doctor executed its report: {combined}"
    );

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// resource get (CLI parity with the MCP resource_get tool)
// ---------------------------------------------------------------------------

#[test]
fn resource_get_prints_bundled_guide_bytes_exactly() {
    let dir = temp_dir("resource-get-guide");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args(["resource", "get", "nask://guide"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "resource get: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        nask_core::resources::VAULT_GUIDE,
        "stdout must carry the bundled guide bytes verbatim"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn resource_get_serves_schema_template_dsl_and_doc_types() {
    let dir = temp_dir("resource-get-kinds");
    init_ok(&dir);

    let schema = nask()
        .current_dir(&dir)
        .args(["resource", "get", "nask://schema"])
        .output()
        .unwrap();
    assert!(
        schema.status.success(),
        "{}",
        String::from_utf8_lossy(&schema.stderr)
    );
    let schema_text = String::from_utf8_lossy(&schema.stdout);
    assert!(schema_text.contains("doc_types:"), "{schema_text}");

    let adr = nask()
        .current_dir(&dir)
        .args(["resource", "get", "nask://template/adr"])
        .output()
        .unwrap();
    assert!(
        adr.status.success(),
        "{}",
        String::from_utf8_lossy(&adr.stderr)
    );
    let adr_text = String::from_utf8_lossy(&adr.stdout);
    assert!(adr_text.contains("### Context"), "{adr_text}");

    let dsl = nask()
        .current_dir(&dir)
        .args(["resource", "get", "nask://reference/query-dsl"])
        .output()
        .unwrap();
    assert!(
        dsl.status.success(),
        "{}",
        String::from_utf8_lossy(&dsl.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&dsl.stdout),
        nask_core::resources::QUERY_DSL
    );

    let doc_types = nask()
        .current_dir(&dir)
        .args(["resource", "get", "nask://reference/doc-types"])
        .output()
        .unwrap();
    assert!(
        doc_types.status.success(),
        "{}",
        String::from_utf8_lossy(&doc_types.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&doc_types.stdout),
        nask_core::resources::DOC_TYPES
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn resource_get_accepts_bare_uri_without_scheme() {
    let dir = temp_dir("resource-get-bare");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args(["resource", "get", "guide"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bare uri: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        nask_core::resources::VAULT_GUIDE
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn resource_get_unknown_uri_fails_loudly_naming_valid_uris() {
    let dir = temp_dir("resource-get-unknown");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args(["resource", "get", "nask://nope"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "unknown uri must exit nonzero");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("unknown resource"), "{stderr}");
    assert!(
        stderr.contains("nask://guide"),
        "error must name valid URIs: {stderr}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn resource_get_json_matches_mcp_dto_shape() {
    let dir = temp_dir("resource-get-json");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args(["resource", "get", "nask://guide", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_str(&String::from_utf8_lossy(&out.stdout))
        .expect("--json output must be valid JSON");
    assert_eq!(value["uri"], "nask://guide");
    assert_eq!(value["content"], nask_core::resources::VAULT_GUIDE);
    assert_eq!(value["ttl_ms"], 300_000);
    assert_eq!(value["cache_scope"], "public");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// vault resources list (the page registry drives the CLI listing —
// CLI-only porcelain over the one listing assembly the protocol's
// resources/list channel serves)
// ---------------------------------------------------------------------------

#[test]
fn vault_resources_list_renders_the_registry_listing() {
    let dir = temp_dir("vault-resources-list");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "resources", "list"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "vault resources list: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    for fragment in [
        "nask://schema",
        "nask://guide/overview",
        "nask://reference/lint",
        "nask://template/adr",
        "text/markdown",
    ] {
        assert!(
            text.contains(fragment),
            "the listing carries {fragment}: {text}"
        );
    }
    assert!(text.contains("resources: "), "the summary line: {text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_resources_list_json_matches_the_listing_assembly() {
    let dir = temp_dir("vault-resources-list-json");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "resources", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_str(&String::from_utf8_lossy(&out.stdout))
        .expect("--json output must be valid JSON");
    let entries = value["entries"].as_array().expect("entries array");
    assert_eq!(value["count"], entries.len());

    let find = |uri: &str| {
        entries
            .iter()
            .find(|entry| entry["uri"] == uri)
            .unwrap_or_else(|| panic!("{uri} is listed"))
    };
    let guide = find("nask://guide");
    assert_eq!(guide["title"], guide["name"]);
    assert_eq!(guide["mime_type"], "text/markdown");
    assert_eq!(guide["audience"], serde_json::json!(["user", "assistant"]));
    let priority = guide["priority"].as_f64().expect("a scaled priority");
    assert!((0.0..=1.0).contains(&priority), "{priority}");

    let agents = find("nask://guide/agents");
    assert_eq!(agents["audience"], serde_json::json!(["assistant"]));
    assert!(agents["priority"].as_f64().unwrap() < priority);

    let schema = find("nask://schema");
    assert_eq!(schema["mime_type"], "application/yaml");
    assert!(schema["audience"].is_null(), "{schema}");
    assert!(schema["priority"].is_null(), "{schema}");

    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// CLI parity of the unified edit contract — the
// porcelain keeps the full text (include_text: true is the CLI default)
// and --json errors emit the SAME {applied, error, ops?, version?}
// envelope the MCP family emits.
// ---------------------------------------------------------------------------

#[test]
fn edit_cli_json_keeps_the_full_text() {
    // The CLI porcelain is the text-primary transport: its --json result
    // still carries the resulting document (include_text defaults true
    // on the CLI), unlike the MCP default.
    let dir = temp_dir("edit-cli-text");
    init_ok(&dir);
    let doc_path = create_doc_via_stdin(
        &dir,
        "Text Doc",
        "# Text Doc\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nold body\n\n## Related\n\nrel\n",
    );
    let read = nask()
        .current_dir(&dir)
        .args(["read", "--json", "text-doc"])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
    let version = parsed["version"].as_str().unwrap().to_string();
    let line_no = parsed["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["text"] == "old body")
        .expect("old body line")["number"]
        .as_u64()
        .unwrap();
    let batch = serde_json::json!([
        {"kind": "update", "range": [line_no, line_no], "text": "new body"}
    ]);
    let applied = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "text-doc",
            "--expect-version",
            &version,
            "--batch",
            "-",
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(batch.to_string().as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(
        applied.status.success(),
        "edit: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(result["text_omitted"], serde_json::json!(false));
    let text = result["text"].as_str().expect("CLI keeps the full text");
    assert!(text.contains("new body"), "{text}");
    assert_eq!(
        text,
        fs::read_to_string(&doc_path).unwrap(),
        "the echoed text is the persisted document"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn edit_cli_json_errors_emit_the_envelope() {
    // --json consumers must never parse prose: even the non-rejection
    // failure path (unresolvable target) emits the structured envelope.
    let dir = temp_dir("edit-cli-envelope");
    init_ok(&dir);
    let out = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "no-such-target",
            "--expect-version",
            "sha256:0000",
            // An empty batch keeps the command well-formed (a missing
            // --range/--section would die at argv-usage level, before
            // any target resolution) so the failure is the intended
            // tool-level "unresolvable target".
            "--batch",
            "-",
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .ok_or_else(|| std::io::Error::other("no stdin"))?
                .write_all(b"[]")?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(!out.status.success(), "a failed edit exits nonzero");
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout)
        .expect("--json errors print the envelope JSON on stdout");
    assert_eq!(envelope["applied"], serde_json::json!(false));
    assert!(
        envelope["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()),
        "the envelope carries the human summary: {envelope}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_update_label_matches_birth_state_normalization() {
    // Birth-state create trims/rejects-empty/dedupes labels; the update
    // path must normalize identically — one rule, both write paths —
    // else a "  ci  " label is stored verbatim and unreachable via
    // `tags:<label>` search.
    let dir = temp_dir("update-label-normalize");
    init_ok(&dir);
    let id = create_issue(&dir, "Label normalize");

    // A whitespace-only label is a loud rejection, never a silent store.
    let empty = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--label",
            "  ",
        ])
        .output()
        .unwrap();
    assert!(
        !empty.status.success(),
        "whitespace-only label must be rejected, got: {}",
        String::from_utf8_lossy(&empty.stdout)
    );
    assert!(
        String::from_utf8_lossy(&empty.stderr).contains("label must not be empty"),
        "rejection names the rule: {}",
        String::from_utf8_lossy(&empty.stderr)
    );

    // Untrimmed labels are stored trimmed and duplicates collapse —
    // the same normalization birth state applies.
    let trimmed = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--label",
            "  ci  ",
            "--label",
            "ci",
        ])
        .output()
        .unwrap();
    assert!(
        trimmed.status.success(),
        "{}",
        String::from_utf8_lossy(&trimmed.stderr)
    );
    let show = nask()
        .current_dir(&dir)
        .args(["issue", "show", &id, "--json"])
        .output()
        .unwrap();
    let shown = parse_json(&show);
    assert_eq!(
        shown["labels"],
        serde_json::json!(["ci"]),
        "update must store trimmed, deduped labels: {shown}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn validate_counts_notes_not_docs() {
    // The vault count spans docs AND issues — calling them all "docs" is
    // ambiguous wording for a newcomer checking the message against
    // their vault.
    let dir = temp_dir("validate-note-noun");
    init_ok(&dir);
    let _doc = create_doc_via_stdin(&dir, "Note noun", "Body.\n");
    let _issue = create_issue(&dir, "Note noun issue");

    // `--schema-only` (the pre-consolidation gate) keeps the clean
    // two-note line in play: the skeleton doc carries conformance findings
    // under the aggregate gate, which is not what this test is about.
    let out = nask()
        .current_dir(&dir)
        .args(["vault", "validate", "--schema-only"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("2 notes checked"),
        "the count spans docs + issues; the umbrella noun is 'notes': {text}"
    );
    assert!(
        !text.contains("docs validated") && !text.contains("docs checked"),
        "issues misread as 'docs': {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Silent no-ops become loud errors.
// ---------------------------------------------------------------------------

#[test]
fn doc_list_unknown_type_errors_loudly() {
    // `doc list --type bogus` must error naming the
    // unknown type (and the valid types), matching the MCP `list` gate —
    // never a silent "(no docs of type bogus)".
    let dir = temp_dir("doc-list");
    init_ok(&dir);
    let output = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--type", "bogus"])
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "an unknown doc_type must error loudly"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("bogus"), "{stderr}");
    assert!(stderr.contains("doc"), "{stderr}");
}

#[test]
fn issue_update_remove_label_unknown_label_errors_loudly() {
    // Removing a label the issue does not carry must
    // error naming the missing label — never a silent no-op.
    let dir = temp_dir("remove-label");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Labels probe"])
        .output()
        .unwrap();
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    assert!(id.starts_with("NASK-"));
    let output = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
            "--remove-label",
            "nonexistent",
        ])
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "removing a missing label must error loudly"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("nonexistent"), "{stderr}");
}

#[test]
fn unified_read_integrity_mode_reports_link_integrity() {
    // The read-side integrity report. `nask read --mode integrity
    // <target>` classifies every link of the target —
    // resolved/self/archived/unresolved/trash — with bounded entries and
    // deterministic counts, JSON matching the MCP read tool.
    let dir = temp_dir("read-integrity");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Beta"])
        .output()
        .unwrap();
    fs::write(
        docs_file(&dir, "a"),
        "---\nid: NASK-intg01\n---\n\n# Integrity\n\n[[a]] and [[no-such]] and [ok](./b.md)\n",
    )
    .unwrap();
    fs::write(docs_file(&dir, "b"), "# B\n").unwrap();

    // JSON mode: the full machine contract (view discriminator, id, path,
    // title, version, entries, summary, truncated).
    let json = nask()
        .current_dir(&dir)
        .args(["read", "--mode", "integrity", "--json", "docs/a.md"])
        .output()
        .unwrap();
    assert!(
        json.status.success(),
        "read --mode integrity --json: {}",
        String::from_utf8_lossy(&json.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json output");
    assert_eq!(parsed["view"], "integrity");
    assert_eq!(parsed["id"], "NASK-intg01");
    assert_eq!(parsed["summary"]["total"], 3);
    assert_eq!(parsed["summary"]["self_links"], 1);
    assert_eq!(parsed["summary"]["unresolved"], 1);
    assert_eq!(parsed["summary"]["resolved"], 1);
    assert_eq!(parsed["entries"].as_array().expect("entries").len(), 3);
    let self_entry = parsed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["target"] == "a")
        .expect("self entry");
    assert_eq!(self_entry["status"], "self");
    assert_eq!(self_entry["line"], 7, "1-based line: {self_entry}");

    // Text mode: one summary line plus one row per link occurrence.
    let text = nask()
        .current_dir(&dir)
        .args(["read", "--mode", "integrity", "docs/a.md"])
        .output()
        .unwrap();
    assert!(
        text.status.success(),
        "read --mode integrity: {}",
        String::from_utf8_lossy(&text.stderr)
    );
    let out = String::from_utf8_lossy(&text.stdout);
    assert!(
        out.contains("link integrity: 1 of 3"),
        "summary line: {out}"
    );
    assert!(
        out.contains("docs/a.md:7:1 wikilink self a -> docs/a.md"),
        "entry rows: {out}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn unified_read_integrity_mode_rejects_unknown_and_misused() {
    // Unknown modes error loudly; archived issues have no file to read.
    let dir = temp_dir("read-integrity-err");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    let unknown = nask()
        .current_dir(&dir)
        .args(["read", "--mode", "checksums", "NASK-any"])
        .output()
        .unwrap();
    assert!(!unknown.status.success(), "unknown mode must fail");
    assert!(
        String::from_utf8_lossy(&unknown.stderr).contains("valid modes"),
        "the error names the valid modes"
    );

    // Integrity-mode parameters reject loudly (section/range/all/rows are
    // not part of the view).
    nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Param probe"])
        .output()
        .unwrap();
    for bad in [
        vec![
            "read",
            "--mode",
            "integrity",
            "--section",
            "Alpha",
            "param-probe",
        ],
        vec![
            "read",
            "--mode",
            "integrity",
            "--range",
            "1",
            "2",
            "param-probe",
        ],
        vec!["read", "--mode", "integrity", "--all", "param-probe"],
    ] {
        let out = nask().current_dir(&dir).args(&bad).output().unwrap();
        assert!(
            !out.status.success(),
            "integrity mode must reject {:?}: {}",
            bad,
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("does not apply"),
            "the rejection names the parameter rule: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn unified_read_neighbors_and_path_modes_traverse_the_graph() {
    // `read --mode neighbors` (typed N-hop, depth/edge/direction
    // filters) and `read --mode path --to <ref>` (the shortest typed
    // path), JSON matching the MCP read tool.
    let dir = temp_dir("read-traversal");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(docs_file(&dir, "a"), "---\ntitle: A\n---\n\n# A\n\n[[b]]\n").unwrap();
    fs::write(
        docs_file(&dir, "b"),
        "---\ntitle: B\n---\n\n# B\n\n[c](docs/c.md)\n",
    )
    .unwrap();
    fs::write(docs_file(&dir, "c"), "---\ntitle: C\n---\n\n# C\n").unwrap();
    fs::write(docs_file(&dir, "iso"), "---\ntitle: Iso\n---\n\n# Iso\n").unwrap();

    let neighbors = nask()
        .current_dir(&dir)
        .args([
            "read",
            "--mode",
            "neighbors",
            "--depth",
            "2",
            "--edge",
            "wikilink",
            "--json",
            "docs/a.md",
        ])
        .output()
        .unwrap();
    assert!(
        neighbors.status.success(),
        "neighbors: {}",
        String::from_utf8_lossy(&neighbors.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&neighbors.stdout).unwrap();
    assert_eq!(parsed["view"], "neighbors");
    assert_eq!(parsed["depth"], 2);
    assert_eq!(parsed["edge"], "wikilink");
    assert_eq!(parsed["direction"], "both");
    assert_eq!(parsed["node"]["path"], "docs/a.md");
    assert_eq!(parsed["node"]["kind"], "doc");
    let hits = parsed["neighbors"].as_array().expect("hits");
    let hit_b = hits
        .iter()
        .find(|hit| hit["node"]["path"] == "docs/b.md")
        .expect("b hit");
    assert_eq!(hit_b["depth"], 1);
    assert_eq!(hit_b["edge"], "wikilink");
    let hit_c = hits
        .iter()
        .find(|hit| hit["node"]["path"] == "docs/c.md")
        .expect("c hit");
    assert_eq!(hit_c["depth"], 2, "two hops through b");

    let path = nask()
        .current_dir(&dir)
        .args([
            "read",
            "--mode",
            "path",
            "--to",
            "docs/c.md",
            "--json",
            "docs/a.md",
        ])
        .output()
        .unwrap();
    assert!(
        path.status.success(),
        "path: {}",
        String::from_utf8_lossy(&path.stderr)
    );
    let path_parsed: serde_json::Value = serde_json::from_slice(&path.stdout).expect("path json");
    assert_eq!(path_parsed["view"], "path");
    assert_eq!(path_parsed["found"], true);
    assert_eq!(path_parsed["length"], 2);
    assert_eq!(
        path_parsed["nodes"].as_array().expect("chain").len(),
        3,
        "a -> b -> c"
    );

    // No path is a loud typed result (success + found:false + note): the
    // path walk is undirected (connectivity), so the isolated doc is the
    // only unreachable endpoint.
    let no_path = nask()
        .current_dir(&dir)
        .args([
            "read",
            "--mode",
            "path",
            "--to",
            "docs/iso.md",
            "--json",
            "docs/c.md",
        ])
        .output()
        .unwrap();
    assert!(
        no_path.status.success(),
        "no-path stays a result: {}",
        String::from_utf8_lossy(&no_path.stderr)
    );
    let no_path_parsed: serde_json::Value =
        serde_json::from_slice(&no_path.stdout).expect("no-path json");
    assert_eq!(no_path_parsed["found"], false);
    assert!(
        no_path_parsed["note"]
            .as_str()
            .is_some_and(|note| note.contains("docs/iso.md")),
        "the note names the unreachable endpoint: {no_path_parsed}"
    );

    // Unknown filter values error loudly.
    let bad = nask()
        .current_dir(&dir)
        .args([
            "read",
            "--mode",
            "neighbors",
            "--edge",
            "sympathy",
            "docs/a.md",
        ])
        .output()
        .unwrap();
    assert!(!bad.status.success(), "unknown edge filter must fail");
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("edge"),
        "the error names the edge filter"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_overview_prints_deterministic_counts() {
    // The CLI overview aggregates the vault state — the same
    // deterministic read the MCP `read view:overview` returns.
    let dir = temp_dir("vault-overview-cli");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Alpha", "# Alpha\n\nbody\n");
    create_doc_with_body(&dir, "doc", "Beta", "# Beta\n\nbody\n");
    create_doc_with_body(&dir, "adr", "Gamma", "# Gamma\n\nbody\n");
    // A plain file under docs/ (unimported).
    fs::write(docs_file(&dir, "plain"), "# Plain\n\nnote\n").unwrap();

    let out = nask()
        .current_dir(&dir)
        .args(["vault", "overview"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "vault overview must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("docs: 3"), "doc total: {stdout}");
    assert!(stdout.contains("doc: 2"), "doc-type count: {stdout}");
    assert!(stdout.contains("adr: 1"), "adr-type count: {stdout}");
    assert!(stdout.contains("(unimported: 1)"), "unimported: {stdout}");
    assert!(stdout.contains("version: sha256:"), "version: {stdout}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn edit_search_replace_kind_replaces_unique_anchor() {
    // The CLI `edit --kind search_replace` prose fast-follow replaces a
    // unique anchor through the versioned snapshot and prints the
    // verification report.
    let dir = temp_dir("edit-search-replace");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Prose Doc",
        "# Prose Doc\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nunique prose line\n\n## Related\n\nrel\n",
    );
    let version = cli_doc_version(&dir, "prose-doc.md");

    let out = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "prose-doc",
            "--expect-version",
            &version,
            "--kind",
            "search_replace",
            "--anchor",
            "unique prose line",
            "--content",
            "replacement line",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "search_replace must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("applied (changed)") && stdout.contains("version: sha256:"),
        "report carries applied+version: {stdout}"
    );
    assert!(
        stdout.contains("reparse: ok") && stdout.contains("lint: 0 new"),
        "report carries the verification fields: {stdout}"
    );
    let text = fs::read_to_string(docs_file(&dir, "prose-doc")).unwrap();
    assert!(text.contains("replacement line"), "{text}");
    assert!(!text.contains("unique prose line"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn edit_search_replace_content_dash_reads_stdin() {
    // `--content -` is the documented stdin carrier on every kind, so the
    // search_replace branch resolves it like a coordinate splice: the
    // payload read from stdin replaces the anchor, never the literal
    // dash.
    let dir = temp_dir("edit-search-replace-stdin");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Stdin Doc",
        "# Stdin Doc\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nunique stdin anchor\n\n## Related\n\nrel\n",
    );
    let version = cli_doc_version(&dir, "stdin-doc.md");

    let mut child = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "stdin-doc",
            "--expect-version",
            &version,
            "--kind",
            "search_replace",
            "--anchor",
            "unique stdin anchor",
            "--content",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"carried by stdin\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "search_replace with stdin content must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = fs::read_to_string(docs_file(&dir, "stdin-doc")).unwrap();
    assert!(
        text.contains("carried by stdin"),
        "the stdin payload reaches the target: {text}"
    );
    assert!(!text.contains("unique stdin anchor"), "{text}");
    assert!(
        !text.lines().any(|line| line.trim() == "-"),
        "the literal dash carrier must not land: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn edit_search_replace_content_at_file_carries_a_multiline_payload() {
    // `--content @file` is the documented file carrier on every kind and
    // the only sanctioned form for a multiline payload (argv transport
    // forbids it): the search_replace branch reads the file, never
    // writing its path over the anchor.
    let dir = temp_dir("edit-search-replace-at-file");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Carrier Doc",
        "# Carrier Doc\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nunique file anchor\n\n## Related\n\nrel\n",
    );
    let payload = dir.join("payload.txt");
    fs::write(&payload, "first carried line\nsecond carried line\n").unwrap();
    let carrier = format!("@{}", payload.display());
    let version = cli_doc_version(&dir, "carrier-doc.md");

    let out = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "carrier-doc",
            "--expect-version",
            &version,
            "--kind",
            "search_replace",
            "--anchor",
            "unique file anchor",
            "--content",
            &carrier,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "search_replace with a file carrier must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = fs::read_to_string(docs_file(&dir, "carrier-doc")).unwrap();
    assert!(
        text.contains("first carried line") && text.contains("second carried line"),
        "the multiline file payload reaches the target: {text}"
    );
    assert!(!text.contains("unique file anchor"), "{text}");
    assert!(
        !text.lines().any(|line| line.trim() == carrier),
        "the literal path carrier must not land: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn edit_anchor_only_applies_without_expect_version() {
    // The CLI opt-out — with `--anchor-only` and NO `--expect-version`,
    // the live unique anchor is the only freshness carrier and the edit
    // applies.
    let dir = temp_dir("edit-anchor-only");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Opt Out",
        "# Opt Out\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nopt out line\n\n## Related\n\nrel\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "opt-out",
            "--kind",
            "search_replace",
            "--anchor-only",
            "--anchor",
            "opt out line",
            "--content",
            "opted in line",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "anchor-only must apply with no token: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("applied (changed)"), "{stdout}");
    let text = fs::read_to_string(docs_file(&dir, "opt-out")).unwrap();
    assert!(text.contains("opted in line"), "{text}");
    assert!(!text.contains("opt out line"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn edit_anchor_only_still_enforces_a_supplied_expect_version() {
    // When a token IS supplied on the opt-out path it is still enforced
    // — a stale one rejects and writes nothing.
    let dir = temp_dir("edit-anchor-only-stale");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Opt Stale",
        "# Opt Stale\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nkeep me\n\n## Related\n\nrel\n",
    );

    let stale = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "opt-stale",
            "--kind",
            "search_replace",
            "--anchor-only",
            "--expect-version",
            "sha256:stale",
            "--anchor",
            "keep me",
            "--content",
            "must not land",
        ])
        .output()
        .unwrap();
    assert!(
        !stale.status.success(),
        "a stale supplied token rejects on the opt-out path"
    );
    let err = String::from_utf8_lossy(&stale.stderr);
    assert!(err.contains("stale"), "{err}");
    let text = fs::read_to_string(docs_file(&dir, "opt-stale")).unwrap();
    assert!(
        !text.contains("must not land"),
        "zero bytes on the stale rejection"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn edit_anchor_only_requires_the_search_replace_kind() {
    // The opt-out is scoped to `search_replace`: the flag on any other
    // kind is a loud usage error, never a silent no-op.
    let dir = temp_dir("edit-anchor-only-kind");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Kind Guard",
        "# Kind Guard\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nbody line\n\n## Related\n\nrel\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "kind-guard",
            "--kind",
            "update",
            "--anchor-only",
            "--range",
            "14",
            "14",
            "--content",
            "x",
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "the opt-out outside search_replace must fail loudly"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("anchor-only"), "{err}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn edit_search_replace_rejects_range_and_section() {
    // `search_replace` is anchor-only by construction: a selector would be
    // silently ignored, so the argv layer rejects it loudly — never a
    // no-op that misleads the caller into believing the selector applied.
    let dir = temp_dir("edit-search-replace-selector");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Selector Guard",
        "# Selector Guard\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nbody line\n\n## Related\n\nrel\n",
    );
    let version = cli_doc_version(&dir, "selector-guard.md");

    for selector in [vec!["--range", "14", "14"], vec!["--section", "Details"]] {
        let mut args = vec![
            "edit",
            "selector-guard",
            "--expect-version",
            &version,
            "--kind",
            "search_replace",
            "--anchor",
            "body line",
            "--content",
            "must not land",
        ];
        args.extend(selector);
        let out = nask().current_dir(&dir).args(&args).output().unwrap();
        assert!(
            !out.status.success(),
            "a selector on search_replace must fail loudly: {args:?}"
        );
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("search_replace"), "{err}");
    }
    let text = fs::read_to_string(docs_file(&dir, "selector-guard")).unwrap();
    assert!(
        !text.contains("must not land"),
        "zero bytes on the selector rejection: {text}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn edit_search_replace_still_requires_expect_version_without_the_flag() {
    // Without `--anchor-only` the token requirement is preserved
    // verbatim at the argv layer.
    let dir = temp_dir("edit-default-token-required");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Default Gate",
        "# Default Gate\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\nbody line\n\n## Related\n\nrel\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "default-gate",
            "--kind",
            "search_replace",
            "--anchor",
            "body line",
            "--content",
            "x",
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "the default still requires --expect-version"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("--expect-version"),
        "the usage error names the flag: {err}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn edit_anchor_only_reaches_the_per_class_counters() {
    // The CLI anchor-only path bumps the per-class counters (the event
    // rides stderr; the counters are the in-process read side, proven
    // in core; here the outcome event must be present and classified).
    let dir = temp_dir("edit-anchor-only-telemetry");
    init_ok(&dir);
    create_doc_with_body(
        &dir,
        "doc",
        "Telemetry Opt",
        "# Telemetry Opt\n\n## Summary\n\nsum\n\n## Context\n\nctx\n\n## Details\n\ntelemetry line\n\n## Related\n\nrel\n",
    );

    let out = nask()
        .current_dir(&dir)
        .args([
            "edit",
            "telemetry-opt",
            "--kind",
            "search_replace",
            "--anchor-only",
            "--anchor",
            "telemetry line",
            "--content",
            "telemetry done",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "anchor-only applies: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(r#""event":"editToolOutcome""#),
        "the bounded outcome event rides stderr: {err}"
    );
    assert!(
        err.contains(r#""match_kind":"exact""#),
        "the event classifies the exact match: {err}"
    );
    fs::remove_dir_all(&dir).ok();
}

// doctor archive-compaction hygiene: `doctor --fix` runs compaction when a
// closed log carries superseded records — whether the set dirty ratio
// exceeds `archive.compact_dirty_ratio` or not — and leaves a log with
// nothing to reclaim untouched. Core seam covered in nask-core
// archive_test.rs and doctor_test.rs; these prove the doctor wiring end to
// end.
// ---------------------------------------------------------------------------

/// Append `archive.compact_dirty_ratio` to a freshly-initialized vault's
/// nask.yaml (CLI `init` writes only version+prefix, so appending is
/// duplicate-safe).
fn cli_set_archive_dirty_ratio(dir: &std::path::Path, ratio: f64) {
    let yaml = dir.join(".nask/nask.yaml");
    fs::write(
        &yaml,
        format!(
            "{}\narchive:\n  compact_dirty_ratio: {ratio}\n",
            fs::read_to_string(&yaml).unwrap()
        ),
    )
    .unwrap();
}

/// Walk the FSM to integrate then close (compaction appends one snapshot).
fn cli_close_and_archive(dir: &std::path::Path, id: &str) {
    // The simple default closes from in_progress.
    let step = nask()
        .current_dir(dir)
        .args([
            "issue",
            "update",
            id,
            "--expect-version",
            &cli_issue_version(dir, id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        step.status.success(),
        "status walk in_progress: {}",
        String::from_utf8_lossy(&step.stderr)
    );
    let close = nask()
        .current_dir(dir)
        .args([
            "issue",
            "update",
            id,
            "--expect-version",
            &cli_issue_version(dir, id),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "close: {}",
        String::from_utf8_lossy(&close.stderr)
    );
}

/// Seed a closed log with `repeats` *superseded snapshots* of one id: the
/// CLI close writes one valid snapshot line, then the same line is written
/// `repeats` times (valid JSONL — the fold is last-wins and the canonical
/// hash is write-side-only, the nask-core fixture convention). Dirty ratio
/// = (repeats-1)/repeats. This is the compactable dirt class — repeated
/// re-snapshots — unlike post-snapshot deltas which `compact_log` retains
/// by design.
fn cli_seed_superseded_archive(dir: &std::path::Path, repeats: usize) -> String {
    let id = create_issue(dir, "Doctor compact");
    cli_close_and_archive(dir, &id);
    let archive = dir.join("issues/.archive/closed.jsonl");
    let line = fs::read_to_string(&archive)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string();
    fs::write(&archive, format!("{line}\n").repeat(repeats)).unwrap();
    id
}

fn cli_closed_archive_lines(dir: &std::path::Path) -> Vec<String> {
    fs::read_to_string(dir.join("issues/.archive/closed.jsonl"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn doctor_fix_compacts_archive_when_dirty_ratio_exceeds_threshold() {
    let dir = temp_dir("doctor-archive-compact-above");
    init_ok(&dir);
    // Threshold 0.3; three snapshot lines (two superseded) = 2/3 dirty
    // (0.667 > 0.3), so the closed log is a compaction candidate.
    cli_set_archive_dirty_ratio(&dir, 0.3);
    let id = cli_seed_superseded_archive(&dir, 3);
    assert_eq!(
        cli_closed_archive_lines(&dir).len(),
        3,
        "three snapshot lines seeded"
    );

    // Plain doctor surfaces an archive-compaction finding (unhealthy).
    let plain = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let report = {
        let mut r = String::from_utf8_lossy(&plain.stdout).to_string();
        r.push_str(&String::from_utf8_lossy(&plain.stderr));
        r
    };
    assert!(
        report.contains("dirty ratio"),
        "doctor must surface the compaction finding: {report}"
    );
    assert!(
        !plain.status.success(),
        "a compaction-worthy archive must mark doctor unhealthy: {report}"
    );

    // --fix drives compaction through the same rewrite path: the two
    // superseded snapshots are chopped, the last one survives.
    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let fix_report = {
        let mut r = String::from_utf8_lossy(&fix.stdout).to_string();
        r.push_str(&String::from_utf8_lossy(&fix.stderr));
        r
    };
    assert!(
        fix.status.success(),
        "doctor --fix must succeed on a repairable archive: {fix_report}"
    );
    let after = cli_closed_archive_lines(&dir);
    assert_eq!(after.len(), 1, "fix must compact the log: {after:?}");
    assert!(
        after[0].contains(&id),
        "the surviving snapshot must carry the id: {after:?}"
    );
    // The compaction finding clears after the fix.
    let clean = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let clean_report = {
        let mut r = String::from_utf8_lossy(&clean.stdout).to_string();
        r.push_str(&String::from_utf8_lossy(&clean.stderr));
        r
    };
    assert!(
        !clean_report.contains("dirty ratio"),
        "the compaction finding must clear after --fix: {clean_report}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_fix_compacts_a_below_threshold_archive_with_superseded_records() {
    let dir = temp_dir("doctor-archive-compact-below");
    init_ok(&dir);
    // Threshold 0.9 keeps the same 2/3-dirty ratio below the compaction
    // threshold. The superseded snapshots are the reclaim term, so the
    // repair chops them regardless of the ratio.
    cli_set_archive_dirty_ratio(&dir, 0.9);
    let id = cli_seed_superseded_archive(&dir, 3);
    let before = cli_closed_archive_lines(&dir);
    assert_eq!(before.len(), 3);

    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let fix_report = {
        let mut r = String::from_utf8_lossy(&fix.stdout).to_string();
        r.push_str(&String::from_utf8_lossy(&fix.stderr));
        r
    };
    assert!(
        fix.status.success(),
        "doctor --fix must succeed on a repairable archive: {fix_report}"
    );
    assert!(
        fix_report.contains("archive compact:"),
        "the repair names the compaction: {fix_report}"
    );
    let after = cli_closed_archive_lines(&dir);
    assert_eq!(
        after.len(),
        1,
        "the superseded snapshots are reclaimed below the ratio: {after:?}"
    );
    assert!(
        after[0].contains(&id),
        "the surviving snapshot must carry the id: {after:?}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// operator archive verb: close -> archive -> restore round-trip
// ---------------------------------------------------------------------------

/// A vault whose archive policy leaves closed issues as markdown files —
/// the migrated-state analogue the operator verb exists for.
fn init_archive_disabled_vault(dir: &std::path::Path) {
    init_ok(dir);
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\narchive:\n  archive_statuses: []\n",
    )
    .unwrap();
}

/// Move `id` to `in_progress` and close it; the fixture vault's empty
/// `archive_statuses` keeps the closed markdown file on disk.
fn close_issue_keeping_file(dir: &std::path::Path, id: &str) {
    let step = nask()
        .current_dir(dir)
        .args([
            "issue",
            "update",
            id,
            "--expect-version",
            &cli_issue_version(dir, id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        step.status.success(),
        "in_progress: {}",
        String::from_utf8_lossy(&step.stderr)
    );
    let close = nask()
        .current_dir(dir)
        .args([
            "issue",
            "update",
            id,
            "--expect-version",
            &cli_issue_version(dir, id),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "close: {}",
        String::from_utf8_lossy(&close.stderr)
    );
}

#[test]
fn issue_archive_dry_run_compacts_and_round_trips_back_to_live() {
    let dir = temp_dir("issue-archive-round-trip");
    init_archive_disabled_vault(&dir);
    let closed = create_issue(&dir, "Archive me");
    let open = create_issue(&dir, "Keep me");
    close_issue_keeping_file(&dir, &closed);

    let closed_file = dir
        .join("issues/closed")
        .join(format!("{closed}-archive-me.md"));
    assert!(
        closed_file.is_file(),
        "closed markdown must survive close when archive_statuses is empty"
    );
    let archive_log = dir.join("issues/.archive/closed.jsonl");

    // --dry-run lists counts + ids without writing.
    let dry = nask()
        .current_dir(&dir)
        .args(["issue", "archive", "--dry-run"])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "dry-run: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry_out.contains("1 closed issue(s) would compact"),
        "{dry_out}"
    );
    assert!(dry_out.contains(&closed), "{dry_out}");
    assert!(closed_file.is_file(), "dry run must not remove the file");
    assert!(!archive_log.exists(), "dry run must not create the log");

    // The real run compacts the closed file; the open issue is untouched.
    let run = nask()
        .current_dir(&dir)
        .args(["issue", "archive"])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "archive: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        !closed_file.exists(),
        "the closed markdown must be compacted away"
    );
    assert!(archive_log.is_file());
    assert!(
        dir.join("issues/open")
            .join(format!("{open}-keep-me.md"))
            .is_file(),
        "open issues must be untouched"
    );
    assert_eq!(
        fs::read_to_string(&archive_log).unwrap().lines().count(),
        1,
        "one record per compacted issue"
    );

    // Idempotent: a re-run changes nothing.
    let again = nask()
        .current_dir(&dir)
        .args(["issue", "archive"])
        .output()
        .unwrap();
    assert!(again.status.success());
    assert!(
        String::from_utf8_lossy(&again.stdout).contains("archived 0 closed issue(s)"),
        "{}",
        String::from_utf8_lossy(&again.stdout)
    );
    assert_eq!(
        fs::read_to_string(&archive_log).unwrap().lines().count(),
        1,
        "a re-run must not append records"
    );

    // Round trip: the archived id reads with a fold token; reopening
    // materializes the markdown file back (the existing restore path).
    let fold = cli_issue_version(&dir, &closed);
    let reopen = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &closed,
            "--expect-version",
            &fold,
            "--reopen",
        ])
        .output()
        .unwrap();
    assert!(
        reopen.status.success(),
        "reopen: {}",
        String::from_utf8_lossy(&reopen.stderr)
    );
    assert!(
        dir.join("issues/open")
            .join(format!("{closed}-archive-me.md"))
            .is_file(),
        "reopen must materialize the markdown file"
    );
    let list = nask()
        .current_dir(&dir)
        .arg("issue")
        .arg("list")
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&list.stdout);
    assert!(listed.contains(&format!("{closed} [open]")), "{listed}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_archive_refuses_a_named_open_issue_loudly() {
    let dir = temp_dir("issue-archive-refuse-open");
    init_archive_disabled_vault(&dir);
    let open = create_issue(&dir, "Open one");

    let out = nask()
        .current_dir(&dir)
        .args(["issue", "archive", &open])
        .output()
        .unwrap();
    assert!(!out.status.success(), "archiving an open issue must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("refusing to archive") && err.contains(&open) && err.contains("open"),
        "{err}"
    );
    assert!(
        dir.join("issues/open")
            .join(format!("{open}-open-one.md"))
            .is_file(),
        "the refused issue must stay live"
    );
    assert!(!dir.join("issues/.archive/closed.jsonl").exists());
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// operator reindex verb: stale -> reindex -> fresh + hints
// ---------------------------------------------------------------------------

/// `vault index status` renders the derived-index state —
/// the shared staleness hint before a build, the document count after.
#[test]
fn vault_index_status_reports_the_derived_index_state() {
    let dir = temp_dir("vault-index-status-cli");
    init_ok(&dir);
    create_issue(&dir, "Status probe");

    // Never built: the shared hint names the rebuild command.
    let missing = nask()
        .current_dir(&dir)
        .args(["vault", "index", "status"])
        .output()
        .unwrap();
    assert!(
        missing.status.success(),
        "vault index status: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    let text = String::from_utf8_lossy(&missing.stdout);
    assert!(
        text.contains("index: not built (run `nask vault index rebuild` to rebuild)"),
        "{text}"
    );

    // A rebuild makes the same leaf report the committed document count.
    let rebuild = nask()
        .current_dir(&dir)
        .args(["vault", "index", "rebuild"])
        .output()
        .unwrap();
    assert!(
        rebuild.status.success(),
        "vault index rebuild: {}",
        String::from_utf8_lossy(&rebuild.stderr)
    );
    let fresh = nask()
        .current_dir(&dir)
        .args(["vault", "index", "status"])
        .output()
        .unwrap();
    assert!(fresh.status.success());
    let fresh_text = String::from_utf8_lossy(&fresh.stdout);
    assert!(
        fresh_text.contains("index: built (1 docs)"),
        "the status leaf reports the committed count: {fresh_text}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn reindex_rebuilds_a_stale_index_and_staleness_hints_name_the_verb() {
    let dir = temp_dir("reindex-stale-cli");
    init_ok(&dir);
    // Auto-indexing off: a source write after the build leaves the index
    // stale, surfaced by doctor / vault info / search.
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nindex:\n  auto: false\n",
    )
    .unwrap();
    create_issue(&dir, "Seed probe");
    // A missing index is still built on demand through the search path.
    let build = nask()
        .current_dir(&dir)
        .args(["search", "seed"])
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "seed search: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let late = create_issue(&dir, "Late probe");

    // doctor: stale line names `nask vault index rebuild` (not doctor fix).
    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor"])
        .output()
        .unwrap();
    let doctor_out = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        doctor_out.contains("index: stale (run `nask vault index rebuild` to rebuild)"),
        "{doctor_out}"
    );

    // vault info: the staleness fields + the same hint text.
    let info = nask()
        .current_dir(&dir)
        .args(["vault", "info"])
        .output()
        .unwrap();
    let info_out = String::from_utf8_lossy(&info.stdout);
    assert!(info_out.contains("index_stale: true"), "{info_out}");
    assert!(
        info_out.contains("index_hint: index: stale (run `nask vault index rebuild` to rebuild)"),
        "{info_out}"
    );

    // The stale search warns and misses the late write.
    let stale = nask()
        .current_dir(&dir)
        .args(["search", "late"])
        .output()
        .unwrap();
    let stale_err = String::from_utf8_lossy(&stale.stderr);
    assert!(
        stale_err.contains("run `nask vault index rebuild` to rebuild"),
        "{stale_err}"
    );
    assert!(
        !String::from_utf8_lossy(&stale.stdout).contains(&late),
        "a stale index must miss the late write"
    );

    // reindex -> fresh; the late write is found and no hint remains.
    let reindex = nask()
        .current_dir(&dir)
        .args(["vault", "index", "rebuild"])
        .output()
        .unwrap();
    assert!(
        reindex.status.success(),
        "vault index rebuild: {}",
        String::from_utf8_lossy(&reindex.stderr)
    );
    let reindex_out = String::from_utf8_lossy(&reindex.stdout);
    assert!(
        reindex_out.contains("reindexed 2 document(s) in"),
        "{reindex_out}"
    );
    let fresh = nask()
        .current_dir(&dir)
        .args(["search", "late"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&fresh.stdout).contains(&late),
        "reindex must pick up the late write"
    );
    assert!(
        !String::from_utf8_lossy(&fresh.stderr).contains("stale"),
        "a fresh index must not warn"
    );
    let info_fresh = nask()
        .current_dir(&dir)
        .args(["vault", "info"])
        .output()
        .unwrap();
    let info_fresh = String::from_utf8_lossy(&info_fresh.stdout);
    assert!(info_fresh.contains("index_stale: false"), "{info_fresh}");
    assert!(
        !info_fresh.contains("index_hint:"),
        "a fresh index carries no hint: {info_fresh}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doctor_fix_still_rebuilds_a_stale_index() {
    let dir = temp_dir("doctor-fix-index-cli");
    init_ok(&dir);
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nindex:\n  auto: false\n",
    )
    .unwrap();
    create_issue(&dir, "Seed probe");
    let _ = nask()
        .current_dir(&dir)
        .args(["search", "seed"])
        .output()
        .unwrap();
    create_issue(&dir, "Late probe");

    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&fix.stdout);
    assert!(
        out.contains("index: built"),
        "--fix must still rebuild: {out}"
    );

    let search = nask()
        .current_dir(&dir)
        .args(["search", "late"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&search.stdout).contains("late-probe"),
        "doctor --fix must leave the index fresh"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_archive_project_scoped_dry_run_names_the_scope_accurately() {
    // With a project-scoped issue the dry-run must not
    // claim the global log; the real run lands in the project archive.
    let dir = temp_dir("issue-archive-project");
    init_ok(&dir);
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nprojects: [alpha]\narchive:\n  archive_statuses: []\n",
    )
    .unwrap();
    let create = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "create",
            "--title",
            "Project archive",
            "--project",
            "alpha",
        ])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    close_issue_keeping_file(&dir, &id);

    let project_file = dir
        .join("issues/alpha/closed")
        .join(format!("{id}-project-archive.md"));
    assert!(
        project_file.is_file(),
        "project issue file must live under issues/alpha/closed/ (got {})",
        project_file.display()
    );

    let dry = nask()
        .current_dir(&dir)
        .args(["issue", "archive", "--dry-run"])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "dry-run: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry_out.contains("1 closed issue(s) would compact into the closed archive"),
        "{dry_out}"
    );
    assert!(
        !dry_out.contains("issues/.archive/closed.jsonl"),
        "the dry-run must not claim the global log for a project-scoped issue: {dry_out}"
    );
    assert!(project_file.is_file(), "dry run must not remove the file");

    let run = nask()
        .current_dir(&dir)
        .args(["issue", "archive"])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "archive: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        !project_file.exists(),
        "the project markdown must be compacted away"
    );
    assert!(
        dir.join("issues/alpha/.archive/closed.jsonl").is_file(),
        "the record must land in the project archive"
    );
    assert!(
        !dir.join("issues/.archive/closed.jsonl").exists(),
        "the global log must stay absent"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// config (registry read + lossless writes + schema fold-in)
// ---------------------------------------------------------------------------

/// The config version token `nask config list` prints.
fn config_token(dir: &std::path::Path) -> String {
    let out = nask()
        .current_dir(dir)
        .args(["config", "list"])
        .output()
        .unwrap();
    assert!(out.status.success(), "config list must succeed");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("version: "))
        .expect("list prints the version token")
        .to_string()
}

#[test]
fn config_reads_report_values_sources_and_discovery() {
    let dir = temp_dir("config-read-cli");
    init_ok(&dir);

    let list = nask()
        .current_dir(&dir)
        .args(["config", "list"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "config list: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let text = String::from_utf8_lossy(&list.stdout);
    assert!(
        text.contains("index.auto = (unset; default: true)"),
        "{text}"
    );
    assert!(
        text.contains(
            "archive.compact_dirty_ratio = (unset; default: unset (auto compaction off))"
        ),
        "{text}"
    );
    assert!(text.contains("version: sha256:"), "{text}");

    let get = nask()
        .current_dir(&dir)
        .args(["config", "get", "archive.compact_dirty_ratio"])
        .output()
        .unwrap();
    assert!(get.status.success());
    let text = String::from_utf8_lossy(&get.stdout);
    assert!(
        text.contains("default: unset (auto compaction off)"),
        "{text}"
    );

    // `config get` states the config file's current version — the
    // acquisition path a token-mandatory write needs. The token is the
    // one `config list` prints.
    let get_json = nask()
        .current_dir(&dir)
        .args(["config", "get", "archive.compact_dirty_ratio", "--json"])
        .output()
        .unwrap();
    assert!(get_json.status.success());
    let get_value: serde_json::Value =
        serde_json::from_slice(&get_json.stdout).expect("config get --json emits JSON");
    assert_eq!(get_value["default"], "unset (auto compaction off)");
    let token = get_value["version"]
        .as_str()
        .expect("config get carries the version token")
        .to_string();
    assert!(token.starts_with("sha256:"), "{token}");
    assert_eq!(
        token,
        config_token(&dir),
        "get serves the token list prints"
    );

    // `--raw` prints the value alone.
    let raw = nask()
        .current_dir(&dir)
        .args(["config", "get", "archive.compact_dirty_ratio", "--raw"])
        .output()
        .unwrap();
    assert!(raw.status.success());
    assert!(
        !String::from_utf8_lossy(&raw.stdout).contains("version"),
        "raw stays value-only"
    );

    let unknown = nask()
        .current_dir(&dir)
        .args(["config", "get", "archive.archive_states"])
        .output()
        .unwrap();
    assert!(!unknown.status.success(), "unknown key must fail");
    assert!(
        String::from_utf8_lossy(&unknown.stderr).contains("archive.archive_statuses"),
        "close match named: {}",
        String::from_utf8_lossy(&unknown.stderr)
    );

    let where_is = nask()
        .current_dir(&dir)
        .args(["config", "where"])
        .output()
        .unwrap();
    assert!(where_is.status.success());
    let text = String::from_utf8_lossy(&where_is.stdout);
    assert!(text.contains("config:"), "{text}");
    assert!(text.contains("exists"), "{text}");
    assert!(text.contains("version: sha256:"), "{text}");

    // The discovery view serves the same token as the key view.
    let where_json = nask()
        .current_dir(&dir)
        .args(["config", "where", "--json"])
        .output()
        .unwrap();
    assert!(where_json.status.success());
    let where_value: serde_json::Value =
        serde_json::from_slice(&where_json.stdout).expect("config where --json emits JSON");
    assert_eq!(
        where_value["version"].as_str(),
        Some(token.as_str()),
        "where serves the token list prints"
    );

    let check = nask()
        .current_dir(&dir)
        .args(["config", "check"])
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "a fresh vault config is clean: {}",
        String::from_utf8_lossy(&check.stdout)
    );

    // The loader view is not a file-identity view.
    let check_json = nask()
        .current_dir(&dir)
        .args(["config", "check", "--json"])
        .output()
        .unwrap();
    assert!(check_json.status.success());
    let check_value: serde_json::Value =
        serde_json::from_slice(&check_json.stdout).expect("config check --json emits JSON");
    assert!(
        check_value.get("version").is_none(),
        "check carries no version: {check_value}"
    );

    // `effective` resolves the runtime view.
    let effective = nask()
        .current_dir(&dir)
        .args(["config", "effective"])
        .output()
        .unwrap();
    assert!(effective.status.success());
    let text = String::from_utf8_lossy(&effective.stdout);
    assert!(text.contains("workflow: simple"), "{text}");
    assert!(text.contains("tools.enabled:"), "{text}");

    let effective_json = nask()
        .current_dir(&dir)
        .args(["config", "effective", "--json"])
        .output()
        .unwrap();
    assert!(effective_json.status.success());
    let effective_value: serde_json::Value =
        serde_json::from_slice(&effective_json.stdout).expect("config effective --json emits JSON");
    assert!(
        effective_value.get("version").is_none(),
        "effective carries no version: {effective_value}"
    );

    // The registry listing is not inflated: the version rides the list
    // envelope, never the individual entries.
    let list_json = nask()
        .current_dir(&dir)
        .args(["config", "list", "--json"])
        .output()
        .unwrap();
    assert!(list_json.status.success());
    let list_value: serde_json::Value =
        serde_json::from_slice(&list_json.stdout).expect("config list --json emits JSON");
    assert_eq!(list_value["version"].as_str(), Some(token.as_str()));
    assert!(
        list_value["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .all(|entry| entry.get("version").is_none()),
        "no per-entry version: {list_value}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_set_unset_round_trip_with_version_token_cas() {
    let dir = temp_dir("config-write-cli");
    init_ok(&dir);
    let token = config_token(&dir);

    let set = nask()
        .current_dir(&dir)
        .args([
            "config",
            "set",
            "index.auto",
            "false",
            "--expect-version",
            &token,
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "config set: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    let text = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(text.contains("auto: false"), "{text}");

    // A no-op set is byte-stable.
    let token2 = config_token(&dir);
    let noop = nask()
        .current_dir(&dir)
        .args([
            "config",
            "set",
            "index.auto",
            "false",
            "--expect-version",
            &token2,
        ])
        .output()
        .unwrap();
    assert!(noop.status.success());
    assert!(
        String::from_utf8_lossy(&noop.stdout).contains("unchanged"),
        "{}",
        String::from_utf8_lossy(&noop.stdout)
    );

    // A stale token rejects loudly with the current one.
    let stale = nask()
        .current_dir(&dir)
        .args([
            "config",
            "set",
            "index.auto",
            "true",
            "--expect-version",
            "sha256:0000",
        ])
        .output()
        .unwrap();
    assert!(!stale.status.success(), "stale token must fail");
    assert!(
        String::from_utf8_lossy(&stale.stderr).contains(&token2),
        "the current token is named: {}",
        String::from_utf8_lossy(&stale.stderr)
    );

    // File-only keys refuse with the reason.
    let refused = nask()
        .current_dir(&dir)
        .args([
            "config",
            "set",
            "tools.preset",
            "safe",
            "--expect-version",
            &token2,
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("file-only"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );

    // unset removes the key.
    let unset = nask()
        .current_dir(&dir)
        .args(["config", "unset", "index.auto", "--expect-version", &token2])
        .output()
        .unwrap();
    assert!(
        unset.status.success(),
        "config unset: {}",
        String::from_utf8_lossy(&unset.stderr)
    );
    let text = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(!text.contains("index"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_edit_is_non_interactive_and_validates_afterwards() {
    let dir = temp_dir("config-edit-cli");
    init_ok(&dir);

    // `EDITOR=true` is the non-interactive editor: the command completes,
    // reports the path, and the file is unchanged.
    let out = nask()
        .current_dir(&dir)
        .env("EDITOR", "true")
        .args(["config", "edit"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "config edit (EDITOR=true): {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("nask.yaml"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // A failing editor propagates.
    let failed = nask()
        .current_dir(&dir)
        .env("EDITOR", "false")
        .args(["config", "edit"])
        .output()
        .unwrap();
    assert!(!failed.status.success(), "a failing editor must fail");

    // No editor configured at all: a loud error, not a hang.
    let no_editor = nask()
        .current_dir(&dir)
        .env_remove("EDITOR")
        .args(["config", "edit"])
        .output()
        .unwrap();
    assert!(!no_editor.status.success());
    assert!(
        String::from_utf8_lossy(&no_editor.stderr).contains("EDITOR"),
        "{}",
        String::from_utf8_lossy(&no_editor.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_schema_absorbs_the_top_level_schema_command() {
    let dir = temp_dir("config-schema-cli");
    fs::create_dir_all(&dir).unwrap();

    // --print works without a vault (no `.nask/` anywhere up the path).
    let print = nask()
        .current_dir(&dir)
        .args(["config", "schema", "--print"])
        .output()
        .unwrap();
    assert!(
        print.status.success(),
        "config schema --print: {}",
        String::from_utf8_lossy(&print.stderr)
    );
    let schema: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&print.stdout)).expect("valid JSON");
    assert_eq!(schema["$schema"], "http://json-schema.org/draft-07/schema#");

    // The top-level spelling is the renamed one.
    let old = nask()
        .current_dir(&dir)
        .args(["schema", "--print"])
        .output()
        .unwrap();
    assert!(!old.status.success(), "top-level `schema` must be gone");
    assert!(
        String::from_utf8_lossy(&old.stderr).contains("unrecognized"),
        "{}",
        String::from_utf8_lossy(&old.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

/// The `--expect-version -` stdin intake is a general transport rule,
/// not a `nask edit` special — the porcelain families honour it too.
/// Probes one family on each transport seat class (an element op through
/// `element_edit`, and a direct seat).
#[test]
fn expect_version_stdin_intake_works_beyond_nask_edit() {
    use std::io::Write as _;
    let dir = temp_dir("stdin-token");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Stdin Token", "# Stdin Token\n\nbody line\n");

    // Element-op family: `doc comment add` with the token on stdin.
    let token = read_doc_version(&dir, "stdin-token");
    let mut comment = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "stdin-token",
            "--expect-version",
            "-",
            "--body",
            "from a pipeline",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    comment
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{token}\n").as_bytes())
        .unwrap();
    let comment = comment.wait_with_output().unwrap();
    assert!(
        comment.status.success(),
        "stdin token must apply the porcelain op: {}",
        String::from_utf8_lossy(&comment.stderr)
    );
    assert!(
        fs::read_to_string(docs_file(&dir, "stdin-token"))
            .unwrap()
            .contains("from a pipeline"),
        "the stdin-token comment landed"
    );

    // Direct seat: `issue update` with the token on stdin.
    let created = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Stdin issue"])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "issue create: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    // `issue create` prints "<id> <title>"; the id is the first token.
    let id = String::from_utf8_lossy(&created.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let issue_token = {
        let read = nask()
            .current_dir(&dir)
            .args(["read", &id, "--mode", "map", "--json"])
            .output()
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
        value["version"].as_str().unwrap().to_string()
    };
    let mut update = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            "-",
            "--priority",
            "Medium",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    update
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{issue_token}\n").as_bytes())
        .unwrap();
    let update = update.wait_with_output().unwrap();
    assert!(
        update.status.success(),
        "stdin token must apply the direct-seat update: {}",
        String::from_utf8_lossy(&update.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn validate_default_samples_the_human_report_and_json_stays_uncapped() {
    // The whole-vault default prints the counts plus at most 20
    // findings-carrying reports with a truncation pointer; `--json` is
    // the uncapped canonical report and a scoped call prints every row.
    let dir = temp_dir("validate-sample-cap");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    fs::create_dir_all(dir.join("docs")).unwrap();
    for index in 0..25 {
        fs::write(
            dir.join("docs").join(format!("sample-{index}.md")),
            format!(
                "---\ntype: doc\ntitle: Sample {index}\n---\n\n# Sample {index}\n\n## Context\n\nc\n"
            ),
        )
        .unwrap();
    }

    // The human default: the summary line states the whole-set count and
    // the sample carries the pointer.
    let default = nask()
        .current_dir(&dir)
        .args(["vault", "validate"])
        .output()
        .unwrap();
    assert!(!default.status.success(), "dirty vault gates");
    let stdout = String::from_utf8_lossy(&default.stdout);
    let stderr = String::from_utf8_lossy(&default.stderr);
    assert!(
        stdout.contains("25 file(s) with findings"),
        "the summary states the whole set: {stdout}"
    );
    assert!(
        stderr.contains("… 5 more file(s) with findings omitted") && stderr.contains("--json"),
        "the sample carries the truncation pointer: {stderr}"
    );

    // The scoped call prints the single row and no pointer.
    let scoped = nask()
        .current_dir(&dir)
        .args(["vault", "validate", "docs/sample-0.md"])
        .output()
        .unwrap();
    assert!(!scoped.status.success(), "the scoped file is dirty");
    let scoped_stderr = String::from_utf8_lossy(&scoped.stderr);
    assert!(
        !scoped_stderr.contains("more file(s) with findings omitted"),
        "a scoped call prints every row: {scoped_stderr}"
    );

    // `--json` is uncapped: the canonical report keeps all 25 reports and
    // omits the sample companions.
    let json = nask()
        .current_dir(&dir)
        .args(["vault", "validate", "--json"])
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value["validated"], 25, "{value}");
    assert_eq!(
        value["findings"].as_array().map(Vec::len),
        Some(25),
        "--json stays uncapped: {value}"
    );
    assert!(
        value.get("findings_truncated").is_none(),
        "--json carries no sample marker: {value}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// `vault archive`: hydrate + the read-only list/inspect/verify reports
// ---------------------------------------------------------------------------

/// Create an issue, move it to `in_progress`, and close it — the archived
/// state the hydrate/report verbs operate on. Returns the issue id.
fn create_archived_issue(dir: &std::path::Path, title: &str) -> String {
    let create = nask()
        .current_dir(dir)
        .args(["issue", "create", "--title", title])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    assert!(id.starts_with("NASK-"), "id: {id}");
    let to_progress = nask()
        .current_dir(dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(dir, &id),
            "--status",
            "in_progress",
        ])
        .output()
        .unwrap();
    assert!(
        to_progress.status.success(),
        "status: {}",
        String::from_utf8_lossy(&to_progress.stderr)
    );
    let close = nask()
        .current_dir(dir)
        .args([
            "issue",
            "update",
            &id,
            "--expect-version",
            &cli_issue_version(dir, &id),
            "--close",
            "done",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "close: {}",
        String::from_utf8_lossy(&close.stderr)
    );
    id
}

#[test]
fn vault_archive_hydrate_round_trip_with_reports() {
    let dir = temp_dir("vault-archive-hydrate");
    init_ok(&dir);
    let id = create_archived_issue(&dir, "Archive hydrate CLI");

    // Hydrate: exit 0 and the markdown lands in the closed status dir.
    let hydrate = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "hydrate", &id])
        .output()
        .unwrap();
    assert!(
        hydrate.status.success(),
        "hydrate: {}",
        String::from_utf8_lossy(&hydrate.stderr)
    );
    let closed_dir = dir.join("issues").join("closed");
    let markdown = fs::read_dir(&closed_dir)
        .unwrap()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&format!("{id}-")))
        })
        .unwrap_or_else(|| panic!("no hydrated markdown for {id} in {closed_dir:?}"));
    let text = fs::read_to_string(&markdown).unwrap();
    assert!(text.contains(&format!("id: \"{id}\"")), "{text}");

    // `list`: exit 0, the row is present with the live marker.
    let list = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "list"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "list: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let list_text = String::from_utf8_lossy(&list.stdout);
    assert!(list_text.contains(&id), "{list_text}");
    assert!(list_text.contains("(live)"), "{list_text}");

    // `inspect`: exit 0, the record line's hash verifies.
    let inspect = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "inspect", &id])
        .output()
        .unwrap();
    assert!(
        inspect.status.success(),
        "inspect: {}",
        String::from_utf8_lossy(&inspect.stderr)
    );
    let inspect_text = String::from_utf8_lossy(&inspect.stdout);
    assert!(inspect_text.contains("hash ok"), "{inspect_text}");

    // `verify`: exit 0, clean.
    let verify = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "verify"])
        .output()
        .unwrap();
    assert!(
        verify.status.success(),
        "verify: {}",
        String::from_utf8_lossy(&verify.stderr)
    );
    assert!(
        String::from_utf8_lossy(&verify.stdout).contains("clean"),
        "{}",
        String::from_utf8_lossy(&verify.stdout)
    );

    // A second hydrate refuses (exit 2); `--if-missing` no-ops (exit 1).
    let again = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "hydrate", &id])
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(2), "collision must refuse");
    let skip = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "hydrate", &id, "--if-missing"])
        .output()
        .unwrap();
    assert_eq!(skip.status.code(), Some(1), "an all-live run is a no-op");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_archive_verify_flags_a_corrupt_hash() {
    let dir = temp_dir("vault-archive-verify");
    init_ok(&dir);
    let id = create_archived_issue(&dir, "Verify target");
    let path = dir.join("issues").join(".archive").join("closed.jsonl");
    let log = fs::read_to_string(&path).unwrap();
    let corrupted = log.replacen(
        "\"content_hash\":\"sha256:",
        "\"content_hash\":\"sha256:0000",
        1,
    );
    fs::write(&path, corrupted).unwrap();

    let verify = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "verify"])
        .output()
        .unwrap();
    assert_eq!(verify.status.code(), Some(1), "findings are exit 1");
    let text = String::from_utf8_lossy(&verify.stdout);
    assert!(text.contains("hash_mismatch"), "{text}");
    assert!(text.contains(&id), "{text}");

    // `--log` scopes the check to the named log.
    let scoped = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "verify", "--log"])
        .arg(&path)
        .output()
        .unwrap();
    assert_eq!(scoped.status.code(), Some(1));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_archive_read_surfaces_clean_negatives() {
    let dir = temp_dir("vault-archive-empty");
    init_ok(&dir);

    // No records yet: `list` exits 1 (no match).
    let list = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "list"])
        .output()
        .unwrap();
    assert_eq!(list.status.code(), Some(1));

    // Unknown id: `inspect` exits 1 (not found), hydrate exits 2 (error).
    let inspect = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "inspect", "NASK-nope00"])
        .output()
        .unwrap();
    assert_eq!(inspect.status.code(), Some(1));
    let hydrate = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "hydrate", "NASK-nope00"])
        .output()
        .unwrap();
    assert_eq!(hydrate.status.code(), Some(2));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_archive_list_summary_refuses_selection_flags() {
    let dir = temp_dir("vault-archive-summary-flags");
    init_ok(&dir);
    let id = create_archived_issue(&dir, "Summary selection conflict");
    assert!(id.starts_with("NASK-"), "{id}");

    // The summary view reports per-log aggregates instead of rows; a
    // selection flag cannot apply to it. The combination is refused loudly
    // (exit 2) — never silently dropped — for an invalid value...
    let invalid = nask()
        .current_dir(&dir)
        .args([
            "vault",
            "archive",
            "list",
            "--summary",
            "--status",
            "notastatus",
        ])
        .output()
        .unwrap();
    assert_eq!(
        invalid.status.code(),
        Some(2),
        "invalid status with --summary must fail: {}",
        String::from_utf8_lossy(&invalid.stderr)
    );
    let stderr = String::from_utf8_lossy(&invalid.stderr);
    assert!(
        stderr.contains("cannot be used with") && stderr.contains("--summary"),
        "the conflict is named: {stderr}"
    );

    // ...and equally for a valid one (the filter would still be ignored).
    let valid = nask()
        .current_dir(&dir)
        .args([
            "vault",
            "archive",
            "list",
            "--summary",
            "--status",
            "closed",
        ])
        .output()
        .unwrap();
    assert_eq!(
        valid.status.code(),
        Some(2),
        "a valid selection is refused the same way"
    );

    // The whole selection flag class is refused, including the time range.
    let since = nask()
        .current_dir(&dir)
        .args([
            "vault",
            "archive",
            "list",
            "--summary",
            "--since",
            "notatime",
        ])
        .output()
        .unwrap();
    assert_eq!(
        since.status.code(),
        Some(2),
        "--since with --summary must fail"
    );

    // The summary view itself still works.
    let summary = nask()
        .current_dir(&dir)
        .args(["vault", "archive", "list", "--summary"])
        .output()
        .unwrap();
    assert!(
        summary.status.success(),
        "summary: {}",
        String::from_utf8_lossy(&summary.stderr)
    );
    assert!(
        String::from_utf8_lossy(&summary.stdout).contains("line(s)"),
        "{}",
        String::from_utf8_lossy(&summary.stdout)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---- comment show ----------------------------------------------------------

#[test]
fn doc_comment_show_prints_the_threaded_selection_and_rejects_unknown_ids() {
    let dir = temp_dir("comment-show");
    init_ok(&dir);
    create_doc_with_body(&dir, "doc", "Comment show", "# Comment show\n");
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "comment-show",
            "--body",
            "top note",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let reply = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "comment",
            "add",
            "comment-show",
            "--reply-to",
            "c1",
            "--body",
            "reply note",
        ])
        .output()
        .unwrap();
    assert!(
        reply.status.success(),
        "{}",
        String::from_utf8_lossy(&reply.stderr)
    );

    // c1 prints threaded — its reply subtree included.
    let show = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "show", "comment-show", "c1"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "{}",
        String::from_utf8_lossy(&show.stderr)
    );
    let text = String::from_utf8_lossy(&show.stdout);
    assert!(text.contains("top note"), "{text}");
    assert!(
        text.contains("reply note"),
        "the reply subtree prints: {text}"
    );
    assert!(text.contains("c1-r1"), "{text}");

    // The reply selects on its own — the top-level body is not printed.
    let show_reply = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "show", "comment-show", "c1-r1"])
        .output()
        .unwrap();
    assert!(
        show_reply.status.success(),
        "{}",
        String::from_utf8_lossy(&show_reply.stderr)
    );
    let text = String::from_utf8_lossy(&show_reply.stdout);
    assert!(
        text.contains("reply note") && !text.contains("top note"),
        "{text}"
    );

    // An unknown id rejects loudly naming the target, the id, and the
    // thread's comment count.
    let missing = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "show", "comment-show", "c9"])
        .output()
        .unwrap();
    assert!(!missing.status.success(), "an unknown id must reject");
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        stderr.contains("c9") && stderr.contains("comment-show") && stderr.contains("2 comment(s)"),
        "{stderr}"
    );

    // No `--json` flag: the structured channel is the MCP surface.
    let json = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "show", "comment-show", "c1", "--json"])
        .output()
        .unwrap();
    assert!(!json.status.success(), "--json must not be accepted");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_comment_show_serves_issue_targets_and_rejects_docs() {
    let dir = temp_dir("issue-comment-show");
    init_ok(&dir);
    let id = create_issue(&dir, "Threaded issue");
    let add = nask()
        .current_dir(&dir)
        .args(["issue", "comment", "add", &id, "--body", "issue note"])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );

    let show = nask()
        .current_dir(&dir)
        .args(["issue", "comment", "show", &id, "c1"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "{}",
        String::from_utf8_lossy(&show.stderr)
    );
    assert!(String::from_utf8_lossy(&show.stdout).contains("issue note"));

    // The doc family rejects an issue target, naming the sibling command.
    create_doc_with_body(&dir, "doc", "A doc", "# A doc\n");
    let wrong = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "show", &id, "c1"])
        .output()
        .unwrap();
    assert!(!wrong.status.success(), "the doc family rejects issues");
    let stderr = String::from_utf8_lossy(&wrong.stderr);
    assert!(
        stderr.contains("issue comment show"),
        "names the sibling command: {stderr}"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_read_is_doc_scoped_on_a_shadowed_name() {
    // `doc read` is a doc-scoped alias, like `doc show` and every other
    // `doc` subcommand: it resolves within the doc family. A name a
    // document holds is served as the document, and a reference that names
    // only an issue is refused by name. The kind-agnostic `nask read` keeps
    // the shared precedence and names the issue.
    let dir = temp_dir("doc-read-scope");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Shadowing issue"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "issue create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    assert!(id.starts_with("NASK-"), "issue id: {id:?}");

    let doc = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Shadowed doc"])
        .output()
        .unwrap();
    assert!(
        doc.status.success(),
        "doc create: {}",
        String::from_utf8_lossy(&doc.stderr)
    );
    let created_doc = docs_file(&dir, "shadowed-doc");
    assert!(created_doc.is_file(), "doc create writes one Markdown file");
    let shadowed = docs_file(&dir, &id);
    fs::rename(&created_doc, &shadowed).unwrap();

    // The kind-agnostic surface keeps the shared precedence: the issue.
    let top = nask()
        .current_dir(&dir)
        .args(["read", "--json", &id])
        .output()
        .unwrap();
    assert!(
        top.status.success(),
        "read: {}",
        String::from_utf8_lossy(&top.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&top.stdout).unwrap();
    assert_eq!(parsed["target"], "issue");
    assert_eq!(parsed["id"], id);

    // The doc-scoped alias serves the document the name legitimately holds.
    let scoped = nask()
        .current_dir(&dir)
        .args(["doc", "read", "--json", &id])
        .output()
        .unwrap();
    assert!(
        scoped.status.success(),
        "doc read must serve the document: {}",
        String::from_utf8_lossy(&scoped.stderr)
    );
    let served: serde_json::Value = serde_json::from_slice(&scoped.stdout).unwrap();
    assert_eq!(served["target"], "doc", "doc read output: {served}");
    assert_eq!(served["title"], "Shadowed doc", "doc read output: {served}");
    assert_ne!(
        served["id"], id,
        "the document keeps its own generated id: {served}"
    );
    let token = served["version"].as_str().unwrap().to_string();

    // The token the alias serves is the document's: a doc mutation accepts
    // it, and the issue survives.
    let renamed = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "--expect-version",
            &token,
            "--new-stem",
            "renamed",
        ])
        .arg(&id)
        .output()
        .unwrap();
    assert!(
        renamed.status.success(),
        "the alias token must drive a doc mutation: {}",
        String::from_utf8_lossy(&renamed.stderr)
    );
    assert!(docs_file(&dir, "renamed").is_file());
    let issues: Vec<_> = fs::read_dir(dir.join("issues").join("open"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        issues.iter().any(|name| name.starts_with(&id)),
        "the issue must survive a doc rename: {issues:?}"
    );

    // A reference that names only an issue is refused by name.
    let only_issue = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Only an issue"])
        .output()
        .unwrap();
    let only_id = String::from_utf8_lossy(&only_issue.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    let refused = nask()
        .current_dir(&dir)
        .args(["doc", "read", &only_id])
        .output()
        .unwrap();
    assert!(
        !refused.status.success(),
        "doc read must refuse an issue-only reference"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("outside the doc family") && stderr.contains("a live issue"),
        "the refusal names what it found: {stderr}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn issue_read_is_issue_scoped() {
    // `issue read` is an issue-scoped alias, like `issue show` and every
    // other `issue` subcommand: it resolves within the issue family. A
    // document is refused by name, and the token it serves is one an issue
    // mutation accepts.
    let dir = temp_dir("issue-read-scope");
    let init = nask().current_dir(&dir).arg("init").output().unwrap();
    assert!(init.status.success());

    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "A real issue"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "issue create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let issue_id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    assert!(issue_id.starts_with("NASK-"), "issue id: {issue_id:?}");

    let doc = nask()
        .current_dir(&dir)
        .args(["doc", "create", "--type", "doc", "--title", "Plain doc"])
        .output()
        .unwrap();
    assert!(
        doc.status.success(),
        "doc create: {}",
        String::from_utf8_lossy(&doc.stderr)
    );
    let listed = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--json"])
        .output()
        .unwrap();
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    let doc_id = listed["docs"][0]["id"].as_str().unwrap().to_string();

    // A document is refused by name, by stem and by id.
    for reference in ["plain-doc", doc_id.as_str()] {
        let refused = nask()
            .current_dir(&dir)
            .args(["issue", "read", reference])
            .output()
            .unwrap();
        assert!(
            !refused.status.success(),
            "issue read must refuse the document {reference:?}: {}",
            String::from_utf8_lossy(&refused.stdout)
        );
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            stderr.contains("outside the issue family") && stderr.contains("a doc"),
            "the refusal names what it found ({reference:?}): {stderr}"
        );
    }

    // The issue is served, and its token drives an issue mutation.
    let read = nask()
        .current_dir(&dir)
        .args(["issue", "read", "--json", &issue_id])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "issue read: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let served: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
    assert_eq!(served["target"], "issue");
    assert_eq!(served["id"], issue_id);
    let token = served["version"].as_str().unwrap().to_string();
    let update = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            "--expect-version",
            &token,
            "--status",
            "in_progress",
            &issue_id,
        ])
        .output()
        .unwrap();
    assert!(
        update.status.success(),
        "the alias token must drive an issue mutation: {}",
        String::from_utf8_lossy(&update.stderr)
    );

    // The kind-agnostic surface still serves the document.
    let top = nask()
        .current_dir(&dir)
        .args(["read", "--json", "plain-doc"])
        .output()
        .unwrap();
    assert!(top.status.success());
    let top_parsed: serde_json::Value = serde_json::from_slice(&top.stdout).unwrap();
    assert_eq!(top_parsed["target"], "doc");

    // The archived pass-through: a closed id is read by id, because the
    // closed archive is a JSONL log rather than a Markdown record — the
    // resolved record has no readable file path to read instead.
    let fresh = nask()
        .current_dir(&dir)
        .args(["issue", "read", "--json", &issue_id])
        .output()
        .unwrap();
    assert!(fresh.status.success(), "issue read before close");
    let fresh: serde_json::Value = serde_json::from_slice(&fresh.stdout).unwrap();
    let fresh_token = fresh["version"].as_str().unwrap().to_string();
    let close = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "update",
            "--expect-version",
            &fresh_token,
            "--close",
            "done",
            &issue_id,
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "issue close: {}",
        String::from_utf8_lossy(&close.stderr)
    );
    let archived = nask()
        .current_dir(&dir)
        .args(["issue", "read", "--json", &issue_id])
        .output()
        .unwrap();
    assert!(
        archived.status.success(),
        "archived issue read: {}",
        String::from_utf8_lossy(&archived.stderr)
    );
    let archived_parsed: serde_json::Value = serde_json::from_slice(&archived.stdout).unwrap();
    assert_eq!(
        archived_parsed["target"], "archived",
        "a closed id is served through the archive pass-through"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// The in-place register on the CLI surfaces: a stale entry is the lint's
// per-path finding (never a load error), and a fatal register stops every
// command at vault discovery.
// ---------------------------------------------------------------------------

#[test]
fn lint_reports_a_stale_registered_entry_by_path() {
    let dir = temp_dir("managed-lint-stale");
    init_ok(&dir);
    let config_path = dir.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    config.push_str("managed_paths:\n  README.md: raw\n");
    fs::write(&config_path, config).unwrap();

    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    assert_eq!(
        lint.status.code(),
        Some(1),
        "a stale entry is a finding: {}",
        String::from_utf8_lossy(&lint.stderr)
    );
    let output = String::from_utf8_lossy(&lint.stdout);
    assert!(output.contains("MANAGED-STALE"), "{output}");
    assert!(output.contains("README.md"), "{output}");
    assert!(output.contains("raw"), "{output}");

    // Scoping the run to a file keeps the register out of it.
    fs::write(dir.join("note.md"), "# Note\n").unwrap();
    let scoped = nask()
        .current_dir(&dir)
        .args(["vault", "lint", "note.md"])
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&scoped.stdout);
    assert!(!output.contains("MANAGED-STALE"), "{output}");
}

#[test]
fn a_fatal_register_stops_every_command_at_discovery() {
    let dir = temp_dir("managed-lint-fatal");
    init_ok(&dir);
    let config_path = dir.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    config.push_str("managed_paths:\n  ./README.md: raw\n");
    fs::write(&config_path, config).unwrap();

    let lint = nask()
        .current_dir(&dir)
        .args(["vault", "lint"])
        .output()
        .unwrap();
    assert_eq!(lint.status.code(), Some(2), "a fatal register is an error");
    let stderr = String::from_utf8_lossy(&lint.stderr);
    assert!(stderr.contains("managed_paths"), "{stderr}");
    assert!(stderr.contains("./README.md"), "{stderr}");
}

// ---------------------------------------------------------------------------
// A hand-written register entry bounds every CLI surface that would write
// nask metadata into the repository-authored file.
// ---------------------------------------------------------------------------

/// Write a root `README.md` with an authored `## Comments` section and
/// declare it in the register. Returns the file's bytes.
fn register_readme_cli(dir: &std::path::Path) -> Vec<u8> {
    fs::write(
        dir.join("README.md"),
        "# Readme\n\n## Comments\n\nAuthored prose, not a thread.\n\n- one\n- two\n",
    )
    .unwrap();
    let config_path = dir.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n  README.md: raw\n");
    fs::write(&config_path, config).unwrap();
    fs::read(dir.join("README.md")).unwrap()
}

/// Write a root `README.md` carrying an authored `## History`,
/// `## Comments` and `## Related` — the section titles nask manages on a
/// document — and declare it in the register. The prose `## Comments` is
/// the shape the comment reader refuses as malformed.
fn register_authored_readme_cli(dir: &std::path::Path) -> String {
    let body = "# Readme\n\nIntro prose.\n\n## History\n\nAuthored history prose.\n\n\
                ## Comments\n\nAuthored prose, not a thread.\n\n- one\n- two\n\n\
                ## Related\n\n- [Example](https://example.com)\n";
    fs::write(dir.join("README.md"), body).unwrap();
    let config_path = dir.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n  README.md: raw\n");
    fs::write(&config_path, config).unwrap();
    body.to_string()
}

#[test]
fn registered_file_is_bounded_across_the_cli_surfaces() {
    let dir = temp_dir("registered-cli-surfaces");
    init_ok(&dir);
    let before = register_readme_cli(&dir);

    // `doc import README.md` reports the register entry instead of the
    // docs-tree miss; nothing is written.
    let import = nask()
        .current_dir(&dir)
        .args(["doc", "import", "README.md"])
        .output()
        .unwrap();
    assert!(
        import.status.success(),
        "import: {}",
        String::from_utf8_lossy(&import.stderr)
    );
    assert!(
        String::from_utf8_lossy(&import.stdout).contains("already managed"),
        "the import reports the register entry: {}",
        String::from_utf8_lossy(&import.stdout)
    );
    assert_eq!(
        fs::read(dir.join("README.md")).unwrap(),
        before,
        "the import leaves the file byte-identical"
    );

    // `vault fmt` with no arguments walks the content roots only.
    let fmt = nask()
        .current_dir(&dir)
        .args(["vault", "fmt"])
        .output()
        .unwrap();
    assert!(
        fmt.status.success(),
        "fmt: {}",
        String::from_utf8_lossy(&fmt.stderr)
    );
    assert_eq!(
        fs::read(dir.join("README.md")).unwrap(),
        before,
        "`vault fmt` leaves the registered file untouched"
    );

    // `vault doctor fix` repairs the content roots and the register, never
    // the file.
    let doctor = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        doctor.status.success(),
        "doctor fix: {}",
        String::from_utf8_lossy(&doctor.stderr)
    );
    assert_eq!(
        fs::read(dir.join("README.md")).unwrap(),
        before,
        "`vault doctor fix` leaves the registered file untouched"
    );

    // `delete` refuses by name, before the version gate.
    // The gate carries a mandatory token, but the register refusal is
    // decided before the token is even consulted.
    let delete = nask()
        .current_dir(&dir)
        .args(["delete", "./README.md", "--expect-version", "stale"])
        .output()
        .unwrap();
    assert!(!delete.status.success(), "delete must refuse the entry");
    assert!(
        String::from_utf8_lossy(&delete.stderr).contains("registered file"),
        "delete names the register: {}",
        String::from_utf8_lossy(&delete.stderr)
    );

    // `restore` refuses by name too (the raw input is read before the
    // trash scan).
    let restore = nask()
        .current_dir(&dir)
        .args(["restore", "README.md"])
        .output()
        .unwrap();
    assert!(!restore.status.success(), "restore must refuse the entry");
    assert!(
        String::from_utf8_lossy(&restore.stderr).contains("registered file"),
        "restore names the register: {}",
        String::from_utf8_lossy(&restore.stderr)
    );

    // The comment listing is served and reports an empty thread without
    // parsing the authored `## Comments` heading.
    let list = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "list", "./README.md"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "comment list: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let listed = String::from_utf8_lossy(&list.stdout);
    assert!(
        listed.contains("0 of 0"),
        "the authored heading is not a thread: {listed}"
    );

    // `comment add` is refused, naming the register.
    let add = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "add", "./README.md", "--body", "hello"])
        .output()
        .unwrap();
    assert!(!add.status.success(), "comment add must refuse the entry");
    assert!(
        String::from_utf8_lossy(&add.stderr).contains("registered file"),
        "comment add names the register: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    // `doc comment show` passes the doc family gate for a register entry
    // and serves the empty thread: the selected id is absent, which proves
    // the gate admitted the read rather than refusing it by kind.
    let show = nask()
        .current_dir(&dir)
        .args(["doc", "comment", "show", "./README.md", "c1"])
        .output()
        .unwrap();
    assert!(!show.status.success(), "no comment carries the id");
    let show_err = String::from_utf8_lossy(&show.stderr);
    assert!(
        show_err.contains("comment id `c1` not found"),
        "the family gate served the register entry: {show_err}"
    );
    assert!(
        !show_err.contains("serves doc targets"),
        "the family gate must not refuse the read by kind: {show_err}"
    );

    assert_eq!(
        fs::read(dir.join("README.md")).unwrap(),
        before,
        "every CLI surface left the file byte-identical"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A registered document is served by `doc show --json` the way `read`
/// serves it: the authored `## Comments` is ordinary content (never parsed
/// as a thread), the payload carries no id, and the type is the entry's
/// declared one. The fixture carries all three authored sections, and its
/// prose `## Comments` is the shape the comment reader refuses as
/// malformed.
#[test]
fn doc_show_json_serves_a_registered_readme_with_authored_sections() {
    let dir = temp_dir("registered-doc-show");
    init_ok(&dir);
    let _ = register_authored_readme_cli(&dir);
    let on_disk = fs::read_to_string(dir.join("README.md")).unwrap();
    let version = nask_core::edit_batch::version_for(&on_disk);

    for spelling in ["README", "README.md"] {
        let out = nask()
            .current_dir(&dir)
            .args(["doc", "show", spelling, "--json"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "`{spelling}` is served: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let detail = parse_json(&out);
        assert!(
            detail.get("id").is_none(),
            "a register entry carries no id: {detail}"
        );
        assert_eq!(detail["doc_type"], "raw", "{detail}");
        assert_eq!(detail["title"], "Readme", "{detail}");
        assert_eq!(
            detail["comments"],
            serde_json::json!([]),
            "the authored heading is not a thread: {detail}"
        );
        assert_eq!(detail["version"], version, "{detail}");
        let served = detail["body"].as_str().expect("body");
        for authored in [
            "## History",
            "## Comments",
            "## Related",
            "Authored history prose.",
            "Authored prose, not a thread.",
            "- [Example](https://example.com)",
        ] {
            assert!(
                served.contains(authored),
                "`{authored}` is served as ordinary content: {served}"
            );
        }
    }
    fs::remove_dir_all(&dir).ok();
}

/// The listing surfaces serve a registered file: `doc list` carries it as
/// a row with its own path, never under `unimported`, the type filter
/// serves it by the entry's declared type, and `read` and `doc show` give
/// the same name the same answer.
#[test]
fn doc_list_serves_a_registered_file_and_read_and_show_agree() {
    let dir = temp_dir("registered-listings");
    init_ok(&dir);
    let body = register_readme_cli(&dir);
    create_doc_with_body(&dir, "doc", "Docs Doc", "docs body");
    let body_text = String::from_utf8_lossy(&body).into_owned();

    // `doc list --json`: one doc row per source, both with their paths.
    let list = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "doc list --json: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let payload = parse_json(&list);
    let docs = payload["docs"].as_array().expect("docs array");
    assert_eq!(docs.len(), 2, "the register entry is a doc row: {payload}");
    let entry = docs
        .iter()
        .find(|doc| {
            doc["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("README.md"))
        })
        .unwrap_or_else(|| panic!("the register entry carries its path: {payload}"));
    assert_eq!(entry["title"], "Readme", "{payload}");
    assert_eq!(
        entry["doc_type"], "raw",
        "the row reports the entry's declared type: {payload}"
    );
    assert!(
        payload["unimported"].as_array().is_none_or(Vec::is_empty),
        "a registered file is never unimported: {payload}"
    );

    // The type filter reads the reported type.
    let filtered = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--type", "raw", "--json"])
        .output()
        .unwrap();
    assert!(
        filtered.status.success(),
        "doc list --type raw: {}",
        String::from_utf8_lossy(&filtered.stderr)
    );
    let filtered_payload = parse_json(&filtered);
    let rows = filtered_payload["docs"].as_array().expect("docs array");
    assert_eq!(rows.len(), 1, "the entry alone: {filtered_payload}");
    assert_eq!(rows[0]["path"], entry["path"], "{filtered_payload}");

    // The text listing shows the row and its declared type.
    let text = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--type", "raw"])
        .output()
        .unwrap();
    assert!(
        text.status.success(),
        "doc list --type raw: {}",
        String::from_utf8_lossy(&text.stderr)
    );
    let table = String::from_utf8_lossy(&text.stdout);
    assert!(table.contains("Readme"), "the entry is listed: {table}");
    assert!(table.contains("raw"), "the row reports its type: {table}");

    // `read` and `doc show` agree on the same name.
    let read = nask()
        .current_dir(&dir)
        .args(["read", "README", "--mode", "markdown"])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "read README: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let shown = nask()
        .current_dir(&dir)
        .args(["doc", "show", "README", "--json"])
        .output()
        .unwrap();
    assert!(
        shown.status.success(),
        "doc show README: {}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let detail = parse_json(&shown);
    assert_eq!(
        String::from_utf8_lossy(&read.stdout).trim_end(),
        body_text.trim_end(),
        "read serves the file itself"
    );
    assert_eq!(
        detail["body"].as_str().unwrap_or_default().trim_end(),
        body_text.trim_end(),
        "doc show serves the same text: {detail}"
    );
    assert_eq!(detail["doc_type"], "raw", "{detail}");
    let version = nask()
        .current_dir(&dir)
        .args(["read", "README", "--mode", "version"])
        .output()
        .unwrap();
    assert!(version.status.success(), "read version");
    assert_eq!(
        detail["version"],
        String::from_utf8_lossy(&version.stdout).trim(),
        "one canonical version for the same name: {detail}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A listing row reports the register identity: a registered file that
/// still carries a stale frontmatter block lists with no id, the same
/// identity `doc show` reports — the entry owns the file, the block does
/// not.
#[test]
fn doc_list_reports_no_id_for_a_registered_file_with_a_stale_block() {
    let dir = temp_dir("registered-stale-id");
    init_ok(&dir);
    let _ = register_readme_cli(&dir);
    fs::write(
        dir.join("README.md"),
        "---\nid: NASK-stale01\ntype: adr\ntitle: Stale Title\n\
         created: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n\
         # Readme\n\nAuthored body.\n",
    )
    .unwrap();

    let list = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "doc list --json: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let payload = parse_json(&list);
    let entry = payload["docs"]
        .as_array()
        .expect("docs array")
        .iter()
        .find(|doc| {
            doc["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("README.md"))
        })
        .unwrap_or_else(|| panic!("the register entry is listed: {payload}"));
    assert_eq!(
        entry["id"], "",
        "the register entry carries no id, whatever the block says: {payload}"
    );
    assert_eq!(
        entry["doc_type"], "raw",
        "the entry's declared type decides, not the block's: {payload}"
    );

    let shown = nask()
        .current_dir(&dir)
        .args(["doc", "show", "README", "--json"])
        .output()
        .unwrap();
    assert!(
        shown.status.success(),
        "doc show README: {}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let detail = parse_json(&shown);
    assert!(
        detail.get("id").is_none(),
        "doc show reports the same absent id: {detail}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// One listing, one identity on every face: the human table and the JSON
/// payload report the same id, type and status for a registered file, and
/// `doc show` agrees with `read view: meta` — a stale frontmatter block
/// reaches no face.
#[test]
fn doc_list_table_and_doc_show_report_the_register_identity() {
    let dir = temp_dir("registered-human-faces");
    init_ok(&dir);
    let _ = register_readme_cli(&dir);
    fs::write(
        dir.join("README.md"),
        "---\nid: NASK-stale01\ntype: adr\ntitle: Stale Title\nstatus: published\n\
         created: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n\
         # Readme\n\nAuthored body.\n",
    )
    .unwrap();
    // A docs-tree doc created from its template carries a status, so the
    // table's STATUS column has a real control row.
    let _ = create_doc_for_resolution(&dir, "Docs Doc");

    // The human table: no stale id, no stale status, the declared type,
    // while the docs-tree row keeps its own id and status.
    let list = nask()
        .current_dir(&dir)
        .args(["doc", "list"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "doc list: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let table = String::from_utf8_lossy(&list.stdout);
    assert!(
        !table.contains("NASK-stale01"),
        "the table renders no stale id: {table}"
    );
    assert!(
        !table.contains("published"),
        "the table renders no stale status: {table}"
    );
    assert!(
        table.contains("raw"),
        "the type column keeps the declared type: {table}"
    );
    assert!(
        table.contains("draft"),
        "a docs-tree row keeps its status: {table}"
    );

    // The JSON face reports the same row.
    let json = nask()
        .current_dir(&dir)
        .args(["doc", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        json.status.success(),
        "doc list --json: {}",
        String::from_utf8_lossy(&json.stderr)
    );
    let payload = parse_json(&json);
    let entry = payload["docs"]
        .as_array()
        .expect("docs array")
        .iter()
        .find(|doc| {
            doc["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("README.md"))
        })
        .unwrap_or_else(|| panic!("the register entry is listed: {payload}"));
    assert_eq!(entry["id"], "", "{payload}");
    assert_eq!(entry["doc_type"], "raw", "{payload}");
    assert!(
        entry["status"].is_null(),
        "the JSON row carries no status: {payload}"
    );

    // `doc show` answers the same way the meta view does.
    let shown = nask()
        .current_dir(&dir)
        .args(["doc", "show", "README", "--json"])
        .output()
        .unwrap();
    assert!(
        shown.status.success(),
        "doc show README: {}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let detail = parse_json(&shown);
    assert!(
        detail.get("id").is_none(),
        "doc show reports no id: {detail}"
    );
    assert_eq!(detail["doc_type"], "raw", "{detail}");
    assert!(
        detail["status"].is_null(),
        "doc show reports no status: {detail}"
    );
    assert_eq!(detail["source"], "register", "{detail}");
    fs::remove_dir_all(&dir).ok();
}

/// `doc show --json` names where the metadata lives: `register` for a
/// register entry and `frontmatter` for a docs-tree document, the same
/// report `read`'s `meta` view serves.
#[test]
fn doc_show_json_reports_the_metadata_source() {
    let dir = temp_dir("registered-show-source");
    init_ok(&dir);
    let _ = register_readme_cli(&dir);
    create_doc_with_body(&dir, "doc", "Docs Doc", "docs body");

    let registered = nask()
        .current_dir(&dir)
        .args(["doc", "show", "README", "--json"])
        .output()
        .unwrap();
    assert!(
        registered.status.success(),
        "doc show README: {}",
        String::from_utf8_lossy(&registered.stderr)
    );
    assert_eq!(
        parse_json(&registered)["source"],
        "register",
        "the register carries the entry's metadata"
    );

    let tree = nask()
        .current_dir(&dir)
        .args(["doc", "show", "docs-doc", "--json"])
        .output()
        .unwrap();
    assert!(
        tree.status.success(),
        "doc show docs-doc: {}",
        String::from_utf8_lossy(&tree.stderr)
    );
    assert_eq!(
        parse_json(&tree)["source"],
        "frontmatter",
        "a docs-tree document carries its own metadata"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The `doc toc` and `doc links` porcelains report a registered document
/// the same way the unified views do: no id in the payload, and the TOC
/// note names the entry's declared type rather than the `doc` fallback.
#[test]
fn doc_toc_and_links_json_serve_a_registered_doc_without_an_id() {
    let dir = temp_dir("registered-toc-links");
    init_ok(&dir);
    let _ = register_authored_readme_cli(&dir);

    let toc = nask()
        .current_dir(&dir)
        .args(["doc", "toc", "README", "--json"])
        .output()
        .unwrap();
    assert!(
        toc.status.success(),
        "doc toc: {}",
        String::from_utf8_lossy(&toc.stderr)
    );
    let payload = parse_json(&toc);
    assert!(
        payload.get("id").is_none(),
        "a register entry carries no id: {payload}"
    );
    assert!(
        payload["note"]
            .as_str()
            .is_some_and(|note| note.contains("doc type `raw`")),
        "the note names the entry's declared type: {payload}"
    );

    // The register entry is a graph node: its neighbourhood is the file's
    // own links (its Related external URL), and the payload still says
    // nothing about an id it does not have.
    let links = nask()
        .current_dir(&dir)
        .args(["doc", "links", "README", "--json"])
        .output()
        .unwrap();
    assert!(
        links.status.success(),
        "doc links: {}",
        String::from_utf8_lossy(&links.stderr)
    );
    let payload = parse_json(&links);
    assert!(
        payload.get("id").is_none(),
        "a register entry carries no id: {payload}"
    );
    assert_eq!(
        payload["forward"],
        serde_json::json!(["https://example.com"]),
        "the node's forward set is the file's own links: {payload}"
    );
    assert_eq!(
        payload["backlinks"],
        serde_json::json!([]),
        "no node links to it: {payload}"
    );
    assert_eq!(
        payload["dangling"],
        serde_json::json!([]),
        "its external URL is not a vault link: {payload}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The unified `delete` and `restore` surfaces answer an ambiguous
/// reference with the resolver's candidate list, never the register
/// clause: the two candidates and the paths that address each are the
/// escape.
#[test]
fn delete_and_restore_surface_the_ambiguity_behind_a_register_key() {
    let dir = temp_dir("registered-ambiguous-unified");
    init_ok(&dir);
    let _ = register_authored_readme_cli(&dir);
    write_doc(
        &dir,
        "README.md",
        "---\nid: NASK-amb000\ntype: doc\ncreated: 2026-08-01T10:00:00Z\n\
         updated: 2026-08-01T10:00:00Z\n---\n\n# Nested readme\n\nBody.\n",
    );

    for spelling in ["README", "README.md"] {
        let delete = nask()
            .current_dir(&dir)
            .args(["delete", spelling, "--expect-version", "stale"])
            .output()
            .unwrap();
        assert_eq!(delete.status.code(), Some(2), "`{spelling}` is an error");
        let stderr = String::from_utf8_lossy(&delete.stderr);
        assert!(stderr.contains("ambiguous"), "`{spelling}`: {stderr}");
        assert!(stderr.contains("docs/README.md"), "`{spelling}`: {stderr}");
        assert!(
            !stderr.contains("registered file"),
            "the candidates stay visible: {stderr}"
        );

        let restore = nask()
            .current_dir(&dir)
            .args(["restore", spelling])
            .output()
            .unwrap();
        assert_eq!(
            restore.status.code(),
            Some(2),
            "`{spelling}` restore is an error"
        );
        let stderr = String::from_utf8_lossy(&restore.stderr);
        assert!(
            stderr.contains("ambiguous"),
            "`{spelling}` restore: {stderr}"
        );
        assert!(
            stderr.contains("docs/README.md"),
            "`{spelling}` restore: {stderr}"
        );
        assert!(
            !stderr.contains("registered file"),
            "the candidates stay visible: {stderr}"
        );
    }

    // The path is the escape: `./README.md` names the register entry, and
    // the delete refuses it by name.
    let path = nask()
        .current_dir(&dir)
        .args(["delete", "./README.md", "--expect-version", "stale"])
        .output()
        .unwrap();
    assert_eq!(path.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&path.stderr).contains("registered file"),
        "the path names the register entry: {}",
        String::from_utf8_lossy(&path.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

/// A register key has no trash record, so `restore` keeps the issue stage
/// open for the same raw reference: an issue whose id matches the key's
/// stem restores through the `.md` spelling, while the register entry
/// itself stays refused by name.
#[test]
fn restore_serves_a_trashed_issue_behind_a_register_key_spelling() {
    let dir = temp_dir("restore-register-issue");
    init_ok(&dir);
    let id = create_issue(&dir, "Register restore");
    let version = cli_issue_version(&dir, &id);
    let delete = nask()
        .current_dir(&dir)
        .args(["issue", "delete", &id, "--expect-version", &version])
        .output()
        .unwrap();
    assert!(
        delete.status.success(),
        "issue delete: {}",
        String::from_utf8_lossy(&delete.stderr)
    );

    let key = format!("{id}.md");
    fs::write(dir.join(&key), "# Managed\n").unwrap();
    let config_path = dir.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config = format!("{config}managed_paths:\n  {key}: raw\n");
    fs::write(&config_path, config).unwrap();

    // The register key spelling names the trashed issue: the doc stage's
    // register clause is a miss for the combined restore, not a verdict.
    let restore = nask()
        .current_dir(&dir)
        .args(["restore", &key])
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "restore: {}",
        String::from_utf8_lossy(&restore.stderr)
    );
    let stdout = String::from_utf8_lossy(&restore.stdout);
    assert!(stdout.contains("restored issue"), "{stdout}");
    let read = nask()
        .current_dir(&dir)
        .args(["issue", "read", &id])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "the issue is live again: {}",
        String::from_utf8_lossy(&read.stderr)
    );

    // The register entry is still not restorable for its own sake.
    let refused = nask()
        .current_dir(&dir)
        .args(["restore", &format!("./{key}")])
        .output()
        .unwrap();
    assert!(
        !refused.status.success(),
        "the register entry is not restorable"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("registered file"),
        "the register clause stands with no trashed namesake: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_eq!(
        fs::read(dir.join(&key)).unwrap(),
        b"# Managed\n",
        "the registered file is byte-identical"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The typed issue delete acts on an issue id: the id leg owns the bare
/// spelling, so the id trashes the issue, while a register key whose stem
/// is that id claims the file spellings and refuses them by name. The
/// registered file is byte-identical throughout.
#[test]
fn issue_delete_is_not_shadowed_by_a_register_key_with_its_id_as_stem() {
    let dir = temp_dir("issue-delete-register-collision");
    init_ok(&dir);
    let id = create_issue(&dir, "Register collision");
    let key = format!("{id}.md");
    fs::write(dir.join(&key), "# Managed\n").unwrap();
    let config_path = dir.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config = format!("{config}managed_paths:\n  {key}: raw\n");
    fs::write(&config_path, config).unwrap();
    let before = fs::read(dir.join(&key)).unwrap();

    for spelling in [key.clone(), format!("./{key}")] {
        let refused = nask()
            .current_dir(&dir)
            .args([
                "issue",
                "delete",
                &spelling,
                "--expect-version",
                &cli_issue_version(&dir, &id),
            ])
            .output()
            .unwrap();
        assert!(
            !refused.status.success(),
            "`{spelling}` names the register file, not the issue"
        );
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("registered file"),
            "`{spelling}` refuses by name: {}",
            String::from_utf8_lossy(&refused.stderr)
        );
    }
    let delete = nask()
        .current_dir(&dir)
        .args([
            "issue",
            "delete",
            &id,
            "--expect-version",
            &cli_issue_version(&dir, &id),
        ])
        .output()
        .unwrap();
    assert!(
        delete.status.success(),
        "the id is the target: {}",
        String::from_utf8_lossy(&delete.stderr)
    );
    assert!(
        String::from_utf8_lossy(&delete.stdout).contains("trash.jsonl"),
        "the issue landed in the trash archive: {}",
        String::from_utf8_lossy(&delete.stdout)
    );
    let live = fs::read_dir(dir.join("issues/open"))
        .unwrap()
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{id}-"))
        });
    assert!(!live, "the live issue file is gone");
    assert_eq!(
        fs::read(dir.join(&key)).unwrap(),
        before,
        "the register entry is byte-identical"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A register entry is the identity whatever its file's frontmatter says:
/// a registered `README.md` carrying a stale `id:`/`type:` block reports
/// no id from `doc show`, `doc toc` and `doc links`, and the entry's
/// declared type wherever the payload names one. A managed docs-tree doc
/// keeps its id on the same three commands.
#[test]
fn doc_show_toc_and_links_serve_the_register_identity_over_a_stale_block() {
    let dir = temp_dir("registered-stale-frontmatter");
    init_ok(&dir);
    fs::write(
        dir.join("README.md"),
        "---\nid: \"NASK-fm0001\"\ntype: \"adr\"\ntitle: \"Readme\"\n\
         created: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n---\n\n\
         # Readme\n\nAuthored body.\n\n## Details\n\nProse.\n",
    )
    .unwrap();
    let config_path = dir.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n  README.md: raw\n");
    fs::write(&config_path, config).unwrap();

    let show = nask()
        .current_dir(&dir)
        .args(["doc", "show", "./README.md", "--json"])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "doc show: {}",
        String::from_utf8_lossy(&show.stderr)
    );
    let payload = parse_json(&show);
    assert!(
        payload.get("id").is_none(),
        "the register entry is the identity: {payload}"
    );
    assert_eq!(payload["doc_type"], "raw", "{payload}");

    let toc = nask()
        .current_dir(&dir)
        .args(["doc", "toc", "./README.md", "--json"])
        .output()
        .unwrap();
    assert!(
        toc.status.success(),
        "doc toc: {}",
        String::from_utf8_lossy(&toc.stderr)
    );
    let payload = parse_json(&toc);
    assert!(
        payload.get("id").is_none(),
        "the register entry is the identity: {payload}"
    );
    assert!(
        payload["note"]
            .as_str()
            .is_some_and(|note| note.contains("doc type `raw`")),
        "the note names the declared type: {payload}"
    );

    let links = nask()
        .current_dir(&dir)
        .args(["doc", "links", "./README.md", "--json"])
        .output()
        .unwrap();
    // The linkless node is an orphan, and the links family's clean negative
    // is `1` for an orphan report.
    assert_eq!(
        links.status.code(),
        Some(1),
        "doc links: {}",
        String::from_utf8_lossy(&links.stderr)
    );
    let payload = parse_json(&links);
    assert!(
        payload.get("id").is_none(),
        "the register entry is the identity: {payload}"
    );
    assert_eq!(
        payload["orphans"],
        serde_json::json!(true),
        "the linkless node is an orphan: {payload}"
    );

    // A managed docs-tree doc still reports its frontmatter id.
    write_doc(
        &dir,
        "managed.md",
        "---\nid: NASK-mng001\ntype: doc\ntitle: Managed\n\
         created: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n---\n\n\
         # Managed\n\n## Details\n\nProse.\n",
    );
    for args in [
        vec!["doc", "show", "managed", "--json"],
        vec!["doc", "toc", "managed", "--json"],
        vec!["doc", "links", "managed", "--json"],
    ] {
        let out = nask().current_dir(&dir).args(&args).output().unwrap();
        // The links family's clean negative is `1` (an orphan is still a
        // report); every other command here exits `0`.
        assert!(
            out.status.success() || (args[1] == "links" && out.status.code() == Some(1)),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let payload = parse_json(&out);
        assert_eq!(
            payload["id"], "NASK-mng001",
            "a managed doc keeps its id on {args:?}: {payload}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

/// The `doc_sections` gate on the CLI porcelain attributes a register
/// entry's declared type: `doc.related: false` does not bound a `raw`
/// entry, so the write lands; `raw.related: false` refuses it and names
/// the declared type.
#[test]
fn doc_related_add_gates_a_register_entry_by_its_declared_type_on_the_cli() {
    let dir = temp_dir("registered-sections");
    init_ok(&dir);
    let _ = register_readme_cli(&dir);
    let config_path = dir.join(".nask/nask.yaml");

    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}doc_sections:\n  doc:\n    related: false\n"),
    )
    .unwrap();
    let version = nask()
        .current_dir(&dir)
        .args(["read", "./README.md", "--mode", "version"])
        .output()
        .unwrap();
    assert!(version.status.success(), "read version");
    let token = String::from_utf8_lossy(&version.stdout).trim().to_string();
    let add = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            "./README.md",
            "--uri",
            "https://example.net",
            "--expect-version",
            &token,
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "a `doc` override does not bound a `raw` entry: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    assert!(
        fs::read_to_string(dir.join("README.md"))
            .unwrap()
            .contains("https://example.net"),
        "the entry lands in the register entry's file"
    );

    let config = fs::read_to_string(&config_path).unwrap();
    let config = config.replace(
        "doc_sections:\n  doc:\n    related: false\n",
        "doc_sections:\n  raw:\n    related: false\n",
    );
    fs::write(&config_path, config).unwrap();
    let version = nask()
        .current_dir(&dir)
        .args(["read", "./README.md", "--mode", "version"])
        .output()
        .unwrap();
    let token = String::from_utf8_lossy(&version.stdout).trim().to_string();
    let refused = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "related",
            "add",
            "./README.md",
            "--uri",
            "https://example.org",
            "--expect-version",
            &token,
        ])
        .output()
        .unwrap();
    assert!(
        !refused.status.success(),
        "a `raw` override bounds the entry"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("`related` section is disabled for doc type `raw`"),
        "the gate names the declared type: {stderr}"
    );
    assert!(
        !fs::read_to_string(dir.join("README.md"))
            .unwrap()
            .contains("https://example.org"),
        "a refused write lands nothing"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Entry creation on the CLI: the register route of `doc import`, the route
// report, the ambiguity report, and `doc unmanage`.
// ---------------------------------------------------------------------------

/// Run `nask` in `dir` and return `(success, stdout, stderr)`.
fn run_in(dir: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    let output = nask().current_dir(dir).args(args).output().unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

#[test]
fn doc_import_registers_an_out_of_root_file_and_reports_the_route() {
    let dir = temp_dir("entry-import-route");
    init_ok(&dir);
    let before = "# Readme\n\nBody prose.\n".to_string();
    fs::write(dir.join("README.md"), &before).unwrap();

    let (ok, stdout, stderr) = run_in(&dir, &["doc", "import", "README.md"]);
    assert!(ok, "import: {stderr}");
    assert!(
        stdout.contains("route: register"),
        "the route is reported: {stdout}"
    );
    assert!(
        stdout.contains("type: raw"),
        "the declared type is reported: {stdout}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("README.md")).unwrap(),
        before,
        "the imported file is byte-identical"
    );

    // The entry is a doc on every reading surface.
    let (ok, shown, stderr) = run_in(&dir, &["doc", "show", "README.md", "--json"]);
    assert!(ok, "doc show: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(parsed["path"], dir.join("README.md").display().to_string());
    assert_eq!(parsed["doc_type"], "raw");
    assert_eq!(parsed["source"], "register");
    let (ok, listed, stderr) = run_in(&dir, &["doc", "list", "--json"]);
    assert!(ok, "list: {stderr}");
    assert!(
        listed.contains("README.md"),
        "the listing serves the entry: {listed}"
    );
    let (ok, read, stderr) = run_in(&dir, &["read", "./README.md"]);
    assert!(ok, "read: {stderr}");
    assert!(read.contains("Body prose."), "{read}");

    // A re-import is the idempotent no-op.
    let (ok, stdout, stderr) = run_in(&dir, &["doc", "import", "README.md"]);
    assert!(ok, "re-import: {stderr}");
    assert!(
        stdout.contains("already managed"),
        "the no-op is reported: {stdout}"
    );

    // A different type is refused into the release boundary's message.
    let (ok, _, stderr) = run_in(&dir, &["doc", "import", "README.md", "--type", "readme"]);
    assert!(!ok, "a different type is refused");
    assert!(
        stderr.contains("manages in-place files as `raw` only"),
        "the boundary is stated: {stderr}"
    );
    assert!(
        stderr.contains("declare `raw`") && stderr.contains("keep the document in the docs tree"),
        "both remedies are named: {stderr}"
    );
    assert!(!stderr.contains("NASK-"), "no tracker id: {stderr}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_unmanage_removes_the_entry_and_leaves_the_file() {
    let dir = temp_dir("entry-unmanage-cli");
    init_ok(&dir);
    let before = "# Readme\n\nBody prose.\n".to_string();
    fs::write(dir.join("README.md"), &before).unwrap();
    let (ok, _, stderr) = run_in(&dir, &["doc", "import", "README.md", "--raw"]);
    assert!(ok, "import: {stderr}");

    let (ok, stdout, stderr) = run_in(&dir, &["doc", "unmanage", "README.md"]);
    assert!(ok, "unmanage: {stderr}");
    assert!(
        stdout.contains("README.md"),
        "the report names the file: {stdout}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("README.md")).unwrap(),
        before,
        "the file is byte-identical"
    );

    // The path is a plain Markdown file again: the doc family refuses it.
    let (ok, _, stderr) = run_in(&dir, &["doc", "show", "README.md"]);
    assert!(!ok, "an unmanaged file is no longer a doc: {stderr}");
    let (ok, _, stderr) = run_in(&dir, &["doc", "list", "--json"]);
    assert!(ok, "list: {stderr}");
    assert!(
        !stderr.contains("README.md"),
        "the listing no longer serves it: {stderr}"
    );
    let (ok, _, stderr) = run_in(&dir, &["doc", "unmanage", "README.md"]);
    assert!(!ok, "a second unmanage has no entry to remove: {stderr}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_import_that_collides_reports_the_candidates_and_the_escapes() {
    let dir = temp_dir("entry-collision-cli");
    init_ok(&dir);
    fs::write(dir.join("README.md"), "# Root readme\n").unwrap();
    fs::create_dir_all(dir.join("docs/guides")).unwrap();
    fs::write(dir.join("docs/guides/README.md"), "# Nested readme\n").unwrap();

    let (ok, stdout, stderr) = run_in(&dir, &["doc", "import", "./README.md"]);
    assert!(ok, "the colliding import succeeds: {stderr}");
    assert!(
        stdout.contains("ambiguous"),
        "the consequence is named: {stdout}"
    );
    assert!(
        stdout.contains("docs/guides/README.md"),
        "the docs-tree candidate is listed: {stdout}"
    );
    assert!(
        stdout.contains("./README.md"),
        "the path escape is given: {stdout}"
    );
    assert!(
        stdout.contains("route: register"),
        "the route rides the collision report: {stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// The import and unmanage seams: each route's refusal ownership, a stale
// entry as the remedy, and an unreadable candidate that never becomes an
// entry.
// ---------------------------------------------------------------------------

#[test]
fn a_declared_type_on_a_docs_tree_input_is_refused() {
    let dir = temp_dir("fix-cli-frontmatter-type");
    init_ok(&dir);
    fs::create_dir_all(dir.join("docs/guides")).unwrap();
    let path = dir.join("docs/guides/guide.md");
    fs::write(&path, "# Guide\n\nBody.\n").unwrap();

    let (ok, _, stderr) = run_in(
        &dir,
        &["doc", "import", "docs/guides/guide.md", "--type", "adr"],
    );
    assert!(!ok, "a declared type on a docs-tree input is refused");
    assert!(
        stderr.contains("in the docs tree") && stderr.contains("frontmatter"),
        "the refusal names the route and where the type comes from: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "# Guide\n\nBody.\n",
        "the file is byte-identical: no frontmatter was written"
    );

    // Without the flag the same input converts.
    let (ok, stdout, stderr) = run_in(&dir, &["doc", "import", "docs/guides/guide.md"]);
    assert!(ok, "import: {stderr}");
    assert!(stdout.contains("route: frontmatter"), "{stdout}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_unmanage_removes_a_stale_entry_named_absolutely() {
    let dir = temp_dir("fix-cli-unmanage-stale");
    init_ok(&dir);
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::write(dir.join("notes/README.md"), "# Notes readme\n").unwrap();
    let (ok, _, stderr) = run_in(&dir, &["doc", "import", "notes/README.md"]);
    assert!(ok, "import: {stderr}");
    fs::remove_file(dir.join("notes/README.md")).unwrap();

    let absolute = dir.join("notes/README.md").display().to_string();
    let (ok, stdout, stderr) = run_in(&dir, &["doc", "unmanage", &absolute]);
    assert!(ok, "unmanage of a stale entry: {stderr}");
    assert!(
        stdout.contains("no file was written"),
        "the report states the write it did not make: {stdout}"
    );
    let config = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(
        !config.contains("README.md"),
        "the stale entry is gone: {config}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_import_refuses_an_unterminated_frontmatter_opener() {
    let dir = temp_dir("fix-cli-unterminated");
    init_ok(&dir);
    fs::write(
        dir.join("UNTERM.md"),
        "---\ntitle: Unterminated\n\n# Body\n",
    )
    .unwrap();
    let config_before = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();

    let (ok, _, stderr) = run_in(&dir, &["doc", "import", "UNTERM.md"]);
    assert!(!ok, "an unterminated opener is refused");
    assert!(
        stderr.contains("---"),
        "the refusal names the missing delimiter: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap(),
        config_before,
        "nothing was registered"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_import_on_a_stale_register_key_reports_the_missing_file() {
    let dir = temp_dir("fix-cli-stale-import");
    init_ok(&dir);
    fs::write(dir.join("README.md"), "# Readme\n").unwrap();
    let (ok, _, stderr) = run_in(&dir, &["doc", "import", "README.md"]);
    assert!(ok, "import: {stderr}");
    fs::remove_file(dir.join("README.md")).unwrap();

    let absolute = dir.join("README.md").display().to_string();
    for spelling in ["README.md", "./README.md", absolute.as_str()] {
        let (ok, _, stderr) = run_in(&dir, &["doc", "import", spelling]);
        assert!(!ok, "a stale entry's file is gone: {stderr}");
        assert!(
            stderr.contains("no file at"),
            "{spelling} reports the miss: {stderr}"
        );
        assert!(
            !stderr.contains(&format!("doc not found: {spelling}")),
            "{spelling} names the input once: {stderr}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

/// Every key the writer can emit round-trips through the CLI: the import
/// registers it in either entry position, and the unmanage removes the
/// entry and leaves the file byte-identical.
#[test]
fn doc_import_and_unmanage_round_trip_an_escaped_key() {
    for (label, key) in [("newline", "NEW\nLINE.md"), ("bom", "BOM\u{feff}B.md")] {
        for later_entry in [false, true] {
            let dir = temp_dir("fix-cli-any-key");
            init_ok(&dir);
            if later_entry {
                fs::write(dir.join("FIRST.md"), "# First\n").unwrap();
                let (ok, _, stderr) = run_in(&dir, &["doc", "import", "FIRST.md"]);
                assert!(ok, "import: {stderr}");
            }
            let before_file = "# Payload\n";
            fs::write(dir.join(key), before_file).unwrap();

            let (ok, stdout, stderr) = run_in(&dir, &["doc", "import", key]);
            assert!(
                ok,
                "{label}/later={later_entry}: the import registers: {stderr}"
            );
            assert!(
                stdout.contains("route: register"),
                "{label}/later={later_entry}: {stdout}"
            );
            assert!(
                fs::read_to_string(dir.join(".nask/nask.yaml"))
                    .unwrap()
                    .contains("managed_paths"),
                "{label}/later={later_entry}: the register exists"
            );

            let (ok, stdout, stderr) = run_in(&dir, &["doc", "unmanage", key]);
            assert!(
                ok,
                "{label}/later={later_entry}: the unmanage removes it: {stderr}"
            );
            assert!(
                stdout.contains("no file was written"),
                "{label}/later={later_entry}: {stdout}"
            );
            let config = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
            assert!(
                nask_core::config::managed_paths_register(&config)
                    .get(key)
                    .is_none(),
                "{label}/later={later_entry}: the entry is gone: {config}"
            );
            if later_entry {
                assert_eq!(
                    nask_core::config::managed_paths_register(&config)
                        .keys()
                        .collect::<Vec<&str>>(),
                    vec!["FIRST.md"],
                    "{label}/later={later_entry}: the sibling survives"
                );
            } else {
                assert!(
                    !config.contains("managed_paths"),
                    "{label}/later={later_entry}: the emptied block goes whole: {config}"
                );
            }
            assert_eq!(
                fs::read_to_string(dir.join(key)).unwrap(),
                before_file,
                "{label}/later={later_entry}: the file is byte-identical"
            );
            fs::remove_dir_all(&dir).ok();
        }
    }
}

/// An unmanage miss renders the caller's input once: the surface names the
/// path it was called with, and the register sentence names the key.
#[test]
fn doc_unmanage_names_the_input_once_on_a_miss() {
    let dir = temp_dir("fix-cli-unmanage-miss");
    init_ok(&dir);
    fs::write(dir.join("README.md"), "# Readme\n").unwrap();

    let (ok, _, stderr) = run_in(&dir, &["doc", "unmanage", "./README.md"]);
    assert!(!ok, "the register declares no entry");
    assert!(
        stderr.contains("declares no entry for `README.md`"),
        "the miss names the key: {stderr}"
    );
    assert_eq!(
        stderr.matches("./README.md").count(),
        1,
        "the input is named once: {stderr}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// A docs tree that cannot be walked degrades the collision report and
/// nothing else: the entry is registered, the run exits 0, and the
/// degradation is stated on its own line.
#[test]
fn a_degraded_collision_report_still_registers_the_entry() {
    let dir = temp_dir("fix-cli-degraded-report");
    init_ok(&dir);
    // A docs tree that is a regular file cannot be walked (ENOTDIR).
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::remove_dir_all(dir.join("docs")).unwrap();
    fs::write(dir.join("docs"), "not a directory\n").unwrap();
    fs::write(dir.join("README.md"), "# Readme\n").unwrap();

    let (ok, stdout, stderr) = run_in(&dir, &["doc", "import", "README.md"]);
    assert!(ok, "a degraded report does not fail the import: {stderr}");
    assert!(
        stdout.contains("registered ./README.md (route: register, type: raw)"),
        "the entry is reported as registered: {stdout}"
    );
    assert!(
        stdout.contains("collision report unavailable: io error: Not a directory"),
        "the degradation is stated: {stdout}"
    );
    let config = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(
        config.contains("managed_paths:") && config.contains("README.md: raw"),
        "the entry is in the register: {config}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// `doc create --path`: one destination parameter, the two storage routes.
// ---------------------------------------------------------------------------

/// Init a vault in `dir` with the standard `nask init`.
fn init_vault_cli(dir: &std::path::Path) {
    let init = nask().current_dir(dir).arg("init").output().unwrap();
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
}

#[test]
fn doc_create_path_registers_a_root_file_and_reports_the_route() {
    let dir = temp_dir("create-path-root");
    init_vault_cli(&dir);

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "raw",
            "--title",
            "Agent guide",
            "--path",
            "AGENTS.md",
        ])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "create: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("AGENTS.md"),
        "the created path is printed: {stdout}"
    );
    assert!(
        stdout.contains("route: register") && stdout.contains("type: raw"),
        "the register route and declared type are reported: {stdout}"
    );
    let text = fs::read_to_string(dir.join("AGENTS.md")).unwrap();
    assert_eq!(text, "# Agent guide\n");
    assert!(
        !text.starts_with("---"),
        "no frontmatter is written in place"
    );
    let config = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(
        config.contains("managed_paths") && config.contains("AGENTS.md: raw"),
        "the register records the path: {config}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_path_inside_the_docs_tree_keeps_the_frontmatter_route() {
    let dir = temp_dir("create-path-docs");
    init_vault_cli(&dir);

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Plan",
            "--path",
            "docs/guides/PLAN.md",
        ])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "create: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("route: register"),
        "a docs-tree destination is the frontmatter route: {stdout}"
    );
    let text = fs::read_to_string(dir.join("docs/guides/PLAN.md")).unwrap();
    assert!(text.starts_with("---\n"), "frontmatter route: {text}");
    let config = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(
        !config.contains("managed_paths"),
        "no register entry is made: {config}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_path_directory_leg_derives_the_file_name_from_the_title() {
    let dir = temp_dir("create-path-dir");
    init_vault_cli(&dir);

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc", "create", "--type", "raw", "--title", "Roadmap", "--path", "notes/",
        ])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "create: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(dir.join("notes/roadmap.md")).unwrap(),
        "# Roadmap\n"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_path_refuses_a_value_that_names_neither_a_file_nor_a_directory() {
    let dir = temp_dir("create-path-grammar");
    init_vault_cli(&dir);

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "raw",
            "--title",
            "Plan",
            "--path",
            "notes/PLAN",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(2), "a grammar error is exit 2");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("`.md`") && stderr.contains("`/`"),
        "the grammar refusal names both spellings: {stderr}"
    );
    assert!(
        !dir.join("notes").exists(),
        "a refused create writes nothing"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_path_refuses_an_existing_destination() {
    let dir = temp_dir("create-path-exists");
    init_vault_cli(&dir);
    fs::write(dir.join("AGENTS.md"), "# Authored\n").unwrap();

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "raw",
            "--title",
            "Agent guide",
            "--path",
            "AGENTS.md",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("already exists"),
        "the Exists refusal: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(dir.join("AGENTS.md")).unwrap(),
        "# Authored\n"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_path_refuses_the_issues_tree() {
    let dir = temp_dir("create-path-issues");
    init_vault_cli(&dir);

    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "raw",
            "--title",
            "Note",
            "--path",
            "issues/note.md",
        ])
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("issues tree"),
        "the issues-tree clause: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!dir.join("issues/note.md").exists());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn doc_create_help_lists_the_path_destination() {
    let out = nask().args(["doc", "create", "--help"]).output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("--path"), "{text}");
    assert!(
        text.contains(".md") && text.contains('/'),
        "the help states the destination grammar: {text}"
    );
}

#[test]
fn doc_create_path_docs_route_prints_the_route_and_the_collision() {
    let dir = temp_dir("create-path-docs-collision");
    init_vault_cli(&dir);

    let first = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Root agents",
            "--path",
            "docs/AGENTS.md",
        ])
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "create: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first_out = String::from_utf8_lossy(&first.stdout);
    assert!(
        first_out.contains("route: frontmatter"),
        "the docs route prints its route: {first_out}"
    );

    let second = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Guides agents",
            "--path",
            "docs/guides/AGENTS.md",
        ])
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "create: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_out = String::from_utf8_lossy(&second.stdout);
    assert!(
        second_out.contains("route: frontmatter")
            && second_out.contains("stem `AGENTS`")
            && second_out.contains("docs/AGENTS.md")
            && second_out.contains("docs/guides/AGENTS.md"),
        "the docs route prints the same ambiguity the wire carries: {second_out}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn concurrent_create_aliases_cannot_both_succeed() {
    let dir = temp_dir("create-path-concurrent-alias");
    init_vault_cli(&dir);

    // Large bodies widen the write window the lock must cover.
    let body_a = "a".repeat(50 * 1024 * 1024);
    let body_b = "b".repeat(50 * 1024 * 1024);
    let body_a_path = dir.join("body-a.md");
    let body_b_path = dir.join("body-b.md");
    fs::write(&body_a_path, &body_a).unwrap();
    fs::write(&body_b_path, &body_b).unwrap();

    let mut first = nask();
    first.current_dir(&dir).args([
        "doc",
        "create",
        "--type",
        "raw",
        "--title",
        "First",
        "--path",
        "notes/SAME.md",
        "--body-file",
        body_a_path.to_str().unwrap(),
    ]);
    let mut second = nask();
    second.current_dir(&dir).args([
        "doc",
        "create",
        "--type",
        "raw",
        "--title",
        "Second",
        "--path",
        "notes/./SAME.md",
        "--body-file",
        body_b_path.to_str().unwrap(),
    ]);

    let first = std::thread::spawn(move || first.output().unwrap());
    let second = std::thread::spawn(move || second.output().unwrap());
    let first = first.join().unwrap();
    let second = second.join().unwrap();

    let successes = [&first, &second]
        .iter()
        .filter(|output| output.status.success())
        .count();
    assert_eq!(
        successes,
        1,
        "exactly one create leaves its body: first={:?} second={:?}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&second.stdout)
    );

    let loser = if first.status.success() {
        &second
    } else {
        &first
    };
    assert_eq!(loser.status.code(), Some(2), "the loser is a refusal");
    let stderr = String::from_utf8_lossy(&loser.stderr);
    assert!(
        stderr.contains("already exists") || stderr.contains("already managed"),
        "the loser names the destination's state: {stderr}"
    );

    let first_won = first.status.success();
    let (winner_body, loser_marker) = if first_won {
        (&body_a, 'b')
    } else {
        (&body_b, 'a')
    };
    let written = fs::read_to_string(dir.join("notes/SAME.md")).unwrap();
    let trimmed = written.trim_end();
    assert!(
        trimmed.len() == winner_body.len() && trimmed.as_bytes() == winner_body.as_bytes(),
        "the file is the winner's body, whole (wrote {} bytes, expected {})",
        trimmed.len(),
        winner_body.len()
    );
    assert!(
        !trimmed.contains(loser_marker),
        "the loser's body never reached the file"
    );
    let config = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert_eq!(
        config.matches("notes/SAME.md").count(),
        1,
        "one register entry for one destination: {config}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// An occupied canonical destination is refused end to end — `--dry-run` and
// `--fix` emit the same row, the run continues past the refusal, and the
// exit code is 1 while the finding stands
// ---------------------------------------------------------------------------

/// The single issue file for `id` under `issues/<status>/`.
fn issue_file_in(dir: &std::path::Path, status: &str, id: &str) -> std::path::PathBuf {
    let mut found: Vec<std::path::PathBuf> = fs::read_dir(dir.join("issues").join(status))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&format!("{id}-")))
        })
        .collect();
    found.sort();
    assert_eq!(found.len(), 1, "one file for {id} in {status}: {found:?}");
    found.remove(0)
}

/// The `[LAYOUT]` rows out of one doctor run's stderr.
fn layout_rows(stderr: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter(|line| line.starts_with("[LAYOUT]"))
        .map(str::to_string)
        .collect()
}

#[test]
fn vault_doctor_fix_refuses_an_occupied_destination_and_exits_1() {
    let dir = temp_dir("doctor-refuse");
    init_ok(&dir);

    // The refused finding: a valid issue whose frontmatter says `open`,
    // hand-placed in `closed/`, while an occupant holds its canonical
    // `open/` destination (identical bytes — the refusal has no byte rule).
    let refused = create_issue(&dir, "Refused move");
    let canonical = issue_file_in(&dir, "open", &refused);
    let occupant_bytes = fs::read(&canonical).unwrap();
    let stem = canonical.file_name().unwrap().to_string_lossy().to_string();
    let misplaced = dir.join("issues").join("closed").join(&stem);
    fs::create_dir_all(misplaced.parent().unwrap()).unwrap();
    fs::rename(&canonical, &misplaced).unwrap();
    fs::write(&canonical, &occupant_bytes).unwrap();

    // The movable finding: a second issue left loose in `issues/`, whose
    // canonical destination is free — the run must repair it despite the
    // refusal beside it.
    let movable = create_issue(&dir, "Movable move");
    let movable_open = issue_file_in(&dir, "open", &movable);
    let movable_stem = movable_open
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    fs::rename(&movable_open, dir.join("issues").join(&movable_stem)).unwrap();

    let before = tree_snapshot(&dir);
    let planned = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--only", "layout", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(
        planned.status.code(),
        Some(1),
        "a refusal leaves a finding: {}",
        String::from_utf8_lossy(&planned.stderr)
    );
    assert_eq!(
        tree_snapshot(&dir),
        before,
        "a dry run writes nothing, refusal or not"
    );
    let planned_rows = layout_rows(&planned.stderr);
    assert_eq!(planned_rows.len(), 1, "one residual row: {planned_rows:?}");

    let fixed = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--only", "layout"])
        .output()
        .unwrap();
    assert_eq!(
        fixed.status.code(),
        Some(1),
        "the refusal keeps the exit code at 1: {}",
        String::from_utf8_lossy(&fixed.stderr)
    );
    let fixed_rows = layout_rows(&fixed.stderr);
    assert_eq!(
        fixed_rows, planned_rows,
        "--dry-run and --fix emit the same refusal row"
    );
    assert!(
        fixed_rows[0].contains(&stem)
            && fixed_rows[0].contains(&canonical.display().to_string())
            && fixed_rows[0]
                .contains("is occupied — nothing was moved. Decide which copy is authoritative"),
        "the row names both paths and states the contract: {fixed_rows:?}"
    );

    // The run continued past the refusal and repaired the movable finding.
    let stdout = String::from_utf8_lossy(&fixed.stdout);
    assert!(
        stdout.contains(&movable_stem),
        "the movable finding was repaired beside the refusal: {stdout}"
    );
    assert!(
        dir.join("issues")
            .join("open")
            .join(&movable_stem)
            .is_file()
    );

    // Nothing was replaced: both copies of the refused issue survive.
    assert_eq!(fs::read(&misplaced).unwrap(), occupant_bytes);
    assert_eq!(fs::read(&canonical).unwrap(), occupant_bytes);

    // The remedy the row names — decide which copy is authoritative, drop
    // the other, re-run — converges to exit 0.
    fs::remove_file(&misplaced).unwrap();
    let resolved = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--only", "layout"])
        .output()
        .unwrap();
    assert_eq!(
        resolved.status.code(),
        Some(0),
        "the remedy converges: {}",
        String::from_utf8_lossy(&resolved.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// The dry run projects the COMPOSED repair run across areas, and the exit
// contract agrees with `--fix`
// ---------------------------------------------------------------------------

/// Write one hand-made issue file at `issues/<status_dir>/<stem>.md`.
fn write_issue_fixture(
    dir: &std::path::Path,
    status_dir: &str,
    stem: &str,
    id: &str,
    status: &str,
    title: &str,
) {
    let target = dir.join("issues").join(status_dir);
    fs::create_dir_all(&target).unwrap();
    fs::write(
        target.join(format!("{stem}.md")),
        format!(
            "---\nid: \"{id}\"\ntitle: \"{title}\"\ntype: \"task\"\nstatus: \"{status}\"\n\
             priority: PriorityUnassigned\nlabels: []\ncreated_at: \"2026-08-01T10:00:00Z\"\n\
             updated_at: \"2026-08-01T10:00:00Z\"\n---\n\n## Description\n\nbody\n"
        ),
    )
    .unwrap();
}

/// The `[SLUG]` rows out of one doctor run's stderr.
fn slug_rows(stderr: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter(|line| line.starts_with("[SLUG]"))
        .map(str::to_string)
        .collect()
}

/// The `(source, destination)` pairs of a doctor run's slug action rows, in
/// either mode's grammar.
///
/// The two modes log one move in different grammars — `would rename X to Y`
/// from a dry run, `X -> Y` from a fix — and that user-visible grammar is
/// frozen, so a cross-mode comparison must extract the paths a row names
/// rather than compare row text. Extracting both forms keeps the comparison
/// honest: a differing path, a dropped row, or an unparsed row still fails.
fn slug_move_pairs_from_stdout(stdout: &str) -> Vec<(String, String)> {
    stdout
        .lines()
        .filter_map(|row| {
            let rest = row.strip_prefix("slug-migration: ")?;
            let rest = rest.strip_prefix("would rename ").unwrap_or(rest);
            rest.split_once(" to ")
                .or_else(|| rest.split_once(" -> "))
                .map(|(from, to)| (from.to_string(), to.to_string()))
        })
        .collect()
}

/// One file that is both a layout finding and a slug candidate, with an
/// occupant at its post-layout slug destination: `--dry-run` must report the
/// same refusal row as `--fix` and exit 1, never `health: ok` and exit 0.
#[test]
fn vault_doctor_fix_dry_run_reports_the_composed_refusal_the_fix_reports() {
    let dir = temp_dir("doctor-composed-refusal");
    init_ok(&dir);
    let id = "NASK-c0m9s2";
    // Frontmatter `blocked`, sitting in `open/`, id-only stem.
    write_issue_fixture(&dir, "open", id, id, "blocked", "Legacy probe");
    // The occupant at the post-layout slug destination.
    write_issue_fixture(
        &dir,
        "blocked",
        "NASK-c0m9s2-legacy-probe",
        id,
        "blocked",
        "Legacy probe",
    );
    let post_layout = dir.join("issues").join("blocked").join(format!("{id}.md"));
    let occupant = dir
        .join("issues")
        .join("blocked")
        .join("NASK-c0m9s2-legacy-probe.md");

    let before = tree_snapshot(&dir);
    let planned = nask()
        .current_dir(&dir)
        .args([
            "vault",
            "doctor",
            "fix",
            "--dry-run",
            "--only",
            "layout",
            "--only",
            "slugs",
        ])
        .output()
        .unwrap();
    assert_eq!(
        tree_snapshot(&dir),
        before,
        "a dry run writes nothing, refusal or not"
    );
    assert_eq!(
        planned.status.code(),
        Some(1),
        "the projection refuses exactly where the fix does: {}{}",
        String::from_utf8_lossy(&planned.stdout),
        String::from_utf8_lossy(&planned.stderr)
    );
    let planned_rows = slug_rows(&planned.stderr);
    assert_eq!(planned_rows.len(), 1, "one refusal: {planned_rows:?}");
    assert!(
        planned_rows[0].contains(&post_layout.display().to_string())
            && planned_rows[0].contains(&occupant.display().to_string())
            && planned_rows[0].contains("is occupied — nothing was renamed"),
        "the refusal names the post-layout source and the occupant: {planned_rows:?}"
    );
    let planned_stdout = String::from_utf8_lossy(&planned.stdout);
    assert!(
        !planned_stdout.contains("slug-migration: would rename"),
        "no rename is projected out of the directory the file leaves: {planned_stdout}"
    );
    assert!(
        planned_stdout.contains("layout: would move")
            && planned_stdout.contains(&post_layout.display().to_string()),
        "the layout move is projected: {planned_stdout}"
    );

    let fixed = nask()
        .current_dir(&dir)
        .args([
            "vault", "doctor", "fix", "--only", "layout", "--only", "slugs",
        ])
        .output()
        .unwrap();
    assert_eq!(
        fixed.status.code(),
        Some(1),
        "the fix refuses: {}",
        String::from_utf8_lossy(&fixed.stderr)
    );
    assert_eq!(
        slug_rows(&fixed.stderr),
        planned_rows,
        "--dry-run and --fix emit the same refusal row"
    );
    assert!(post_layout.is_file(), "the layout move landed");

    // A second dry run over the converged-by-refusal tree agrees again.
    let again = nask()
        .current_dir(&dir)
        .args([
            "vault",
            "doctor",
            "fix",
            "--dry-run",
            "--only",
            "layout",
            "--only",
            "slugs",
        ])
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(1));
    assert_eq!(
        slug_rows(&again.stderr),
        planned_rows,
        "the refusal is idempotent across modes"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The converging shape end to end: the dry run's projected rename is the
/// path the fix writes, and both exit 0.
#[test]
fn vault_doctor_fix_dry_run_projects_the_path_the_fix_writes() {
    let dir = temp_dir("doctor-composed-move");
    init_ok(&dir);
    let id = "NASK-p0s7l2";
    write_issue_fixture(&dir, "open", id, id, "in_progress", "Moving legacy");
    let migrated = dir
        .join("issues")
        .join("in_progress")
        .join("NASK-p0s7l2-moving-legacy.md");

    let planned = nask()
        .current_dir(&dir)
        .args([
            "vault",
            "doctor",
            "fix",
            "--dry-run",
            "--only",
            "layout",
            "--only",
            "slugs",
        ])
        .output()
        .unwrap();
    assert_eq!(
        planned.status.code(),
        Some(0),
        "the projection converges: {}{}",
        String::from_utf8_lossy(&planned.stdout),
        String::from_utf8_lossy(&planned.stderr)
    );
    let planned_stdout = String::from_utf8_lossy(&planned.stdout);
    let planned_pairs = slug_move_pairs_from_stdout(&planned_stdout);
    assert_eq!(
        planned_pairs.len(),
        1,
        "one projected rename: {planned_stdout}{}",
        String::from_utf8_lossy(&planned.stderr)
    );
    let post_layout = dir
        .join("issues")
        .join("in_progress")
        .join(format!("{id}.md"));
    assert_eq!(
        planned_pairs[0],
        (
            post_layout.display().to_string(),
            migrated.display().to_string()
        ),
        "the projection renames the post-layout path to the slug destination"
    );

    let fixed = nask()
        .current_dir(&dir)
        .args([
            "vault", "doctor", "fix", "--only", "layout", "--only", "slugs",
        ])
        .output()
        .unwrap();
    assert_eq!(fixed.status.code(), Some(0));
    assert!(
        migrated.is_file(),
        "the fix writes the projected path: {}",
        String::from_utf8_lossy(&fixed.stderr)
    );
    // The modes ship different grammars by design (`would rename X to Y` in
    // a dry run, `X -> Y` in a fix), so the rows are compared as the paths
    // they name — plus the row count — and never as text.
    let fixed_stdout = String::from_utf8_lossy(&fixed.stdout);
    let fixed_pairs = slug_move_pairs_from_stdout(&fixed_stdout);
    assert_eq!(
        fixed_pairs.len(),
        1,
        "one performed rename: {fixed_stdout}{}",
        String::from_utf8_lossy(&fixed.stderr)
    );
    assert_eq!(
        fixed_pairs, planned_pairs,
        "the fix performs the projected (source, destination) pair: \
         {planned_stdout} vs {fixed_stdout}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The index area's claim follows a SLUGS-only projection end to end. Both
/// modes exit 0, so the exit code cannot carry the difference: the
/// structured face must. The dry run reports an `index` finding whose plan
/// names the rebuild; the fix reports the rebuild as a repair, never as a
/// freshness check; the settled tree reports the built index again.
#[test]
fn vault_doctor_fix_dry_run_index_claim_follows_a_slugs_move() {
    let dir = temp_dir("doctor-index-slug-claim");
    init_ok(&dir);
    let id = "NASK-s1ug02";
    // The frontmatter status matches its directory: a slug-only finding.
    write_issue_fixture(&dir, "open", id, id, "open", "Legacy probe");
    // Settle the index on the current tree; the run below must not inherit a
    // stale index of its own making.
    let settled = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--only", "index"])
        .output()
        .unwrap();
    assert_eq!(
        settled.status.code(),
        Some(0),
        "the index settles: {}",
        String::from_utf8_lossy(&settled.stderr)
    );

    let planned = nask()
        .current_dir(&dir)
        .args([
            "vault",
            "doctor",
            "fix",
            "--dry-run",
            "--only",
            "slugs",
            "--only",
            "index",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        planned.status.code(),
        Some(0),
        "the projected rebuild is a fixable plan: {}",
        String::from_utf8_lossy(&planned.stderr)
    );
    let planned: serde_json::Value = serde_json::from_slice(&planned.stdout)
        .unwrap_or_else(|error| panic!("dry run JSON: {error}"));
    let planned_index = planned["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["id"] == "index")
        .unwrap_or_else(|| panic!("the dry run reports the index check: {planned}"));
    assert_eq!(
        planned_index["status"].as_str(),
        Some("finding"),
        "the dry run declines the freshness claim: {planned_index}"
    );
    assert_eq!(
        planned_index["fixable"].as_bool(),
        Some(true),
        "the rebuild is planned, not resourceless: {planned_index}"
    );
    assert!(
        planned_index["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("would rebuild after the planned repairs"),
        "the row names the rebuild the fix will perform: {planned_index}"
    );
    assert!(
        !planned["repairs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|repair| repair["area"] == "index"),
        "the dry run plans the rebuild but performs none: {planned}"
    );

    let fixed = nask()
        .current_dir(&dir)
        .args([
            "vault", "doctor", "fix", "--only", "slugs", "--only", "index", "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(fixed.status.code(), Some(0));
    let fixed: serde_json::Value =
        serde_json::from_slice(&fixed.stdout).unwrap_or_else(|error| panic!("fix JSON: {error}"));
    assert!(
        fixed["repairs"].as_array().unwrap().iter().any(|repair| {
            repair["area"] == "index"
                && repair["action"]
                    .as_str()
                    .is_some_and(|action| action.starts_with("index: built"))
        }),
        "the fix performs the rebuild the dry run named: {fixed}"
    );
    assert!(
        !fixed["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["id"] == "index"),
        "the fix never claims a freshness check beside its rebuild: {fixed}"
    );
    assert!(
        dir.join("issues")
            .join("open")
            .join("NASK-s1ug02-legacy-probe.md")
            .is_file(),
        "the fix performs the projected rename"
    );

    let again = nask()
        .current_dir(&dir)
        .args([
            "vault",
            "doctor",
            "fix",
            "--dry-run",
            "--only",
            "slugs",
            "--only",
            "index",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(0));
    let again: serde_json::Value = serde_json::from_slice(&again.stdout)
        .unwrap_or_else(|error| panic!("second dry run: {error}"));
    let again_index = again["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["id"] == "index")
        .unwrap_or_else(|| panic!("the settled dry run reports the index: {again}"));
    assert_eq!(
        again_index["status"].as_str(),
        Some("ok"),
        "the settled tree reports the built index: {again_index}"
    );
    assert_eq!(again_index["detail"].as_str(), Some("index: built"));
    assert!(
        again["repairs"].as_array().unwrap().is_empty(),
        "nothing is left to plan: {again}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// D6 (rewritten) — a converged same-id two-copy family is never healthy:
/// a full run exits 1 with the report-only `[ID-DUPLICATE]` row until an
/// operator merges or deletes one copy, in BOTH geometries — the asymmetric
/// chain (`--only layout` exits 0) and the symmetric pair (it exits 1 on its
/// own residuals).
#[test]
fn d6_vault_doctor_full_run_exits_1_on_a_converged_duplicate_family() {
    let id = "NASK-ii0009";
    for (name, first_status, second_status, layout_exit) in [
        ("asymmetric", "closed", "deferred", 0),
        ("symmetric", "closed", "blocked", 1),
    ] {
        let dir = temp_dir(&format!("doctor-d6-{name}"));
        init_ok(&dir);
        write_issue_fixture(
            &dir,
            "blocked",
            &format!("{id}-one"),
            id,
            first_status,
            "One",
        );
        write_issue_fixture(
            &dir,
            "closed",
            &format!("{id}-one"),
            id,
            second_status,
            "One",
        );

        let layout = nask()
            .current_dir(&dir)
            .args(["vault", "doctor", "fix", "--only", "layout"])
            .output()
            .unwrap();
        assert_eq!(
            layout.status.code(),
            Some(layout_exit),
            "{name}: --only layout's exit is the residual state: {}{}",
            String::from_utf8_lossy(&layout.stdout),
            String::from_utf8_lossy(&layout.stderr)
        );

        let full = nask()
            .current_dir(&dir)
            .arg("vault")
            .arg("doctor")
            .output()
            .unwrap();
        assert_eq!(
            full.status.code(),
            Some(1),
            "{name}: the full run keeps the duplicate finding: {}{}",
            String::from_utf8_lossy(&full.stdout),
            String::from_utf8_lossy(&full.stderr)
        );
        let duplicate_rows: Vec<String> = String::from_utf8_lossy(&full.stderr)
            .lines()
            .filter(|line| line.starts_with("[ID-DUPLICATE]"))
            .map(str::to_string)
            .collect();
        assert_eq!(duplicate_rows.len(), 1, "{name}: {duplicate_rows:?}");
        assert!(
            duplicate_rows[0].contains(id),
            "{name}: the row names the id: {duplicate_rows:?}"
        );

        // The operator's remedy — drop one copy — clears the duplicate
        // finding.
        fs::remove_file(
            dir.join("issues")
                .join("closed")
                .join(format!("{id}-one.md")),
        )
        .unwrap();
        let resolved = nask()
            .current_dir(&dir)
            .arg("vault")
            .arg("doctor")
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&resolved.stderr)
                .lines()
                .all(|line| !line.starts_with("[ID-DUPLICATE]")),
            "{name}: dropping one copy clears the finding: {}",
            String::from_utf8_lossy(&resolved.stderr)
        );
        fs::remove_dir_all(&dir).ok();
    }
}

/// M9/M11 — a symlink loop under `issues/` fails BOTH faces with the same
/// error and the same exit code (2): the check cannot read the tree, and the
/// repair must not paper over it with a refusal row beside it.
#[cfg(unix)]
#[test]
fn vault_doctor_and_doctor_fix_agree_on_a_symlink_loop() {
    let dir = temp_dir("doctor-symlink-loop");
    init_ok(&dir);
    let id = "NASK-l00p02";
    write_issue_fixture(&dir, "open", id, id, "open", "Loop");
    // The flat source stays a regular file; the status-directory entry is a
    // self-referential symlink, so every read of it is ELOOP.
    fs::rename(
        dir.join("issues").join("open").join(format!("{id}.md")),
        dir.join("issues").join(format!("{id}.md")),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        format!("{id}.md"),
        dir.join("issues").join("open").join(format!("{id}.md")),
    )
    .unwrap();

    let diagnose = nask()
        .current_dir(&dir)
        .arg("vault")
        .arg("doctor")
        .output()
        .unwrap();
    assert_eq!(
        diagnose.status.code(),
        Some(2),
        "the full scan cannot read the loop: {}",
        String::from_utf8_lossy(&diagnose.stderr)
    );

    let repair = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix", "--only", "layout"])
        .output()
        .unwrap();
    assert_eq!(
        repair.status.code(),
        Some(2),
        "the repair reports the same scan failure, not a refusal: {}{}",
        String::from_utf8_lossy(&repair.stdout),
        String::from_utf8_lossy(&repair.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// G2c: a move's re-anchored forward targets, composed with the repair that
// relocates an issue and with the destination that resolves to nothing.
// ---------------------------------------------------------------------------

/// A conformant docs-tree body whose only external reference is `link`.
fn travelling_doc_text(id: &str, title: &str, link: &str) -> String {
    format!(
        "---\nid: {id}\ntype: doc\ntitle: {title}\ncreated: 2026-01-01T00:00:00Z\n\
         updated: 2026-01-01T00:00:00Z\n---\n\n# {title}\n\n## Summary\n\nsummary\n\n\
         ## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\n- {link}\n"
    )
}

#[test]
fn x1_a_rename_after_a_layout_repair_names_the_post_repair_path() {
    // The composed G2b -> G2c row: `doctor fix` lands an issue at the path
    // the doc already names, then the doc's rename re-anchors that
    // destination from its new directory and the destination resolves.
    let dir = temp_dir("g2c-x1");
    init_ok(&dir);
    let create = nask()
        .current_dir(&dir)
        .args(["issue", "create", "--title", "Linked issue"])
        .output()
        .unwrap();
    assert!(
        create.status.success(),
        "issue create: {}",
        String::from_utf8_lossy(&create.stderr)
    );
    let id = String::from_utf8_lossy(&create.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    let canonical = issue_file(&dir, &id);
    let file_name = canonical.file_name().unwrap().to_string_lossy().to_string();
    let loose = dir.join("issues").join(&file_name);
    fs::rename(&canonical, &loose).unwrap();
    assert!(!canonical.is_file(), "the issue starts misplaced");

    // The body names the issue's CANONICAL path: dead before the repair,
    // live after it.
    let note = dir.join("docs/research/cat-src/note.md");
    fs::create_dir_all(note.parent().unwrap()).unwrap();
    fs::write(
        &note,
        travelling_doc_text(
            "NASK-x1doc01",
            "Repair Rename",
            &format!("[Issue](../../../issues/open/{file_name})"),
        ),
    )
    .unwrap();

    let fix = nask()
        .current_dir(&dir)
        .args(["vault", "doctor", "fix"])
        .output()
        .unwrap();
    assert!(
        fix.status.success(),
        "doctor fix: {}{}",
        String::from_utf8_lossy(&fix.stdout),
        String::from_utf8_lossy(&fix.stderr)
    );
    assert!(
        canonical.is_file(),
        "the repair lands the issue at its canonical path"
    );
    assert!(!loose.is_file(), "the repair vacates the loose path");

    let version = cli_doc_version(&dir, "docs/research/cat-src/note.md");
    let rename = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "docs/research/cat-src/note.md",
            "--new-stem",
            "note-two",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();
    assert!(
        rename.status.success(),
        "rename: {}{}",
        String::from_utf8_lossy(&rename.stdout),
        String::from_utf8_lossy(&rename.stderr)
    );
    let landed = docs_file(&dir, "note-two");
    let text = fs::read_to_string(&landed).unwrap();
    let target = format!("issues/open/{file_name}");
    let expected = nask_core::link_form::emit("docs/note-two.md", &target);
    assert!(
        text.contains(&expected),
        "the written destination is the emitted form ({expected}): {text}"
    );
    let vault = nask_core::vault::Vault::discover(&dir).unwrap();
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph
            .resolve_md_uri("docs/note-two.md", &expected)
            .map(str::to_string),
        Some(target),
        "the destination resolves to the post-repair path"
    );
    assert!(
        graph.dangling_links("docs/note-two.md").is_empty(),
        "no destination dangles from the landed document: {:?}",
        graph.dangling_links("docs/note-two.md")
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn c9_a_rename_leaves_a_dead_forward_destination_byte_identical() {
    // A destination that resolved to nothing before the move is left as
    // written: no emission, no abort, no write at that link.
    let dir = temp_dir("g2c-c9-cli");
    init_ok(&dir);
    let note = dir.join("docs/research/cat-src/note.md");
    fs::create_dir_all(note.parent().unwrap()).unwrap();
    fs::write(
        &note,
        travelling_doc_text("NASK-c9doc01", "Dead Link", "[Gone](../../gone.md)"),
    )
    .unwrap();
    let before = fs::read_to_string(&note).unwrap();
    let version = cli_doc_version(&dir, "docs/research/cat-src/note.md");
    let rename = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "rename",
            "docs/research/cat-src/note.md",
            "--new-stem",
            "note-two",
            "--expect-version",
            &version,
        ])
        .output()
        .unwrap();
    assert!(
        rename.status.success(),
        "rename: {}{}",
        String::from_utf8_lossy(&rename.stdout),
        String::from_utf8_lossy(&rename.stderr)
    );
    let after = fs::read_to_string(docs_file(&dir, "note-two")).unwrap();
    assert_eq!(
        after, before,
        "a dead forward destination plans no write: the file is byte-identical"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn c16b_a_category_move_on_a_missing_source_answers_the_typed_not_found() {
    // The CLI pin for the not-found class the post-lock race now answers:
    // a missing source resolves to the doc family's typed not-found, the
    // command keeps its error exit code (2), and nothing is written. The
    // race itself — the source vanishing after resolution — is pinned
    // deterministically by the core lock row; no CLI seam can hold the
    // source key, so this row pins the mapping, not the window.
    let dir = temp_dir("g2c-c16b");
    init_ok(&dir);
    let before = tree_snapshot(&dir);
    let out = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "category",
            "set",
            "docs/missing.md",
            "cat-x",
            "--expect-version",
            "sha256:absent",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "a not-found keeps the CLI's error exit: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("not found: docs/missing.md"),
        "the typed not-found names the source: {stderr}"
    );
    assert!(
        !stderr.contains("parse error") && !stderr.contains("io error"),
        "no raw parse/io detail reaches the user: {stderr}"
    );
    assert_eq!(
        tree_snapshot(&dir),
        before,
        "a missing source writes nothing"
    );
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Declared placement: `doc_types.<name>.dir` at the CLI surface
// ---------------------------------------------------------------------------

#[test]
fn declared_placement_is_visible_and_steers_create() {
    let dir = temp_dir("declared-placement");
    init_ok(&dir);
    // `doc create` prints the created file's absolute path.
    let created_path = |relative: &str| dir.join(relative).display().to_string();

    // The built-in family is the row's default, visible before the key is
    // declared in the file.
    let get = nask()
        .current_dir(&dir)
        .args(["config", "get", "doc_types.doc.dir", "--json"])
        .output()
        .unwrap();
    assert!(
        get.status.success(),
        "config get doc_types.doc.dir: {}",
        String::from_utf8_lossy(&get.stderr)
    );
    let entry: serde_json::Value =
        serde_json::from_slice(&get.stdout).expect("config get --json emits JSON");
    assert_eq!(entry["default"], "knowledge");
    assert!(entry["value"].is_null(), "the key is not declared: {entry}");

    // A register type carries no placement default.
    let register = nask()
        .current_dir(&dir)
        .args(["config", "get", "doc_types.changelog.dir", "--json"])
        .output()
        .unwrap();
    assert!(
        register.status.success(),
        "config get doc_types.changelog.dir: {}",
        String::from_utf8_lossy(&register.stderr)
    );
    let entry: serde_json::Value =
        serde_json::from_slice(&register.stdout).expect("config get --json emits JSON");
    assert!(
        entry["default"].is_null(),
        "a register type has no placement: {entry}"
    );

    // A family type lands in its directory; a register type keeps the
    // docs-root fallback and never creates the retired `docs/community/`.
    let created = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Placement probe",
        ])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "create doc: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    assert_eq!(
        created_line(&created.stdout),
        created_path("docs/knowledge/placement-probe.md")
    );

    let created = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "changelog",
            "--title",
            "Changelog probe",
        ])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "create changelog: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    assert_eq!(
        created_line(&created.stdout),
        created_path("docs/changelog-probe.md")
    );
    assert!(
        !dir.join("docs/community").exists(),
        "the community directory is retired"
    );

    // A declared directory overrides the family for that type alone.
    let config_path = dir.join(".nask/nask.yaml");
    let mut text = fs::read_to_string(&config_path).unwrap();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("doc_types:\n  doc:\n    dir: reference\n");
    fs::write(&config_path, text).unwrap();

    let created = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "doc",
            "--title",
            "Declared probe",
        ])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "create into the declared dir: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    assert_eq!(
        created_line(&created.stdout),
        created_path("docs/reference/declared-probe.md")
    );

    let sibling = nask()
        .current_dir(&dir)
        .args([
            "doc",
            "create",
            "--type",
            "decision-brief",
            "--title",
            "Sibling probe",
        ])
        .output()
        .unwrap();
    assert!(
        sibling.status.success(),
        "create sibling: {}",
        String::from_utf8_lossy(&sibling.stderr)
    );
    assert_eq!(
        created_line(&sibling.stdout),
        created_path("docs/knowledge/sibling-probe.md")
    );
    fs::remove_dir_all(&dir).ok();
}
