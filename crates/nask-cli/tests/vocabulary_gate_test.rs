// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! User-facing vocabulary gate: CLI surfaces.
//!
//! Three layers over one shared pattern list
//! ([`nask_api::vocabulary::VOCABULARY_CLASSES`], mirrored by the shell
//! gate `scripts/help-text-hygiene.sh`):
//!
//! - **Coverage**: every file in the repo that derives a clap parser
//!   type must appear in the shell gate's scan targets. A new clap source
//!   can never be added unscanned — the class of gap that let
//!   `element_ops.rs` carry a decision reference.
//! - **Rendered goldens**: the frozen help goldens
//!   (`tests/help_snapshots/*.txt`) are the CLI's rendered text. They are
//!   scanned line-by-line, so a leak is caught even if its source slips
//!   past the comment scan.
//! - **README**: the shipped README is user-facing. Clean
//!   today; the guard is for regressions.
//!
//! The golden compose header (the `# ...` metadata lines the test itself
//! writes) is NOT rendered help and is exempt — the scan skips lines
//! starting with `#` in the golden files only.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::path::{Path, PathBuf};

use nask_api::vocabulary::{VOCABULARY_CLASSES, scan_text};

/// The repository root, from the crate manifest.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Recursively collect `.rs` files under `dir`, excluding build output.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("walk dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "target" | ".git" | "node_modules") {
                continue;
            }
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// True when the file declares a clap-derived type (`#[derive(... Args /
/// Subcommand / Parser / ValueEnum ...)]` or a `clap::` path marker), i.e.
/// its `///` doc comments can reach rendered help.
fn declares_clap_type(text: &str) -> bool {
    let markers = [
        "clap::Args",
        "clap::Subcommand",
        "clap::Parser",
        "clap::ValueEnum",
        "derive(Parser)",
        "derive(Subcommand)",
        "clap::Parser,",
    ];
    if markers.iter().any(|marker| text.contains(marker)) {
        return true;
    }
    // The derive-macro form: `#[derive(..., Args)]` / `Subcommand` /
    // `Parser` / `ValueEnum` inside a derive list.
    text.lines().any(|line| {
        let trimmed = line.trim();
        if !trimmed.starts_with("#[derive(") {
            return false;
        }
        ["Args", "Subcommand", "Parser", "ValueEnum"]
            .iter()
            .any(|name| {
                trimmed.contains(&format!(", {name})"))
                    || trimmed.contains(&format!("({name},"))
                    || trimmed.contains(&format!(", {name},"))
                    || trimmed == format!("#[derive({name})]").as_str()
            })
    })
}

/// The scan targets the shell gate declares (parsed from
/// `scripts/help-text-hygiene.sh`'s `DEFAULT_TARGETS` array).
fn shell_gate_targets(root: &Path) -> Vec<String> {
    let script = std::fs::read_to_string(root.join("scripts/help-text-hygiene.sh"))
        .expect("the shell gate must exist");
    let mut in_array = false;
    let mut targets = Vec::new();
    for line in script.lines() {
        if line.starts_with("DEFAULT_TARGETS=(") {
            in_array = true;
            continue;
        }
        if in_array {
            if line.trim() == ")" {
                break;
            }
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                targets.push(trimmed.to_string());
            }
        }
    }
    targets
}

