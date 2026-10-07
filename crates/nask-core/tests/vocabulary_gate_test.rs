// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! User-facing vocabulary gate: shipped resources.
//!
//! The `resources/**` tree ships into user vaults and is served to MCP
//! clients through `resources/read`, `resource_get`, and
//! `nask resource get`. This test walks the tree with the
//! shared pattern list ([`nask_api::vocabulary`]) and enforces the ONE
//! path allow-list the rule names: the decision-log template's
//! `<ADR-0001>` placeholder is the user's own record vocabulary, not a
//! nask reference.
//!
//! This test is the resource half of the shared vocabulary gate: it
//! walks the tree with the shared classes, so a resource added to the
//! tree is covered without a separate registration step.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::{Path, PathBuf};

use nask_api::vocabulary::{VocabularyFinding, scan_text};

/// The bundled resource root for the core crate.
fn resources_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources")
}

/// All files under `resources/`, as `(path, content)`.
fn resource_files(root: &Path) -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in fs::read_dir(dir).expect("resource dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                let text = fs::read_to_string(&path).expect("resource file");
                out.push((path.to_string_lossy().to_string(), text));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

/// The shipped resource tree carries zero banned vocabulary beyond the
/// scaffolding allow-list.
#[test]
fn shipped_resources_carry_no_process_vocabulary() {
    let root = resources_root();
    let files = resource_files(&root);
    assert!(
        files.len() > 10,
        "expected the whole bundled resource tree, got {} files",
        files.len()
    );
    let mut findings = Vec::new();
    for (path, text) in &files {
        let relative = Path::new(path)
            .strip_prefix(Path::new(env!("CARGO_MANIFEST_DIR")))
            .expect("resource path under the crate")
            .to_string_lossy()
            .replace('\\', "/");
        findings.extend(scan_text(&relative, text));
    }
    assert!(
        findings.is_empty(),
        "shipped resources carry user-facing process vocabulary:\n{}",
        findings
            .iter()
            .map(VocabularyFinding::render)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Allow-list proof: the decision-log template's `<ADR-0001>` row does
/// NOT flag — but a real nask ADR reference in the same path still does.
#[test]
fn the_decision_log_placeholder_is_allowlisted_but_real_refs_are_not() {
    let placeholder = "| <ADR-0001> | <title> | <proposed/accepted/superseded> | <owner> | \
                       YYYY-MM-DD | <trigger> | <!-- [[<slug>]] --> |";
    let path = "crates/nask-core/resources/templates/docs/decision/decision-log.md";
    assert!(
        scan_text(path, placeholder).is_empty(),
        "the <ADR-0001> scaffolding placeholder must not flag"
    );
    let real = "The guard follows ADR-0015.";
    assert!(
        !scan_text(path, real).is_empty(),
        "a REAL ADR ref in the same allow-listed path must still flag"
    );
}

/// Negative control: a guide line embedding the guarded shapes must fail —
/// the guard is proven able to catch the class it exists for.
#[test]
fn the_resource_scan_fails_on_the_pre_fix_guide_shape() {
    let pre_fix = "The guard is per-op-class (ADR-0015), and the class table is bound to\n\
                   the implemented surface by the policy matrix; a new\n\
                   mutating surface without a row fails the build";
    let findings = scan_text("crates/nask-core/resources/guides/vault-guide.md", pre_fix);
    let classes: Vec<&str> = findings.iter().map(|finding| finding.class).collect();
    assert!(
        classes.contains(&"adr-ref"),
        "the resource scan must catch the pre-fix ADR ref: {findings:?}"
    );
    assert!(
        classes.contains(&"internal-contract"),
        "the resource scan must catch the policy-matrix jargon: {findings:?}"
    );
    assert!(
        classes.contains(&"ci-claim"),
        "the resource scan must catch the build-gate claim: {findings:?}"
    );
}

/// Positive control: every retired classification shape fails — the class
/// proves it catches each member, not just one carrier. The four
/// retired template scales, the label/bracket/body-line forms, and the
/// numeric-priority prose shapes all classify.
#[test]
fn the_resource_scan_fails_on_each_retired_classification_shape() {
    for shape in [
        "Severity label: severity:P1 on the issue",
        "[P2] Crash on login",
        "**Severity**: impact TBD",
        "**Severity**: <critical / high / medium / low>",
        "<critical / high / medium / low>",
        "critical/high/medium/low",
        "<Critical/Major/Minor>",
        "<Critical/High/Med/Low>",
        "severity: \"<P0 | P1 | P2 | P3>\"",
        "P0 | P1 | P2 | P3",
        "assess priority (0-4), suggest labels",
        "numeric; `priority:2` is an exact match on the integer",
        "a malformed numeric value for `priority` is also a loud error",
    ] {
        let findings = scan_text("crates/nask-core/resources/probe.md", shape);
        assert!(
            findings
                .iter()
                .any(|finding| finding.class == "retired-classification-token"),
            "{shape:?} must classify as retired-classification-token: {findings:?}"
        );
    }
}

/// False-positive control for the retired-classification class: the
/// retained adjacent scales and the bare `P<n>` planning placeholders
/// must stay clean. The class anchors on the retired shapes only.
#[test]
fn retained_adjacent_scales_do_not_flag() {
    for benign in [
        "severity: \"sev1 | sev2 | sev3 | sev4\"",
        "| Severity | <sev1-sev4> |",
        "severity: \"low | medium | high | critical\"",
        "severity: \"P1 | P2 | P3 | P4\"",
        "| Severity | <P1-P4> |",
        "assign an incident commander for P1, confirm the symptom",
        "| iOS | <P0/P1/P2> | <%> | <%> | <notes> |",
        "| <fix> | @name | Prevention / Detection / Mitigation | P0/P1/P2 | YYYY-MM-DD | Open |",
        "| 2 | <recommendation> | Finding 3 | P1/P2 |",
        "assess priority (High, Medium, Low, PriorityUnassigned) and \
         severity (Blocker, Critical, Major, Minor, SeverityUnassigned)",
    ] {
        let findings = scan_text("crates/nask-core/resources/probe.md", benign);
        assert!(
            findings.is_empty(),
            "retained adjacent vocabulary must not flag: {benign:?} -> {findings:?}"
        );
    }
}

/// Positive control: the wrapper-tag class catches the `…_text` tag family
/// in a served guide line, so a stray authoring wrapper cannot ship
/// through the resource scan. Word-boundary control: benign
/// angle-bracket placeholders stay clean.
#[test]
fn the_resource_scan_fails_on_the_wrapper_tag_shape() {
    for shape in [
        "</file_text>",
        "<file_text>",
        "A stray </file_text> line rode the tail.",
        "<output_text> wraps the payload.",
    ] {
        let findings = scan_text("crates/nask-core/resources/guides/vault-guide.md", shape);
        assert!(
            findings
                .iter()
                .any(|finding| finding.class == "wrapper-tag"),
            "{shape:?} must classify as wrapper-tag: {findings:?}"
        );
    }
    for benign in ["<title>", "The <type> segment names the target doc type."] {
        let findings = scan_text("crates/nask-core/resources/guides/vault-guide.md", benign);
        assert!(
            findings.is_empty(),
            "benign angle-bracket placeholders must not flag: {benign:?} -> {findings:?}"
        );
    }
}
