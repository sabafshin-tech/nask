// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! User-facing vocabulary patterns.
//!
//! The user-facing vocabulary hygiene rule bans development-process
//! apparatus from every string a user or an MCP client can observe
//! without reading the nask source tree: ADR numbers, issue ids,
//! band/slice/decision labels, CI or build-gate claims, internal
//! threshold names, owner-ruling language, internal contract vocabulary,
//! retired flag names, retired classification tokens, and
//! authoring-wrapper tags (the `…_text` family a stray `</file_text>`
//! line belongs to).
//!
//! This module is the ONE home for the pattern list: the workspace test
//! suites scan every user-facing surface with these classes — the
//! clap-derive sources' indented `///` help lines, the shipped
//! resources, the frozen CLI help goldens, the live MCP descriptors,
//! and the README — so a class added here reaches every gate.

/// One banned vocabulary class: a label plus the exact regex that
/// detects it. The label is what a findings report names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VocabularyClass {
    /// Stable label used in findings reports.
    pub label: &'static str,
    /// Exact pattern (word-boundary discipline; no loose prefixes).
    pub pattern: &'static str,
}

/// Every banned vocabulary class, in report order.
///
/// Word-boundary exactness matters: `(band|slice) [0-9]` deliberately
/// requires the plan-label context instead of a bare `B1`/`S2` token,
/// because those short tokens collide with legitimate user prose
/// (`B2B`, `S3-compatible storage`, a `D4` printer preset). The
/// parenthesised decision form `(D2)` is anchored to the parens, which
/// is how decision labels appear in shipped text.
///
/// The retired-flag class anchors on the double-hyphen name plus trailing
/// context, never a bare `version` token: the flag NAMED as the caller
/// guard (followed by `token`/`flag`) or CALLED with a value (followed by
/// a `sha256:` prefix, an angle-bracket placeholder, or a hex run). The
/// live auto print-version option, its `Print version` help line, a
/// reference to its output, and a bare version request carry none of that
/// trailing context and stay clean.
///
/// The retired-classification class anchors on the issue taxonomy the
/// named-field standard replaced: the `severity:P0`-`P3` label form, the
/// `[P0]`-`[P3]` bracket form, the `**Severity**:` body line, the four
/// retired template scales (`<critical / high / medium / low>`,
/// `<Critical/Major/Minor>`, `<Critical/High/Med/Low>`, and the
/// doc-side bug-report `severity: "<P0 | P1 | P2 | P3>"` sequence), and
/// the numeric-priority prose shapes (`priority (0-4)`, a numeric
/// `priority:2` value, a malformed-numeric-value claim about
/// `priority`).
///
/// The authoring-wrapper class anchors on the tag shape itself: an
/// opening or closing bare tag whose name ends in `_text` — the wrapper
/// family a stray `</file_text>` line belongs to. The angle brackets and
/// the `_text` suffix keep benign placeholders (`<title>`, `<type>`)
/// clean.
///
/// The retained adjacent set must NOT flag: the postmortem incident
/// ladder (`sev1`-`sev4`), the protocol-document severity
/// (`low|medium|high|critical`), and the runbook incident ladder
/// (`P1`-`P4`, its `<P1-P4>` table form included) are distinct domains;
/// a bare `P0`/`P1` token (a `<P0/P1/P2>` planning placeholder, a
/// `P1/P2` pair) flags nowhere. Shape-anchoring keeps the pristine tree
/// green with no allow-list entry.
pub const VOCABULARY_CLASSES: &[VocabularyClass] = &[
    VocabularyClass {
        label: "issue-id",
        pattern: r"NASK-[a-z0-9]{4}",
    },
    VocabularyClass {
        label: "adr-ref",
        pattern: r"ADR-[0-9]{4}",
    },
    VocabularyClass {
        label: "decision-label",
        pattern: r"ruling [A-Z]?[0-9]{1,2}[ab]?\b|\((B|S|D)[0-9]{1,2}[ab]?\)",
    },
    VocabularyClass {
        label: "plan-label",
        pattern: r"(band|slice) [0-9]{1,2}[ab]?\b",
    },
    VocabularyClass {
        label: "ci-claim",
        pattern: r"fails the build|checked against the live registr(y|ies)|telemetry-gated",
    },
    VocabularyClass {
        label: "threshold-jargon",
        pattern: r"U1 thresholds|anchor-miss|false-reject|pilot class",
    },
    VocabularyClass {
        label: "owner-ruling",
        pattern: r"owner must rule|the owner must|owner ruling",
    },
    VocabularyClass {
        label: "internal-contract",
        pattern: r"in-call CAS|CAS read-modify-write|CAS-RMW|policy matrix|guard class",
    },
    VocabularyClass {
        label: "dev-talk",
        pattern: r"for debugging|single-source seam|closing the legacy bypass",
    },
    VocabularyClass {
        label: "retired-token-flag",
        pattern: r"--version`?\s+(tokens?|flags?)\b|--version\s+(sha256:|<[A-Za-z0-9_]+>|[0-9a-f]{7,}\b)",
    },
    VocabularyClass {
        label: "retired-classification-token",
        pattern: r"severity:P[0-3]\b|\[P[0-3]\]|\*\*Severity\*\*:|critical\s*/\s*high\s*/\s*medium\s*/\s*low|Critical\s*/\s*Major\s*/\s*Minor|Critical\s*/\s*High\s*/\s*Med\s*/\s*Low|P0\s*\|\s*P1\s*\|\s*P2\s*\|\s*P3|priority \(0[-–]4\)|priority:\s*[0-9]|numeric value for `?priority`?",
    },
    VocabularyClass {
        label: "wrapper-tag",
        pattern: r"</?[a-z_]+_text>",
    },
];