/// The shell gate's scan targets cover EVERY clap-derive source in
/// the repository. A new source file must be added to
/// `scripts/help-text-hygiene.sh` — the test fails until it is.
///
/// Scope: `crates/*/src/**`. A clap-derived type declared in a test file
/// is test scaffolding — nothing in it renders as user-facing help (the
/// goldens freeze what the CLI renders, and the golden scan covers those).
#[test]
fn the_shell_gate_scans_every_clap_derive_source() {
    let root = repo_root();
    let mut files = Vec::new();
    for crate_dir in std::fs::read_dir(root.join("crates")).expect("crates dir") {
        let src = crate_dir.expect("crate entry").path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    let clap_sources: Vec<String> = files
        .iter()
        .filter(|path| std::fs::read_to_string(path).is_ok_and(|text| declares_clap_type(&text)))
        .map(|path| {
            path.strip_prefix(&root)
                .expect("path under root")
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert!(
        !clap_sources.is_empty(),
        "the coverage test found no clap sources — the detector is broken"
    );
    let targets = shell_gate_targets(&root);
    let mut missing: Vec<&String> = clap_sources
        .iter()
        .filter(|source| !targets.contains(source))
        .collect();
    missing.sort();
    assert!(
        missing.is_empty(),
        "clap-derive sources missing from the shell gate's DEFAULT_TARGETS \
         (scripts/help-text-hygiene.sh): {missing:?}\n\
         A clap source's `///` docs render as user-facing help; add the file \
         to the array so its rendered text is scanned."
    );
}

/// The rendered golden set: every `tests/help_snapshots/*.txt`.
fn golden_files(root: &Path) -> Vec<PathBuf> {
    let dir = root.join("crates/nask-cli/tests/help_snapshots");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("help_snapshots dir")
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "txt"))
        .collect();
    files.sort();
    files
}

/// The frozen CLI help goldens carry zero banned vocabulary.
#[test]
fn frozen_cli_help_goldens_carry_no_process_vocabulary() {
    let root = repo_root();
    let files = golden_files(&root);
    assert!(
        files.len() >= 5,
        "expected the frozen golden set, found {}",
        files.len()
    );
    let mut findings = Vec::new();
    for path in &files {
        let text = std::fs::read_to_string(path).expect("golden readable");
        let name = path
            .strip_prefix(&root)
            .expect("path under root")
            .to_string_lossy()
            .to_string();
        // The compose header (`# ...`) is test metadata written by
        // cli_help_snapshot.rs — not rendered help. Rendered help lines
        // never start with `#`.
        let rendered: String = text
            .lines()
            .filter(|line| !line.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        findings.extend(scan_text(&name, &rendered));
    }
    assert!(
        findings.is_empty(),
        "frozen CLI help goldens carry user-facing process vocabulary:\n{}",
        findings
            .iter()
            .map(nask_api::vocabulary::VocabularyFinding::render)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Negative control: the scan must fail on a leaking golden line — a
/// guard that cannot fail is not a guard.
#[test]
fn the_golden_scan_fails_on_the_pre_fix_shape() {
    let injected = "          ADR-0015 B1: absence proceeds through the internal in-call \
                     CAS read-modify-write; a\n";
    let findings = scan_text("help_snapshots/link_family_grammar.txt", injected);
    assert!(
        findings
            .iter()
            .any(|finding| finding.class == "adr-ref" && finding.line == 1),
        "the scan must catch the pre-fix golden line: {findings:?}"
    );
    assert!(
        findings
            .iter()
            .any(|finding| finding.class == "internal-contract"),
        "the scan must classify the in-call-CAS jargon: {findings:?}"
    );
}

/// The shipped README carries zero banned vocabulary; the guard is for
/// regressions.
#[test]
fn shipped_readme_carries_no_process_vocabulary() {
    let root = repo_root();
    let readme = std::fs::read_to_string(root.join("README.md")).expect("README readable");
    let findings = scan_text("README.md", &readme);
    assert!(
        findings.is_empty(),
        "the shipped README carries user-facing process vocabulary:\n{}",
        findings
            .iter()
            .map(nask_api::vocabulary::VocabularyFinding::render)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Every declared pattern compiles: the scan degrades to "no match" on a
/// bad pattern (it must never panic a gate), so this test is where a
/// malformed class is caught loudly.
#[test]
fn every_declared_vocabulary_pattern_compiles() {
    for class in VOCABULARY_CLASSES {
        assert!(
            regex::Regex::new(class.pattern).is_ok(),
            "class {} declares an invalid pattern: {}",
            class.label,
            class.pattern
        );
        assert!(
            !class.label.is_empty() && !class.pattern.is_empty(),
            "every class declares a label and a pattern"
        );
    }
}

/// Negative control: an injected leak in the README shape fails.
#[test]
fn the_readme_scan_fails_on_an_injected_leak() {
    let injected = "Quality gates, including the ADR-0015 ruling and the \
                    owner must rule decision.\n";
    let findings = scan_text("README.md", injected);
    assert!(
        findings.iter().any(|finding| finding.class == "adr-ref")
            && findings
                .iter()
                .any(|finding| finding.class == "owner-ruling"),
        "the README scan must catch both injected classes: {findings:?}"
    );
}

/// False-positive control: legitimate user prose that LOOKS like a label
/// must NOT match. `B2B`, `S3-compatible storage`, and a `D4` preset are
/// real user vocabulary — the patterns require plan/decision CONTEXT.
#[test]
fn label_patterns_do_not_false_positive_on_user_prose() {
    for benign in [
        "Supports S3-compatible object storage and B2B deployments.",
        "Print with a D4 preset; the table spans B1 to B2.",
        "A B7 paper size and an A10 chip are unrelated to this tool.",
        "Guard clauses keep the parser honest.",
        "Telemetry is bounded and carried on every payload.",
    ] {
        let findings = scan_text("README.md", benign);
        assert!(
            findings.is_empty(),
            "benign user prose must not match: {benign:?} -> {findings:?}"
        );
    }
}

/// Word-boundary control: the exact banned forms DO match.
#[test]
fn the_exact_banned_forms_match() {
    let cases = [
        ("ADR-0015 governs this", "adr-ref"),
        ("see NASK-abcde", "issue-id"),
        ("(ruling D5)", "decision-label"),
        ("(D2) registers a type", "decision-label"),
        ("B1 slice 5 landed", "plan-label"),
        ("it fails the build", "ci-claim"),
        ("the U1 thresholds", "threshold-jargon"),
        ("the owner must rule", "owner-ruling"),
        ("in-call CAS read-modify-write", "internal-contract"),
        ("for debugging only", "dev-talk"),
        ("The `--version` token is stale", "retired-token-flag"),
        (
            "nask config set k v --version sha256:abc",
            "retired-token-flag",
        ),
        ("severity:P3 on the issue", "retired-classification-token"),
        ("[P1] Fix the crash", "retired-classification-token"),
        (
            "**Severity**: <critical / high / medium / low>",
            "retired-classification-token",
        ),
        (
            "severity: \"<P0 | P1 | P2 | P3>\"",
            "retired-classification-token",
        ),
        ("assess priority (0-4)", "retired-classification-token"),
    ];
    for (text, expected) in cases {
        let findings = scan_text("probe.md", text);
        assert!(
            findings.iter().any(|finding| finding.class == expected),
            "{text:?} must classify as {expected}: {findings:?}"
        );
    }
}

/// False-positive control for the retired-flag class: the LIVE auto
/// print-version option, its `Print version` help line, the rule's
/// reference to `--version` OUTPUT, the restored-flag assertion, and a
/// bare version request are all legitimate. None may flag — the class
/// anchors on the double-hyphen name plus the token/argument context, so
/// a bare flag or a version mention stays clean.
#[test]
fn retired_flag_forms_do_not_false_positive_on_the_live_auto_flag() {
    for benign in [
        "  -V, --version\n          Print version",
        "  | 2 | CLI `--help` / `--version` output | `///` doc comments on clap items |",
        "            \"edit carries exactly one `--version` (the auto print-version flag)\"",
        "        assert_eq!(root_version_flags, 1, \"root keeps `nask --version`\");",
        "nask --version",
        "      --expect-version <EXPECT_VERSION>",
        "The `--expect-version` token is the config file's current version.",
    ] {
        let findings = scan_text("probe.md", benign);
        assert!(
            !findings
                .iter()
                .any(|finding| finding.class == "retired-token-flag"),
            "legitimate auto-flag prose must not flag: {benign:?} -> {findings:?}"
        );
    }
}

/// The retired-flag class positive control: the exact shipped README line
/// that survived the rename (a value-taking call the prose form misses)
/// must flag — a guard that cannot fail is not a guard.
#[test]
fn the_readme_scan_fails_on_the_pre_fix_retired_flag_shape() {
    let pre_fix =
        "nask config set index.auto false --version sha256:...   # safe scalar write (token CAS)";
    let findings = scan_text("README.md", pre_fix);
    assert!(
        findings
            .iter()
            .any(|finding| finding.class == "retired-token-flag"),
        "the README scan must catch the pre-fix retired-flag call: {findings:?}"
    );
}

/// The shared-list control: the shell gate's pattern list must still
/// declare every class the Rust list declares. The two lists are separate
/// sources (shell cannot import Rust), so this probe fails when one drifts.
#[test]
fn the_shell_and_rust_pattern_lists_declare_the_same_classes() {
    let root = repo_root();
    let script = std::fs::read_to_string(root.join("scripts/help-text-hygiene.sh"))
        .expect("the shell gate must exist");
    for class in VOCABULARY_CLASSES {
        assert!(
            script.contains(&format!("'{}|", class.label)),
            "the shell gate's PATTERNS lost the {} class ({})",
            class.label,
            class.pattern
        );
    }
    // And the reverse: no stale class in the shell list.
    let declared: Vec<&str> = script
        .lines()
        .filter_map(|line| line.trim().strip_prefix('\''))
        .filter_map(|line| line.split('|').next())
        .filter(|label| label.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
        .collect();
    for label in declared {
        assert!(
            VOCABULARY_CLASSES.iter().any(|class| class.label == label),
            "the shell gate declares class {label:?} that the Rust list dropped"
        );
    }
}
