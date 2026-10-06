// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Repository corpus inventory pin for the doc-link convention.
//!
//! This test reads the repository itself as a vault and classifies every
//! markdown-link destination through the same seam the lint reports
//! (`link_form::classify_with_roots` over the vault graph), so the
//! inventory it records is exactly the set of findings a `nask lint` run
//! would produce for the doc-link rules.
//!
//! Why a pin: without a recorded inventory, a wrong-form link could
//! re-enter the corpus unnoticed until the next audit. The pin keeps the
//! corpus's form debt visible and countable, so a re-entry is a deliberate
//! update.
//!
//! The classes are separated because they are not the same debt:
//!
//! - **root** — the vault-root form (`docs/...`) written from a nested
//!   file. It resolves at the vault root only, so an editor renders it
//!   broken; the pin holds the count at zero so a wrong-form destination
//!   cannot re-enter the corpus unnoticed.
//! - **stem** — a bare file name that resolves only by its unique file
//!   stem. Same editor-broken outcome; zero, and the pin holds it at zero.
//! - **dead** — nothing resolves. A corpus-wide rewrite does not fix a
//!   destination that names no file.
//!   The live corpus must carry none. The archive-bound status trees
//!   (the statuses that compact on write, derived from the vault's own
//!   archive policy) are exempt: they are frozen history, and a record
//!   that quotes a superseded decision verbatim is not a link to fix.
//!
//! The pin is shaped for the corpus it covers: the docs tree is pinned
//! exactly, both ways, while the tracker trees are one-sided. Tracker
//! churn (the archive compacting records away, new issues being authored)
//! may only take entries away; a new source file with a wrong-form
//! destination still fails even when the counts would fit under the
//! recorded ceilings.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use nask_core::graph;
use nask_core::index;
use nask_core::link_form::{self, ContentRoots, LinkClassification};
use nask_core::lint::{display_path, lint_context};
use nask_core::parse;
use nask_core::vault::Vault;

/// One inventory class: the number of links and the number of files
/// carrying at least one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Class {
    links: usize,
    files: usize,
}

/// One class's recorded inventory, split by content tree: the docs tree
/// is pinned exactly, while the issues trees are one-sided — ceilings
/// plus a closed source set — because the tracker churns on its own
/// schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pin {
    /// The docs-tree subset: exact.
    docs: Class,
    /// The recorded docs-tree source files: exact.
    docs_sources: &'static [&'static str],
    /// The issues-tree subset: a ceiling.
    issues: Class,
    /// The recorded issues-tree source files: closed.
    issues_sources: &'static [&'static str],
}

/// The recorded root-form inventory: the docs subset is pinned exactly,
/// the issues subset one-sided. Recorded as zero links across zero files
/// on both sides, so only a re-entry can fail this pin.
const ROOT_PIN: Pin = Pin {
    docs: Class { links: 0, files: 0 },
    docs_sources: &[],
    issues: Class { links: 0, files: 0 },
    issues_sources: &[],
};

/// The recorded stem-form inventory; same shape and recorded values as
/// [`ROOT_PIN`].
const STEM_PIN: Pin = Pin {
    docs: Class { links: 0, files: 0 },
    docs_sources: &[],
    issues: Class { links: 0, files: 0 },
    issues_sources: &[],
};

/// The measured inventory of the repository corpus.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Inventory {
    root: Class,
    stem: Class,
    dead: Class,
    canonical: Class,
    /// `(class, vault-relative source path, destination)` per legacy or
    /// dead link.
    entries: Vec<(String, String, String)>,
    /// The vault-relative prefixes of the archive-bound status trees: the
    /// statuses that compact on write, and therefore frozen history.
    frozen_trees: Vec<String>,
    /// The vault-relative docs-tree root, splitting the pin's exact side.
    docs_root: String,
    /// The vault-relative issues-tree root, splitting the pin's one-sided
    /// side.
    issues_root: String,
}

