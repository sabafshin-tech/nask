// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Editorial-bans vocabulary for the wiki guide corpus.
//!
//! The wiki tree (`wiki/` at the repository root) is the guide system's
//! single authored source, and its pages read as manpages: current-state
//! only, with no version, history, status, roadmap, channel, or
//! internal-narration meta. This list is the single class list: the
//! workspace test `crates/nask-api/tests/guides_hygiene_test.rs` scans
//! the wiki tree with these classes, the same contract as
//! [`crate::vocabulary`].
//!
//! Scoping rules (the classes never fire on examples or mandated
//! vocabulary):
//!
//! - Fenced code blocks and inline code spans are masked before scanning
//!   ([`nask_core::guide::masked_code`]): a doc-type name or an example
//!   inside backticks never flags.
//! - Patterns use exact word forms (`historical|historically`, never
//!   `histor\w*`), so the mandated `history` vocabulary stays clean.
//! - [`GUIDES_ALLOW`] exempts the vocabulary a page carries by design —
//!   a `path:token` pair, never a relaxed pattern and never a whole-file
//!   pass.
//!
//! The link-table ban class is enforced by the link-liveness and
//! bijection gates, not here: they distinguish real link syntax from
//! code examples structurally.

use crate::vocabulary::VocabularyFinding;
use nask_core::guide::masked_code;

/// One editorial class: a label plus the exact regex that detects it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuidesClass {
    /// Stable label used in findings reports.
    pub label: &'static str,
    /// Exact pattern (word-boundary discipline; no loose prefixes).
    pub pattern: &'static str,
}

/// Every editorial class over the wiki tree, in report order.
///
/// The indicative shapes come from the guide skeleton's editorial bans:
/// version markers (`v2`, `beta`), history narration (`previously`,
/// `formerly`, `no longer`, `changelog` — the `changelog` doc-type name
/// is allow-listed where it is mandated vocabulary), status/roadmap
/// promises (`will be`, `planned`, `once … lands`, `re-evaluat*`),
/// channel claims (`served at`, `this wiki`), internal narration
/// (crate paths, parser crate names), tracker references, hedges
/// (`currently`, `today`), placeholders, and authoring-wrapper tags —
/// the `…_text` tag family a stray `</file_text>` wrapper line belongs
/// to.
///
/// The `once … lands` pattern is anchored to the promise shape: a plain
/// "lands as a loud error" (a result, not a roadmap) stays clean.
pub const GUIDES_CLASSES: &[GuidesClass] = &[
    GuidesClass {
        label: "version-marker",
        pattern: r"\bv[0-9]+\b|version [0-9]|\bbeta\b|\balpha\b|post-M2|\bGA\b",
    },
    GuidesClass {
        label: "history-narration",
        pattern: r"historically|historical|previously|used to|formerly|no longer|was the|changelog",
    },
    GuidesClass {
        label: "status-roadmap",
        pattern: r"honest status|status note|\bwill be\b|\bplanned\b|\bfuture\b|\broadmap\b|\bsoon\b|once [a-z ]+lands|re-evaluat",
    },
    GuidesClass {
        label: "channel-claim",
        pattern: r"served at|served as|this wiki|this resource",
    },
    GuidesClass {
        label: "internal-narration",
        pattern: r"crates/|resources/|\.rs\b|tantivy|merman|katex-rs|\bgix\b|schemars",
    },
    GuidesClass {
        label: "tracker-ref",
        pattern: r"NASK-[a-z0-9]{4}|ADR-[0-9]{4}",
    },
    GuidesClass {
        label: "hedge",
        pattern: r"\bcurrently\b|\btoday\b|at the time of writing",
    },
    GuidesClass {
        label: "placeholder",
        pattern: r"TODO|TBD|FIXME",
    },
    GuidesClass {
        label: "wrapper-tag",
        pattern: r"</?[a-z_]+_text>",
    },
];

/// `path:token` exemptions: the vocabulary a page carries by design.
/// A line of `path` that contains `token` is exempt from every class —
/// the mandated `changelog` doc-type name is the one live entry.
pub const GUIDES_ALLOW: &[(&str, &str)] = &[("wiki/reference/doc-types.md", "changelog")];

/// The findings for one wiki page: `file` is the wiki-relative path (the
/// allow-list key), `text` the page's source.
///
/// The scan masks code spans and fences first, then reports the first
/// match per class per line.
#[must_use]
pub fn scan_wiki_text(file: &str, text: &str) -> Vec<VocabularyFinding> {
    let masked = masked_code(text);
    let source_lines: Vec<&str> = text.lines().collect();
    let mut findings = Vec::new();
    for (index, line) in masked.lines().enumerate() {
        let source_line = source_lines.get(index).copied().unwrap_or(line);
        if GUIDES_ALLOW
            .iter()
            .any(|(path, token)| file == *path && source_line.contains(token))
        {
            continue;
        }
        for class in GUIDES_CLASSES {
            let Some(matched) = match_pattern(class.pattern, line) else {
                continue;
            };
            findings.push(VocabularyFinding {
                path: file.to_string(),
                line: index + 1,
                class: class.label,
                matched,
                text: source_line.trim().to_string(),
            });
        }
    }
    findings
}

/// The first match of `pattern` in `line`, if any. A compile failure in a
/// static pattern is a bug in the class list; the scan returns no match
/// for that class instead of panicking a caller's build (the tests assert
/// every declared pattern compiles).
fn match_pattern(pattern: &str, line: &str) -> Option<String> {
    use std::sync::{Mutex, OnceLock};

    type Cache = Mutex<std::collections::HashMap<String, Option<regex::Regex>>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let Ok(mut guard) = cache.lock() else {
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
