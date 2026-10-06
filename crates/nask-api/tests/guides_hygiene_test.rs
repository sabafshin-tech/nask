// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Wiki editorial-hygiene gates: the whole wiki
//! tree scans clean through the Rust scanner, the shell gate
//! (`scripts/guides-hygiene.sh`) cannot drift from [`GUIDES_CLASSES`] /
//! [`GUIDES_ALLOW`], and every class carries a positive control (a guard
//! that cannot fail is not a guard) plus a negative control for the
//! mandated vocabulary the scans must never flag.
//!
//! The shell gate runs on every wiki edit (prek); this test is the CI
//! half and the drift check. Both scan the same tree with the same
//! classes over the same masked text.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::{Path, PathBuf};

use nask_api::guides_vocabulary::{GUIDES_ALLOW, GUIDES_CLASSES, scan_wiki_text};
use nask_api::vocabulary::VocabularyFinding;

/// The repository root (`crates/nask-api` → `../..`).
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

/// Every `.md` file under `dir`, recursively, in deterministic order.
fn wiki_pages(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        .map(|entry| entry.expect("readable dentry").path())
        .collect();
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            wiki_pages(&entry, out);
        } else if entry.extension().is_some_and(|ext| ext == "md") {
            out.push(entry);
        }
    }
}

/// One finding rendered for the assertion message.
fn render(findings: &[VocabularyFinding]) -> String {
    findings
        .iter()
        .map(VocabularyFinding::render)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The wiki-relative path form the allow-list keys on.
fn wiki_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .expect("wiki paths live under the repository root")
        .to_string_lossy()
        .replace('\\', "/")
}

/// The real gate: every wiki page scans clean through the same scanner the
/// shell hook mirrors.
#[test]
fn the_wiki_tree_scans_clean() {
    let root = repo_root();
    let mut pages = Vec::new();
    wiki_pages(&root.join("wiki"), &mut pages);
    assert!(
        pages.len() >= 13,
        "expected the wiki tree to carry the full page set, found {}",
        pages.len()
    );
    let mut findings = Vec::new();
    for page in &pages {
        let text =
            fs::read_to_string(page).unwrap_or_else(|error| panic!("{}: {error}", page.display()));
        findings.extend(scan_wiki_text(&wiki_relative(&root, page), &text));
    }
    assert!(
        findings.is_empty(),
        "the wiki tree carries editorial meta vocabulary:\n{}",
        render(&findings)
    );
}

/// Positive controls: every class flags its canonical shape. The probe
/// lines are the shapes the classes exist for; a class whose pattern
/// stops matching them is dead weight and fails here.
#[test]
fn every_class_flags_its_canonical_shape() {
    let probes = [
        ("version-marker", "Supported since v2 of the grammar."),
        (
            "history-narration",
            "This was previously documented elsewhere.",
        ),
        ("status-roadmap", "The lint will be extended later."),
        (
            "channel-claim",
            "The same page is served at the repository root.",
        ),
        (
            "internal-narration",
            "The parser lives in crates/nask-core/src.",
        ),
        ("tracker-ref", "Tracked as NASK-lzouad in the queue."),
        ("hedge", "The field currently accepts both spellings."),
        ("placeholder", "TODO: describe the toggle."),
    ];
    for (label, probe) in probes {
        let findings = scan_wiki_text("wiki/guide/README.md", probe);
        assert!(
            findings.iter().any(|finding| finding.class == label),
            "the {label} class must flag its canonical shape {probe:?}: {findings:?}"
        );
    }
}

/// Negative controls: mandated vocabulary, results-not-roadmaps prose,
/// and example code stay clean.
#[test]
fn mandated_vocabulary_and_examples_stay_clean() {
    let benign = [
        // The `history` section vocabulary, not history narration.
        "The history field records each change.",
        // A result, not a roadmap promise.
        "A duplicate name lands as a loud error.",
        // Code spans: an example never fires.
        "The `previously` marker never fires inside a code span.",
        "The parser crate `crates/nask-core` never fires inside a code span.",
        // A fenced example never fires.
        "```text\npreviously TODO v2\n```",
    ];
    for probe in benign {
        let findings = scan_wiki_text("wiki/guide/README.md", probe);
        assert!(
            findings.is_empty(),
            "benign mandate-shaped prose must not flag: {probe:?} -> {findings:?}"
        );
    }
}

/// The allow-list is a `path:token` pair, never a relaxed pattern or a
/// whole-file pass: the allow-listed token is exempt in its own page and
/// flags in any other page.
#[test]
fn the_allowlist_exempts_only_its_own_page() {
    let probe = "The changelog doc type records released versions.";
    let (allow_path, allow_token) = GUIDES_ALLOW
        .first()
        .expect("the allow-list carries the mandated changelog vocabulary");
    assert!(
        scan_wiki_text(allow_path, probe).is_empty(),
        "the allow-listed token {allow_token:?} must not flag in {allow_path}"
    );
    let findings = scan_wiki_text("wiki/config/overview.md", probe);
    assert!(
        findings
            .iter()
            .any(|finding| finding.class == "history-narration"),
        "the same token must flag outside {allow_path}: {findings:?}"
    );
}

/// Shared-list control: shell cannot import Rust, so the two class lists
/// are separate sources and this probe fails when either drifts.
#[test]
fn the_shell_and_rust_lists_cannot_drift() {
    let script = fs::read_to_string(repo_root().join("scripts/guides-hygiene.sh"))
        .expect("the shell gate must exist");
    let declared = shell_array(&script, "CLASSES");
    assert_eq!(
        declared.len(),
        GUIDES_CLASSES.len(),
        "the shell gate declares {} classes, the Rust list {}",
        declared.len(),
        GUIDES_CLASSES.len()
    );
    for (index, entry) in declared.iter().enumerate() {
        let rust = &GUIDES_CLASSES[index];
        let (label, pattern) = entry
            .split_once('|')
            .unwrap_or_else(|| panic!("the shell class {entry:?} must be `label|pattern`"));
        assert_eq!(label, rust.label, "class {index} label drift");
        assert_eq!(pattern, rust.pattern, "the {} pattern drift", rust.label);
    }
    let declared_allow = shell_array(&script, "ALLOW");
    let rust_allow: Vec<String> = GUIDES_ALLOW
        .iter()
        .map(|(path, token)| format!("{path}:{token}"))
        .collect();
    assert_eq!(declared_allow, rust_allow, "the allow-lists drift");
}

/// The declared patterns are real regexes: a typo must fail here, not
/// silently no-op the class.
#[test]
fn every_declared_pattern_compiles() {
    for class in GUIDES_CLASSES {
        regex::Regex::new(class.pattern)
            .unwrap_or_else(|error| panic!("the {} pattern must compile: {error}", class.label));
    }
}

/// The `LABEL=(` block of the shell gate, one raw element per line.
fn shell_array(script: &str, name: &str) -> Vec<String> {
    let header = format!("{name}=(");
    let mut entries = Vec::new();
    let mut inside = false;
    for line in script.lines() {
        let trimmed = line.trim();
        if !inside {
            if trimmed == header {
                inside = true;
            }
            continue;
        }
        if trimmed == ")" {
            break;
        }
        entries.push(trimmed.trim_matches('\'').to_string());
    }
    assert!(inside, "the shell gate must declare a {name} array");
    entries
}
