// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Typed doc CRUD tests.
//!
//! Contract under test:
//! - `create_doc` renders a template (or uses the body override), fills
//!   the auto fields (`id`, `created`, `updated`), validates against the
//!   vault schema, and writes to a slugged path under `docs/`.
//! - The obsolete derived keys (`content_hash`, `word_count`) are never
//!   emitted and are stripped from files that still carry them
//!   (strip-on-write normalisation).
//! - Mandatory schema fields that the user did not provide and that have
//!   no built-in default produce a loud error listing them.
//! - `read_doc` resolves by path, file stem, or frontmatter id;
//!   `list_docs` filters by type and sorts by path; `delete_doc` moves
//!   the file to `docs/.trash/`.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::conformance;
use nask_core::doc::{self, DocError};
use nask_core::edit_ops::SpanOwnership;
use nask_core::parse;
use nask_core::schema::{self, SchemaError};
use nask_core::template::TemplateError;
use nask_core::vault::Vault;
use serde_yaml::{Mapping, Value};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-doc-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_vault(name: &str) -> Vault {
    let dir = temp_dir(name);
    Vault::init(&dir, "NASK").unwrap()
}

fn fm_str(fm: &Mapping, key: &str) -> String {
    fm.get(Value::String(key.to_string()))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[test]
fn create_writes_slugged_file_with_all_auto_fields() {
    let vault = init_vault("create");
    let doc = doc::create_doc(&vault, "doc", "Hello World", None).unwrap();
    assert_eq!(doc.path, vault.docs_dir().join("knowledge/hello-world.md"));
    assert!(doc.path.is_file());

    let fm = doc.doc.frontmatter.as_ref().expect("frontmatter present");
    for key in ["id", "type", "title", "created", "updated"] {
        assert!(
            fm.contains_key(Value::String(key.to_string())),
            "missing {key}"
        );
    }
    // The obsolete derived keys are never emitted.
    for key in ["content_hash", "word_count"] {
        assert!(
            !fm.contains_key(Value::String(key.to_string())),
            "{key} must not be emitted"
        );
    }
    assert_eq!(fm_str(fm, "type"), "doc");
    assert_eq!(fm_str(fm, "title"), "Hello World");
    let id = fm_str(fm, "id");
    assert!(id.starts_with("NASK-"), "unexpected id {id}");
    assert_eq!(
        id.len(),
        "NASK-xxxxxx".len(),
        "new vaults default to 6-char ids"
    );
    assert_ne!(fm_str(fm, "created"), "");
    assert_ne!(fm_str(fm, "updated"), "");

    // Body came from the built-in doc template.
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(text.contains("## Summary"), "{text}");
    assert!(text.contains("## Details"), "{text}");
    assert!(text.contains("## Related"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

/// A doc title that folds to a Windows-reserved device name is guarded at
/// the stem, so the file can exist on every supported filesystem
/// (`docs/nul.md` cannot check out on Windows).
#[test]
fn create_doc_guards_reserved_device_name_titles() {
    let vault = init_vault("device-name");
    let doc = doc::create_doc(&vault, "doc", "NUL", None).unwrap();
    assert_eq!(doc.path, vault.docs_dir().join("knowledge/nul-file.md"));
    assert!(doc.path.is_file());
    let fm = doc.doc.frontmatter.as_ref().expect("frontmatter present");
    assert_eq!(fm_str(fm, "title"), "NUL");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// id width: every id is 6 chars (no width detection)
// ---------------------------------------------------------------------------

#[test]
fn create_doc_always_uses_six_char_ids() {
    let vault = init_vault("id-width");
    // A pre-existing 4-char doc id never narrows the generated width.
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(
        vault.docs_dir().join("old.md"),
        "---\nid: NASK-ab12\ntitle: old\n---\n\nbody\n",
    )
    .unwrap();

    let doc = doc::create_doc(&vault, "doc", "New doc", None).unwrap();
    let id = fm_str(doc.doc.frontmatter.as_ref().expect("frontmatter"), "id");
    assert_eq!(id.len(), "NASK-xxxxxx".len(), "unexpected id {id}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn research_note_lands_in_category_subdir() {
    let vault = init_vault("research-category");
    // Explicit category: docs/research/<category>/<slug>.md.
    let doc = doc::create_doc_with(
        &vault,
        "research-note",
        "Notes on X",
        None,
        Some("standards"),
    )
    .unwrap();
    assert_eq!(
        doc.path,
        vault
            .docs_dir()
            .join("research")
            .join("standards")
            .join("notes-on-x.md")
    );
    let fm = doc.doc.frontmatter.as_ref().expect("frontmatter");
    assert_eq!(fm_str(fm, "category"), "standards");
    // Without a category, derive from the default subdir (projects).
    let doc = doc::create_doc_with(&vault, "research-note", "Notes on Y", None, None).unwrap();
    assert_eq!(
        doc.path,
        vault
            .docs_dir()
            .join("research")
            .join("projects")
            .join("notes-on-y.md")
    );
    let fm = doc.doc.frontmatter.as_ref().expect("frontmatter");
    assert_eq!(fm_str(fm, "category"), "projects");
    // The doc resolves by stem from the nested path.
    let by_stem = doc::read_doc(&vault, "notes-on-y").unwrap();
    assert_eq!(by_stem.path, doc.path);
    // Non-research types land in their family directory.
    let plain = doc::create_doc_with(&vault, "doc", "Plain", None, Some("standards")).unwrap();
    assert_eq!(plain.path, vault.docs_dir().join("knowledge/plain.md"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn research_note_category_is_mandatory_in_default_schema() {
    let schema_text = fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/schemas/default.yaml"),
    )
    .unwrap();
    let schema = nask_core::schema::parse_schema(&schema_text).unwrap();
    let research_note = &schema.doc_types["research-note"];
    let category = &research_note.fields["category"];
    assert_eq!(
        category.kind,
        nask_core::schema::FieldKind::Mandatory,
        "research-note conformance requires category"
    );
    assert_eq!(
        category.field_type,
        Some(nask_core::schema::FieldType::String)
    );
    // The template carries the category placeholder.
    let source = nask_core::template::resolve_template(
        &Vault {
            root: std::path::Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf(),
            prefix: "NASK".to_string(),
            paths: nask_core::vault::PathsConfig::default(),
        },
        "research-note",
    )
    .unwrap();
    assert!(source.contains("category"), "{source}");
}

#[test]
fn create_doc_never_reuses_an_existing_id() {
    // Two docs created in the same second would share a seed; the second
    // create must re-derive rather than write a duplicate id. The slug
    // collision guard redirects same-title docs to id-based filenames, so
    // this exercises the full path for distinct titles in one second.
    let vault = init_vault("doc-id-unique");
    let mut seen = std::collections::HashSet::new();
    for title in ["Doc A", "Doc B", "Doc C", "Doc D", "Doc E"] {
        let doc = doc::create_doc(&vault, "doc", title, None).unwrap();
        let id = fm_str(doc.doc.frontmatter.as_ref().expect("frontmatter"), "id");
        assert!(seen.insert(id.clone()), "duplicate doc id {id}");
        assert!(doc.path.is_file(), "doc file must exist");
    }
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// bundled doc templates
// ---------------------------------------------------------------------------

#[test]
fn create_doc_from_bundled_docs_template_parses_frontmatter() {
    let vault = init_vault("bundled-adr");
    let doc = doc::create_doc(&vault, "adr", "Adopt ZFS", None).unwrap();

    // Template frontmatter is parsed into doc frontmatter — never leaked
    // into the body.
    let fm = doc.doc.frontmatter.as_ref().expect("frontmatter");
    assert_eq!(fm_str(fm, "status"), "proposed");
    assert_eq!(fm_str(fm, "type"), "adr");
    assert_eq!(fm_str(fm, "title"), "Adopt ZFS");
    assert!(
        !fm_str(fm, "date").is_empty(),
        "date must be filled from the creation timestamp"
    );

    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(text.contains("### Context"), "{text}");
    assert!(text.contains("## Adopt ZFS"), "{text}");
    // The template's frontmatter was consumed — the body carries no
    // second frontmatter block and no `{{ }}` placeholders.
    let body = &doc.doc.body;
    assert!(
        !body.trim_start().starts_with("---"),
        "frontmatter must not leak into the body: {body}"
    );
    assert!(!text.contains("{{ title }}"), "placeholder leaked: {text}");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// ADR path convention: decisions live only as docs at
// `docs/adr/ADR-NNNN-<slug>.md` with a sequential number.
// ---------------------------------------------------------------------------

#[test]
fn adr_docs_land_in_docs_adr_with_sequential_numbers() {
    let vault = init_vault("adr-convention");
    let first = doc::create_doc(&vault, "adr", "My Decision", None).unwrap();
    assert_eq!(
        first.path,
        vault.docs_dir().join("adr").join("ADR-0001-my-decision.md")
    );
    assert!(first.path.is_file());
    let fm = first.doc.frontmatter.as_ref().expect("frontmatter");
    assert_eq!(
        fm_str(fm, "adr"),
        "ADR-0001",
        "the adr frontmatter carries the real number"
    );

    // The second ADR in the same vault gets the next number.
    let second = doc::create_doc(&vault, "adr", "Another Choice", None).unwrap();
    assert_eq!(
        second.path,
        vault
            .docs_dir()
            .join("adr")
            .join("ADR-0002-another-choice.md")
    );
    let fm2 = second.doc.frontmatter.as_ref().expect("frontmatter");
    assert_eq!(fm_str(fm2, "adr"), "ADR-0002");

    // The ADR resolves by its numbered stem and by path.
    let by_stem = doc::read_doc(&vault, "ADR-0001-my-decision").unwrap();
    assert_eq!(by_stem.path, first.path);
    let by_path = doc::read_doc(&vault, "docs/adr/ADR-0001-my-decision.md").unwrap();
    assert_eq!(by_path.path, first.path);

    // Non-adr types land in their family directory.
    let plain = doc::create_doc(&vault, "doc", "Plain Doc", None).unwrap();
    assert_eq!(plain.path, vault.docs_dir().join("knowledge/plain-doc.md"));

    // Duplicate ADR titles are rejected even though the numbered file
    // name would differ — numbering must not hide duplicates.
    match doc::create_doc(&vault, "adr", "My Decision", None) {
        Err(DocError::Exists(path)) => assert!(
            path.ends_with("ADR-0001-my-decision.md"),
            "Exists must point at the existing ADR: {path:?}"
        ),
        other => panic!("duplicate ADR title must error with Exists, got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// The create path allocates its target path by checking `path.exists()`
/// and then writing, with no lock spanning the two steps. Same-title
/// callers, each with its own vault handle, released by one barrier:
/// exactly one create may win, every loser must fail loud with `Exists`,
/// and the file on disk must carry the winner's id — a loser's read-back
/// must never describe the survivor.
#[test]
fn concurrent_same_title_doc_creates_never_clobber() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    const CALLERS: usize = 16;
    let root = nask_core::test_support::scratch_path(format!(
        "nask-doc-create-race-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").unwrap();

    let start = Arc::new(Barrier::new(CALLERS));
    let mut callers = Vec::with_capacity(CALLERS);
    for _ in 0..CALLERS {
        let root = root.clone();
        let start = Arc::clone(&start);
        callers.push(thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            start.wait();
            doc::create_doc(&vault, "doc", "Pooled", None)
        }));
    }
    let results: Vec<Result<doc::Doc, DocError>> = callers
        .into_iter()
        .map(|caller| caller.join().expect("caller thread"))
        .collect();

    let mut winners: Vec<(std::path::PathBuf, String)> = Vec::new();
    let mut exists_failures = 0usize;
    let mut unexpected: Vec<String> = Vec::new();
    for result in results {
        match result {
            Ok(doc) => {
                let id = doc.field_str("id").expect("created doc carries an id");
                winners.push((doc.path, id));
            }
            Err(DocError::Exists(_)) => exists_failures += 1,
            Err(other) => unexpected.push(other.to_string()),
        }
    }
    assert_eq!(
        winners.len(),
        1,
        "exactly one same-title create may win: {winners:?}"
    );
    assert_eq!(
        exists_failures,
        CALLERS - 1,
        "every loser fails loud with Exists (unexpected: {unexpected:?})"
    );
    assert!(
        unexpected.is_empty(),
        "no other error class: {unexpected:?}"
    );

    // The one file on disk carries the winner's id.
    let (winner_path, winner_id) = &winners[0];
    let vault = Vault::discover(&root).expect("discover vault");
    let on_disk = doc::read_doc(&vault, "pooled").expect("the winning file is readable");
    assert_eq!(
        on_disk.field_str("id").as_deref(),
        Some(winner_id.as_str()),
        "the on-disk file must be the winner's record, not a loser's read-back"
    );
    assert_eq!(&on_disk.path, winner_path);
    let winner_directory = winner_path.parent().expect("the winner has a directory");
    let files = fs::read_dir(winner_directory)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .ok()
                .and_then(|entry| entry.path().extension().map(|ext| ext == "md"))
                .unwrap_or(false)
        })
        .count();
    assert_eq!(files, 1, "one file only, never a clobbered pair");
    fs::remove_dir_all(&root).ok();
}

/// ADR numbers derive from a directory scan (`adr_sequence`), so
/// concurrent ADR creates must serialise on that scan: every create
/// succeeds and every number allocated is distinct.
#[test]
fn concurrent_adr_creates_allocate_distinct_numbers() {
    use std::collections::HashSet;
    use std::sync::{Arc, Barrier};
    use std::thread;

    const CALLERS: usize = 12;
    let root =
        nask_core::test_support::scratch_path(format!("nask-doc-adr-race-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").unwrap();

    let start = Arc::new(Barrier::new(CALLERS));
    let mut callers = Vec::with_capacity(CALLERS);
    for index in 0..CALLERS {
        let root = root.clone();
        let start = Arc::clone(&start);
        callers.push(thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            start.wait();
            doc::create_doc(&vault, "adr", &format!("Decision {index}"), None)
        }));
    }
    let results: Vec<Result<doc::Doc, DocError>> = callers
        .into_iter()
        .map(|caller| caller.join().expect("caller thread"))
        .collect();

    let mut numbers: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for result in results {
        match result {
            Ok(doc) => {
                let name = doc
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_string();
                let number = name
                    .strip_prefix("ADR-")
                    .and_then(|rest| rest.split_once('-').map(|(digits, _)| digits.to_string()))
                    .expect("an ADR stem carries ADR-NNNN-slug");
                numbers.push(number);
            }
            Err(error) => failures.push(error.to_string()),
        }
    }
    assert!(
        failures.is_empty(),
        "concurrent ADR creates must not fail: {failures:?}"
    );
    let distinct: HashSet<&String> = numbers.iter().collect();
    assert_eq!(
        distinct.len(),
        CALLERS,
        "ADR numbers must be distinct across concurrent creates: {numbers:?}"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn create_doc_runbook_works_with_bundled_template() {
    let vault = init_vault("bundled-runbook");
    let doc = doc::create_doc(&vault, "runbook", "Outage runbook", None).unwrap();
    let fm = doc.doc.frontmatter.as_ref().expect("frontmatter");
    assert_eq!(fm_str(fm, "type"), "runbook");
    assert_eq!(fm_str(fm, "status"), "draft");
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(text.contains("## Symptoms and signals"), "{text}");
    assert!(text.contains("## Escalation path"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_doc_bug_report_is_refused_as_a_retired_doc_type() {
    // `bug-report` is not a doc type: bug reports are tracker issues only.
    let vault = init_vault("retired-bug-report-create");
    let err = doc::create_doc(&vault, "bug-report", "Crash on login", None)
        .expect_err("bug-report is no longer a doc type");
    let message = err.to_string();
    assert!(
        message.contains("unknown doc type: bug-report"),
        "{message}"
    );
    assert!(message.contains("valid types:"), "{message}");
    // The list filter refuses the retired name with the doc-type
    // validation error naming the valid types.
    let err = doc::validate_doc_type(&vault, "bug-report").expect_err("retired list filter");
    let message = err.to_string();
    assert!(
        message.contains("unknown doc type \"bug-report\""),
        "{message}"
    );
    assert!(message.contains("valid types:"), "{message}");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Auto ## History (fixed at END, types lacking a revision-history section)
// ---------------------------------------------------------------------------

#[test]
fn create_doc_appends_auto_history_with_created_entry() {
    let vault = init_vault("auto-history");
    let doc = doc::create_doc(&vault, "doc", "Tracked", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    // ## History is the last section, with the issue-style bullet
    // `- <ts> created` (RFC3339).
    assert!(text.contains("## History"), "History section: {text}");
    let created = fm_str(doc.doc.frontmatter.as_ref().unwrap(), "created");
    assert!(
        text.contains(&format!("- {created} created")),
        "created entry: {text}"
    );
    assert!(
        text.ends_with("</details>\n"),
        "folded History must be the last section: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_doc_skips_auto_history_for_revision_history_types() {
    // protocol and research-brief carry their own revision-history
    // section, so the auto ## History must not be appended (per-type
    // rule: types whose templates already have a revision history).
    for (doc_type, name) in [("protocol", "Recovery"), ("research-brief", "ZFS research")] {
        let vault = init_vault(&format!("no-history-{doc_type}"));
        let doc = doc::create_doc(&vault, doc_type, name, None).unwrap();
        let text = fs::read_to_string(&doc.path).unwrap();
        assert!(
            !text.contains("## History"),
            "{doc_type} must not get an auto ## History: {text}"
        );
        assert!(
            text.contains("Revision history"),
            "{doc_type} keeps its own revision history: {text}"
        );
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[test]
fn create_doc_appends_into_existing_history_section() {
    // A body that already carries a `## History` section must not get a
    // second heading: the created entry lands inside the existing section.
    let vault = init_vault("history-existing");
    let doc = doc::create_doc(
        &vault,
        "doc",
        "Tracked issue",
        Some("# T\n\n## History\n\n- 2026-08-01T00:00:00Z hand-written\n"),
    )
    .unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert_eq!(text.matches("## History").count(), 1, "{text}");
    assert!(
        text.contains("- 2026-08-01T00:00:00Z hand-written"),
        "existing entries preserved: {text}"
    );
    let created = fm_str(doc.doc.frontmatter.as_ref().unwrap(), "created");
    assert!(
        text.contains(&format!("- {created} created")),
        "created entry: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_doc_history_append_keeps_blank_line_after_heading() {
    // MD032 (blank lines around lists) must pass on tool-written docs —
    // the appended history bullet needs a blank line after the `## History`
    // heading, the same shape the issue renderer and the no-section branch
    // emit. Without it, every doc whose body already carries an empty
    // History section fails `nask lint` on its own canonical output.
    let vault = init_vault("history-blank");
    let doc = doc::create_doc(&vault, "doc", "Tracked issue", Some("# T\n\n## History\n")).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(
        text.contains("## History\n\n- "),
        "history bullets need a blank line after the heading: {text:?}"
    );
    assert!(
        !text.contains("## History\n- "),
        "flush bullets are the non-canonical shape: {text:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// doc_sections config: built-in sections enable/disable
// ---------------------------------------------------------------------------

/// Rewrite the vault's nask.yaml with a `doc_sections:` block (the
/// other keys are kept minimal; the status machine is switched off so
/// issue-free tests stay simple).
fn write_doc_sections_config(vault: &Vault, block: &str) {
    let text = format!(
        "version: \"1\"\nprefix: {}\nstatus_fsm: false\n{block}\n",
        vault.prefix
    );
    fs::write(vault.root.join(".nask").join("nask.yaml"), text).unwrap();
}

#[test]
fn create_doc_honors_doc_sections_history_disabled() {
    let vault = init_vault("sections-create");
    write_doc_sections_config(&vault, "doc_sections:\n  runbook:\n    history: false\n");
    let doc = doc::create_doc(&vault, "runbook", "Recovery", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(
        !text.contains("## History"),
        "runbook history disabled must not append ## History: {text}"
    );
    // A type without an override keeps the default (enabled).
    let other = doc::create_doc(&vault, "doc", "Tracked", None).unwrap();
    let text = fs::read_to_string(&other.path).unwrap();
    assert!(
        text.contains("## History"),
        "doc keeps the default enabled history: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_sections_sparse_override_inherits_configured_default_on_create() {
    let vault = init_vault("sections-sparse-inherit");
    write_doc_sections_config(
        &vault,
        "doc_sections:\n  default:\n    history: false\n  doc:\n    toc: true\n",
    );
    let doc = doc::create_doc(&vault, "doc", "Inherited toggles", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(
        !text.contains("## History"),
        "doc history must inherit configured default false: {text}"
    );
    assert!(
        text.contains("## Table of Contents"),
        "doc toc override must apply: {text}"
    );
    // An unlisted type inherits `default` too.
    let runbook = doc::create_doc(&vault, "runbook", "Recovery", None).unwrap();
    let runbook_text = fs::read_to_string(&runbook.path).unwrap();
    assert!(
        !runbook_text.contains("## History"),
        "runbook history must inherit configured default false: {runbook_text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn unknown_doc_sections_type_makes_doc_operations_fail_loudly() {
    let vault = init_vault("sections-unknown-type");
    write_doc_sections_config(&vault, "doc_sections:\n  dco:\n    history: false\n");
    let error = doc::create_doc(&vault, "doc", "Must not be created", None).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("unknown doc type"), "{message}");
    assert!(message.contains("dco"), "{message}");
    let docs_exist = vault.docs_dir().exists()
        && fs::read_dir(vault.docs_dir()).is_ok_and(|mut entries| entries.next().is_some());
    assert!(!docs_exist, "a refused create must not write a doc file");
    let gate_error =
        doc::ensure_section_enabled(&vault, "doc", nask_core::doc_sections::Section::History)
            .unwrap_err();
    let gate_message = gate_error.to_string();
    assert!(gate_message.contains("unknown doc type"), "{gate_message}");
    assert!(gate_message.contains("dco"), "{gate_message}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn serialized_writes_never_produce_duplicate_same_second_history_entries() {
    // The auto `## History` `- <ts> updated` entry appended by the
    // canonical write path must be monotonic against the document's own
    // previous History entry — two changes
    // applied in the same second (serialized same-doc writes, the
    // concurrency test's exact shape) must never produce two entries
    // with the same timestamp, because a duplicate timestamp is the
    // stale-reappend signature. The canonical write path re-reads the
    // current doc under the per-target flock, so the anchor (the last
    // History timestamp of the PRE-write body) is race-free.
    let vault = init_vault("history-monotonic");
    let doc = doc::create_doc(&vault, "doc", "Monotonic", None).unwrap();
    let id = fm_str(doc.doc.frontmatter.as_ref().expect("frontmatter"), "id");
    let path = doc.path.clone();

    // Three writes in rapid succession — far more likely to land in the
    // same second than the six-mutation MCP test, so the seam is
    // exercised without a multi-thread runtime.
    let mut last_version = doc.version();
    for i in 0..3 {
        let read = doc::read_doc(&vault, &id).unwrap();
        let body = format!("{}\n\n## Rapid {i}\n\nbody {i}\n", read.doc.body);
        let written = doc::write_doc_body_checked(&vault, &id, &last_version, &body)
            .expect("rapid write must land");
        last_version = written.version();
    }

    let text = fs::read_to_string(&path).unwrap();
    let updated_entries: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("- ") && line.ends_with(" updated"))
        .collect();
    assert_eq!(
        updated_entries.len(),
        3,
        "three writes → three entries: {text}"
    );
    let timestamps: Vec<&str> = updated_entries
        .iter()
        .map(|line| {
            line.trim_start_matches("- ")
                .split_once(' ')
                .map_or("", |(at, _)| at)
        })
        .collect();
    let mut distinct = timestamps.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        timestamps.len(),
        "duplicate same-second History entries: {timestamps:?}\n{text}"
    );

    // The created entry and every updated entry stay RFC 3339 (the
    // monotonic bump is a valid RFC 3339 timestamp, not a suffix hack).
    // Only the History section's bullets are tool-written — the
    // template's `- <Question n>` placeholders and frontmatter tags
    // are unrelated, so the check is scoped to the section body.
    let document = nask_core::parse::Document::parse(&text).expect("file must parse");
    let history = nask_core::parse::flat_headings(&document.body)
        .into_iter()
        .find(|heading| heading.level == 2 && heading.title == "History")
        .expect("auto History must exist");
    let history_body = &document.body[history.start..history.end];
    for line in history_body.lines().filter(|line| line.starts_with("- ")) {
        let stamp = line
            .trim_start_matches("- ")
            .split_once(' ')
            .map_or("", |(at, _)| at);
        assert!(
            stamp.ends_with('Z') && stamp.contains('T'),
            "entry stamp must stay RFC 3339: {line:?}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_doc_text_honors_doc_sections_history_disabled() {
    let vault = init_vault("sections-write");
    write_doc_sections_config(&vault, "doc_sections:\n  runbook:\n    history: false\n");
    let doc = doc::create_doc(&vault, "runbook", "Recovery", None).unwrap();
    let before = fs::read_to_string(&doc.path).unwrap();
    assert!(!before.contains("## History"), "{before}");
    doc::write_doc_text(
        &vault,
        &doc.path.to_string_lossy(),
        &format!("{before}extra\n"),
    )
    .unwrap();
    let after = fs::read_to_string(&doc.path).unwrap();
    assert!(
        !after.contains("## History"),
        "no auto History may be appended for a disabled type: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn checked_structural_doc_writes_require_current_version() {
    let vault = init_vault("checked-structural-writes");
    let initial_body = "# Report\n\nintro\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n";
    let created = doc::create_doc(&vault, "doc", "Checked", Some(initial_body)).unwrap();
    let id = fm_str(created.doc.frontmatter.as_ref().expect("frontmatter"), "id");
    let old_version = created.version();
    let path = created.path;

    let external = fs::read_to_string(&path)
        .unwrap()
        .replace("intro", "external");
    fs::write(&path, &external).unwrap();
    let current = doc::read_doc(&vault, &id).unwrap();
    let section_out = nask_core::edit_ops::section_add(
        &current.doc.body,
        &["Report"],
        "## New\n\nsection\n",
        nask_core::edit_ops::SectionPosition::After,
        SpanOwnership::Managed,
    )
    .unwrap();
    let stale = doc::write_doc_body_checked(&vault, &id, &old_version, &section_out)
        .expect_err("stale structural write");
    let message = stale.to_string();
    assert!(message.contains("stale"), "{message}");
    assert!(message.contains("re-read"), "{message}");
    assert_eq!(fs::read_to_string(&path).unwrap(), external);
    assert!(!external.contains("## New"));

    let current = doc::read_doc(&vault, &id).unwrap();
    let table_out = nask_core::edit_ops::table_insert_row(
        &current.doc.body,
        &["Report"],
        &["b", "2"],
        SpanOwnership::Managed,
    )
    .unwrap();
    let written = doc::write_doc_body_checked(&vault, &id, &current.version(), &table_out)
        .expect("fresh structural write");
    assert_ne!(written.version(), current.version());
    assert!(fs::read_to_string(&path).unwrap().contains("| b | 2 |"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn checked_structural_doc_write_refuses_a_duplicate_stem_and_binds_the_exact_path() {
    // Two docs sharing a stem are a loud ambiguity, so no alias can drive
    // a checked write at all: the call is refused before anything is
    // written. The write seam then threads the resolved `current.path`
    // into the inner writer, so an explicit path binds the outer-validated
    // version and the inner-locked target to the same file.
    let vault = init_vault("checked-structural-exact-path");
    let alpha =
        doc::create_doc_with(&vault, "research-note", "Same Stem", None, Some("alpha")).unwrap();
    let beta =
        doc::create_doc_with(&vault, "research-note", "Same Stem", None, Some("beta")).unwrap();
    let alpha_before = fs::read_to_string(&alpha.path).unwrap();
    let beta_before = fs::read_to_string(&beta.path).unwrap();

    let ambiguous = doc::write_doc_body_checked(&vault, "same-stem", "deadbeef", "body")
        .expect_err("a duplicate stem cannot drive a write");
    assert!(
        matches!(
            ambiguous,
            DocError::Resolve(nask_core::target::TargetError::Ambiguous { .. })
        ),
        "expected a loud ambiguity, got {ambiguous:?}"
    );
    assert_eq!(fs::read_to_string(&alpha.path).unwrap(), alpha_before);
    assert_eq!(fs::read_to_string(&beta.path).unwrap(), beta_before);

    // An explicit path is a path: the checked write lands there and leaves
    // the sibling byte-identical.
    let resolved = doc::read_doc(&vault, &alpha.path.display().to_string()).unwrap();
    let resolved_version = resolved.version();
    let body = format!(
        "{}\n\n## Exact path marker\n\nresolved\n",
        resolved.doc.body
    );
    let written = doc::write_doc_body_checked(
        &vault,
        &alpha.path.display().to_string(),
        &resolved_version,
        &body,
    )
    .expect("checked structural write by exact path");

    assert_eq!(written.path, alpha.path);
    assert_ne!(written.version(), resolved_version);
    assert!(
        fs::read_to_string(&alpha.path)
            .unwrap()
            .contains("## Exact path marker")
    );
    assert_eq!(fs::read_to_string(&beta.path).unwrap(), beta_before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn checked_element_wrapper_seam_rejects_stale_before_write() {
    // Element-wrapper seam: every element wrapper
    // (item_add, callout_add, link_add/edit/remove, wikilink_add/edit/
    // remove, codeblock_add/edit/remove, details_add/edit/remove,
    // comment_add, frontmatter_set/set_json/remove, category_set)
    // follows the same seam as the structural section/table slice:
    // a `validate_version` preflight against the just-read snapshot,
    // then `write_doc_body_checked` (or `write_doc_text_checked`) to
    // thread the resolved path. A stale token must fail before any
    // byte on disk is touched. This regression exercises one
    // representative wrapper (`list_item_add`) through the seam and
    // asserts (1) stale preflight, (2) external write is rejected
    // (no partial edit), (3) a fresh token advances the version and
    // persists the edit. The same seam covers the other wrappers —
    // they reuse the helpers, not a fresh code path.
    let vault = init_vault("checked-element-seam");
    let initial = "# Notes\n\nfirst item\n";
    let created = doc::create_doc(&vault, "doc", "Element seam", Some(initial)).unwrap();
    let id = fm_str(created.doc.frontmatter.as_ref().expect("frontmatter"), "id");
    let path = created.path;
    // Read once and capture the on-disk version (the create-time hash
    // and the read-time hash must match; the test mutates the file
    // before the stale preflight so the read-time hash IS the version
    // the wrapper would see in production).
    let pre = doc::read_doc(&vault, &id).unwrap();
    let pre_version = pre.version();

    // Mutate the file externally so a stale token cannot match.
    let external = fs::read_to_string(&path)
        .unwrap()
        .replace("first item", "first item (external)");
    fs::write(&path, &external).unwrap();
    let current = doc::read_doc(&vault, &id).unwrap();
    assert_ne!(
        current.version(),
        pre_version,
        "external write bumps version"
    );

    // (1) Stale preflight fails before any write.
    let body_with_item = nask_core::edit_ops::list_item_add(
        &current.doc.body,
        &["Notes"],
        "appended",
        "-",
        SpanOwnership::Managed,
    )
    .unwrap();
    let stale = doc::write_doc_body_checked(&vault, &id, &pre_version, &body_with_item)
        .expect_err("stale element write");
    let message = stale.to_string();
    assert!(message.contains("stale"), "{message}");
    assert!(message.contains("re-read"), "{message}");
    let on_disk = fs::read_to_string(&path).unwrap();
    assert!(
        !on_disk.contains("appended"),
        "no write on stale: {on_disk}"
    );
    assert!(
        on_disk.contains("first item (external)"),
        "external edit untouched: {on_disk}"
    );

    // (2) Current + invalid target still reports the target error
    // (the version check is preflight, the op is the second gate).
    let bogus_path = ["NoSuchSection"];
    let bogus = nask_core::edit_ops::list_item_add(
        &current.doc.body,
        &bogus_path,
        "x",
        "-",
        SpanOwnership::Managed,
    )
    .expect_err("missing target");
    assert!(bogus.to_string().contains("section"), "{}", bogus);

    // (3) Fresh token advances the version and persists the edit.
    let out = nask_core::edit_ops::list_item_add(
        &current.doc.body,
        &["Notes"],
        "appended",
        "-",
        SpanOwnership::Managed,
    )
    .unwrap();
    let written = doc::write_doc_body_checked(&vault, &id, &current.version(), &out)
        .expect("fresh element write");
    assert_ne!(written.version(), current.version());
    assert!(fs::read_to_string(&path).unwrap().contains("- appended"));

    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Table delimiter normalization on write
// ---------------------------------------------------------------------------

#[test]
fn doc_write_normalizes_overlong_table_delimiters() {
    // An over-long GFM table delimiter (`| ----- |`) is normalized to
    // exactly `---` (alignment colons preserved) on doc writes — rumdl's
    // compact formatter preserves over-long separators verbatim, so nask
    // fixes them itself.
    let vault = init_vault("table-sep");
    let body = "# Report\n\n| Name | Qty |\n| ----- | :---: |\n| a | 1 |\n";
    let doc = doc::create_doc(&vault, "doc", "Report", Some(body)).unwrap();
    let id = fm_str(doc.doc.frontmatter.as_ref().expect("frontmatter"), "id");
    // A no-op-content body write still normalizes the delimiter row.
    let written = doc::write_doc_body(&vault, &id, body).expect("write");
    let text = fs::read_to_string(&written.path).unwrap();
    let table: Vec<&str> = text
        .lines()
        .skip_while(|line| !line.starts_with("| Name |"))
        .take(3)
        .collect();
    assert_eq!(
        table,
        vec!["| Name | Qty |", "| --- | :---: |", "| a | 1 |"],
        "over-long delimiter normalized on write: {text}"
    );
    // A doc with canonical `---` delimiters round-trips unchanged.
    let clean = "# Report\n\n| Name | Qty |\n| --- | --- |\n| a | 1 |\n";
    doc::write_doc_body(&vault, &id, clean).expect("write");
    let text = fs::read_to_string(&written.path).unwrap();
    let table: Vec<&str> = text
        .lines()
        .skip_while(|line| !line.starts_with("| Name |"))
        .take(3)
        .collect();
    assert_eq!(
        table,
        vec!["| Name | Qty |", "| --- | --- |", "| a | 1 |"],
        "{text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_write_keeps_html_commented_tables_byte_identical() {
    // A commented-out table example inside `<!-- -->` is not a live table —
    // doc writes must leave its over-long delimiters byte-identical (no
    // rewrite, no churn).
    let vault = init_vault("table-sep-comment-write");
    let body = "# Report\n\n<!-- template\n| Name | Qty |\n| ----- | --- |\n| a | 1 |\n-->\n";
    let doc = doc::create_doc(&vault, "doc", "Report", Some(body)).unwrap();
    let id = fm_str(doc.doc.frontmatter.as_ref().expect("frontmatter"), "id");
    let written = doc::write_doc_body(&vault, &id, body).expect("write");
    let text = fs::read_to_string(&written.path).unwrap();
    assert!(
        text.contains(body),
        "commented table must survive the write verbatim: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The `## Table of Contents` section block of a doc (heading plus its
/// entry list), for churn comparison across writes.
fn toc_block(text: &str) -> String {
    let start = text.find("## Table of Contents").expect("toc heading");
    let rest = &text[start..];
    let end = rest.find("\n## ").unwrap_or(rest.len());
    rest[..end].to_string()
}

#[test]
fn write_path_toc_indexes_history_created_by_the_write_without_churn() {
    let vault = init_vault("toc-history-order");
    // History disabled at create (the doc carries no `## History` yet),
    // TOC enabled — the doc's first write creates the History section.
    write_doc_sections_config(
        &vault,
        "doc_sections:\n  doc:\n    toc: true\n    history: false\n",
    );
    let doc = doc::create_doc(
        &vault,
        "doc",
        "Ordered",
        Some("# Ordered\n\n## Alpha\n\none\n\n## Beta\n\ntwo\n"),
    )
    .unwrap();
    let id = doc.field_str("id").unwrap();
    let first = fs::read_to_string(&doc.path).unwrap();
    assert!(
        !first.contains("## History"),
        "no history at create: {first}"
    );
    assert!(first.contains("Table of Contents"), "{first}");

    // History toggled on: the first write appends the `## History`
    // section. The TOC regenerated by that SAME write must already
    // index it (create order: history first, TOC second).
    write_doc_sections_config(
        &vault,
        "doc_sections:\n  doc:\n    toc: true\n    history: true\n",
    );
    let changed = format!("{first}extra\n");
    doc::write_doc_text(&vault, &id, &changed).unwrap();
    let second = fs::read_to_string(&doc.path).unwrap();
    assert!(second.contains("## History"), "history created: {second}");
    let toc_after_first = toc_block(&second);
    assert!(
        toc_after_first.contains("- [History](#history)"),
        "the creating write's TOC must already index History: {toc_after_first}"
    );

    // A second write regenerates the TOC byte-identically — the one
    // write that creates the section is not followed by a TOC churn.
    let changed_again = format!("{second}extra2\n");
    doc::write_doc_text(&vault, &id, &changed_again).unwrap();
    let third = fs::read_to_string(&doc.path).unwrap();
    let toc_after_second = toc_block(&third);
    assert_eq!(
        toc_after_first, toc_after_second,
        "TOC must not churn across writes"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn ensure_section_enabled_respects_config() {
    let vault = init_vault("sections-ensure");
    write_doc_sections_config(&vault, "doc_sections:\n  doc:\n    comments: false\n");
    let error =
        doc::ensure_section_enabled(&vault, "doc", nask_core::doc_sections::Section::Comments)
            .unwrap_err();
    assert!(
        error.to_string().contains("comments"),
        "disabled comments must error loudly: {error}"
    );
    doc::ensure_section_enabled(&vault, "doc", nask_core::doc_sections::Section::History).unwrap();
    doc::ensure_section_enabled(
        &vault,
        "runbook",
        nask_core::doc_sections::Section::Comments,
    )
    .unwrap();
    // Malformed config errors loudly (unknown section key).
    write_doc_sections_config(&vault, "doc_sections:\n  doc:\n    histroy: true\n");
    doc::ensure_section_enabled(&vault, "doc", nask_core::doc_sections::Section::History)
        .unwrap_err();
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_doc_emits_single_blank_line_after_frontmatter_fence() {
    // Canonical format: exactly one blank line between the closing fence
    // and the body — for body overrides (the serializer owns the blank)
    // and template bodies (whose source starts with a blank line — no
    // double blank).
    let vault = init_vault("canonical-blank");
    // Body override path.
    let doc = doc::create_doc(&vault, "doc", "Direct", Some("Body line\n")).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(
        text.contains("type: \"doc\"") && text.contains("title: \"Direct\""),
        "{text}"
    );
    let (_, body) = parse::parse_frontmatter(&text).expect("parses");
    assert!(
        body.starts_with("\nBody line\n"),
        "exactly one blank line after the fence, then the body: {text}"
    );
    assert!(!text.contains("---\n\n\n"), "no double blank: {text}");
    // Template path: the template's own leading blank must not double.
    let doc2 = doc::create_doc(&vault, "doc", "Templated", None).unwrap();
    let text2 = fs::read_to_string(&doc2.path).unwrap();
    let (_, body2) = parse::parse_frontmatter(&text2).expect("parses");
    assert!(body2.starts_with("\n# Templated"), "{text2}");
    assert!(!text2.contains("---\n\n\n"), "no double blank: {text2}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_doc_body_override_gets_history_too() {
    let vault = init_vault("history-override");
    let doc = doc::create_doc(&vault, "doc", "Overridden", Some("# Only a title\n")).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(text.contains("## History"), "{text}");
    let created = fm_str(doc.doc.frontmatter.as_ref().unwrap(), "created");
    assert!(
        text.contains(&format!("- {created} created")),
        "created entry: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn user_template_with_revision_history_follows_doc_sections_config() {
    // No template inspection: a user template that carries its own
    // revision history does not exempt itself — the `doc_sections:` config
    // decides.
    let vault = init_vault("history-user-template");
    fs::create_dir_all(vault.root.join(".nask/templates/docs/doc")).unwrap();
    fs::write(
        vault.root.join(".nask/templates/docs/doc/doc.md"),
        "---\ntype: doc\n---\n\n# {{ title }}\n\n## Revision history\n\n| Version | Date | Author | Change |\n| --- | --- | --- | --- |\n",
    )
    .unwrap();
    // Without a config override the default applies: history enabled, so
    // the auto ## History IS appended.
    let doc = doc::create_doc(&vault, "doc", "Custom thing", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(text.contains("## History"), "default keeps history: {text}");
    assert!(text.contains("## Revision history"), "{text}");
    // With `history: false` declared, the auto section is skipped.
    write_doc_sections_config(&vault, "doc_sections:\n  doc:\n    history: false\n");
    let doc = doc::create_doc(&vault, "doc", "Custom thing 2", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(
        !text.contains("## History"),
        "config disables history: {text}"
    );
    assert!(text.contains("## Revision history"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_doc_text_appends_updated_entry_when_text_changes() {
    let vault = init_vault("history-updated");
    let doc = doc::create_doc(&vault, "doc", "Mutable", None).unwrap();
    let before = fs::read_to_string(&doc.path).unwrap();
    assert!(!before.contains(" updated\n"), "{before}");

    let mut new_text = before;
    new_text.push_str("\n\nMore content.\n");
    let updated = doc::write_doc_text(&vault, &doc.field_str("id").unwrap(), &new_text).unwrap();
    let text = fs::read_to_string(&updated.path).unwrap();
    assert!(
        text.contains("## History") && text.contains("- ") && text.contains("updated"),
        "updated entry: {text}"
    );

    // An unchanged write appends no entry (and the body stays stable).
    let stable = doc::write_doc_text(&vault, &doc.field_str("id").unwrap(), &text).unwrap();
    let stable_text = fs::read_to_string(&stable.path).unwrap();
    assert_eq!(
        text.lines().filter(|l| l.ends_with("updated")).count(),
        stable_text
            .lines()
            .filter(|l| l.ends_with("updated"))
            .count(),
        "no-op write must not add history entries"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn frontmatter_only_write_preserves_the_updated_history_pair() {
    // The managed pair is exact for every write: a body change appends the
    // auto `## History` entry and re-stamps `updated` from ONE shared
    // stamp; a frontmatter-only write moves neither (the body stays
    // byte-identical); a no-op write touches nothing.
    let vault = init_vault("history-frontmatter");
    let doc = doc::create_doc(&vault, "doc", "Mutable", None).unwrap();
    let before = fs::read_to_string(&doc.path).unwrap();
    let before_updated = fm_str(
        &parse::parse_frontmatter(&before).unwrap().0.unwrap(),
        "updated",
    );

    // A body change: the entry and `updated` carry the same new stamp.
    let edited = format!("{before}\nAdditional paragraph.\n");
    let written = doc::write_doc_text(&vault, &doc.field_str("id").unwrap(), &edited).unwrap();
    let after = fs::read_to_string(&written.path).unwrap();
    let updated = fm_str(
        &parse::parse_frontmatter(&after).unwrap().0.unwrap(),
        "updated",
    );
    assert!(
        after.contains(&format!("- {updated} updated")),
        "the body change carries the paired History entry: {after}"
    );
    assert_ne!(
        updated, before_updated,
        "the pair moves with the content: {after}"
    );

    // A frontmatter-only change: the field lands, the body and the pair
    // stay exactly as they were.
    let rewritten =
        parse::set_frontmatter_key(&after, "description", "A revised description").unwrap();
    let written = doc::write_doc_text(&vault, &doc.field_str("id").unwrap(), &rewritten).unwrap();
    let frontmatter_only = fs::read_to_string(&written.path).unwrap();
    let frontmatter = parse::parse_frontmatter(&frontmatter_only).unwrap();
    let fields = frontmatter.0.unwrap();
    assert_eq!(fm_str(&fields, "description"), "A revised description");
    assert_eq!(
        fm_str(&fields, "updated"),
        updated,
        "a frontmatter-only write must not move `updated`: {frontmatter_only}"
    );
    assert_eq!(
        frontmatter.1,
        parse::parse_frontmatter(&after).unwrap().1,
        "the body is byte-identical: {frontmatter_only}"
    );

    // A no-op write touches neither the pair nor the file bytes.
    let stable =
        doc::write_doc_text(&vault, &doc.field_str("id").unwrap(), &frontmatter_only).unwrap();
    let stable_text = fs::read_to_string(&stable.path).unwrap();
    assert_eq!(
        frontmatter_only, stable_text,
        "a no-op write must not re-stamp `updated` or append an entry: {stable_text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_doc_body_replaces_body_and_preserves_frontmatter() {
    let vault = init_vault("write-body");
    let doc = doc::create_doc(&vault, "doc", "Body editor", None).unwrap();
    let path = doc.path;
    let before = fs::read_to_string(&path).unwrap();
    let (frontmatter_before, _) = parse::parse_frontmatter(&before).unwrap();

    // The body is replaced wholesale; every original frontmatter key is
    // preserved and the auto fields are recomputed exactly like
    // write_doc_text (the auto History entry lands after the new body).
    // The canonical render owns the blank line after the frontmatter
    // fence, so the parsed body carries that one newline before the body.
    let new_body = "# Changed\n\nsection text\n";
    let updated = doc::write_doc_body(&vault, "body-editor", new_body).unwrap();
    assert!(
        updated.doc.body.starts_with(&format!("\n{new_body}")),
        "body replaced: {:?}",
        updated.doc.body
    );
    let after = fs::read_to_string(&path).unwrap();
    let frontmatter_after = parse::parse_frontmatter(&after)
        .unwrap()
        .0
        .expect("frontmatter");
    let frontmatter_before = frontmatter_before.expect("frontmatter");
    // Every original key survives except the obsolete derived keys
    // (content_hash, word_count — stripped on write); the recomputed
    // auto field (`updated`) may legitimately change value.
    let stripped = ["word_count", "content_hash"];
    let auto = ["updated"];
    for (key, value) in &frontmatter_before {
        if stripped.contains(&key.as_str().unwrap_or_default()) {
            assert!(
                !frontmatter_after.contains_key(key),
                "obsolete derived key {key:?} must be stripped on write"
            );
        } else {
            assert!(
                frontmatter_after.contains_key(key),
                "frontmatter key {key:?} preserved"
            );
            if !auto.contains(&key.as_str().unwrap_or_default()) {
                assert_eq!(
                    frontmatter_after.get(key),
                    Some(value),
                    "frontmatter key {key:?} value preserved"
                );
            }
        }
    }
    let body_after = parse::parse_frontmatter(&after).unwrap().1;
    assert!(
        body_after.starts_with(&format!("\n{new_body}")),
        "body after: {body_after}"
    );
    assert!(
        body_after.contains("## History") && body_after.contains("updated"),
        "auto history entry: {body_after}"
    );
    assert!(
        !after.contains("content_hash") && !after.contains("word_count"),
        "no derived keys may be emitted: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_doc_text_skips_history_for_revision_history_types() {
    let vault = init_vault("history-write-protocol");
    let doc = doc::create_doc(&vault, "protocol", "Incident protocol", None).unwrap();
    let before = fs::read_to_string(&doc.path).unwrap();
    let mut new_text = before;
    new_text.push_str("\n\nExtra.\n");
    let updated = doc::write_doc_text(&vault, &doc.field_str("id").unwrap(), &new_text).unwrap();
    let text = fs::read_to_string(&updated.path).unwrap();
    assert!(!text.contains("## History"), "{text}");
    assert!(text.contains("## Revision history"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_doc_text_recomputes_auto_fields_and_persists() {
    let vault = init_vault("write-text");
    let doc = doc::create_doc(&vault, "doc", "Rewrite me", Some("old body\n")).unwrap();
    let path = doc.path.clone();
    let before = fs::read_to_string(&path).unwrap();
    assert!(before.contains("old body"));

    // The new text carries a fenced code block (the codeblock-edit path).
    let new_text = format!(
        "{}```rust\nfn main() {{}}\n```\n",
        &before[..before.find("old body").expect("body marker")]
    );
    let updated = doc::write_doc_text(&vault, &doc.field_str("id").unwrap(), &new_text).unwrap();
    assert_eq!(updated.path, path);
    assert!(updated.doc.body.contains("```rust"));

    let after = fs::read_to_string(&path).unwrap();
    assert_ne!(after, before, "file must be rewritten");
    assert_eq!(after, updated.doc.to_markdown());

    // The written file carries a fresh `updated` and no derived keys
    // (content_hash/word_count).
    assert!(
        updated.field_str("updated").is_some_and(|u| !u.is_empty()),
        "updated must be bumped"
    );
    assert!(
        !after.contains("content_hash") && !after.contains("word_count"),
        "no derived keys may be emitted: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_doc_text_rejects_unparseable_text_and_unknown_docs() {
    let vault = init_vault("write-text-errors");
    let doc = doc::create_doc(&vault, "doc", "Guard me", None).unwrap();

    // A text that opens a frontmatter block without closing it must be
    // rejected — the write path never persists unparseable documents.
    let broken = "---\ntitle: broken\n";
    assert!(matches!(
        doc::write_doc_text(&vault, &doc.field_str("id").unwrap(), broken),
        Err(DocError::Parse(_))
    ));

    // Unknown ids stay loud.
    assert!(matches!(
        doc::write_doc_text(&vault, "NASK-zzzz", "ok"),
        Err(DocError::NotFound(_))
    ));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_write_refuses_when_a_managed_heading_ends_the_comments_span() {
    // A hand-written comment body carrying a managed-titled line (`##
    // History` here) ends the `## Comments` span there: the next canonical
    // write folds the thread to that boundary and leaves the line and
    // everything behind it as a bare duplicate managed section at the
    // tail. The write is refused with zero bytes instead; a body heading
    // that is NOT a managed title stays legal.
    let vault = init_vault("comments-managed-tail");
    let doc = doc::create_doc(&vault, "doc", "Tail guard", None).unwrap();
    let path = &doc.path;
    let current = fs::read_to_string(path).unwrap();

    let hazard = format!(
        "{current}\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-09-23T00:00:00Z\n\nintro\n\n## History\n\nstray tail\n"
    );
    let err = doc::write_doc_text(&vault, &path.display().to_string(), &hazard)
        .expect_err("a managed heading ending the span refuses the write");
    let message = err.to_string();
    assert!(
        matches!(err, DocError::ManagedHeadingEndsComments { .. })
            && message.contains("## History"),
        "the refusal names the managed heading: {message}"
    );
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        current,
        "a refused write leaves zero bytes"
    );

    // The legal control: a non-managed body heading line writes through.
    let legal = format!(
        "{current}\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-09-23T00:00:00Z\n\nintro\n\n## Body heading\n\noutro\n"
    );
    doc::write_doc_text(&vault, &path.display().to_string(), &legal)
        .expect("a non-managed body heading stays legal");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_write_refuses_when_comment_elements_sit_outside_the_section() {
    // A `## History` line inside a comment body ends the `## Comments`
    // section there; an element heading behind it is then read by nothing.
    // The section splice replaces only the span, so a write would orphan
    // (and silently duplicate the id of) that element on the next read —
    // a loud refusal with zero bytes instead.
    let vault = init_vault("orphaned-comment-element");
    let doc = doc::create_doc(&vault, "doc", "Orphan guard", None).unwrap();
    let path = &doc.path;
    let current = fs::read_to_string(path).unwrap();

    let orphaned = format!(
        "{current}\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-09-23T00:00:00Z\n\nbefore\n\n## History\n\nafter\n\n### comment-c2\n\nB <b@example.com>, 2026-09-23T00:00:01Z\n\nsecond\n"
    );
    let err = doc::write_doc_text(&vault, &path.display().to_string(), &orphaned)
        .expect_err("an element outside the section must refuse the write");
    let message = err.to_string();
    assert!(
        matches!(err, DocError::OrphanedCommentElement { .. })
            && message.contains("### comment-c2")
            && message.contains("## Comments"),
        "the refusal names the orphaned element and the section: {message}"
    );
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        current,
        "the refusal writes zero bytes"
    );

    // Control: the same thread without the orphaned element still writes.
    let contained = format!(
        "{current}\n## Comments\n\n### comment-c1\n\nA <a@example.com>, 2026-09-23T00:00:00Z\n\nbefore\n\nafter\n"
    );
    doc::write_doc_text(&vault, &path.display().to_string(), &contained)
        .expect("a section-contained thread writes");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn write_text_on_a_complex_key_doc_preserves_the_frontmatter_block() {
    // A doc carrying a hand-written complex key cannot ride the canonical
    // re-render (the render is lossy for that entry), so the auto-field
    // rewrite steps aside: the edit lands and the frontmatter block
    // survives byte-identically instead of being silently restructured.
    let vault = init_vault("complex-key-preserve");
    let path = vault.docs_dir().join("exotic.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let block = "---\nid: \"NASK-fm0100\"\ntitle: \"Exotic\"\ntype: \"doc\"\ncreated: \"2026-08-01T00:00:00Z\"\nupdated: \"2026-08-01T00:00:00Z\"\n? [a, b]: \"v\"\n---\n";
    let text = format!("{block}\nold body\n");
    fs::write(&path, &text).unwrap();

    let new_text = format!("{block}\nnew body\n");
    let updated = doc::write_doc_text(&vault, "NASK-fm0100", &new_text).unwrap();
    assert_eq!(updated.path, path);
    let after = fs::read_to_string(&path).unwrap();
    assert!(
        after.starts_with(block),
        "the exotic frontmatter block must survive byte-identically: {after}"
    );
    assert!(after.contains("new body"), "the body edit lands: {after}");
    assert_eq!(
        parse::parse_frontmatter(&after).unwrap().0,
        parse::parse_frontmatter(&text).unwrap().0,
        "the parsed frontmatter is unchanged"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_with_empty_title_errors() {
    let vault = init_vault("empty-title");
    match doc::create_doc(&vault, "doc", "", None) {
        Err(DocError::Schema(SchemaError::MissingMandatory(field))) => {
            assert_eq!(field, "title");
        }
        other => panic!("expected MissingMandatory(title), got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_with_unknown_type_errors() {
    let vault = init_vault("unknown-type");
    match doc::create_doc(&vault, "nope", "X", None) {
        Err(DocError::Schema(SchemaError::UnknownDocType { requested, valid })) => {
            assert_eq!(requested, "nope");
            assert!(
                valid.iter().any(|t| t == "doc"),
                "error must list valid types: {valid:?}"
            );
        }
        other => panic!("expected UnknownDocType, got {other:?}"),
    }
    let err = doc::create_doc(&vault, "nope", "X", None).expect_err("unknown");
    let message = err.to_string();
    assert!(message.contains("unknown doc type: nope"), "{message}");
    assert!(message.contains("valid types:"), "{message}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn missing_mandatory_field_without_default_errors_loudly() {
    let vault = init_vault("mandatory");
    fs::write(
        vault.schema_path(),
        r"doc_types:
  widget:
    fields:
      title:
        kind: mandatory
      owner:
        kind: mandatory
",
    )
    .unwrap();
    // A user template that supplies no `owner` value: the mandatory field
    // has no value anywhere and must error loudly.
    fs::create_dir_all(vault.root.join(".nask/templates/docs/widget")).unwrap();
    fs::write(
        vault.root.join(".nask/templates/docs/widget/widget.md"),
        "# {{ title }}\n",
    )
    .unwrap();
    match doc::create_doc(&vault, "widget", "Pick X", None) {
        Err(DocError::Schema(SchemaError::MissingMandatory(fields))) => {
            assert!(
                fields.contains("owner"),
                "error should list owner, got: {fields}"
            );
        }
        other => panic!("expected MissingMandatory, got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn mandatory_status_defaults_to_draft() {
    // The bundled adr template supplies `status: proposed`, so the built-in
    // `draft` default is exercised through a type whose template has no
    // `status:` frontmatter.
    let vault = init_vault("adr-status");
    fs::write(
        vault.schema_path(),
        r"doc_types:
  widget:
    fields:
      title:
        kind: mandatory
      status:
        kind: mandatory
",
    )
    .unwrap();
    fs::create_dir_all(vault.root.join(".nask/templates/docs/widget")).unwrap();
    fs::write(
        vault.root.join(".nask/templates/docs/widget/widget.md"),
        "# {{ title }}\n",
    )
    .unwrap();
    let doc = doc::create_doc(&vault, "widget", "Widget", None).unwrap();
    let fm = doc.doc.frontmatter.as_ref().unwrap();
    assert_eq!(fm_str(fm, "status"), "draft");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn schema_type_without_template_errors() {
    let vault = init_vault("no-template");
    fs::write(
        vault.schema_path(),
        r"doc_types:
  widget:
    fields:
      title:
        kind: mandatory
",
    )
    .unwrap();
    // A non-built-in type without a template is blocked with the loud
    // mandatory-template error — the deferred error path carries the
    // actionable message for custom types.
    match doc::create_doc(&vault, "widget", "W", None) {
        Err(DocError::Template(t)) => {
            assert!(t.to_string().contains("has no template"), "{t}");
        }
        other => panic!("expected Template error, got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// new doc-type registration end-to-end
// ---------------------------------------------------------------------------

#[test]
fn new_doc_type_registration_end_to_end() {
    // `doc_types:` registers a brand-new type; with the matching template
    // at `.nask/templates/docs/<type>/<type>.md` create works and lint
    // enforces the manifest. Without the template,
    // template-driven create is blocked with the loud mandatory-template
    // error; `--body-file` (with `--field` values for mandatory fields)
    // stays the escape hatch.
    let vault = init_vault("new-type");
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  incident:\n    fields:\n      title:\n        kind: mandatory\n      severity:\n        kind: mandatory\n    sections:\n      - name: \"Impact\"\n        kind: required\n",
    )
    .unwrap();
    fs::create_dir_all(vault.root.join(".nask/templates/docs/incident")).unwrap();
    fs::write(
        vault.root.join(".nask/templates/docs/incident/incident.md"),
        "---\nseverity: \"high\"\n---\n\n# {{ title }}\n\n## Impact\n\n- TBD\n",
    )
    .unwrap();

    // Template-driven create: the template frontmatter supplies the
    // mandatory severity; the body renders from the template.
    let doc = doc::create_doc(&vault, "incident", "Server down", None).unwrap();
    let fm = doc.doc.frontmatter.as_ref().unwrap();
    assert_eq!(fm_str(fm, "severity"), "high");
    assert!(doc.doc.body.contains("## Impact"), "{}", doc.doc.body);

    // The effective schema includes the new type and validate passes.
    let schema = doc::load_schema(&vault).unwrap();
    assert!(schema.doc_types.contains_key("incident"));
    schema::validate_doc(&schema, "incident", fm).expect("valid");

    // The manifest drives SECTIONS enforcement: strip the required
    // section and conformance must flag it.
    let text = fs::read_to_string(&doc.path).unwrap();
    let stripped = text.replace("## Impact\n\n- TBD\n", "");
    let parsed = parse::Document::parse(&stripped).unwrap();
    let findings = conformance::check(
        &schema,
        &vault.conformance_config(),
        &vault.doc_sections_config().unwrap(),
        "incident",
        parsed.frontmatter.as_ref().unwrap(),
        &stripped,
    );
    assert!(
        findings
            .iter()
            .any(|finding| finding.rule == "SECTIONS" && finding.message.contains("Impact")),
        "manifest must be enforced: {findings:?}"
    );

    // Mandatory template: remove the template and template-driven create
    // is blocked. The deferred-template design lets the missing-mandatory
    // error win first (no template could supply `severity`); once the
    // field is supplied via `--field`, the loud mandatory-template error
    // surfaces.
    fs::remove_dir_all(vault.root.join(".nask/templates/docs/incident")).unwrap();
    let severity = serde_yaml::Value::String("high".to_string());
    match doc::create_doc_with_fields(
        &vault,
        "incident",
        "Server down 2",
        None,
        None,
        &[("severity".to_string(), severity.clone())],
    ) {
        Err(DocError::Template(TemplateError::MissingTemplateForCustomType { name })) => {
            assert_eq!(name, "incident");
        }
        other => panic!("expected MissingTemplateForCustomType, got {other:?}"),
    }
    let err = doc::create_doc_with_fields(
        &vault,
        "incident",
        "Server down 3",
        None,
        None,
        &[("severity".to_string(), severity.clone())],
    )
    .expect_err("no template");
    let message = err.to_string();
    assert!(message.contains("docs/incident/incident.md"), "{message}");
    assert!(message.contains("--body-file"), "{message}");

    // --body-file escape hatch: create works without a template — but
    // the manifest's mandatory fields still must be satisfied (via
    // `--field` values).
    let doc = doc::create_doc_with_fields(
        &vault,
        "incident",
        "Server down 4",
        Some("# Server down 4\n\n## Impact\n\n- TBD\n"),
        None,
        &[("severity".to_string(), severity)],
    )
    .unwrap();
    assert!(doc.doc.body.contains("## Impact"));
    let err = doc::create_doc(&vault, "incident", "Server down 5", Some("# X\n"))
        .expect_err("missing severity");
    assert!(err.to_string().contains("severity"), "{err}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn duplicate_title_errors_exists() {
    let vault = init_vault("duplicate");
    doc::create_doc(&vault, "doc", "Same Title", None).unwrap();
    match doc::create_doc(&vault, "doc", "Same Title", None) {
        Err(DocError::Exists(path)) => {
            assert_eq!(path, "docs/knowledge/same-title.md");
        }
        other => panic!("expected Exists, got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn slug_collapses_punctuation_and_spacing() {
    let vault = init_vault("slug");
    let doc = doc::create_doc(&vault, "doc", "  Hello,, World!  ", None).unwrap();
    assert_eq!(doc.path, vault.docs_dir().join("knowledge/hello-world.md"));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Non-ASCII title handling
// ---------------------------------------------------------------------------

#[test]
fn non_ascii_titles_fall_back_to_id_based_filenames() {
    let vault = init_vault("non-ascii");
    let first = doc::create_doc(&vault, "doc", "Πολιτεία — رستاخیز 中文 🚀", None).unwrap();
    let second = doc::create_doc(&vault, "doc", "Политика 中文", None).unwrap();

    assert_ne!(first.path, second.path, "distinct titles must not collide");
    let first_name = first
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let second_name = second
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    // Id-based fallback: `NASK-xxxx.md`.
    assert_eq!(first_name, format!("{}.md", first.field_str("id").unwrap()));
    assert_eq!(
        second_name,
        format!("{}.md", second.field_str("id").unwrap())
    );
    assert!(first.path.is_file());
    assert!(second.path.is_file());
    // No `untitled.md` may be produced.
    assert!(
        !vault.docs_dir().join("untitled.md").exists(),
        "untitled.md must not exist"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn punctuation_only_titles_do_not_collide() {
    let vault = init_vault("punctuation");
    let first = doc::create_doc(&vault, "doc", "!!!", None).unwrap();
    let second = doc::create_doc(&vault, "doc", "???", None).unwrap();
    assert_ne!(first.path, second.path, "distinct titles must not collide");
    assert!(first.path.is_file());
    assert!(second.path.is_file());
    assert!(
        !vault.docs_dir().join("untitled.md").exists(),
        "untitled.md must not exist"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn slug_collision_with_different_title_uses_id_fallback() {
    let vault = init_vault("slug-collision");
    doc::create_doc(&vault, "doc", "hello world", None).unwrap();
    // A distinct title that slugifies to the same ASCII slug must not be
    // rejected as a duplicate: it falls back to the id-based file name.
    let second = doc::create_doc(&vault, "doc", "hello 中文 world", None).unwrap();
    assert!(second.path.is_file());
    let id = second.field_str("id").unwrap();
    assert_eq!(
        second
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        format!("{id}.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn read_by_path_stem_and_id() {
    let vault = init_vault("read");
    let created = doc::create_doc(&vault, "doc", "Readable Doc", None).unwrap();
    let id = created.field_str("id").unwrap();

    // By full path.
    let via_path = doc::read_doc(&vault, &created.path.display().to_string()).unwrap();
    assert_eq!(via_path.path, created.path);
    // By file stem.
    let via_stem = doc::read_doc(&vault, "readable-doc").unwrap();
    assert_eq!(via_stem.path, created.path);
    // By frontmatter id.
    let via_id = doc::read_doc(&vault, &id).unwrap();
    assert_eq!(via_id.path, created.path);
    fs::remove_dir_all(&vault.root).ok();
}

/// One precedence for every doc reader: an id outranks a stem that
/// spells it, so `doc show` and `read` name the same file.
#[test]
fn read_by_id_outranks_a_stem_that_spells_the_id() {
    let vault = init_vault("read-id-over-stem");
    let id_owner = doc::create_doc(&vault, "doc", "Id owner", None).unwrap();
    let id = id_owner.field_str("id").unwrap();
    let stem_owner = doc::create_doc(&vault, "doc", "Stem owner", None).unwrap();
    let renamed = vault.docs_dir().join(format!("{id}.md"));
    fs::rename(&stem_owner.path, &renamed).unwrap();

    let read = doc::read_doc(&vault, &id).unwrap();
    assert_eq!(read.path, id_owner.path, "the id owns the name");

    // The explicit path addresses the stem owner — the escape from the
    // collision, and never a different answer than `read` gives for the
    // same path.
    let by_path = doc::read_doc(&vault, &renamed.display().to_string()).unwrap();
    assert_eq!(by_path.path, renamed);
    fs::remove_dir_all(&vault.root).ok();
}

/// Two docs sharing a stem are a loud ambiguity on the doc readers, with
/// both candidates named — never a first-match pick.
#[test]
fn read_reports_duplicate_stems_loudly() {
    let vault = init_vault("read-dup-stem");
    let first = doc::create_doc(&vault, "doc", "Alpha note", None).unwrap();
    let second = doc::create_doc(&vault, "doc", "Beta note", None).unwrap();
    let nested = vault.docs_dir().join("sub");
    fs::create_dir_all(&nested).unwrap();
    let moved = nested.join("alpha-note.md");
    fs::rename(&second.path, &moved).unwrap();

    let error = doc::read_doc(&vault, "alpha-note").unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("ambiguous"),
        "the ambiguity must be named: {message}"
    );
    assert!(
        message.contains(&nask_core::graph::vault_relative_path(&vault, &first.path))
            && message.contains(&nask_core::graph::vault_relative_path(&vault, &moved)),
        "the error must name both candidates: {message}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A bare `x.md` reference resolves the same way as the stem form, so a
/// doc in a subdirectory is readable through it.
#[test]
fn read_accepts_a_bare_md_reference_in_a_subdirectory() {
    let vault = init_vault("read-bare-md");
    let created = doc::create_doc(&vault, "doc", "Nested note", None).unwrap();
    let nested = vault.docs_dir().join("sub");
    fs::create_dir_all(&nested).unwrap();
    let moved = nested.join("nested-note.md");
    fs::rename(&created.path, &moved).unwrap();

    for form in ["nested-note", "nested-note.md", "docs/sub/nested-note.md"] {
        let read = doc::read_doc(&vault, form).unwrap();
        assert_eq!(read.path, moved, "form {form:?}");
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn read_missing_errors_not_found() {
    let vault = init_vault("read-missing");
    match doc::read_doc(&vault, "missing") {
        Err(DocError::NotFound(_)) => {}
        other => panic!("expected NotFound, got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn read_rejects_paths_outside_docs_dir() {
    let vault = init_vault("traversal");
    doc::create_doc(&vault, "doc", "Safe", None).unwrap();
    // An absolute path outside docs/ must not be readable.
    match doc::read_doc(&vault, &vault.root.join("nask.yaml").display().to_string()) {
        Err(DocError::NotFound(_)) => {}
        other => panic!("expected NotFound, got {other:?}"),
    }
    // Parent traversal must be rejected.
    match doc::read_doc(&vault, "../nask.yaml") {
        Err(DocError::NotFound(_)) => {}
        other => panic!("expected NotFound, got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// Full-pipeline pin: a frontmatter-only document (frontmatter + zero body)
/// must flow through read → list → graph without error and stay readable
/// by id — the end-to-end arm of the document-shape edges.
#[test]
fn frontmatter_only_flows_through_read_list_graph() {
    let vault = init_vault("fm-only-pipeline");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let path = vault.docs_dir().join("fm-only.md");
    // A hand-written, schema-complete frontmatter-only doc (no body at all).
    fs::write(
        &path,
        "---\nid: NASK-ab12cd\ntype: doc\ntitle: Frontmatter only\ncreated: 2026-08-22T00:00:00Z\nupdated: 2026-08-22T00:00:00Z\n---\n",
    )
    .unwrap();

    // read: resolves by frontmatter id with an empty body.
    let doc = doc::read_doc(&vault, "NASK-ab12cd").unwrap();
    assert!(doc.doc.frontmatter.as_ref().is_some());
    assert_eq!(doc.doc.body, "", "frontmatter-only doc has empty body");

    // list: the doc is listed as a typed doc (schema-complete frontmatter).
    let report = doc::list_docs(&vault, None).unwrap();
    assert_eq!(
        report.docs.len(),
        1,
        "frontmatter-only doc must appear in the typed listing: {:?}",
        report.errors
    );
    assert!(
        report.errors.is_empty(),
        "no listing errors: {:?}",
        report.errors
    );

    // graph: the empty body is scanned without error and produces a node.
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph
            .nodes()
            .iter()
            .any(|node| node.id.as_deref() == Some("NASK-ab12cd")
                || node.path.ends_with("fm-only.md")),
        "frontmatter-only doc must appear as a graph node"
    );

    fs::remove_dir_all(&vault.root).ok();
}

/// Unix helper: the test-only symlink creation wrapper (mirrors the
/// `target_test.rs` pattern). Returns `false` when symlinks are unavailable
/// so the caller can skip.
#[cfg(unix)]
fn symlink_or_skip(target: &std::path::Path, link: &std::path::Path) -> bool {
    match std::os::unix::fs::symlink(target, link) {
        Ok(()) => true,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported
            ) =>
        {
            false
        }
        Err(error) => panic!("could not create test symlink: {error}"),
    }
}

/// A symlinked directory INSIDE the vault pointing outside must not let a
/// doc write escape the vault root. A direct `docs/escape/x.md` path
/// resolves lexically inside `docs/` but canonically outside; the write
/// must be rejected with a containment error, never written through the
/// link.
#[cfg(unix)]
#[test]
fn doc_write_rejects_symlinked_dir_escaping_outward() {
    let vault = init_vault("symlink-write");
    let outside = nask_core::test_support::scratch_path(format!(
        "nask-doc-symlink-outside-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&outside);
    fs::create_dir_all(&outside).unwrap();

    // The escape link: vault docs/escape -> outside.
    let escape = vault.docs_dir().join("escape");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    if !symlink_or_skip(&outside, &escape) {
        return;
    }
    // An existing doc inside the vault that we attempt to write via the
    // linked path.
    let doc = doc::create_doc(&vault, "doc", "Target", None).unwrap();
    let linked = escape.join(doc.path.file_name().unwrap());
    let outside_target = outside.join(doc.path.file_name().unwrap());
    // The write-through path resolves to the linked file.
    fs::copy(&doc.path, &outside_target).unwrap();
    ls_ensure_link_target(&linked, &outside_target);

    // The write must be rejected (containment), never landing outside.
    let text = fs::read_to_string(&doc.path).unwrap();
    let result = doc::write_doc_text(&vault, &linked.display().to_string(), &text);
    assert!(
        result.is_err(),
        "write through an escaping symlink must be rejected"
    );

    let _ = fs::remove_dir_all(&outside);
    fs::remove_dir_all(&vault.root).ok();
}

/// A symlinked source directory inside the vault pointing outside must not
/// let a doc rename read its source through the link; the source resolution
/// (via `resolve_doc_path`) enforces canonical containment, so a rename
/// keyed by the linked path is rejected rather than operating on the file
/// outside.
#[cfg(unix)]
#[test]
fn doc_rename_rejects_symlinked_dir_escaping_outward() {
    let vault = init_vault("symlink-rename");
    let outside = nask_core::test_support::scratch_path(format!(
        "nask-doc-symlink-ren-outside-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&outside);
    fs::create_dir_all(&outside).unwrap();

    let escape = vault.docs_dir().join("escape");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    if !symlink_or_skip(&outside, &escape) {
        return;
    }
    let doc = doc::create_doc(&vault, "doc", "Rename me", None).unwrap();
    let version = doc.version();
    // A copy of the doc lives OUTSIDE through the link; the source path
    // `docs/escape/<stem>.md` resolves lexically inside but canonically
    // outside.
    let linked = escape.join(doc.path.file_name().unwrap());
    let outside_target = outside.join(doc.path.file_name().unwrap());
    fs::copy(&doc.path, &outside_target).unwrap();
    ls_ensure_link_target(&linked, &outside_target);

    // Renaming FROM the linked path must be rejected (containment), never
    // operating on the outside file.
    let res = doc::doc_rename_checked(&vault, &linked.display().to_string(), "renamed", &version);
    assert!(
        res.is_err(),
        "rename sourced through an escaping symlink must be rejected"
    );
    // The outside original stays untouched and the vault doc is intact.
    assert_eq!(
        fs::read_to_string(&outside_target).unwrap(),
        fs::read_to_string(&doc.path).unwrap()
    );
    assert!(
        !vault.docs_dir().join("knowledge/renamed.md").exists(),
        "no rename may land when the source failed containment"
    );

    let _ = fs::remove_dir_all(&outside);
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
fn ls_ensure_link_target(link: &std::path::Path, target: &std::path::Path) {
    let canonical = fs::canonicalize(link).unwrap();
    assert_eq!(canonical, fs::canonicalize(target).unwrap());
}

#[test]
fn list_filters_by_type_and_sorts_by_path() {
    let vault = init_vault("list");
    doc::create_doc(&vault, "doc", "Zebra", None).unwrap();
    doc::create_doc(&vault, "adr", "Gamma ADR", None).unwrap();
    doc::create_doc(&vault, "doc", "Alpha", None).unwrap();

    let all = doc::list_docs(&vault, None).unwrap();
    let paths: Vec<String> = all
        .docs
        .iter()
        .map(|n| n.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    // ADRs live under docs/adr/ with a sequential number;
    // `ADR-…` sorts before the lowercase flat docs.
    assert_eq!(paths, ["ADR-0001-gamma-adr.md", "alpha.md", "zebra.md"]);
    assert!(
        all.unimported.is_empty(),
        "no unimported: {:?}",
        all.unimported
    );
    assert!(all.errors.is_empty(), "no errors: {:?}", all.errors);

    let docs = doc::list_docs(&vault, Some("doc")).unwrap();
    assert_eq!(docs.docs.len(), 2);
    assert!(
        docs.docs
            .iter()
            .all(|n| n.field_str("type").as_deref() == Some("doc"))
    );

    let adrs = doc::list_docs(&vault, Some("adr")).unwrap();
    assert_eq!(adrs.docs.len(), 1);
    assert_eq!(
        adrs.docs[0].field_str("title").as_deref(),
        Some("Gamma ADR")
    );

    assert_eq!(
        doc::list_docs(&vault, Some("nope")).unwrap().docs,
        [] as [nask_core::doc::Doc; 0]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn list_on_vault_without_docs_dir_is_empty() {
    let vault = init_vault("no-docs");
    let report = doc::list_docs(&vault, None).unwrap();
    assert_eq!(report.docs, [] as [nask_core::doc::Doc; 0]);
    assert_eq!(report.unimported, [] as [nask_core::doc::UnimportedDoc; 0]);
    assert_eq!(
        report.errors,
        [] as [(std::path::PathBuf, std::string::String); 0]
    );
    fs::remove_dir_all(&vault.root).ok();
}

// doc list: per-file resilience + unimported listing
// ---------------------------------------------------------------------------

#[test]
fn list_reports_parse_errors_per_file_and_keeps_listing() {
    let vault = init_vault("list-malformed");
    doc::create_doc(&vault, "doc", "Good Doc", None).unwrap();
    // A malformed-YAML doc must not derail the listing: the per-file error
    // carries the file path, and the good doc still lists.
    let bad = vault.docs_dir().join("malformed.md");
    fs::write(&bad, "---\ntitle: [unclosed\n---\nbody\n").unwrap();

    let report = doc::list_docs(&vault, None).unwrap();
    assert_eq!(report.docs.len(), 1, "good doc still listed");
    assert_eq!(
        report.docs[0].field_str("title").as_deref(),
        Some("Good Doc")
    );
    assert_eq!(report.errors.len(), 1, "one per-file error");
    let (path, message) = &report.errors[0];
    assert_eq!(path, &bad, "error names the malformed file");
    assert!(!message.is_empty(), "error carries the parse reason");
    assert!(report.unimported.is_empty(), "no unimported entries");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn list_marks_unimported_docs_with_ephemeral_ids() {
    let vault = init_vault("list-unimported");
    // Plain markdown, no frontmatter: not a nask doc.
    let plain = vault.docs_dir().join("legacy.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&plain, "# Legacy heading\n\nOld body.\n").unwrap();
    // Frontmatter but no type: also not a nask doc.
    let typeless = vault.docs_dir().join("typeless.md");
    fs::write(&typeless, "---\ntitle: No Type\n---\n\nBody.\n").unwrap();

    let report = doc::list_docs(&vault, None).unwrap();
    assert!(report.docs.is_empty(), "no conformant docs");
    assert!(report.errors.is_empty(), "both files parse");
    assert_eq!(report.unimported.len(), 2, "both listed as unimported");
    let by_path: Vec<&doc::UnimportedDoc> = report
        .unimported
        .iter()
        .filter(|u| u.path == plain || u.path == typeless)
        .collect();
    assert_eq!(by_path.len(), 2);
    for unimported in &report.unimported {
        // Ephemeral index-only id: derived, stable, never collides with
        // generated ids (distinct prefix), never written into the file.
        assert!(
            unimported.id.starts_with("idx-"),
            "ephemeral id prefix: {}",
            unimported.id
        );
        assert!(
            !fs::read_to_string(&unimported.path)
                .unwrap()
                .contains(&unimported.id),
            "ephemeral id never lands in the file"
        );
        assert!(!unimported.title.is_empty(), "title from heading/stem");
    }
    let plain_entry = report
        .unimported
        .iter()
        .find(|u| u.path == plain)
        .expect("plain entry");
    assert_eq!(plain_entry.title, "Legacy heading");
    assert!(
        plain_entry.reason.contains("no frontmatter"),
        "reason: {}",
        plain_entry.reason
    );
    let typeless_entry = report
        .unimported
        .iter()
        .find(|u| u.path == typeless)
        .expect("typeless entry");
    assert!(
        typeless_entry.reason.contains("type"),
        "reason: {}",
        typeless_entry.reason
    );

    // Ephemeral ids are stable across runs (path-derived).
    let again = doc::list_docs(&vault, None).unwrap();
    assert_eq!(
        again.unimported[0].id, report.unimported[0].id,
        "ephemeral id must be stable"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn list_type_filter_hides_unimported_docs() {
    let vault = init_vault("list-unimported-filter");
    doc::create_doc(&vault, "doc", "Typed Doc", None).unwrap();
    let plain = vault.docs_dir().join("legacy.md");
    fs::write(&plain, "# Legacy\n\nBody.\n").unwrap();

    let unfiltered = doc::list_docs(&vault, None).unwrap();
    assert_eq!(unfiltered.docs.len(), 1);
    assert_eq!(unfiltered.unimported.len(), 1, "visible without a filter");

    // A type filter asks for typed docs; unimported docs have no valid
    // type and are excluded (documented decision).
    let filtered = doc::list_docs(&vault, Some("doc")).unwrap();
    assert_eq!(filtered.docs.len(), 1);
    assert!(
        filtered.unimported.is_empty(),
        "filtered listing hides unimported: {:?}",
        filtered.unimported
    );
    fs::remove_dir_all(&vault.root).ok();
}

// A doc with a MATCHING declared type but missing auto fields must be
// classified as unimported, never listed as a typed doc with a blank id —
// the classification runs regardless of the filter; only the rendering
// hides unimported when filtered.
#[test]
fn list_type_filter_excludes_nonconformant_docs_with_matching_type() {
    let vault = init_vault("list-filter-nonconformant");
    doc::create_doc(&vault, "doc", "Typed Doc", None).unwrap();
    // Declares a valid type + title but carries none of the auto fields:
    // not a nask doc.
    let partial = vault.docs_dir().join("partial.md");
    fs::write(
        &partial,
        "---\ntype: research-note\ntitle: Partial Note\n---\n\n# Partial Note\n",
    )
    .unwrap();

    // Unfiltered: classified as unimported with the reason, not a doc.
    let unfiltered = doc::list_docs(&vault, None).unwrap();
    assert!(
        unfiltered.docs.iter().all(|d| d.path != partial),
        "non-conformant doc is not a doc"
    );
    let entry = unfiltered
        .unimported
        .iter()
        .find(|u| u.path == partial)
        .expect("unimported entry");
    assert!(
        entry.reason.contains("missing auto field"),
        "reason: {}",
        entry.reason
    );

    // Filtered: the declared type MATCHES, but the doc is not conformant
    // — it must be excluded from the typed listing, and unimported stays
    // hidden.
    let filtered = doc::list_docs(&vault, Some("research-note")).unwrap();
    assert!(
        filtered.docs.iter().all(|d| d.path != partial),
        "non-conformant doc must not be listed as a typed doc"
    );
    assert_eq!(filtered.docs.len(), 0, "no conformant research notes");
    assert!(
        filtered.unimported.is_empty(),
        "unimported hidden when filtered"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_moves_to_trash() {
    let vault = init_vault("delete");
    let created = doc::create_doc(&vault, "doc", "Doomed", None).unwrap();
    let destination = doc::delete_doc(&vault, "doomed").unwrap();
    assert!(!created.path.exists());
    assert!(destination.starts_with(vault.docs_dir().join(".trash")));
    assert!(destination.is_file());
    assert_eq!(destination.file_name(), created.path.file_name());

    // Deleted docs disappear from list and reads.
    assert_eq!(
        doc::list_docs(&vault, None).unwrap().docs,
        [] as [nask_core::doc::Doc; 0]
    );
    match doc::read_doc(&vault, "doomed") {
        Err(DocError::NotFound(_)) => {}
        other => panic!("expected NotFound after delete, got {other:?}"),
    }
    // Deleting twice errors.
    match doc::delete_doc(&vault, "doomed") {
        Err(DocError::NotFound(_)) => {}
        other => panic!("expected NotFound on second delete, got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// version-checked doc delete: the current token deletes under the lock;
// stale and empty tokens are loud rejections that move nothing.

// ---------------------------------------------------------------------------
// Declared placement at create: the built-in family or the declared `dir`
// ---------------------------------------------------------------------------

/// Append text to the vault config.
fn append_placement_config(vault: &Vault, text: &str) {
    let path = vault.root.join(".nask/nask.yaml");
    let mut current = fs::read_to_string(&path).unwrap();
    if !current.ends_with('\n') {
        current.push('\n');
    }
    current.push_str(text);
    fs::write(&path, current).unwrap();
}

#[test]
fn create_lands_family_types_in_their_builtin_directory() {
    let vault = init_vault("placement-create");
    for (doc_type, directory) in [
        ("doc", "knowledge"),
        ("decision-brief", "knowledge"),
        ("api-reference", "engineering"),
        ("research-brief", "research"),
        ("plan", "planning"),
    ] {
        let created = doc::create_doc(&vault, doc_type, &format!("{doc_type} probe"), None)
            .unwrap_or_else(|error| panic!("{doc_type}: {error}"));
        assert_eq!(
            created.path.parent(),
            Some(vault.docs_dir().join(directory).as_path()),
            "{doc_type}"
        );
        assert!(created.path.is_file());
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_keeps_the_docs_root_for_a_register_type() {
    let vault = init_vault("placement-create-register");
    let created = doc::create_doc(&vault, "changelog", "Changelog probe", None).unwrap();
    assert_eq!(created.path, vault.docs_dir().join("changelog-probe.md"));
    assert!(
        !vault.docs_dir().join("community").exists(),
        "the community directory is retired"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_respects_a_declared_dir() {
    let vault = init_vault("placement-create-declared");
    append_placement_config(&vault, "doc_types:\n  doc:\n    dir: reference\n");
    let created = doc::create_doc(&vault, "doc", "Declared probe", None).unwrap();
    assert_eq!(
        created.path,
        vault.docs_dir().join("reference/declared-probe.md")
    );
    // A sibling type still uses its built-in family.
    let sibling = doc::create_doc(&vault, "decision-brief", "Sibling probe", None).unwrap();
    assert_eq!(
        sibling.path,
        vault.docs_dir().join("knowledge/sibling-probe.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The import twin of [`concurrent_adr_creates_allocate_distinct_numbers`]:
/// an unnumbered ADR's number comes from a scan-then-write held under the
/// destination directory's lock, so concurrent imports must allocate
/// distinct numbers.
#[test]
fn concurrent_adr_imports_allocate_distinct_numbers() {
    use std::collections::HashSet;
    use std::sync::{Arc, Barrier};
    use std::thread;

    const CALLERS: usize = 8;
    let root = nask_core::test_support::scratch_path(format!(
        "nask-doc-adr-import-race-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let vault = Vault::init(&root, "NASK").unwrap();
    fs::create_dir_all(vault.docs_dir()).unwrap();
    for index in 0..CALLERS {
        fs::write(
            vault.docs_dir().join(format!("foreign-{index}.md")),
            "---\ntype: adr\ntitle: \"Foreign\"\nstatus: \"proposed\"\n---\n\n# Foreign\n",
        )
        .unwrap();
    }

    let start = Arc::new(Barrier::new(CALLERS));
    let mut callers = Vec::with_capacity(CALLERS);
    for index in 0..CALLERS {
        let root = root.clone();
        let start = Arc::clone(&start);
        callers.push(thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            let source = vault.docs_dir().join(format!("foreign-{index}.md"));
            start.wait();
            doc::import_doc(&vault, &source, false)
        }));
    }
    let results: Vec<Result<doc::ImportOutcome, DocError>> = callers
        .into_iter()
        .map(|caller| caller.join().expect("caller thread"))
        .collect();

    let mut numbers: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for result in results {
        match result {
            Ok(doc::ImportOutcome::Converted { path, .. }) => {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_string();
                let number = name
                    .strip_prefix("ADR-")
                    .and_then(|rest| rest.split_once('-').map(|(digits, _)| digits.to_string()))
                    .expect("an imported ADR stem carries ADR-NNNN-");
                numbers.push(number);
            }
            Ok(other) => failures.push(format!("unexpected outcome: {other:?}")),
            Err(error) => failures.push(error.to_string()),
        }
    }
    assert!(
        failures.is_empty(),
        "concurrent ADR imports must not fail: {failures:?}"
    );
    let distinct: HashSet<&String> = numbers.iter().collect();
    assert_eq!(
        distinct.len(),
        CALLERS,
        "ADR numbers must be distinct across concurrent imports: {numbers:?}"
    );
    fs::remove_dir_all(&root).ok();
}
