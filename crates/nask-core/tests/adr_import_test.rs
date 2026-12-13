// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! `doc import` and the ADR number space: an imported ADR keeps the number
//! it names, gains the next free one when it names none, and refuses a
//! number another document already claims.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::{Path, PathBuf};

use nask_core::doc::{self, ImportOutcome};
use nask_core::vault::Vault;

fn temp_dir(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-adr-import-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_vault(name: &str) -> Vault {
    Vault::init(&temp_dir(name), "NASK").unwrap()
}

/// A foreign ADR source at a vault-relative path: an `adr`-typed document
/// with the fields the type requires, and an optional `adr:` line.
fn write_adr(vault: &Vault, relative: &str, adr_field: Option<&str>, title: &str) -> PathBuf {
    let path = vault.root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let field = adr_field.map_or_else(String::new, |value| format!("adr: \"{value}\"\n"));
    fs::write(
        &path,
        format!(
            "---\ntype: adr\ntitle: \"{title}\"\nstatus: \"proposed\"\n{field}---\n\n\
             # {title}\n\n## Context\n\ncontext\n"
        ),
    )
    .unwrap();
    path
}

/// The `Converted` parts of one import, or a panic naming the outcome.
fn converted(outcome: ImportOutcome) -> (PathBuf, Option<PathBuf>, Vec<String>, String) {
    let ImportOutcome::Converted {
        path,
        relocated_from,
        added,
        doc_type,
        ..
    } = outcome
    else {
        panic!("expected a conversion, got {outcome:?}");
    };
    (path, relocated_from, added, doc_type)
}

fn field(vault: &Vault, path: &Path) -> Option<String> {
    doc::read_doc(vault, &path.display().to_string())
        .ok()
        .and_then(|doc| doc.field_str("adr"))
}

// ---------------------------------------------------------------------------
// R1: an unnumbered source takes the next free number
// ---------------------------------------------------------------------------

#[test]
fn an_unnumbered_adr_import_takes_the_next_number_and_welds_the_prefix() {
    let vault = init_vault("next-number");
    let source = write_adr(&vault, "docs/foreign-adr.md", None, "Foreign ADR");

    let (path, relocated_from, added, doc_type) =
        converted(doc::import_doc(&vault, &source, false).unwrap());

    assert_eq!(doc_type, "adr");
    assert_eq!(path, vault.docs_dir().join("adr/ADR-0001-foreign-adr.md"));
    assert_eq!(relocated_from.as_deref(), Some(source.as_path()));
    assert!(
        added.contains(&"adr".to_string()),
        "the written field is reported: {added:?}"
    );
    assert!(!source.exists(), "the source path is vacated");
    assert_eq!(
        field(&vault, &path).as_deref(),
        Some("ADR-0001"),
        "the number is written in the frontmatter too"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_imported_adr_advances_the_next_derived_create() {
    let vault = init_vault("advances-create");
    let source = write_adr(&vault, "docs/foreign-adr.md", None, "Foreign ADR");
    doc::import_doc(&vault, &source, false).unwrap();

    let created = doc::create_doc(&vault, "adr", "Next Decision", None).unwrap();
    assert_eq!(
        created.path.file_name().and_then(|name| name.to_str()),
        Some("ADR-0002-next-decision.md"),
        "the import advanced the ledger the create allocates from"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn two_unnumbered_adr_imports_in_one_call_allocate_consecutive_numbers() {
    let vault = init_vault("consecutive");
    let first = write_adr(&vault, "docs/foreign-one.md", None, "Foreign One");
    let second = write_adr(&vault, "docs/foreign-two.md", None, "Foreign Two");

    let mut numbers = Vec::new();
    for source in [&first, &second] {
        let (path, _, _, _) = converted(doc::import_doc(&vault, source, false).unwrap());
        numbers.push(path.file_name().unwrap().to_str().unwrap().to_string());
    }
    assert_eq!(
        numbers,
        vec![
            "ADR-0001-foreign-one.md".to_string(),
            "ADR-0002-foreign-two.md".to_string()
        ],
        "one call allocates consecutive numbers"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_unnumbered_adr_import_keeps_the_source_stem_verbatim() {
    let vault = init_vault("verbatim-stem");
    let source = write_adr(&vault, "docs/Foreign ADR Draft.md", None, "Foreign ADR");

    let (path, _, _, _) = converted(doc::import_doc(&vault, &source, false).unwrap());
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("ADR-0001-Foreign ADR Draft.md"),
        "the source's own stem is welded on, never slug-rewritten"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_import_dry_run_reports_the_planned_name_and_writes_nothing() {
    let vault = init_vault("dry-run");
    let source = write_adr(&vault, "docs/foreign-adr.md", None, "Foreign ADR");
    let before = fs::read(&source).unwrap();

    let outcome = doc::import_doc(&vault, &source, true).unwrap();
    let (path, relocated_from, added, _) = converted(outcome);
    assert_eq!(path, vault.docs_dir().join("adr/ADR-0001-foreign-adr.md"));
    assert_eq!(relocated_from.as_deref(), Some(source.as_path()));
    assert!(added.contains(&"adr".to_string()), "{added:?}");
    assert_eq!(fs::read(&source).unwrap(), before, "nothing is written");
    assert!(
        !vault
            .docs_dir()
            .join("adr/ADR-0001-foreign-adr.md")
            .exists(),
        "a plan is not a reservation"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_marker_is_case_insensitive_in_the_name_and_the_field() {
    let vault = init_vault("case-insensitive");
    let source = write_adr(&vault, "docs/adr-0003-x.md", Some("adr-0003"), "Mixed Case");

    let (path, _, added, _) = converted(doc::import_doc(&vault, &source, false).unwrap());
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("ADR-0003-x.md"),
        "the marker is canonicalised, the stem kept"
    );
    assert_eq!(field(&vault, &path).as_deref(), Some("ADR-0003"));
    assert!(
        added.contains(&"adr".to_string()),
        "the field was rewritten canonically: {added:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_bare_four_digit_source_name_is_not_a_claim() {
    let vault = init_vault("bare-digits");
    let source = write_adr(&vault, "docs/0003-x.md", None, "Bare Digits");

    let (path, _, _, _) = converted(doc::import_doc(&vault, &source, false).unwrap());
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("ADR-0001-0003-x.md"),
        "a bare four-digit name is not a claim, so the source allocates"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// R2: a claimed number refuses; it is never renumbered
// ---------------------------------------------------------------------------

#[test]
fn an_adr_import_naming_a_taken_number_is_refused_with_the_source_untouched() {
    let vault = init_vault("taken-number");
    let holder = write_adr(
        &vault,
        "docs/adr/ADR-0007-other.md",
        Some("ADR-0007"),
        "Other",
    );
    let source = write_adr(&vault, "docs/ADR-0007-mine.md", None, "Mine");
    let before = fs::read(&source).unwrap();
    let linker = vault.docs_dir().join("misc/linker.md");
    fs::create_dir_all(linker.parent().unwrap()).unwrap();
    fs::write(&linker, "# Linker\n\n[adr](../ADR-0007-mine.md)\n").unwrap();
    let linker_before = fs::read_to_string(&linker).unwrap();

    let error =
        doc::import_doc(&vault, &source, false).expect_err("a claimed number refuses the import");
    let message = error.to_string();
    assert!(
        message.contains("ADR-0007"),
        "the claim is named: {message}"
    );
    assert!(
        message.contains("already holds"),
        "the refusal names the holder's relation: {message}"
    );
    assert!(
        message.contains(
            &holder
                .strip_prefix(&vault.root)
                .unwrap()
                .to_string_lossy()
                .to_string()
        ),
        "the holding document is named: {message}"
    );
    assert!(
        message.contains("import it again"),
        "the remedy is stated: {message}"
    );
    assert_eq!(
        fs::read(&source).unwrap(),
        before,
        "the source is untouched"
    );
    assert!(
        !vault.docs_dir().join("adr/ADR-0007-mine.md").exists(),
        "no destination file is written"
    );
    assert_eq!(
        fs::read_to_string(&linker).unwrap(),
        linker_before,
        "no inbound link is rewritten"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_import_naming_a_number_claimed_by_a_frontmatter_field_is_refused() {
    let vault = init_vault("field-claimed");
    write_adr(&vault, "docs/adr/other.md", Some("ADR-0004"), "Other");
    let source = write_adr(&vault, "docs/ADR-0004-mine.md", None, "Mine");

    let error =
        doc::import_doc(&vault, &source, false).expect_err("a field claim reserves the number");
    assert!(
        error.to_string().contains("ADR-0004"),
        "the claim is named: {error}"
    );
    assert!(source.exists(), "the source stays");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_import_with_two_disagreeing_claims_is_refused() {
    let vault = init_vault("disagreeing");
    let source = write_adr(&vault, "docs/ADR-0002-mine.md", Some("ADR-0005"), "Mine");
    let before = fs::read(&source).unwrap();

    let error =
        doc::import_doc(&vault, &source, false).expect_err("two identities in one document refuse");
    let message = error.to_string();
    assert!(
        message.contains("ADR-0002") && message.contains("ADR-0005"),
        "both claims are named: {message}"
    );
    assert!(
        message.contains("make the two agree"),
        "the remedy is stated: {message}"
    );
    assert_eq!(fs::read(&source).unwrap(), before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_import_refusal_is_identical_on_a_second_run() {
    let vault = init_vault("stable-refusal");
    write_adr(
        &vault,
        "docs/adr/ADR-0007-other.md",
        Some("ADR-0007"),
        "Other",
    );
    let source = write_adr(&vault, "docs/ADR-0007-mine.md", None, "Mine");

    let first = doc::import_doc(&vault, &source, false).expect_err("the first run refuses");
    let second = doc::import_doc(&vault, &source, false).expect_err("the second run refuses");
    assert_eq!(first.to_string(), second.to_string(), "the state is stable");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// R3: a free number is adopted, in sequence or out
// ---------------------------------------------------------------------------

#[test]
fn an_adr_import_above_the_high_water_mark_keeps_its_number() {
    let vault = init_vault("above-mark");
    write_adr(
        &vault,
        "docs/adr/ADR-0007-seed.md",
        Some("ADR-0007"),
        "Seed",
    );
    let source = write_adr(&vault, "docs/ADR-0042-mine.md", None, "Mine");

    let (path, _, _, _) = converted(doc::import_doc(&vault, &source, false).unwrap());
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("ADR-0042-mine.md"),
        "a free number above the mark keeps its value"
    );
    assert_eq!(field(&vault, &path).as_deref(), Some("ADR-0042"));

    let created = doc::create_doc(&vault, "adr", "After Adopt", None).unwrap();
    assert_eq!(
        created.path.file_name().and_then(|name| name.to_str()),
        Some("ADR-0043-after-adopt.md"),
        "the adopted number becomes the high-water mark"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_import_below_the_high_water_mark_keeps_its_number() {
    let vault = init_vault("below-mark");
    write_adr(
        &vault,
        "docs/adr/ADR-0007-seed.md",
        Some("ADR-0007"),
        "Seed",
    );
    let source = write_adr(&vault, "docs/ADR-0003-mine.md", None, "Mine");

    let (path, _, _, _) = converted(doc::import_doc(&vault, &source, false).unwrap());
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("ADR-0003-mine.md"),
        "a free number below the mark keeps its value; no gap-filling"
    );
    assert_eq!(
        field(&vault, &path).as_deref(),
        Some("ADR-0003"),
        "the field spells the number the name carries"
    );

    let created = doc::create_doc(&vault, "adr", "After Gap", None).unwrap();
    assert_eq!(
        created.path.file_name().and_then(|name| name.to_str()),
        Some("ADR-0008-after-gap.md"),
        "the gap stays a gap"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// R4: the guide states the rule
// ---------------------------------------------------------------------------

#[test]
fn the_import_guide_states_that_an_adr_number_survives_the_import() {
    // The page is hard-wrapped, so the prose is compared with its line
    // breaks collapsed.
    let guide = include_str!("../resources/guides/guide/docs.md")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        guide.contains("An ADR's number travels with the document."),
        "the Import page carries the ADR paragraph"
    );
    assert!(
        guide.contains("a source that names none takes the next free number"),
        "the allocation rule is stated"
    );
    assert!(
        guide.contains("Numbers are unique and never reused"),
        "the uniqueness rule is stated"
    );
}