/// Paths whose tokens are the product's own SCAFFOLDING, not nask
/// references: the decision-log template's `<ADR-0001>` row stands for
/// the user's own record. A path allow-list, never a relaxed pattern.
/// Entries are suffix-matched, so a caller may pass the path
/// crate-relative (`resources/...`) or workspace-relative
/// (`crates/nask-core/resources/...`) — the surface is the same file.
pub const TEMPLATE_SCAFFOLDING_ALLOW: &[&str] = &[
    // `<ADR-0001>` is a placeholder the user fills with THEIR decision-log
    // number — the template teaches their format, not nask's ADRs.
    "resources/templates/docs/decision/decision-log.md",
];

/// Findings for `text`: every `(label, line_number, line)` whose line
/// matches a banned class. `path` selects the allow-list behaviour — an
/// allow-listed path suppresses only the scaffolding token classes, so
/// an unrelated leak in the same file still reports.
#[must_use]
pub fn scan_text(path: &str, text: &str) -> Vec<VocabularyFinding> {
    let allowed = TEMPLATE_SCAFFOLDING_ALLOW
        .iter()
        .any(|allow| path == *allow || path.ends_with(allow));
    let mut findings = Vec::new();
    for (index, line) in text.lines().enumerate() {
        for class in VOCABULARY_CLASSES {
            let Some(hit) = match_pattern(class.pattern, line) else {
                continue;
            };
            // The scaffolding allowance covers exactly the placeholder
            // forms; a real nask reference in the same file still fails.
            if allowed && line_carries_scaffolding_placeholder(line, &hit) {
                continue;
            }
            findings.push(VocabularyFinding {
                path: path.to_string(),
                line: index + 1,
                class: class.label,
                matched: hit,
                text: line.trim().to_string(),
            });
        }
    }
    findings
}

/// True when the LINE carries the match in a placeholder form. The rule's
/// corollary: a token is scaffolding when it is a placeholder the user
/// fills with THEIR own record — `<ADR-0001>` (angle-bracketed) is the
/// decision-log's placeholder; a bare `ADR-0001` would be a real leak.
fn line_carries_scaffolding_placeholder(line: &str, matched: &str) -> bool {
    line.contains(&format!("<{matched}>"))
}

/// The first match of `pattern` in `line`, if any.
///
/// The patterns are static and known-good; a compile failure is a bug in
/// the class list, and the scan must never panic a caller's build — it
/// returns no match for that class instead (the tests assert every
/// declared pattern compiles).
fn match_pattern(pattern: &str, line: &str) -> Option<String> {
    use std::sync::{Mutex, OnceLock};

    type Cache = Mutex<std::collections::HashMap<String, Option<regex::Regex>>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let Ok(mut guard) = cache.lock() else {
        // A poisoned cache (another thread panicked mid-insert) must not
        // take the caller's gate down: fall back to a one-shot compile.
        return regex::Regex::new(pattern)
            .ok()
            .and_then(|regex| regex.find(line).map(|m| m.as_str().to_string()));
    };
    let entry = guard
        .entry(pattern.to_string())
        .or_insert_with(|| regex::Regex::new(pattern).ok());
    entry
        .as_ref()
        .and_then(|regex| regex.find(line).map(|m| m.as_str().to_string()))
}

/// One vocabulary finding: where, which class, and the offending line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VocabularyFinding {
    /// Vault-relative path (or the scanned surface's name).
    pub path: String,
    /// 1-based line number.
    pub line: usize,
    /// The class label (`adr-ref`, `issue-id`, ...).
    pub class: &'static str,
    /// The exact matched token.
    pub matched: String,
    /// The trimmed line text, for the report.
    pub text: String,
}

impl VocabularyFinding {
    /// One-line report form: `path:line: [class] text`.
    #[must_use]
    pub fn render(&self) -> String {
        format!(
            "{}:{}: [{}] {}",
            self.path, self.line, self.class, self.text
        )
    }
}