/// The repository root, from the crate manifest.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Classify every markdown-link destination in the repository vault.
fn measure() -> Inventory {
    let vault = Vault::discover(&repo_root()).expect("the repository is a vault");
    let (graph, _, _, _, _, _) = lint_context(&vault).expect("lint context");
    let docs_root = graph::vault_relative_path(&vault, &vault.docs_dir());
    let issues_root = graph::vault_relative_path(&vault, &vault.issues_dir());
    let roots = ContentRoots::new(&docs_root, &issues_root);
    let resolve_exact =
        |_source: &str, candidate: &str| graph.resolve_exact_path(candidate).map(str::to_string);
    let resolve_stem = |stem: &str| graph.resolve_unique_stem(stem).map(str::to_string);

    let mut entries: Vec<(String, String, String)> = Vec::new();
    let mut canonical_links = 0;
    let mut canonical_files: BTreeSet<String> = BTreeSet::new();

    let mut files: Vec<PathBuf> = index::markdown_files(&vault.docs_dir()).expect("docs walk");
    files.extend(index::markdown_files(&vault.issues_dir()).expect("issues walk"));
    files.sort();

    for path in files {
        let text = std::fs::read_to_string(&path).expect("markdown file readable");
        let source = display_path(&vault, &path);
        for link in parse::extract_markdown_links(&text) {
            match link_form::classify_with_roots(
                &link.uri,
                &source,
                roots,
                resolve_exact,
                resolve_stem,
            ) {
                LinkClassification::Canonical => {
                    canonical_links += 1;
                    canonical_files.insert(source.clone());
                }
                LinkClassification::LegacyRoot { .. } => {
                    entries.push(("root".to_string(), source.clone(), link.uri));
                }
                LinkClassification::LegacyStem { .. } => {
                    entries.push(("stem".to_string(), source.clone(), link.uri));
                }
                LinkClassification::Dead => {
                    entries.push(("dead".to_string(), source.clone(), link.uri));
                }
                LinkClassification::NonVault => {}
            }
        }
    }
    entries.sort();
    let frozen_trees = vault
        .archive_config()
        .expect("archive config")
        .archive_statuses
        .iter()
        .map(|status| format!("{issues_root}/{status}"))
        .collect();
    Inventory {
        root: class_of(&entries, "root"),
        stem: class_of(&entries, "stem"),
        dead: class_of(&entries, "dead"),
        canonical: Class {
            links: canonical_links,
            files: canonical_files.len(),
        },
        entries,
        frozen_trees,
        docs_root,
        issues_root,
    }
}

/// The `(links, files)` counts for one recorded class.
fn class_of(entries: &[(String, String, String)], class: &str) -> Class {
    let matched: Vec<&(String, String, String)> = entries
        .iter()
        .filter(|(recorded, _, _)| recorded == class)
        .collect();
    let files: BTreeSet<&str> = matched
        .iter()
        .map(|(_, source, _)| source.as_str())
        .collect();
    Class {
        links: matched.len(),
        files: files.len(),
    }
}

