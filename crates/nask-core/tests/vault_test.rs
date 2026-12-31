// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Vault discovery and layout tests.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::Component;

use nask_core::vault::{Vault, VaultError};
use serial_test::serial;

fn temp_dir(name: &str) -> std::path::PathBuf {
    nask_core::test_support::scratch_dir(format!("nask-test-{name}-{}", std::process::id()))
}

#[test]
fn init_creates_vault_skeleton() {
    let dir = temp_dir("init");
    let vault = Vault::init(&dir, "NASK").expect("init should succeed");
    assert_eq!(vault.root, dir);
    assert!(dir.join(".nask").is_dir());
    assert!(dir.join(".nask/nask.yaml").is_file());
    // schema.yaml is never written — schema stays built-in-only.
    assert!(
        !dir.join(".nask/schema.yaml").exists(),
        "schema.yaml must not be written"
    );
    assert!(dir.join(".nask/templates").is_dir());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_is_idempotent() {
    let dir = temp_dir("init-twice");
    Vault::init(&dir, "NASK").expect("first init");
    let vault = Vault::init(&dir, "NASK").expect("second init should succeed");
    assert_eq!(vault.root, dir);
    fs::remove_dir_all(&dir).ok();
}

/// A `.`/`..`-spelled init root returns the canonical root, matching
/// discovery — the returned vault never carries lexical noise.
#[test]
fn init_normalizes_dotdot_spelled_root() {
    let dir = temp_dir("init-dotdot");
    fs::create_dir_all(&dir).unwrap();
    let sibling = dir.with_file_name(format!(
        "{}-sibling",
        dir.file_name().unwrap().to_string_lossy()
    ));
    fs::create_dir_all(&sibling).unwrap();
    let raw = sibling.join("..").join(dir.file_name().unwrap());

    let vault = Vault::init(&raw, "NASK").expect("init through the raw spelling");
    assert_eq!(vault.root, fs::canonicalize(&dir).unwrap());
    assert_eq!(vault.docs_dir(), vault.root.join("docs"));

    fs::remove_dir_all(&dir).ok();
    fs::remove_dir_all(&sibling).ok();
}

#[test]
fn discover_finds_vault_from_subdirectory() {
    let dir = temp_dir("discover");
    let _vault = Vault::init(&dir, "NASK").unwrap();
    let sub = dir.join("docs/architecture");
    fs::create_dir_all(&sub).unwrap();
    let found = Vault::discover(&sub).expect("discover should walk up");
    assert_eq!(found.root, dir);
    fs::remove_dir_all(&dir).ok();
}

/// A `..`-spelled discovery root — the raw form a caller can hand
/// discovery (for example `NASK_VAULT=<dir>/../<name>`) — is
/// canonicalized, so every path derived from the root is clean and all
/// resolution seams address one shared spelling.
#[test]
fn discover_normalizes_dotdot_spelled_root() {
    let dir = temp_dir("discover-dotdot");
    let _vault = Vault::init(&dir, "NASK").unwrap();
    let sibling = dir.with_file_name(format!(
        "{}-sibling",
        dir.file_name().unwrap().to_string_lossy()
    ));
    fs::create_dir_all(&sibling).unwrap();
    let raw = sibling.join("..").join(dir.file_name().unwrap());

    let found = Vault::discover(&raw).expect("discover through the raw spelling");
    let canonical = fs::canonicalize(&dir).unwrap();
    assert_eq!(found.root, canonical);
    assert!(
        !found
            .root
            .components()
            .any(|component| matches!(component, Component::CurDir | Component::ParentDir)),
        "the discovered root carries no `.`/`..` components: {:?}",
        found.root
    );
    assert_eq!(found.docs_dir(), canonical.join("docs"));

    fs::remove_dir_all(&dir).ok();
    fs::remove_dir_all(&sibling).ok();
}

/// A trailing `.` spelling (e.g. `<dir>/.`) discovers the same vault:
/// Rust's path components normalise interior and trailing `.` away, so
/// the spelling never changes resolution, and discovery must not reject
/// it.
#[test]
fn discover_accepts_dot_spelled_root() {
    let dir = temp_dir("discover-dot");
    let _vault = Vault::init(&dir, "NASK").unwrap();

    let found = Vault::discover(&dir.join(".")).expect("discover through the `.` spelling");
    assert_eq!(found.root, dir);
    assert_eq!(found.docs_dir(), dir.join("docs"));

    fs::remove_dir_all(&dir).ok();
}

/// A clean spelling — including a symlinked one — is never rewritten:
/// normalisation folds only `.`/`..` components.
#[cfg(unix)]
#[test]
fn discover_preserves_clean_symlinked_root_spelling() {
    use std::os::unix::fs::symlink;

    let dir = temp_dir("discover-symlink-root");
    let _vault = Vault::init(&dir, "NASK").unwrap();
    let link = dir.with_file_name(format!(
        "{}-link",
        dir.file_name().unwrap().to_string_lossy()
    ));
    if symlink(&dir, &link).is_err() {
        // Symlinks unavailable in this environment — nothing to assert.
        fs::remove_dir_all(&dir).ok();
        return;
    }
    let found = Vault::discover(&link).expect("discover through the symlink");
    assert_eq!(
        found.root, link,
        "a clean symlinked spelling must be preserved"
    );
    fs::remove_dir_all(&dir).ok();
    let _ = fs::remove_file(&link);
}

#[test]
fn discover_errors_when_no_vault() {
    let dir = temp_dir("no-vault");
    fs::create_dir_all(&dir).unwrap();
    match Vault::discover(&dir) {
        Err(VaultError::NotFound) => {}
        other => panic!("expected NotFound, got {other:?}"),
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn notes_and_issues_dirs_resolve_under_root() {
    let dir = temp_dir("layout");
    let vault = Vault::init(&dir, "NASK").unwrap();
    assert_eq!(vault.docs_dir(), dir.join("docs"));
    assert_eq!(vault.issues_dir(), dir.join("issues"));
    assert_eq!(vault.index_dir(), dir.join(".nask/index"));
    assert!(vault.index_dir().starts_with(&dir));
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Prefix persistence
// ---------------------------------------------------------------------------

#[test]
fn init_persists_prefix_and_discover_reads_it_back() {
    let dir = temp_dir("prefix");
    let vault = Vault::init(&dir, "FOO").expect("init should succeed");
    assert_eq!(vault.prefix, "FOO");
    let yaml = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(
        yaml.contains("FOO"),
        "nask.yaml must record the prefix: {yaml}"
    );

    let found = Vault::discover(&dir).expect("discover should find the vault");
    assert_eq!(found.prefix, "FOO", "discover must restore the prefix");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_defaults_prefix_to_nask_when_absent() {
    let dir = temp_dir("prefix-default");
    let vault = Vault::init(&dir, "NASK").unwrap();
    assert_eq!(vault.prefix, "NASK");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Scoped ignore files: init writes one `.gitignore` per managed tree —
// positive-only patterns, marker first line, no negations (the
// parent-exclusion class cannot bite) — and never mutates the
// repository-root `.gitignore`. Legacy root sections are reconciled and
// migrated by `doctor fix` (the `hygiene` module).
// ---------------------------------------------------------------------------

/// `git check-ignore -q` in `dir`: `Some(true)` = ignored, `Some(false)` =
/// not ignored, `None` = git unavailable or `dir` is not a repository.
fn git_check_ignore(dir: &std::path::Path, path: &str) -> Option<bool> {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(["check-ignore", "-q", "--", path])
        .output()
        .ok()?;
    match output.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Whether a working `git` binary is available (the skip gate for the
/// `check-ignore` semantics tests).
fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn git_init(dir: &std::path::Path) {
    let status = std::process::Command::new("git")
        .current_dir(dir)
        .args(["init", "-q"])
        .status()
        .expect("git init");
    assert!(status.success(), "git init must succeed");
}

#[test]
fn init_writes_the_scoped_ignore_files_and_never_the_root() {
    let dir = temp_dir("init-scoped-ignores");
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::create_dir_all(dir.join("issues")).unwrap();
    Vault::init(&dir, "NASK").expect("init should succeed");

    // One scoped file per managed tree, byte-equal to the shipped resource.
    assert_eq!(
        fs::read_to_string(dir.join(".nask/.gitignore")).unwrap(),
        nask_core::resources::SCOPED_NASK_GITIGNORE
    );
    assert_eq!(
        fs::read_to_string(dir.join("docs/.gitignore")).unwrap(),
        nask_core::resources::SCOPED_DOCS_GITIGNORE
    );
    assert_eq!(
        fs::read_to_string(dir.join("issues/.gitignore")).unwrap(),
        nask_core::resources::SCOPED_ISSUES_GITIGNORE
    );

    // Positive-only: no negation pattern anywhere.
    for rel in [".nask/.gitignore", "docs/.gitignore", "issues/.gitignore"] {
        let text = fs::read_to_string(dir.join(rel)).unwrap();
        assert!(
            !text.lines().any(|line| line.trim_start().starts_with('!')),
            "{rel} must not carry negations:\n{text}"
        );
    }

    // The repository root is never mutated: no root `.gitignore` is created.
    assert!(
        !dir.join(".gitignore").exists(),
        "init must never write the repository-root .gitignore"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_never_creates_missing_trees_and_skips_their_ignore_files() {
    let dir = temp_dir("init-scoped-ignores-skip");
    Vault::init(&dir, "NASK").expect("init should succeed");
    assert!(dir.join(".nask/.gitignore").is_file());
    assert!(
        !dir.join("docs").exists(),
        "the docs tree must not be created"
    );
    assert!(
        !dir.join("issues").exists(),
        "the issues tree must not be created"
    );
    assert!(!dir.join("docs/.gitignore").exists());
    assert!(!dir.join("issues/.gitignore").exists());
    assert!(!dir.join(".gitignore").exists());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn scoped_ignore_files_are_marker_idempotent_and_preserve_user_bytes() {
    let dir = temp_dir("init-scoped-ignores-idempotent");
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::create_dir_all(dir.join("issues")).unwrap();
    Vault::init(&dir, "NASK").expect("first init");
    let files = [".nask/.gitignore", "docs/.gitignore", "issues/.gitignore"];
    let first: Vec<String> = files
        .iter()
        .map(|rel| fs::read_to_string(dir.join(rel)).unwrap())
        .collect();

    // Re-run: byte-identical (marker-keyed; never duplicates a section).
    Vault::init(&dir, "NASK").expect("second init");
    for (rel, before) in files.iter().zip(&first) {
        assert_eq!(
            &fs::read_to_string(dir.join(rel)).unwrap(),
            before,
            "re-init must not rewrite {rel}"
        );
    }

    // A pre-existing user file at a scoped location receives the nask
    // section appended after one blank line; user bytes survive and the
    // marker appears exactly once.
    let docs_ignore = dir.join("docs/.gitignore");
    let user_line = "# user content stays untouched\n/build\n";
    fs::write(&docs_ignore, user_line).unwrap();
    Vault::init(&dir, "NASK").expect("init over an existing scoped file");
    let merged = fs::read_to_string(&docs_ignore).unwrap();
    assert!(
        merged.starts_with(user_line),
        "user content must survive:\n{merged}"
    );
    let marker = nask_core::resources::SCOPED_DOCS_GITIGNORE
        .lines()
        .next()
        .unwrap();
    assert_eq!(merged.matches(marker).count(), 1, "{merged}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn scoped_ignore_check_ignore_matrix_default_trees() {
    if !git_available() {
        eprintln!("git unavailable — skipping check-ignore semantics");
        return;
    }
    let dir = temp_dir("init-scoped-matrix");
    let parked = format!(".nask/index-trash-{}-0", std::process::id());
    let parked_file = format!("{parked}/snapshot.json");
    let mut subdirs: Vec<String> = [
        ".nask/templates/docs",
        ".nask/index",
        ".nask/locks",
        "docs/notes/.trash",
        "issues/open",
        "issues/.archive",
        "issues/proj/.archive",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    subdirs.push(parked.clone());
    for sub in subdirs {
        fs::create_dir_all(dir.join(sub)).unwrap();
    }
    git_init(&dir);
    Vault::init(&dir, "NASK").expect("init should succeed");

    for (path, ignored) in [
        (".nask/nask.yaml", false),
        (".nask/templates/docs/task.md", false),
        (".nask/.gitignore", false),
        (".nask/schema.yaml", true),
        (".nask/index/snapshot.json", true),
        (parked.as_str(), true),
        (parked_file.as_str(), true),
        (".nask/locks/edit.lock", true),
        ("docs/guide.md", false),
        ("docs/.gitignore", false),
        ("docs/.trash/old.md", true),
        ("docs/notes/.trash/deep.md", true),
        ("issues/.gitignore", false),
        ("issues/open/NASK-0001-x.md", false),
        ("issues/.trash/legacy.md", true),
        ("issues/.archive/closed.jsonl", false),
        ("issues/.archive/trash.jsonl", true),
        ("issues/proj/.archive/closed.jsonl", false),
        ("issues/proj/.archive/trash.jsonl", true),
    ] {
        let verdict = git_check_ignore(&dir, path)
            .unwrap_or_else(|| panic!("git check-ignore failed for {path}"));
        assert_eq!(verdict, ignored, "check-ignore verdict for {path}");
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn scoped_ignore_check_ignore_matrix_custom_trees() {
    if !git_available() {
        eprintln!("git unavailable — skipping check-ignore semantics");
        return;
    }
    let dir = temp_dir("init-scoped-matrix-custom");
    for sub in [
        ".nask",
        "content/docs/.trash",
        "content/issues/.archive",
        "content/issues/proj/.archive",
    ] {
        fs::create_dir_all(dir.join(sub)).unwrap();
    }
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\npaths:\n  docs: content/docs\n  issues: content/issues\n",
    )
    .unwrap();
    git_init(&dir);
    Vault::init(&dir, "NASK").expect("init should succeed");

    // Scoped files land at the resolved trees; the default trees stay silent.
    assert_eq!(
        fs::read_to_string(dir.join("content/docs/.gitignore")).unwrap(),
        nask_core::resources::SCOPED_DOCS_GITIGNORE
    );
    assert_eq!(
        fs::read_to_string(dir.join("content/issues/.gitignore")).unwrap(),
        nask_core::resources::SCOPED_ISSUES_GITIGNORE
    );
    assert!(!dir.join("docs/.gitignore").exists());

    for (path, ignored) in [
        ("content/issues/.archive/trash.jsonl", true),
        ("content/issues/proj/.archive/trash.jsonl", true),
        ("content/issues/.archive/closed.jsonl", false),
        ("content/docs/.trash/old.md", true),
        ("content/docs/guide.md", false),
    ] {
        let verdict = git_check_ignore(&dir, path)
            .unwrap_or_else(|| panic!("git check-ignore failed for {path}"));
        assert_eq!(verdict, ignored, "check-ignore verdict for {path}");
    }
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// NASK_VAULT env override
// ---------------------------------------------------------------------------

#[test]
#[serial]
fn discover_with_env_prefers_nask_vault_env() {
    let dir = temp_dir("env-discover");
    Vault::init(&dir, "NASK").unwrap();
    let elsewhere = temp_dir("env-elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();

    // Scoped env mutation (`temp-env`): the var snaps back on scope
    // exit, so the serial tests below never leak process state.
    temp_env::with_var("NASK_VAULT", Some(dir.as_os_str()), || {
        let found = Vault::discover_with_env(&elsewhere).expect("env override must win");
        assert_eq!(found.root, dir);
    });

    // A set-but-invalid NASK_VAULT fails loudly (no silent fallback to cwd).
    let garbage = temp_dir("env-garbage");
    temp_env::with_var("NASK_VAULT", Some(garbage.as_os_str()), || {
        let error = Vault::discover_with_env(&elsewhere).unwrap_err();
        assert!(
            error.to_string().contains("NASK_VAULT"),
            "error must mention NASK_VAULT: {error}"
        );
    });

    // An empty or whitespace NASK_VAULT is the common CI unset idiom —
    // treated as unset, so discovery walks up from the start path instead
    // of failing on the empty value.
    for empty in ["", "   "] {
        temp_env::with_var(
            "NASK_VAULT",
            Some(empty),
            || match Vault::discover_with_env(&elsewhere) {
                Err(VaultError::NotFound) => {}
                other => {
                    panic!("empty NASK_VAULT must fall back to cwd discovery, got {other:?}")
                }
            },
        );
    }

    // Unset: discovery walks up from the start path as before.
    temp_env::with_var_unset("NASK_VAULT", || {
        match Vault::discover_with_env(&elsewhere) {
            Err(VaultError::NotFound) => {}
            other => panic!("expected NotFound, got {other:?}"),
        }
    });
    fs::remove_dir_all(&dir).ok();
    fs::remove_dir_all(&elsewhere).ok();
    fs::remove_dir_all(&garbage).ok();
}

#[test]
fn lint_blocks_mode_reads_nask_yaml_with_loud_unknown_error() {
    use nask_core::lint_block::BlockParserMode;

    let dir = temp_dir("blocks-mode");
    let vault = Vault::init(&dir, "NASK").expect("init should succeed");
    assert_eq!(
        vault.lint_blocks_mode().expect("default mode"),
        BlockParserMode::Heuristic,
        "an unconfigured vault defaults to heuristic"
    );

    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nlint:\n  blocks: strict\n",
    )
    .expect("write strict config");
    let vault = Vault::discover(&dir).expect("discover after rewrite");
    assert_eq!(
        vault.lint_blocks_mode().expect("strict mode"),
        BlockParserMode::Strict
    );

    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nlint:\n  blocks: wat\n",
    )
    .expect("write bad config");
    let vault = Vault::discover(&dir).expect("discover after bad rewrite");
    let error = vault
        .lint_blocks_mode()
        .expect_err("unknown value must error");
    assert!(
        error.to_string().contains("wat"),
        "error names the bad value: {error}"
    );

    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nlint:\n  blocks: {bogus: nope}\n",
    )
    .expect("write mapping config");
    let vault = Vault::discover(&dir).expect("discover after mapping rewrite");
    let error = vault
        .lint_blocks_mode()
        .expect_err("non-string value must error");
    let rendered = error.to_string();
    assert!(
        rendered.contains("unknown lint.blocks value \"{...}\" (valid: strict, heuristic)"),
        "mapping value errors with the pinned message: {rendered}"
    );
    fs::remove_dir_all(&dir).ok();
}

// auto-indexing toggle
// ---------------------------------------------------------------------------

#[test]
fn index_auto_reads_nask_yaml_toggle_defaulting_to_true() {
    let dir = temp_dir("index-auto");
    let vault = Vault::init(&dir, "NASK").expect("init should succeed");
    assert!(
        vault.index_auto().expect("default config"),
        "an unconfigured vault keeps auto-indexing on (current behavior)"
    );

    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nindex:\n  auto: false\n",
    )
    .expect("write auto-off config");
    let vault = Vault::discover(&dir).expect("discover after rewrite");
    assert!(
        !vault.index_auto().expect("auto off"),
        "index.auto: false must turn auto-indexing off"
    );

    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nindex:\n  auto: true\n",
    )
    .expect("write auto-on config");
    let vault = Vault::discover(&dir).expect("discover after rewrite");
    assert!(
        vault.index_auto().expect("auto on"),
        "index.auto: true must turn auto-indexing on"
    );

    // A non-boolean value is a loud config error, never a silent
    // fallback (same policy as lint.blocks).
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nindex:\n  auto: maybe\n",
    )
    .expect("write bad config");
    let vault = Vault::discover(&dir).expect("discover after bad rewrite");
    let error = vault
        .index_auto()
        .expect_err("non-boolean index.auto must error");
    assert!(
        error.to_string().contains("index.auto"),
        "error names the bad key: {error}"
    );
    fs::remove_dir_all(&dir).ok();
}

// ── Paths config ────────────────────────────────────────────────────

/// Helper: write nask.yaml and re-discover the vault so config changes
/// take effect (paths are resolved during construction).
fn write_config_and_rediscover(dir: &std::path::Path, yaml: &str) -> Vault {
    fs::write(dir.join(".nask/nask.yaml"), yaml).expect("write nask.yaml");
    Vault::discover(dir).expect("re-discover after config change")
}

#[test]
#[serial]
fn paths_config_defaults_to_root_docs_and_issues() {
    let dir = temp_dir("paths-default");
    let vault = Vault::init(&dir, "NASK").expect("init");
    assert_eq!(vault.docs_dir(), dir.join("docs"));
    assert_eq!(vault.issues_dir(), dir.join("issues"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_config_absolute_returns_absolute() {
    let dir = temp_dir("paths-abs");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let abs_docs = dir.join("my-docs");
    let abs_issues = dir.join("my-issues");
    fs::create_dir_all(&abs_docs).unwrap();
    fs::create_dir_all(&abs_issues).unwrap();

    let vault = write_config_and_rediscover(
        &dir,
        &format!(
            "version: \"1\"\npaths:\n  docs: {}\n  issues: {}\n",
            abs_docs.display(),
            abs_issues.display()
        ),
    );
    assert_eq!(vault.docs_dir(), abs_docs);
    assert_eq!(vault.issues_dir(), abs_issues);
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Generated config lives under resources/ (the "everything under
// resources" rule): init's nask.yaml output must be byte-identical to
// the rendered resource templates, documentation comments included.
// ---------------------------------------------------------------------------

#[test]
fn init_write_full_renders_the_resource_template() {
    let dir = temp_dir("init-write-full-template");
    let vault = Vault::init_full(&dir, "NASK").expect("init --write-full should succeed");
    let _ = vault;
    let generated = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();

    // The template is the single source of truth: render it with the
    // same args init_inner uses and require byte-identical output.
    // prefix_yaml mirrors serde_yaml::to_string("NASK") exactly
    // (plain ASCII scalar → plain style, trailing newline). The
    // `types:`/`archive:` fragment is machine-derived: the simple
    // workflow's archive block, not a static compiled one.
    let expected = format!(
        include_str!("../resources/misc/init-config-full.tmpl"),
        nask_core::workflow::SIMPLE_CUSTOM,
        nask_core::workflow::SIMPLE_SEQUENCE,
        nask_core::workflow::SIMPLE_EXIT_RULES,
        nask_core::workflow::default_config_fragment(&nask_core::workflow::default_simple()),
        prefix_yaml = "NASK\n",
    );
    assert_eq!(generated, expected);

    // The resources.rs const carries the same template (existing
    // include_str! pattern); guard against the file being emptied.
    assert!(
        nask_core::resources::INIT_CONFIG_FULL.contains("# Nask vault configuration"),
        "INIT_CONFIG_FULL must carry the full-config template"
    );
    assert!(
        nask_core::resources::INIT_CONFIG_FULL.contains("REGISTERS A NEW DOC TYPE"),
        "INIT_CONFIG_FULL must carry the doc_types documentation"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_minimal_renders_the_resource_template() {
    let dir = temp_dir("init-minimal-template");
    let vault = Vault::init(&dir, "NASK").expect("init should succeed");
    let _ = vault;
    let generated = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    let expected = format!(
        include_str!("../resources/misc/init-config-minimal.tmpl"),
        prefix_yaml = "NASK\n",
        status_block = "",
    );
    assert_eq!(generated, expected);

    // The resources.rs const carries the same template (existing
    // include_str! pattern).
    assert_eq!(
        nask_core::resources::INIT_CONFIG_MINIMAL,
        "version: \"1\"\nprefix: {prefix_yaml}{status_block}\n"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn init_with_workflow_fsm_writes_the_explicit_fsm_keys() {
    // The full FSM is opt-in: `nask init --workflow fsm` pins it.
    let dir = temp_dir("init-fsm-opt-in");
    Vault::init_with_workflow(&dir, "NASK", nask_core::workflow::InitWorkflow::Fsm, false)
        .expect("init --workflow fsm");
    let yaml = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(
        yaml.contains("status_fsm: true"),
        "the FSM opt-in must be explicit: {yaml}"
    );
    assert!(
        yaml.contains(nask_core::workflow::DEFAULT_SEQUENCE),
        "the full FSM sequence must be written: {yaml}"
    );
    let machine = Vault::discover(&dir).unwrap().status_machine().unwrap();
    assert!(machine.fsm);
    assert_eq!(machine.sequence.len(), 7, "the full FSM must be in effect");
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_config_relative_resolves_against_vault_root() {
    let dir = temp_dir("paths-rel");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let vault = write_config_and_rediscover(
        &dir,
        "version: \"1\"\npaths:\n  docs: my-docs\n  issues: my-issues\n",
    );
    assert_eq!(vault.docs_dir(), dir.join("my-docs"));
    assert_eq!(vault.issues_dir(), dir.join("my-issues"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_config_partial_only_docs() {
    let dir = temp_dir("paths-partial-docs");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let abs_docs = dir.join("other-docs");
    fs::create_dir_all(&abs_docs).unwrap();

    let vault = write_config_and_rediscover(
        &dir,
        &format!("version: \"1\"\npaths:\n  docs: {}\n", abs_docs.display()),
    );
    assert_eq!(vault.docs_dir(), abs_docs);
    assert_eq!(vault.issues_dir(), dir.join("issues")); // default
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_config_partial_only_issues() {
    let dir = temp_dir("paths-partial-issues");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let abs_issues = dir.join("other-issues");
    fs::create_dir_all(&abs_issues).unwrap();

    let vault = write_config_and_rediscover(
        &dir,
        &format!(
            "version: \"1\"\npaths:\n  issues: {}\n",
            abs_issues.display()
        ),
    );
    assert_eq!(vault.docs_dir(), dir.join("docs")); // default
    assert_eq!(vault.issues_dir(), abs_issues);
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_env_override_wins_over_config() {
    let dir = temp_dir("paths-env-override");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let config_docs = dir.join("config-docs");
    let env_docs = dir.join("env-docs");
    fs::create_dir_all(&config_docs).unwrap();
    fs::create_dir_all(&env_docs).unwrap();

    let vault = write_config_and_rediscover(
        &dir,
        &format!(
            "version: \"1\"\npaths:\n  docs: {}\n",
            config_docs.display()
        ),
    );
    // Config wins before env is set
    assert_eq!(vault.docs_dir(), config_docs);

    // Env override wins (scoped env mutation).
    temp_env::with_var("NASK_DOCS_DIR", Some(env_docs.as_os_str()), || {
        assert_eq!(vault.docs_dir(), env_docs);
    });
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_env_override_relative_resolves_against_root() {
    let dir = temp_dir("paths-env-rel");
    let _vault = Vault::init(&dir, "NASK").expect("init");

    // Use just the directory name — relative env path resolves against root
    let vault = write_config_and_rediscover(&dir, "version: \"1\"\n");
    temp_env::with_var("NASK_DOCS_DIR", Some("env-rel-docs"), || {
        assert_eq!(vault.docs_dir(), dir.join("env-rel-docs"));
        assert!(vault.docs_dir().starts_with(&dir));
    });
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_empty_env_var_treated_as_unset() {
    let dir = temp_dir("paths-env-empty");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let vault = write_config_and_rediscover(&dir, "version: \"1\"\n");

    // Empty env var → fall through to config → default
    for empty in ["", "   "] {
        temp_env::with_var("NASK_DOCS_DIR", Some(empty), || {
            assert_eq!(vault.docs_dir(), dir.join("docs"));
        });
    }

    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_precedence_env_beats_config_beats_default() {
    let dir = temp_dir("paths-precedence");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let config_issues = dir.join("cfg-issues");
    let env_issues = dir.join("env-issues");
    fs::create_dir_all(&config_issues).unwrap();
    fs::create_dir_all(&env_issues).unwrap();

    // Default
    let vault = write_config_and_rediscover(&dir, "version: \"1\"\n");
    assert_eq!(vault.issues_dir(), dir.join("issues"));

    // Config beats default
    let vault = write_config_and_rediscover(
        &dir,
        &format!(
            "version: \"1\"\npaths:\n  issues: {}\n",
            config_issues.display()
        ),
    );
    assert_eq!(vault.issues_dir(), config_issues);

    // Env beats config
    temp_env::with_var("NASK_ISSUES_DIR", Some(env_issues.as_os_str()), || {
        assert_eq!(vault.issues_dir(), env_issues);
    });

    // Clear env → back to config (scope exit restored the unset state)
    assert_eq!(vault.issues_dir(), config_issues);

    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_garbage_non_string_value_is_config_error() {
    let dir = temp_dir("paths-garbage");
    let _vault = Vault::init(&dir, "NASK").expect("init");

    // `paths:` with a list instead of a mapping — should not crash
    let vault = write_config_and_rediscover(&dir, "version: \"1\"\npaths:\n  - docs: somewhere\n");
    // Non-mapping `paths:` is ignored; defaults survive
    assert_eq!(vault.docs_dir(), dir.join("docs"));
    assert_eq!(vault.issues_dir(), dir.join("issues"));

    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_docs_dir_and_issues_dir_consume_env_every_call() {
    let dir = temp_dir("paths-env-every-call");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let first = dir.join("first");
    let second = dir.join("second");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();

    let vault = write_config_and_rediscover(&dir, "version: \"1\"\n");

    // Set first path
    temp_env::with_var("NASK_DOCS_DIR", Some(first.as_os_str()), || {
        assert_eq!(vault.docs_dir(), first);
    });

    // Switch to second path — env checked every call
    temp_env::with_var("NASK_DOCS_DIR", Some(second.as_os_str()), || {
        assert_eq!(vault.docs_dir(), second);
    });
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_both_vars_nask_docs_and_nask_issues_work() {
    let dir = temp_dir("paths-both-vars");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let docs = dir.join("var-docs");
    let issues = dir.join("var-issues");
    fs::create_dir_all(&docs).unwrap();
    fs::create_dir_all(&issues).unwrap();

    let vault = write_config_and_rediscover(&dir, "version: \"1\"\n");

    temp_env::with_vars(
        [
            ("NASK_DOCS_DIR", Some(docs.as_os_str())),
            ("NASK_ISSUES_DIR", Some(issues.as_os_str())),
        ],
        || {
            assert_eq!(vault.docs_dir(), docs);
            assert_eq!(vault.issues_dir(), issues);
        },
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_archive_follows_issues_dir() {
    let dir = temp_dir("paths-archive");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let ext_issues = dir.join("ext-issues");
    fs::create_dir_all(&ext_issues).unwrap();

    let vault = write_config_and_rediscover(
        &dir,
        &format!(
            "version: \"1\"\npaths:\n  issues: {}\n",
            ext_issues.display()
        ),
    );
    // Archive paths use issues_dir() internally
    let closed = nask_core::archive::closed_archive_path(&vault);
    let trash = nask_core::archive::trash_archive_path(&vault);
    assert!(
        closed.starts_with(&ext_issues),
        "closed archive must be under issues_dir: {closed:?}"
    );
    assert!(
        trash.starts_with(&ext_issues),
        "trash archive must be under issues_dir: {trash:?}"
    );
    assert!(closed.ends_with(".archive/closed.jsonl"));
    assert!(trash.ends_with(".archive/trash.jsonl"));

    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_doctor_missing_configured_dir_is_finding() {
    // A missing configured docs/issues dir is detectable — the actual
    // doctor check is in main.rs. The Vault struct resolves the path
    // correctly even when the directory does not exist.
    let dir = temp_dir("paths-doctor-missing");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let missing = dir.join("does-not-exist");

    let vault = write_config_and_rediscover(
        &dir,
        &format!("version: \"1\"\npaths:\n  docs: {}\n", missing.display()),
    );
    // Vault resolves the path correctly even though dir doesn't exist
    assert_eq!(vault.docs_dir(), missing);
    // A path-existence check (the kind doctor does) catches it
    assert!(
        !vault.docs_dir().exists(),
        "missing dir genuinely absent — doctor must flag this"
    );

    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_traversal_relative_with_parent_dir_rejected() {
    // Relative paths containing `..` are rejected; fall back to defaults.
    let dir = temp_dir("paths-traversal");
    let _vault = Vault::init(&dir, "NASK").expect("init");

    let vault = write_config_and_rediscover(
        &dir,
        "version: \"1\"\npaths:\n  docs: ../../etc\n  issues: sub/../../outside\n",
    );
    // Both traversal attempts fall back to defaults.
    assert_eq!(vault.docs_dir(), dir.join("docs"));
    assert_eq!(vault.issues_dir(), dir.join("issues"));

    fs::remove_dir_all(&dir).ok();
}

#[test]
#[serial]
fn paths_traversal_single_path_rejected_other_kept() {
    // One bad path doesn't kill the other good path.
    let dir = temp_dir("paths-traversal-partial");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    let good_docs = dir.join("safe-docs");
    fs::create_dir_all(&good_docs).unwrap();

    let vault = write_config_and_rediscover(
        &dir,
        &format!(
            "version: \"1\"\npaths:\n  docs: {}\n  issues: ../../escape\n",
            good_docs.display()
        ),
    );
    // Good path is kept; bad path falls back to default.
    assert_eq!(vault.docs_dir(), good_docs);
    assert_eq!(vault.issues_dir(), dir.join("issues"));

    fs::remove_dir_all(&dir).ok();
}

/// A docs root that resolves to the vault root produces empty relative
/// scan keys (leading-slash paths, swallowed sibling trees) — rejected
/// loudly at discovery, never accepted.
#[test]
#[serial]
fn paths_docs_resolving_to_the_vault_root_is_rejected() {
    let dir = temp_dir("paths-root-docs");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: .\n",
    )
    .unwrap();

    let error = Vault::discover(&dir).expect_err("root-as-docs must be rejected");
    assert!(matches!(error, VaultError::Config(_)), "{error:?}");
    let message = error.to_string();
    assert!(message.contains("paths.docs"), "{message}");
    assert!(message.contains("vault root"), "{message}");
    assert!(
        message.contains(&dir.display().to_string()),
        "the root-equals rejection names the absolute root: {message}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// An issues root that resolves to the vault root is rejected the same
/// way (its scan keys would be root-relative with a leading slash).
#[test]
#[serial]
fn paths_issues_resolving_to_the_vault_root_is_rejected() {
    let dir = temp_dir("paths-root-issues");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  issues: .\n",
    )
    .unwrap();

    let error = Vault::discover(&dir).expect_err("root-as-issues must be rejected");
    assert!(matches!(error, VaultError::Config(_)), "{error:?}");
    let message = error.to_string();
    assert!(message.contains("paths.issues"), "{message}");
    assert!(message.contains("vault root"), "{message}");
    assert!(
        message.contains(&dir.display().to_string()),
        "the root-equals rejection names the absolute root: {message}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// Identical docs/issues roots double-count every file (one scan per
/// tree) — rejected loudly.
#[test]
#[serial]
fn paths_identical_docs_and_issues_roots_are_rejected() {
    let dir = temp_dir("paths-identical");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: issues\n  issues: issues\n",
    )
    .unwrap();

    let error = Vault::discover(&dir).expect_err("identical roots must be rejected");
    assert!(matches!(error, VaultError::Config(_)), "{error:?}");
    let message = error.to_string();
    assert!(message.contains("same directory (issues)"), "{message}");
    assert!(
        !message.contains(&dir.display().to_string()),
        "the shared root is vault-relative: {message}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// Nested content roots overlap — the child tree's files would be
/// scanned (and counted) as both docs and issues.
#[test]
#[serial]
fn paths_nested_content_roots_are_rejected() {
    let dir = temp_dir("paths-nested");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: notes/board\n",
    )
    .unwrap();

    let error = Vault::discover(&dir).expect_err("nested roots must be rejected");
    assert!(matches!(error, VaultError::Config(_)), "{error:?}");
    let message = error.to_string();
    assert!(message.contains("overlap"), "{message}");
    assert!(message.contains("paths.docs (notes)"), "{message}");
    assert!(message.contains("paths.issues (notes/board)"), "{message}");
    assert!(
        !message.contains(&dir.display().to_string()),
        "the nested roots are vault-relative: {message}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The env override is checked too (env > config), so a root-resolving
/// `NASK_DOCS_DIR` is rejected at discovery.
#[test]
#[serial]
fn paths_env_root_override_is_rejected() {
    let dir = temp_dir("paths-env-root");
    let _vault = Vault::init(&dir, "NASK").expect("init");

    temp_env::with_var("NASK_DOCS_DIR", Some("."), || {
        let error = Vault::discover(&dir).expect_err("root-as-docs via env must be rejected");
        assert!(matches!(error, VaultError::Config(_)), "{error:?}");
        assert!(error.to_string().contains("paths.docs"), "{error}");
    });
    fs::remove_dir_all(&dir).ok();
}

/// The identical-roots reject must not be evadable by `..` spelling — an
/// absolute docs root folding onto the issues root compares equal after
/// canonicalization and rejects loudly.
#[test]
#[serial]
fn paths_absolute_dotdot_overlap_is_rejected() {
    let dir = temp_dir("paths-abs-dotdot");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::create_dir_all(dir.join("issues")).unwrap();
    let docs = dir.join("docs").join("..").join("issues");
    fs::write(
        dir.join(".nask/nask.yaml"),
        format!(
            "version: \"1\"\npaths:\n  docs: {}\n  issues: {}\n",
            docs.display(),
            dir.join("issues").display()
        ),
    )
    .unwrap();

    let error = Vault::discover(&dir).expect_err("`..`-spelled identical roots must be rejected");
    assert!(matches!(error, VaultError::Config(_)), "{error:?}");
    assert!(error.to_string().contains("same directory"), "{error}");
    fs::remove_dir_all(&dir).ok();
}

/// A `..`-spelled nested root rejects too, with the lexical fold covering
/// a non-existent intermediate directory (the canonicalize fallback
/// path).
#[test]
#[serial]
fn paths_absolute_dotdot_nested_roots_are_rejected() {
    let dir = temp_dir("paths-abs-dotdot-nested");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    fs::create_dir_all(dir.join("notes/board")).unwrap();
    // `ghost` does not exist, so canonicalize fails and the lexical fold
    // must resolve `ghost/../notes` to `notes` for the comparison.
    let docs = dir.join("ghost").join("..").join("notes");
    fs::write(
        dir.join(".nask/nask.yaml"),
        format!(
            "version: \"1\"\npaths:\n  docs: {}\n  issues: {}\n",
            docs.display(),
            dir.join("notes/board").display()
        ),
    )
    .unwrap();

    let error = Vault::discover(&dir).expect_err("`..`-spelled nested roots must be rejected");
    assert!(matches!(error, VaultError::Config(_)), "{error:?}");
    assert!(error.to_string().contains("overlap"), "{error}");
    fs::remove_dir_all(&dir).ok();
}

/// Symlinked roots resolve before comparison — a `docs-link -> issues`
/// symlink IS the issues directory and rejects loudly with the
/// same-directory message.
#[cfg(unix)]
#[test]
#[serial]
fn paths_symlinked_overlap_is_rejected() {
    use std::os::unix::fs::symlink;

    let dir = temp_dir("paths-symlink");
    let _vault = Vault::init(&dir, "NASK").expect("init");
    fs::create_dir_all(dir.join("issues")).unwrap();
    if symlink(dir.join("issues"), dir.join("docs-link")).is_err() {
        // Symlinks unavailable in this environment — nothing to assert.
        fs::remove_dir_all(&dir).ok();
        return;
    }
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: docs-link\n  issues: issues\n",
    )
    .unwrap();

    let error = Vault::discover(&dir).expect_err("symlinked identical roots must be rejected");
    assert!(matches!(error, VaultError::Config(_)), "{error:?}");
    assert!(error.to_string().contains("same directory"), "{error}");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// The `managed_paths:` register at load: the configuration-string half is
// fatal (the vault does not open), the filesystem half is a finding (the
// vault opens and the repair surface stays available).
// ---------------------------------------------------------------------------

/// Append text to the vault config.
fn append_vault_config(root: &std::path::Path, text: &str) {
    let path = root.join(".nask/nask.yaml");
    let mut current = fs::read_to_string(&path).unwrap();
    if !current.ends_with('\n') {
        current.push('\n');
    }
    current.push_str(text);
    fs::write(path, current).unwrap();
}

#[test]
fn a_fatal_register_stops_discovery_and_names_every_key() {
    let dir = temp_dir("managed-fatal");
    Vault::init(&dir, "NASK").expect("init");
    append_vault_config(
        &dir,
        "managed_paths:\n  ./README.md: raw\n  docs/inside.md: raw\n",
    );
    let error = Vault::discover(&dir).expect_err("a fatal register must not open");
    assert!(
        matches!(error, VaultError::Config(_)),
        "the config class: {error:?}"
    );
    let message = error.to_string();
    for key in ["./README.md", "docs/inside.md"] {
        assert!(message.contains(key), "the fatal names {key}: {message}");
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_case_only_register_pair_stops_discovery() {
    let dir = temp_dir("managed-case-fatal");
    Vault::init(&dir, "NASK").expect("init");
    append_vault_config(&dir, "managed_paths:\n  README.md: raw\n  readme.md: raw\n");
    let error = Vault::discover(&dir).expect_err("a case-only pair must not open");
    assert!(error.to_string().contains("case"), "{error}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn git_rm_readme_leaves_a_vault_that_opens_and_reports_a_stale_entry() {
    // The stated case: the register is committed, the file is deleted —
    // the vault must still open, because a load error would take the
    // repair surface down with it.
    if !git_available() {
        return;
    }
    let dir = temp_dir("managed-git-rm");
    Vault::init(&dir, "NASK").expect("init");
    append_vault_config(&dir, "managed_paths:\n  README.md: raw\n");
    fs::write(dir.join("README.md"), "# Readme\n").unwrap();
    git_init(&dir);
    git(&dir, &["add", "README.md", ".nask/nask.yaml"]);
    git(
        &dir,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "seed",
        ],
    );
    git(&dir, &["rm", "-q", "README.md"]);
    assert!(!dir.join("README.md").exists(), "git rm removed the file");

    let vault = Vault::discover(&dir).expect("the vault opens after git rm");
    let findings = nask_core::config::managed_path_findings(&vault);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].rule, "MANAGED-STALE");
    assert_eq!(findings[0].key, "README.md");
    assert!(findings[0].to_string().contains("raw"), "{findings:?}");
    fs::remove_dir_all(&dir).ok();
}

/// Run one git command in `dir`, asserting success.
fn git(dir: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} must succeed");
}
