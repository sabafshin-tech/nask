// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Standards document tests.
//!
//! The field-name mapping in `docs/standards.md` is the normative
//! reference for the OSLC-CM-aligned naming convention. These tests keep
//! it honest:
//!
//! - the mapping table parses (3-cell rows, known actions only) and
//!   covers every field of the `Issue` record (the JSONL archive line
//!   carries the same fields);
//! - the README carries the standards posture summary and points at the
//!   mapping document.
use std::fs;
use std::path::PathBuf;

/// The workspace root: `crates/nask-core/../../` from the manifest dir.
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn read_workspace_file(relative: &str) -> String {
    let path = workspace_root().join(relative);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// Every field of the issue record — frontmatter keys and the JSONL
/// archive line serialize the same struct, so the mapping must cover all
/// of them.
const ISSUE_FIELDS: &[&str] = &[
    "id",
    "title",
    "type",
    "parent",
    "status",
    "priority",
    "labels",
    "created_at",
    "updated_at",
    "body",
    "history",
];

const NOTE_FIELDS: &[&str] = &["id", "title", "type", "created", "updated"];

/// The `Action` column's closed vocabulary. The mapping table is
/// machine-checkable: every row's action is one of these tokens, and a
/// genuinely unknown action is rejected. The vocabulary is the doc's own
/// — `keep` (name already conventional), `alias` (rename with an alias
/// layer), `rename` (rename without an alias layer), `rebase` (the
/// field's value scale is re-based), `add` (a declared target field not
/// yet landed). Explanations belong in the conventional-name cell, never
/// in the action cell.
const ACTION_VOCABULARY: &[&str] = &["keep", "alias", "rename", "rebase", "add"];

/// Extract the first table whose header row contains `anchor`, as rows of
/// trimmed cells. The doc uses `| a | b | c |` rows with a `| --- |`
/// separator line.
fn parse_table(text: &str, anchor: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut in_table = false;
    let mut seen_header = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('|') {
            let cells: Vec<String> = line
                .trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_string())
                .collect();
            if !seen_header && cells.iter().any(|c| c.contains(anchor)) {
                in_table = true;
                seen_header = true;
                continue;
            }
            if in_table
                && cells
                    .iter()
                    .all(|c| c.chars().all(|ch| ch == '-' || ch == ':'))
            {
                continue; // separator row
            }
            if in_table {
                rows.push(cells);
            }
        } else if in_table {
            break;
        }
    }
    rows
}

#[test]
fn issue_field_mapping_table_parses_and_covers_every_field() {
    let doc = read_workspace_file("docs/standards.md");
    let rows = parse_table(&doc, "Current field");
    assert!(
        rows.len() >= ISSUE_FIELDS.len(),
        "the mapping table must carry one row per issue field (found {})",
        rows.len()
    );

    let mut covered: Vec<String> = Vec::new();
    for row in &rows {
        assert_eq!(
            row.len(),
            3,
            "mapping rows must be `current | conventional | action`: {row:?}"
        );
        let current = row[0].trim_matches('`').to_string();
        let action = row[2].trim_matches('`').to_string();
        assert!(
            ACTION_VOCABULARY.contains(&action.as_str()),
            "action for {current} must be one of {ACTION_VOCABULARY:?}, got {action:?}"
        );
        covered.push(current);
    }

    for field in ISSUE_FIELDS {
        assert!(
            covered.iter().any(|c| c == field),
            "the mapping must cover the issue field {field:?} (found {covered:?})"
        );
    }

    // No rename is adopted without alias support: the alias policy
    // section must be present when any row says rename.
    let any_rename = rows.iter().any(|row| row[2].trim_matches('`') == "rename");
    if any_rename {
        assert!(
            doc.contains("write canonical, read both"),
            "a rename requires the alias policy (write canonical, read both)"
        );
    }
}

#[test]
fn doc_field_mapping_table_parses_and_covers_every_field() {
    let doc = read_workspace_file("docs/standards.md");
    // The doc table is the second table in the Field-name mapping
    // section; find it after the issue table by locating the doc-table
    // header line.
    let doc_section = doc.split("Doc frontmatter fields").nth(1).unwrap_or("");
    let doc_rows = parse_table(doc_section, "Current field");
    assert!(
        !doc_rows.is_empty(),
        "the doc mapping table must exist after the doc-fields header"
    );
    for row in &doc_rows {
        assert_eq!(row.len(), 3, "doc mapping rows must be 3 cells: {row:?}");
        let action = row[2].trim_matches('`').to_string();
        assert!(
            ACTION_VOCABULARY.contains(&action.as_str()),
            "doc action must be one of {ACTION_VOCABULARY:?}: {row:?}"
        );
    }
    let covered: Vec<&str> = doc_rows
        .iter()
        .map(|row| row[0].trim_matches('`'))
        .collect();
    for field in NOTE_FIELDS {
        assert!(
            covered.contains(field),
            "the doc mapping must cover {field:?} (found {covered:?})"
        );
    }
}