/// Whether `path` (vault-relative, `/`-separated) sits under the content
/// `root`.
fn under(root: &str, path: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The one-sided verdict for one recorded class. The docs-tree subset
/// must match `pin.docs` and its source set exactly; the issues-tree
/// subset may only stay at or below the recorded counts and may not name
/// a source file outside the recorded set. `Err` carries the actionable
/// message; callers add the measured inventory.
fn pin_verdict(
    class: &str,
    entries: &[(String, String, String)],
    docs_root: &str,
    issues_root: &str,
    pin: &Pin,
) -> Result<(), String> {
    let subset = |root: &str| -> Vec<(String, String, String)> {
        entries
            .iter()
            .filter(|(recorded, source, _)| recorded == class && under(root, source))
            .cloned()
            .collect()
    };
    let files_of = |rows: &[(String, String, String)]| -> BTreeSet<String> {
        rows.iter().map(|(_, source, _)| source.clone()).collect()
    };
    let recorded_files = |recorded: &[&str]| -> BTreeSet<String> {
        recorded.iter().copied().map(String::from).collect()
    };

    let docs = subset(docs_root);
    if class_of(&docs, class) != pin.docs || files_of(&docs) != recorded_files(pin.docs_sources) {
        return Err(format!(
            "the docs-tree {class}-form inventory moved off the recorded value — the docs \
             corpus is pinned exactly (counts and source set)"
        ));
    }

    let issues = subset(issues_root);
    let measured_issues = class_of(&issues, class);
    if measured_issues.links > pin.issues.links || measured_issues.files > pin.issues.files {
        return Err(format!(
            "the issues-tree {class}-form count grew past the recorded ceiling — tracker \
             churn may only take entries away"
        ));
    }
    if !files_of(&issues).is_subset(&recorded_files(pin.issues_sources)) {
        return Err(format!(
            "a source file outside the recorded set carries a {class}-form destination — \
             a wrong-form link must not re-enter the corpus"
        ));
    }
    Ok(())
}

/// Assert the one-sided pin for one class, reporting the measured
/// inventory on failure.
fn assert_pin(inventory: &Inventory, class: &str, pin: &Pin) {
    if let Err(message) = pin_verdict(
        class,
        &inventory.entries,
        &inventory.docs_root,
        &inventory.issues_root,
        pin,
    ) {
        panic!("{message}:\n{}", summary(inventory));
    }
}

/// The legacy-link work list, grouped by class and source file.
fn render(entries: &[(String, String, String)]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let mut seen: BTreeSet<(&str, &str)> = BTreeSet::new();
    for (class, source, uri) in entries {
        if seen.insert((class, source)) {
            let _ = writeln!(out, "\n  [{class}] {source}");
        }
        let _ = writeln!(out, "      {uri}");
    }
    out
}

fn summary(inventory: &Inventory) -> String {
    format!(
        "measured repository corpus inventory:\n  \
         root form: {} links across {} files\n  \
         stem form: {} links across {} files\n  \
         dead:      {} links across {} files\n  \
         canonical: {} links across {} files\n{}",
        inventory.root.links,
        inventory.root.files,
        inventory.stem.links,
        inventory.stem.files,
        inventory.dead.links,
        inventory.dead.files,
        inventory.canonical.links,
        inventory.canonical.files,
        render(&inventory.entries),
    )
}

#[test]
fn the_repository_corpus_legacy_link_inventory_is_pinned() {
    let inventory = measure();
    let measured = summary(&inventory);
    assert_pin(&inventory, "root", &ROOT_PIN);
    assert_pin(&inventory, "stem", &STEM_PIN);
    assert!(
        inventory.canonical.links > 0,
        "the classifier found no canonical links — the harness is broken:\n{measured}"
    );
}

#[test]
fn the_one_sided_pin_shape_tolerates_churn_and_catches_re_entry() {
    // The live corpus sits at zero, so the churn window is exercised
    // synthetically: churn that removes issues-tree entries passes, while
    // a new source file — even under the count ceiling — fails; the docs
    // tree is exact in both directions.
    let pin = Pin {
        docs: Class { links: 1, files: 1 },
        docs_sources: &["docs/one.md"],
        issues: Class { links: 2, files: 2 },
        issues_sources: &["issues/open/TEST-1.md", "issues/open/TEST-2.md"],
    };
    let entry = |source: &str| {
        (
            "root".to_string(),
            source.to_string(),
            "docs/destination.md".to_string(),
        )
    };
    let verdict =
        |entries: &[(String, String, String)]| pin_verdict("root", entries, "docs", "issues", &pin);

    // Both trees exactly at the recorded values.
    assert!(
        verdict(&[
            entry("docs/one.md"),
            entry("issues/open/TEST-1.md"),
            entry("issues/open/TEST-2.md"),
        ])
        .is_ok()
    );
    // Downward churn in the issues tree never reds the pin.
    assert!(verdict(&[entry("docs/one.md")]).is_ok());
    // A source file outside the recorded set fails even when the counts
    // still fit under the ceiling (a recorded source compacts away, a
    // new one appears).
    assert!(
        verdict(&[
            entry("docs/one.md"),
            entry("issues/open/TEST-1.md"),
            entry("issues/open/TEST-3.md"),
        ])
        .is_err()
    );
    // The issues-tree counts are ceilings.
    assert!(
        verdict(&[
            entry("docs/one.md"),
            entry("issues/open/TEST-1.md"),
            entry("issues/open/TEST-2.md"),
            entry("issues/open/TEST-2.md"),
        ])
        .is_err()
    );
    // The docs tree is exact: a missing entry fails, and so does an
    // extra one.
    assert!(verdict(&[]).is_err());
    assert!(verdict(&[entry("docs/one.md"), entry("docs/one.md")]).is_err());
}

#[test]
fn the_live_corpus_carries_no_dead_destination() {
    let inventory = measure();
    let measured = summary(&inventory);
    let unknown: Vec<&(String, String, String)> = inventory
        .entries
        .iter()
        .filter(|(class, _, _)| class == "dead")
        .filter(|(_, source, _)| {
            !inventory
                .frozen_trees
                .iter()
                .any(|tree| source.starts_with(tree.as_str()))
        })
        .collect();
    assert!(
        unknown.is_empty(),
        "a dead destination entered the live corpus; every stored doc link must \
         name an existing file (the archive-bound trees hold frozen records and \
         are exempt):\n{unknown:#?}\n{measured}"
    );
    assert!(
        !inventory.frozen_trees.is_empty(),
        "the archive policy named no archive-bound tree — the exemption would \
         exempt nothing:\n{measured}"
    );
}

// ---------------------------------------------------------------------------
// The archive corpus: every archived record must materialize to markdown that
// re-parses. An archived read renders the effective record to markdown and
// parses that text back, so a record whose History entry spans more than one
// line — a multi-paragraph close reason the acceptance path refuses —
// materializes to a document the parser refuses. The materialized copy
// would shadow the archive record. The pin names every offending id.
//
// The render/parse pair is the reader's own seam, not a stand-in: an archived
// read builds its snapshot from `render_issue` and parses it with
// `parse_issue`. Rendering in memory rather than writing a file keeps the
// corpus check read-only — the on-disk outcome is the same text.
// ---------------------------------------------------------------------------

#[test]
fn archived_records_round_trip_through_markdown() {
    let vault = Vault::discover(&repo_root()).expect("the repository is a vault");
    let records =
        nask_core::archive::closed_effective_records(&vault).expect("effective archive records");
    assert!(
        records.len() > 100,
        "the corpus is present (found {} records)",
        records.len()
    );
    let mut with_history = 0usize;
    let mut unbulleted = Vec::new();
    let mut failures = Vec::new();
    for record in &records {
        let rendered = nask_core::issue::render_issue(record);
        // Non-vacuity: the round trip reaches the History parser only when
        // the corpus carries History entries and the render emits them as
        // bullets. If either went empty, every document would round-trip
        // trivially and this pin would stay green on a broken reader.
        if let Some(first) = record.history.first() {
            with_history += 1;
            let bullet = format!("- {}", first.trim_end());
            if !rendered.lines().any(|line| line == bullet) {
                unbulleted.push(record.id.clone());
            }
        }
        if let Err(error) = nask_core::issue::parse_issue(&format!("{}.md", record.id), &rendered) {
            failures.push(format!("{}: {error}", record.id));
        }
    }
    assert!(
        with_history > 100,
        "the History path is exercised ({with_history} of {} records carry history)",
        records.len()
    );
    assert!(
        unbulleted.is_empty(),
        "the render must place every History entry as a `- ` line — the shape the \
         parser accepts; these records render their entries elsewhere:\n{unbulleted:#?}"
    );
    assert!(
        failures.is_empty(),
        "archived records must materialize to parseable markdown:\n{failures:#?}"
    );
}