#[test]
fn readme_has_standards_posture_section_and_mapping_pointer() {
    let readme = read_workspace_file("README.md");
    for fragment in [
        "## Standards posture",
        "## Field-name mapping",
        "docs/standards.md",
    ] {
        assert!(
            readme.contains(fragment),
            "README must contain {fragment:?}"
        );
    }
}

#[test]
fn readme_documents_archive_gitignore_decision() {
    let readme = read_workspace_file("README.md");
    assert!(
        readme.contains("trash.jsonl") && readme.contains("gitignored"),
        "README must document which archive files are tracked vs ignored"
    );
}

/// The `oslc_cm:State` extension table in `docs/standards.md` is the
/// recorded mapping; it must mirror the core table (`nask_core::oslc`),
/// carry the refinement marker on the refining statuses, and state the
/// extension convention.
#[test]
fn state_value_mapping_table_matches_the_core() {
    use nask_core::issue::ALL_STATUSES;
    use nask_core::oslc::StatePredicate;

    let doc = read_workspace_file("docs/standards.md");
    let section = doc
        .split("### The `oslc_cm:State` extension")
        .nth(1)
        .unwrap_or_else(|| panic!("the state-value extension section exists"));
    let rows = parse_table(section, "nask state");
    assert_eq!(
        rows.len(),
        ALL_STATUSES.len() + 1,
        "one row per status plus the no-counterpart row: {rows:?}"
    );

    // Cell helpers: the state name is the backticked token; `—` is none.
    let state_of = |cell: &str| -> Option<(String, bool)> {
        let mut parts = cell.split('`');
        let _empty = parts.next();
        parts
            .next()
            .map(|name| (name.to_string(), cell.contains("(refined)")))
    };

    for status in ALL_STATUSES {
        let row = rows
            .iter()
            .find(|row| row[0].trim_matches('`') == status.to_string())
            .unwrap_or_else(|| panic!("the mapping table covers {status}: {rows:?}"));
        assert_eq!(row.len(), 3, "mapping rows are 3 cells: {row:?}");
        let expected = status.oslc_state().map(|state| state.as_str().to_string());
        match (&expected, state_of(&row[1])) {
            (None, None) => {}
            (Some(expected), Some((recorded, refined))) => {
                assert_eq!(&recorded, expected, "the recorded state of {status}");
                assert_eq!(
                    refined,
                    status.oslc_state().is_some() && recorded == "Reviewed",
                    "{status}: the refinement marker is carried exactly on the Reviewed refines"
                );
            }
            (expected, recorded) => {
                panic!("{status}: expected {expected:?}, recorded {recorded:?}")
            }
        }
    }

    // The no-counterpart row: `Verified` is recorded, mapped to no status.
    assert!(
        rows.iter()
            .any(|row| row[0].trim_matches('`') == "—" && row[1].contains("Verified")),
        "the `Verified` no-counterpart row exists: {rows:?}"
    );

    // The extension convention and the predicate statement are stated.
    for fragment in [
        "skos:narrower",
        "owl:sameAs",
        "inProgress ⇒ ¬fixed ∧ ¬closed",
    ] {
        assert!(
            section.contains(fragment),
            "the section must state {fragment:?}"
        );
    }
    for predicate in StatePredicate::ALL {
        assert!(
            section.contains(predicate.wire_name()),
            "the section must name the {} predicate",
            predicate.wire_name()
        );
    }
}

#[test]
fn readme_adr_policy_docs_only_and_convention() {
    // ADR policy: decisions live only as docs — the README must not
    // advertise a decision-adr issue template, and must document
    // the docs/adr/ADR-NNNN naming + the bidirectional linking convention
    // (issue side: wikilink, graph-resolved and archive-aware; ADR side:
    // wikilink for issue refs — [[PREFIX-xxxx]] — per the compaction-stable
    // link strategy).
    let readme = read_workspace_file("README.md");
    assert!(
        !readme.contains("decision-adr"),
        "README must not advertise the removed decision-adr issue template"
    );
    for fragment in [
        "docs/adr/ADR-NNNN-kebab-case-title.md",
        "Related decision: [[docs/adr/ADR-NNNN-kebab-case-title]]",
        "Related issues: [[PREFIX-xxxx]]",
    ] {
        assert!(
            readme.contains(fragment),
            "README must document the ADR convention {fragment:?}"
        );
    }
}

/// The issue `type` class table in `docs/standards.md` is the recorded
/// mapping; it must mirror the core table (`nask_core::oslc`), carry an
/// extension row for every built-in type with no standard class, record
/// the standard classes with no nask type, and state `rdf:type` as the
/// kind carrier.
#[test]
fn type_class_mapping_table_matches_the_core() {
    use nask_core::oslc::{BUILT_IN_TYPE_CLASSES, OslcTypeClass};

    let doc = read_workspace_file("docs/standards.md");
    let section = doc
        .split("### The issue `type` classes")
        .nth(1)
        .unwrap_or_else(|| panic!("the type-class section exists"));
    let rows = parse_table(section, "nask type");
    assert_eq!(
        rows.len(),
        BUILT_IN_TYPE_CLASSES.len() + 1,
        "one row per built-in type plus the no-counterpart row: {rows:?}"
    );

    // The class cell carries the backticked `oslc_cm:<Class>` token; a
    // cell with no backticked token is a declared extension.
    let class_of = |cell: &str| -> Option<String> {
        let mut parts = cell.split('`');
        let _unused = parts.next();
        parts.next().map(str::to_string)
    };

    for (name, expected) in BUILT_IN_TYPE_CLASSES {
        let row = rows
            .iter()
            .find(|row| row[0].trim_matches('`') == *name)
            .unwrap_or_else(|| panic!("the type table covers {name}: {rows:?}"));
        assert_eq!(row.len(), 3, "type rows are 3 cells: {row:?}");
        match (expected, class_of(&row[1])) {
            (Some(class), Some(recorded)) => assert_eq!(
                recorded,
                format!("oslc_cm:{class}"),
                "the recorded class of {name}"
            ),
            (None, None) => {}
            (expected, recorded) => {
                panic!("{name}: expected {expected:?}, recorded {recorded:?}")
            }
        }
    }

    // The recorded class set is exactly the core's: the doc records no
    // class nask does not map onto (and misses none).
    let mut recorded: Vec<String> = rows
        .iter()
        .filter(|row| row[0].trim_matches('`') != "—")
        .filter_map(|row| class_of(&row[1]))
        .collect();
    let mut expected: Vec<String> = OslcTypeClass::ALL
        .iter()
        .map(|class| format!("oslc_cm:{class}"))
        .collect();
    recorded.sort();
    expected.sort();
    assert_eq!(recorded, expected, "the recorded class set");

    // The no-counterpart row: the standard classes with no nask type are
    // recorded, not forced (nask expresses review as a state).
    assert!(
        rows.iter().any(|row| row[0].trim_matches('`') == "—"
            && row[1].contains("ReviewTask")
            && row[1].contains("ChangeNotice")),
        "the ReviewTask/ChangeNotice no-counterpart row exists: {rows:?}"
    );

    // Kind is carried by `rdf:type`, and the record says so.
    assert!(
        section.contains("`rdf:type`"),
        "the section states the kind carrier"
    );
}

/// The OSLC-CM citation discipline: the two terms the standard deprecates
/// are never cited as nask's own. Every mention of `dcterms:type` or the
/// archaic `oslc_cm:status` in the posture (the standards doc and the
/// `AGENTS.md` normative line) must carry the deprecation note on the
/// same line, and the non-deprecated carriers are named.
#[test]
fn deprecated_terms_appear_only_in_deprecation_notes() {
    for file in ["docs/standards.md", "AGENTS.md"] {
        let text = read_workspace_file(file);
        for line in text.lines() {
            for term in ["dcterms:type", "oslc_cm:status"] {
                if line.contains(term) {
                    assert!(
                        line.contains("deprecat") || line.contains("archaic"),
                        "{file}: {term:?} must carry its deprecation note on the same \
                         line — it is never cited as nask's own posture: {line:?}"
                    );
                }
            }
        }
    }

    let doc = read_workspace_file("docs/standards.md");
    assert!(
        doc.contains("`rdf:type`") && doc.contains("`oslc_cm:state`"),
        "the posture names the non-deprecated carriers (`rdf:type`, `oslc_cm:state`)"
    );
}
