// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doc lifecycle tests (delete / read-path / import / rename / template
//! field-satisfaction).
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;

use nask_core::doc::{self, DocError};
use nask_core::parse;
use nask_core::schema::SchemaError;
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

// ---------------------------------------------------------------------------

#[test]
fn delete_doc_checked_current_token_moves_to_trash() {
    let vault = init_vault("d5-doc-ok");
    let created = doc::create_doc(&vault, "doc", "Doomed", None).unwrap();
    let token = doc::read_doc(&vault, "doomed").unwrap().version();
    let destination = doc::delete_doc_checked(&vault, "doomed", &token).unwrap();
    assert!(!created.path.exists(), "the file is gone from docs/");
    assert!(destination.starts_with(vault.docs_dir().join(".trash")));
    assert!(destination.is_file());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_doc_checked_stale_token_deletes_nothing() {
    let vault = init_vault("d5-doc-stale");
    let created = doc::create_doc(&vault, "doc", "Doomed", None).unwrap();
    let err = doc::delete_doc_checked(&vault, "doomed", "deadbeef").unwrap_err();
    assert!(
        matches!(
            err,
            DocError::Precondition(nask_core::mutation::PreconditionError::Failed { .. })
        ),
        "err: {err:?}"
    );
    assert!(
        created.path.exists(),
        "a stale token must not move the live file"
    );
    // The doc must still read (the file was never moved away).
    assert_eq!(
        doc::read_doc(&vault, "doomed")
            .unwrap()
            .field_str("title")
            .as_deref(),
        Some("Doomed")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_doc_checked_empty_token_is_precondition_required() {
    let vault = init_vault("d5-doc-empty");
    let created = doc::create_doc(&vault, "doc", "Doomed", None).unwrap();
    let err = doc::delete_doc_checked(&vault, "doomed", "").unwrap_err();
    assert!(matches!(
        err,
        DocError::Precondition(nask_core::mutation::PreconditionError::Required { .. })
    ));
    assert!(created.path.exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_avoids_trash_collisions_with_timestamp() {
    let vault = init_vault("delete-collision");
    doc::create_doc(&vault, "doc", "Collision", None).unwrap();
    doc::delete_doc(&vault, "collision").unwrap();
    // Recreate the same title and delete again — must not clobber the
    // first trashed file.
    doc::create_doc(&vault, "doc", "Collision", None).unwrap();
    let destination = doc::delete_doc(&vault, "collision").unwrap();
    assert_ne!(destination, vault.docs_dir().join(".trash/collision.md"));
    assert!(destination.is_file());
    let trashed: Vec<_> = fs::read_dir(vault.docs_dir().join(".trash"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        trashed.len(),
        2,
        "both trashed files must survive: {trashed:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// restore: a trashed doc comes back with content intact
// ---------------------------------------------------------------------------

#[test]
fn restore_doc_round_trips_content_and_prunes_trash() {
    let vault = init_vault("doc-restore");
    let created = doc::create_doc(
        &vault,
        "doc",
        "Restorable",
        Some("body text\n\n## Notes\n\nkept"),
    )
    .unwrap();
    let before = fs::read_to_string(&created.path).unwrap();
    let token = doc::read_doc(&vault, "restorable").unwrap().version();
    let trash = doc::delete_doc_checked(&vault, "restorable", &token).unwrap();
    assert!(trash.starts_with(vault.docs_dir().join(".trash")));

    let restored = doc::restore_doc(&vault, "restorable").unwrap();
    assert!(
        restored.is_file(),
        "restored file exists: {}",
        restored.display()
    );
    assert!(!trash.exists(), "the trashed file is gone after restore");
    // True round-trip: the restored file is byte-identical to the
    // pre-delete doc (no data loss on delete → restore).
    let after = fs::read_to_string(&restored).unwrap();
    assert_eq!(after, before, "restored bytes equal pre-delete bytes");

    let read_back = doc::read_doc(&vault, "restorable").unwrap();
    assert_eq!(read_back.field_str("title").as_deref(), Some("Restorable"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn restore_doc_does_not_misstrip_stems_containing_yearish_tokens() {
    // A legit stem containing `-20<digit>` (`changelog-2023-notes`) must
    // NOT be treated as a collision-stamp prefix. The stamp stripper is
    // END-anchored to the exact `-YYYY-MM-DDTHH-MM-SSZ` shape the trash
    // fallback appends.
    let vault = init_vault("restore-stamp");
    let created = doc::create_doc(&vault, "doc", "Changelog 2023 Notes", None).unwrap();
    let stem = created
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .expect("slug stem");
    doc::delete_doc(&vault, stem).unwrap();

    // Restore by the FULL original stem: an exact match, never a false
    // NotFound caused by stripping `-2023` out of the name.
    let restored = doc::restore_doc(&vault, stem).unwrap();
    assert!(
        restored.is_file(),
        "full-stem restore matches: {}",
        restored.display()
    );
    assert!(doc::read_doc(&vault, stem).is_ok());

    // The mis-stripped prefix (`changelog`, the prefix a first-`-20` cut
    // would derive) must NOT false-match this doc.
    doc::delete_doc(&vault, stem).unwrap();
    let err = doc::restore_doc(&vault, "changelog").unwrap_err();
    assert!(
        matches!(err, DocError::NotFound(_)),
        "restoring the mis-stripped prefix must not resurrect a different doc: {err:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn restore_doc_by_id_and_refuses_unknown() {
    let vault = init_vault("doc-restore-id");
    let created = doc::create_doc(&vault, "doc", "By Id", None).unwrap();
    let id = created.field_str("id").unwrap();
    doc::delete_doc(&vault, &id).unwrap();
    let restored = doc::restore_doc(&vault, &id).unwrap();
    assert!(restored.is_file());
    let err = doc::restore_doc(&vault, "no-such-doc").unwrap_err();
    assert!(matches!(err, DocError::NotFound(_)), "err: {err:?}");
    fs::remove_dir_all(&vault.root).ok();
}

/// Three same-stem docs, one stem, three deletes back to back inside one
/// second (the serial-loss transcript): every delete must keep its own
/// file in `docs/.trash`, and every deleted document must be recoverable
/// by its id.
#[test]
fn three_same_name_deletes_in_one_second_keep_every_record() {
    use std::collections::HashSet;

    let vault = init_vault("trash-three");
    let mut ids: Vec<String> = Vec::new();
    for category in ["cat-a", "cat-b", "cat-c"] {
        let created = doc::create_doc_with(
            &vault,
            "research-note",
            "Trash Probe",
            Some("kept body\n"),
            Some(category),
        )
        .unwrap();
        assert_eq!(
            created.path.parent().unwrap(),
            vault.docs_dir().join("research").join(category),
            "each same-stem doc lands in its own category"
        );
        ids.push(created.field_str("id").unwrap());
    }

    for id in &ids {
        doc::delete_doc(&vault, id).unwrap();
    }

    let trash = vault.docs_dir().join(".trash");
    let names: Vec<String> = fs::read_dir(&trash)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names.len(),
        ids.len(),
        "every delete keeps its own trashed file: {names:?}"
    );
    let distinct: HashSet<&String> = names.iter().collect();
    assert_eq!(
        distinct.len(),
        ids.len(),
        "distinct trashed names: {names:?}"
    );

    // Every record survives: recover each by its id, with body intact.
    for id in &ids {
        let restored = doc::restore_doc(&vault, id).unwrap();
        assert!(restored.is_file(), "restored: {}", restored.display());
        let read_back = doc::read_doc(&vault, id).unwrap();
        assert_eq!(read_back.field_str("title").as_deref(), Some("Trash Probe"));
        assert!(
            read_back.doc.body.contains("kept body"),
            "body survives the trash round trip: {}",
            read_back.doc.body
        );
    }
    assert_eq!(
        fs::read_dir(&trash).unwrap().count(),
        0,
        "the trash is empty after every restore"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The restore fallback name must be verified, never renamed onto blindly:
/// a live doc sitting on the restore's preferred name must not be
/// clobbered — the restore extends to `<base>-<stamp>-2`.
#[test]
fn restore_into_a_taken_live_fallback_name_does_not_clobber() {
    const LIVE_BYTES: &str =
        "---\nid: NASK-live00\ntitle: 'Live Twin'\ntype: doc\n---\n\nlive original\n";
    let vault = init_vault("restore-clobber");
    let docs = vault.docs_dir();
    let trash = docs.join(".trash");

    // A first same-stem trash holds the trash's preferred name, so the
    // twin below lands on the stamped fallback name.
    let first_id = doc::create_doc(&vault, "doc", "Twin Contest", None)
        .unwrap()
        .field_str("id")
        .unwrap();
    doc::delete_doc(&vault, &first_id).unwrap();
    let created = doc::create_doc(&vault, "doc", "Twin Contest", Some("twin body\n")).unwrap();
    let twin_bytes = fs::read_to_string(&created.path).unwrap();
    let id = created.field_str("id").unwrap();

    // Each attempt mints the twin's trashed name (the delete) and restores
    // it inside the same second; when the clock boundary falls between the
    // two, the restore's fresh-stamp fallback lands on a free name instead
    // and the twin comes back live — the next attempt re-mints its stamp,
    // so a crossed boundary is recovered rather than retried against a
    // fixed stamp. The live-bytes assertion runs on every attempt: that is
    // the no-clobber guarantee under test.
    let mut landed: Option<std::path::PathBuf> = None;
    for _attempt in 0..50 {
        doc::delete_doc(&vault, &id).unwrap();
        let trashed_name = fs::read_dir(&trash)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .find(|name| name != "twin-contest.md")
            .expect("the twin carries the stamped fallback name");
        // Take the restore's preferred name live with bytes of its own.
        let live = docs.join(&trashed_name);
        fs::write(&live, LIVE_BYTES).unwrap();

        let restored = doc::restore_doc(&vault, &id).unwrap();
        assert_eq!(
            fs::read_to_string(&live).unwrap(),
            LIVE_BYTES,
            "the live file must never be clobbered"
        );
        let expected = format!("{}-2.md", trashed_name.trim_end_matches(".md"));
        if restored.file_name().unwrap().to_string_lossy() == expected {
            landed = Some(restored);
            break;
        }
        // The clock crossed the second boundary: the fallback landed on a
        // free fresh-stamp name and the twin is live again. Drop the seed
        // and re-mint on the next attempt.
        fs::remove_file(&live).unwrap();
    }
    let landed = landed.expect("a same-second attempt within 50 tries");
    assert_eq!(
        fs::read_to_string(&landed).unwrap(),
        twin_bytes,
        "the extended name carries the twin's bytes"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// N same-stem docs deleted from N threads released by one barrier: the
/// trash-directory lock makes check-and-extend one critical section, so
/// every delete keeps its own file.
#[test]
fn concurrent_same_name_deletes_keep_every_record() {
    use std::collections::HashSet;
    use std::sync::{Arc, Barrier};
    use std::thread;

    const CALLERS: usize = 8;
    let root = nask_core::test_support::scratch_path(format!(
        "nask-doc-trash-race-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let vault = Vault::init(&root, "NASK").unwrap();
    let mut paths = Vec::with_capacity(CALLERS);
    for index in 0..CALLERS {
        let created = doc::create_doc_with(
            &vault,
            "research-note",
            "Pooled Trash",
            None,
            Some(&format!("race-{index}")),
        )
        .unwrap();
        paths.push(created.path.display().to_string());
    }

    let start = Arc::new(Barrier::new(CALLERS));
    let mut callers = Vec::with_capacity(CALLERS);
    for path in paths {
        let root = root.clone();
        let start = Arc::clone(&start);
        callers.push(thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            start.wait();
            doc::delete_doc(&vault, &path)
        }));
    }
    let results: Vec<Result<std::path::PathBuf, DocError>> = callers
        .into_iter()
        .map(|caller| caller.join().expect("caller thread"))
        .collect();

    let failures: Vec<String> = results
        .iter()
        .filter_map(|result| result.as_ref().err().map(ToString::to_string))
        .collect();
    assert!(
        failures.is_empty(),
        "every concurrent delete must succeed: {failures:?}"
    );

    let vault = Vault::discover(&root).expect("discover vault");
    let names: Vec<String> = fs::read_dir(vault.docs_dir().join(".trash"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names.len(),
        CALLERS,
        "every deleted doc keeps its own file: {names:?}"
    );
    let distinct: HashSet<&String> = names.iter().collect();
    assert_eq!(distinct.len(), CALLERS, "distinct trashed names: {names:?}");
    fs::remove_dir_all(&root).ok();
}

#[test]
fn concurrent_renames_to_one_stem_leave_one_winner() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let root = nask_core::test_support::scratch_path(format!(
        "nask-doc-rename-race-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let vault = Vault::init(&root, "NASK").unwrap();
    let alpha = doc::create_doc(&vault, "doc", "Alpha One", None).unwrap();
    let bravo = doc::create_doc(&vault, "doc", "Bravo Two", None).unwrap();
    let alpha_text = fs::read_to_string(&alpha.path).unwrap();
    let bravo_text = fs::read_to_string(&bravo.path).unwrap();
    let alpha_token = doc::read_doc(&vault, &alpha.path.display().to_string())
        .unwrap()
        .version();
    let bravo_token = doc::read_doc(&vault, &bravo.path.display().to_string())
        .unwrap()
        .version();

    let start = Arc::new(Barrier::new(2));
    let callers = [
        (alpha.path.clone(), alpha_token),
        (bravo.path.clone(), bravo_token),
    ]
    .into_iter()
    .map(|(path, token)| {
        let root = root.clone();
        let start = Arc::clone(&start);
        thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            start.wait();
            doc::doc_rename_checked(&vault, &path.display().to_string(), "collision", &token)
        })
    })
    .collect::<Vec<_>>();
    let results: Vec<Result<std::path::PathBuf, DocError>> = callers
        .into_iter()
        .map(|caller| caller.join().expect("caller thread"))
        .collect();

    let destination = vault.docs_dir().join("knowledge/collision.md");
    let wins: Vec<&std::path::PathBuf> = results
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .collect();
    let losses: Vec<&DocError> = results
        .iter()
        .filter_map(|result| result.as_ref().err())
        .collect();
    assert_eq!(wins.len(), 1, "exactly one rename may land: {results:?}");
    assert_eq!(losses.len(), 1, "the other must refuse loudly: {results:?}");
    assert_eq!(
        wins[0], &destination,
        "the winner lands at the contested path"
    );
    match losses[0] {
        DocError::Exists(path) => {
            assert_eq!(
                path.as_str(),
                nask_core::graph::vault_relative_path(&vault, &destination),
                "the refusal names the occupied path"
            );
        }
        other => panic!("expected a loud Exists, got {other:?}"),
    }
    assert!(destination.is_file(), "one file at the contested path");

    // The loser stays at its source path with its bytes intact; the
    // winner's content is the file at the destination.
    let alpha_gone = !alpha.path.exists();
    let bravo_gone = !bravo.path.exists();
    assert_ne!(alpha_gone, bravo_gone, "exactly one source file was moved");
    let (winner_text, loser_path, loser_text) = if alpha_gone {
        (&alpha_text, &bravo.path, &bravo_text)
    } else {
        (&bravo_text, &alpha.path, &alpha_text)
    };
    assert_eq!(
        fs::read_to_string(&destination).unwrap(),
        *winner_text,
        "the winner's content is intact"
    );
    assert!(
        loser_path.is_file(),
        "the loser is still at its source path"
    );
    assert_eq!(
        fs::read_to_string(loser_path).unwrap(),
        *loser_text,
        "the loser's bytes are intact"
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn rename_and_create_landing_the_same_stem_agree() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let root = nask_core::test_support::scratch_path(format!(
        "nask-doc-rename-create-race-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let vault = Vault::init(&root, "NASK").unwrap();
    // The source doc carries the same title the create will use, so the
    // collision takes the loud same-title `Exists` arm (never the
    // different-title id fallback), whichever op lands second.
    let source = write_doc_at(
        &vault,
        "docs/alpha-one.md",
        "NASK-renameA",
        "Shared Stem",
        None,
    );
    // Inbound linkers widen the rename's destination-check-to-move window
    // (the graph plan and the per-file rewrites run inside it), so the
    // create's path check genuinely lands inside the rename's window.
    for index in 0..6 {
        write_doc_at(
            &vault,
            &format!("docs/inbound-{index}.md"),
            &format!("NASK-inb{index:03}"),
            &format!("Inbound {index}"),
            Some("[[alpha-one]]"),
        );
    }
    let source_text = fs::read_to_string(&source).unwrap();
    let token = doc::read_doc(&vault, &source.display().to_string())
        .unwrap()
        .version();

    let start = Arc::new(Barrier::new(2));
    let rename_root = root.clone();
    let rename_start = Arc::clone(&start);
    let rename_source = source.display().to_string();
    let renamer = thread::spawn(move || {
        let vault = Vault::discover(&rename_root).expect("discover vault");
        rename_start.wait();
        doc::doc_rename_checked(&vault, &rename_source, "shared-stem", &token)
    });
    let create_root = root.clone();
    let create_start = Arc::clone(&start);
    let creator = thread::spawn(move || {
        let vault = Vault::discover(&create_root).expect("discover vault");
        create_start.wait();
        doc::create_doc(&vault, "doc", "Shared Stem", None)
    });

    let rename_result = renamer.join().expect("renamer thread");
    let create_result = creator.join().expect("creator thread");
    let target = vault.docs_dir().join("knowledge/shared-stem.md");

    let wins = usize::from(rename_result.is_ok()) + usize::from(create_result.is_ok());
    assert_eq!(
        wins, 1,
        "exactly one of rename/create may land: rename={rename_result:?} create={create_result:?}"
    );
    for error in [rename_result.as_ref().err(), create_result.as_ref().err()]
        .into_iter()
        .flatten()
    {
        match error {
            DocError::Exists(path) => {
                assert_eq!(
                    path.as_str(),
                    nask_core::graph::vault_relative_path(&vault, &target),
                    "the refusal names the contested path"
                );
            }
            other => panic!("expected a loud Exists, got {other:?}"),
        }
    }
    assert!(target.is_file(), "one file at the contested path");
    if rename_result.is_ok() {
        // The rename landed: the source moved to the contested path and
        // the create refused without writing.
        assert!(!source.exists(), "the renamed source is gone");
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            source_text,
            "the renamed file's content is intact"
        );
    } else {
        // The create landed: the source is untouched and the contested
        // file is the created doc.
        assert!(
            source.is_file(),
            "the source stays put when the create wins"
        );
        assert_eq!(
            fs::read_to_string(&source).unwrap(),
            source_text,
            "the source's bytes are intact"
        );
        let created = doc::read_doc(&vault, &target.display().to_string()).unwrap();
        assert_ne!(
            created.field_str("id").as_deref(),
            Some("NASK-renameA"),
            "the contested file is the created doc, not the source"
        );
    }
    fs::remove_dir_all(&root).ok();
}

#[test]
fn body_override_bypasses_template() {
    let vault = init_vault("body-override");
    let doc = doc::create_doc(&vault, "doc", "Direct", Some("custom body line\n")).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(text.contains("custom body line"), "{text}");
    assert!(
        !text.contains("## Overview"),
        "template body leaked into override: {text}"
    );
    let fm = doc.doc.frontmatter.as_ref().unwrap();
    assert_eq!(fm_str(fm, "title"), "Direct");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn user_template_renders_into_created_doc() {
    let vault = init_vault("user-template");
    fs::create_dir_all(vault.root.join(".nask/templates/docs/adr")).unwrap();
    fs::write(
        vault.root.join(".nask/templates/docs/adr/adr.md"),
        "# {{ title }}\n\nCustom ADR body for {{ id }}\n",
    )
    .unwrap();
    let doc = doc::create_doc(&vault, "adr", "Overridden", None).unwrap();
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(text.contains("Custom ADR body"), "{text}");
    assert!(!text.contains("## Context"), "builtin leaked: {text}");
    let fm = doc.doc.frontmatter.as_ref().unwrap();
    assert_eq!(fm_str(fm, "status"), "draft");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn update_auto_fields_strips_obsolete_derived_keys() {
    // The auto-field pass bumps `updated` and strips the obsolete derived
    // keys content_hash/word_count from files that still carry them
    // (strip-on-write normalisation).
    let vault = init_vault("update");
    let mut doc = doc::create_doc(&vault, "doc", "Mutable", None).unwrap();
    let before_created = doc.field_str("created").unwrap();

    doc.doc.body.push_str("\nextra words for the update");
    let updated = doc::update_doc_auto_fields(&doc);

    let fm = updated.doc.frontmatter.as_ref().unwrap();
    assert!(
        fm_str(fm, "updated") >= before_created,
        "updated must be bumped"
    );
    assert!(
        !fm.contains_key(Value::String("content_hash".to_string())),
        "content_hash must be stripped"
    );
    assert!(
        !fm.contains_key(Value::String("word_count".to_string())),
        "word_count must be stripped"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Path resolution forms
// ---------------------------------------------------------------------------

#[test]
fn read_doc_accepts_docs_prefixed_path() {
    let vault = init_vault("docs-prefix");
    doc::create_doc(&vault, "doc", "Hello World", None).unwrap();
    let doc = doc::read_doc(&vault, "docs/knowledge/hello-world.md").unwrap();
    assert_eq!(doc.path, vault.docs_dir().join("knowledge/hello-world.md"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn read_doc_accepts_dot_docs_prefixed_path() {
    let vault = init_vault("dot-docs-prefix");
    doc::create_doc(&vault, "doc", "Hello World", None).unwrap();
    let doc = doc::read_doc(&vault, "./docs/knowledge/hello-world.md").unwrap();
    assert_eq!(doc.path, vault.docs_dir().join("knowledge/hello-world.md"));
    fs::remove_dir_all(&vault.root).ok();
}

/// A `./` spelling is a vault-root path, not a docs-relative name: the
/// docs tree is named by its bare stem or its `docs/` path.
#[test]
fn read_doc_refuses_a_dot_path_that_names_no_root_file() {
    let vault = init_vault("dot-relative");
    doc::create_doc(&vault, "doc", "Hello World", None).unwrap();
    let error = doc::read_doc(&vault, "./hello-world.md").unwrap_err();
    assert!(matches!(error, DocError::NotFound(_)), "{error}");
    let doc = doc::read_doc(&vault, "docs/knowledge/hello-world.md").unwrap();
    assert_eq!(doc.path, vault.docs_dir().join("knowledge/hello-world.md"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn read_doc_accepts_docs_prefixed_stem() {
    let vault = init_vault("docs-stem");
    doc::create_doc(&vault, "doc", "Hello World", None).unwrap();
    let doc = doc::read_doc(&vault, "docs/knowledge/hello-world").unwrap();
    assert_eq!(doc.path, vault.docs_dir().join("knowledge/hello-world.md"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn read_doc_accepts_absolute_path_within_docs_dir() {
    let vault = init_vault("absolute");
    doc::create_doc(&vault, "doc", "Hello World", None).unwrap();
    let absolute = vault.docs_dir().join("knowledge/hello-world.md");
    let doc = doc::read_doc(&vault, &absolute.display().to_string()).unwrap();
    assert_eq!(doc.path, absolute);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn delete_doc_accepts_docs_prefixed_path() {
    let vault = init_vault("delete-docs-prefix");
    doc::create_doc(&vault, "doc", "Hello World", None).unwrap();
    let target = doc::delete_doc(&vault, "docs/knowledge/hello-world.md").unwrap();
    assert_eq!(target, vault.docs_dir().join(".trash/hello-world.md"));
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Custom types with mandatory fields via template frontmatter
// ---------------------------------------------------------------------------

fn write_changelog_schema(vault: &Vault) {
    fs::write(
        vault.schema_path(),
        r"doc_types:
  changelog:
    fields:
      title:
        kind: mandatory
      version:
        kind: mandatory
",
    )
    .unwrap();
}

fn write_changelog_template(vault: &Vault, frontmatter: &str, body: &str) {
    let templates = vault.root.join(".nask/templates/docs/changelog");
    fs::create_dir_all(&templates).unwrap();
    fs::write(
        templates.join("changelog.md"),
        format!("{frontmatter}{body}"),
    )
    .unwrap();
}

#[test]
fn template_frontmatter_satisfies_mandatory_fields() {
    let vault = init_vault("changelog");
    write_changelog_schema(&vault);
    write_changelog_template(
        &vault,
        "---\nversion: \"0.0.0\"\n---\n",
        "# {{ title }}\n\n## Changelog\n",
    );

    let doc = doc::create_doc(&vault, "changelog", "v1.0.0", None).unwrap();
    let fm = doc.doc.frontmatter.as_ref().expect("frontmatter");
    assert_eq!(fm_str(fm, "version"), "0.0.0");
    assert_eq!(fm_str(fm, "title"), "v1.0.0");
    // The template frontmatter must land in the doc frontmatter — never in
    // the body.
    assert!(
        !doc.doc.body.contains("version"),
        "template frontmatter leaked into body: {}",
        doc.doc.body
    );
    assert!(
        !doc.doc.body.contains("---"),
        "frontmatter delimiters leaked into body: {}",
        doc.doc.body
    );
    assert!(doc.doc.body.contains("# v1.0.0"), "{}", doc.doc.body);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn template_frontmatter_renders_placeholders() {
    let vault = init_vault("changelog-placeholder");
    write_changelog_schema(&vault);
    write_changelog_template(
        &vault,
        "---\nversion: \"{{ title }}\"\n---\n",
        "# {{ title }}\n",
    );

    let doc = doc::create_doc(&vault, "changelog", "v1.0.0", None).unwrap();
    let fm = doc.doc.frontmatter.as_ref().unwrap();
    assert_eq!(fm_str(fm, "version"), "v1.0.0");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn template_frontmatter_values_available_to_body() {
    let vault = init_vault("changelog-body");
    write_changelog_schema(&vault);
    write_changelog_template(
        &vault,
        "---\nversion: \"0.0.0\"\n---\n",
        "# {{ title }}\n\nCurrent version: {{ version }}\n",
    );

    let doc = doc::create_doc(&vault, "changelog", "v1.0.0", None).unwrap();
    assert!(
        doc.doc.body.contains("Current version: 0.0.0"),
        "{}",
        doc.doc.body
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn template_without_frontmatter_value_still_errors_on_missing() {
    let vault = init_vault("changelog-missing");
    write_changelog_schema(&vault);
    // Template exists but provides no `version` value.
    write_changelog_template(&vault, "", "# {{ title }}\n");

    match doc::create_doc(&vault, "changelog", "v1.0.0", None) {
        Err(DocError::Schema(SchemaError::MissingMandatory(fields))) => {
            assert!(fields.contains("version"), "got: {fields}");
        }
        other => panic!("expected MissingMandatory(version), got {other:?}"),
    }
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// doc import: foreign-doc conversion
// ---------------------------------------------------------------------------

#[test]
fn import_plain_md_becomes_valid_doc_with_byte_identical_body() {
    let vault = init_vault("import-plain");
    let path = vault.docs_dir().join("legacy.md");
    let body = "# Legacy doc\n\nSome **existing** content.\n\n- one\n- two\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, body).unwrap();

    let outcome = doc::import_doc(&vault, &path, false).unwrap();
    assert!(
        matches!(outcome, doc::ImportOutcome::Converted { .. }),
        "plain md must be converted: {outcome:?}"
    );

    let text = imported_text(&vault, &path);
    let doc = parse::Document::parse(&text).unwrap();
    let fm = doc.frontmatter.as_ref().expect("frontmatter added");
    for key in ["id", "type", "title", "created", "updated"] {
        assert!(
            fm.contains_key(Value::String(key.to_string())),
            "missing {key} after import"
        );
    }
    // The obsolete derived keys are not added by import.
    for key in ["content_hash", "word_count"] {
        assert!(
            !fm.contains_key(Value::String(key.to_string())),
            "{key} must not be emitted after import"
        );
    }
    assert_eq!(
        fm_str(fm, "title"),
        "Legacy doc",
        "title from first heading"
    );
    assert_eq!(fm_str(fm, "type"), "doc", "type from schema default");
    // The canonical blank line after the fence is serializer-owned; the
    // body content itself is byte-identical.
    assert_eq!(doc.body, format!("\n{body}"), "body must be byte-identical");

    // The result validates against the vault schema.
    let schema = nask_core::schema::builtin_schema();
    nask_core::schema::validate_doc(&schema, "doc", fm).unwrap();
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_foreign_frontmatter_preserves_keys_and_adds_auto_fields() {
    let vault = init_vault("import-foreign");
    let path = vault.docs_dir().join("foreign.md");
    let body = "---\ntitle: Foreign\nauthor: sabafshin\ncustom:\n  - a\n  - b\n---\n\n# Foreign\n\nBody here.\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, body).unwrap();

    let outcome = doc::import_doc(&vault, &path, false).unwrap();
    let doc::ImportOutcome::Converted {
        added,
        sections_added,
        doc_type,
        ..
    } = outcome
    else {
        panic!("foreign frontmatter doc must be converted: {outcome:?}");
    };
    assert!(
        added.contains(&"id".to_string()),
        "auto fields must be added: {added:?}"
    );
    assert_eq!(doc_type, "doc");
    assert!(sections_added.is_empty(), "no backfill by default");

    let text = imported_text(&vault, &path);
    let doc = parse::Document::parse(&text).unwrap();
    let fm = doc.frontmatter.as_ref().expect("frontmatter present");
    assert_eq!(fm_str(fm, "title"), "Foreign", "existing title preserved");
    assert_eq!(fm_str(fm, "author"), "sabafshin", "foreign key preserved");
    assert!(
        fm.contains_key(Value::String("custom".to_string())),
        "foreign list key preserved"
    );
    assert!(
        fm_str(fm, "id").starts_with("NASK-"),
        "id generated: {}",
        fm_str(fm, "id")
    );
    assert!(!fm_str(fm, "created").is_empty(), "created added");
    assert!(doc.body.contains("# Foreign"), "body preserved");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_of_a_complex_key_foreign_doc_is_refused_with_zero_bytes() {
    // A foreign file carrying a complex key cannot ride the canonical
    // re-render the import performs: the import refuses loudly and leaves
    // the file byte-identical (zero bytes) instead of silently
    // restructuring the entry. Every field the import would otherwise
    // fill is present except `type`, so the aborted set is the ONLY
    // re-render the import performs — the refusal is the gate's, never a
    // downstream parse failure of an already-mangled render.
    let vault = init_vault("import-complex-key");
    let path = vault.docs_dir().join("exotic-foreign.md");
    let text = "---\ntitle: \"Foreign\"\nid: \"NASK-fm99\"\ncreated: \"2026-08-01T00:00:00Z\"\nupdated: \"2026-08-01T00:00:00Z\"\n? [a, b]: \"v\"\n---\n\n# Foreign\n\nBody.\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, text).unwrap();

    let error = doc::import_doc(&vault, &path, false).expect_err("a lossy import is refused");
    assert!(matches!(error, DocError::Parse(_)), "{error:?}");
    assert_eq!(
        imported_text(&vault, &path),
        text,
        "zero bytes: a refused import leaves the file unchanged"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_fills_title_and_type_when_foreign_auto_fields_are_present() {
    let vault = init_vault("import-missing-schema-fields");
    let path = vault.docs_dir().join("schema-fields.md");
    let body = "# Inferred title\n\nForeign body.\n";
    let foreign = format!(
        "---\nid: NASK-foreign\ncreated: 2026-08-01T00:00:00Z\nupdated: 2026-08-01T00:00:00Z\ncontent_hash: sha256:placeholder\nword_count: 2\nauthor: external\n---\n\n{body}"
    );
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, foreign).unwrap();

    let outcome = doc::import_doc(&vault, &path, false)
        .expect("foreign docs with placeholder auto fields remain importable");
    assert!(
        matches!(outcome, doc::ImportOutcome::Converted { .. }),
        "schema fields must be filled: {outcome:?}"
    );

    let text = imported_text(&vault, &path);
    let doc = parse::Document::parse(&text).unwrap();
    let frontmatter = doc.frontmatter.as_ref().expect("frontmatter present");
    assert_eq!(fm_str(frontmatter, "title"), "Inferred title");
    assert_eq!(fm_str(frontmatter, "type"), "doc");
    // A foreign id is not a nask id: import re-mints one in the vault
    // shape instead of blessing a borrowed address.
    let id = fm_str(frontmatter, "id");
    assert_ne!(id, "NASK-foreign", "a foreign id must not be preserved");
    assert!(
        id.strip_prefix("NASK-").is_some_and(|suffix| {
            suffix.len() == 6
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        }),
        "the re-minted id has the vault shape: {id}"
    );
    assert_eq!(fm_str(frontmatter, "author"), "external");
    assert_eq!(doc.body, format!("\n{body}"));
    fs::remove_dir_all(&vault.root).ok();
}

/// A shape-valid, unclaimed id is the document's own: import keeps it.
#[test]
fn import_preserves_a_shape_valid_unclaimed_id() {
    let vault = init_vault("import-valid-id");
    let path = vault.docs_dir().join("kept.md");
    let text = "---\nid: NASK-keep01\ntitle: Kept\n---\n\n# Kept\n\nbody\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, text).unwrap();

    doc::import_doc(&vault, &path, false).expect("import");
    let parsed = parse::Document::parse(&imported_text(&vault, &path)).unwrap();
    assert_eq!(
        fm_str(parsed.frontmatter.as_ref().expect("frontmatter"), "id"),
        "NASK-keep01"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// `doc import` must not mint an id another document already claims: the
/// address would then silently name one of two files.
#[test]
fn import_remints_an_id_another_document_already_claims() {
    let vault = init_vault("import-claimed-id");
    let real = doc::create_doc(&vault, "doc", "Real", None).unwrap();
    let real_id = real.field_str("id").unwrap();
    let path = vault.docs_dir().join("claimant.md");
    fs::write(
        &path,
        format!("---\nid: {real_id}\ntitle: Claimant\n---\n\n# Claimant\n\nbody\n"),
    )
    .unwrap();

    doc::import_doc(&vault, &path, false).expect("import");
    let parsed = parse::Document::parse(&imported_text(&vault, &path)).unwrap();
    let imported_id = fm_str(parsed.frontmatter.as_ref().expect("frontmatter"), "id");
    assert_ne!(
        imported_id, real_id,
        "import must not create a duplicate id address"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_dry_run_changes_nothing() {
    let vault = init_vault("import-dry");
    let path = vault.docs_dir().join("dry.md");
    let body = "# Dry\n\nBody.\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, body).unwrap();
    let before = fs::read(&path).unwrap();

    let outcome = doc::import_doc(&vault, &path, true).unwrap();
    assert!(
        matches!(outcome, doc::ImportOutcome::Converted { .. }),
        "dry-run still reports what would change: {outcome:?}"
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        before,
        "dry-run must not write the file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_existing_doc_is_noop() {
    let vault = init_vault("import-noop");
    let doc = doc::create_doc(&vault, "doc", "Existing", None).unwrap();
    let before = fs::read(&doc.path).unwrap();

    let outcome = doc::import_doc(&vault, &doc.path, false).unwrap();
    assert!(
        matches!(outcome, doc::ImportOutcome::AlreadyNote { .. }),
        "an existing nask doc is a no-op: {outcome:?}"
    );
    assert_eq!(
        fs::read(&doc.path).unwrap(),
        before,
        "no-op must not rewrite the file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_rejects_non_markdown_and_missing_files() {
    let vault = init_vault("import-bad");
    let txt = vault.docs_dir().join("docs.txt");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&txt, "hello\n").unwrap();
    assert!(
        doc::import_doc(&vault, &txt, false).is_err(),
        "non-markdown must be rejected"
    );
    assert!(
        doc::import_doc(&vault, &vault.docs_dir().join("nope.md"), false).is_err(),
        "missing files must be rejected"
    );
    assert!(
        doc::import_doc(&vault, &vault.root.join("outside.md"), false).is_err(),
        "paths outside docs/ must be rejected"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// doc import: no section backfill by default; --skeleton-only
// headings-only backfill + verbose report
// ---------------------------------------------------------------------------

#[test]
fn import_default_never_backfills_template_sections() {
    let vault = init_vault("import-no-backfill");
    let path = vault.docs_dir().join("plain.md");
    let body = "# Plain\n\nJust content.\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, body).unwrap();

    let outcome = doc::import_doc(&vault, &path, false).unwrap();
    let doc::ImportOutcome::Converted {
        added,
        sections_added,
        doc_type,
        ..
    } = &outcome
    else {
        panic!("plain md must be converted: {outcome:?}");
    };
    assert_eq!(doc_type, "doc", "default type");
    assert!(
        sections_added.is_empty(),
        "default import must NEVER add sections: {sections_added:?}"
    );
    assert!(
        added.contains(&"title".to_string()) && added.contains(&"type".to_string()),
        "title/type are inferred by the import: {added:?}"
    );

    let text = imported_text(&vault, &path);
    for section in ["## Summary", "## Context", "## Details", "## Related"] {
        assert!(
            !text.contains(section),
            "body must stay byte-for-byte without the flag: {text}"
        );
    }
    assert!(text.contains("Just content."), "body preserved");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_skeleton_only_backfills_required_headings_without_template_prose() {
    let vault = init_vault("import-backfill");
    let path = vault.docs_dir().join("typed.md");
    let body = "---\ntype: doc\ntitle: Typed\n---\n\n# Typed\n\nContent.\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, body).unwrap();

    let outcome = doc::import_doc_opts(
        &vault,
        &path,
        doc::ImportOptions {
            dry_run: false,
            skeleton_only: true,
            raw: false,
        },
    )
    .unwrap();
    let doc::ImportOutcome::Converted { sections_added, .. } = &outcome else {
        panic!("must be converted: {outcome:?}");
    };

    let text = imported_text(&vault, &path);
    for section in ["Summary", "Context", "Details", "Related"] {
        assert!(
            text.contains(&format!("## {section}")),
            "missing required section {section} after backfill: {text}"
        );
        assert!(
            sections_added
                .iter()
                .any(|added| added.eq_ignore_ascii_case(section)),
            "report lists {section}: {sections_added:?}"
        );
    }
    // Skeleton-only: the template's placeholder prose is NEVER copied.
    assert!(
        !text.contains("<2-4 sentences") && !text.contains("why this note exists"),
        "no template placeholder prose on the skeleton path: {text}"
    );
    assert!(text.contains("Content."), "existing content preserved");
    // The backfilled doc validates and has no missing required sections.
    let schema = nask_core::schema::builtin_schema();
    let parsed = parse::Document::parse(&text).unwrap();
    nask_core::schema::validate_doc(
        &schema,
        "doc",
        parsed.frontmatter.as_ref().expect("frontmatter"),
    )
    .unwrap();
    assert!(
        !nask_core::conformance::backfill_candidate(&schema, "doc", &text),
        "no missing required sections after backfill"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_raw_pins_the_raw_caliber_and_preserves_declared_type() {
    let vault = init_vault("import-raw");
    let path = vault.docs_dir().join("shape-free.md");
    // A fully conformant doc of another type: without --raw this import
    // would be a no-op; --raw must still convert it (explicit intent).
    let body = "---\nid: NASK-raw01\ntype: research-note\ntitle: Shape free\ncategory: projects\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Shape free\n\n## Summary\n\nReal summary.\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, body).unwrap();

    let outcome = doc::import_doc_opts(
        &vault,
        &path,
        doc::ImportOptions {
            dry_run: false,
            skeleton_only: false,
            raw: true,
        },
    )
    .unwrap();
    let doc::ImportOutcome::Converted {
        doc_type,
        sections_added,
        ..
    } = &outcome
    else {
        panic!("--raw must convert even a conformant doc: {outcome:?}");
    };
    assert_eq!(doc_type, "raw");
    assert!(
        sections_added.is_empty(),
        "the raw caliber has no required sections: {sections_added:?}"
    );

    let text = imported_text(&vault, &path);
    let parsed = parse::Document::parse(&text).unwrap();
    let fm = parsed.frontmatter.as_ref().expect("frontmatter");
    assert_eq!(fm_str(fm, "type"), "raw");
    assert_eq!(
        fm_str(fm, "original_type"),
        "research-note",
        "the declared type is preserved losslessly: {text}"
    );
    assert!(text.contains("Real summary."), "body preserved");
    // The raw caliber is shape-free: it validates without any sections.
    let schema = nask_core::schema::builtin_schema();
    nask_core::schema::validate_doc(&schema, "raw", fm).unwrap();
    assert!(
        schema.doc_types["raw"].sections.is_empty(),
        "raw must declare no required sections"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_raw_accepts_a_foreign_file_without_frontmatter() {
    let vault = init_vault("import-raw-foreign");
    let path = vault.docs_dir().join("legacy.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, "# Legacy readme\n\nArbitrary text.\n").unwrap();

    let outcome = doc::import_doc_opts(
        &vault,
        &path,
        doc::ImportOptions {
            dry_run: false,
            skeleton_only: false,
            raw: true,
        },
    )
    .unwrap();
    let doc::ImportOutcome::Converted { doc_type, .. } = outcome else {
        panic!("foreign file must convert: {outcome:?}");
    };
    assert_eq!(doc_type, "raw");
    let text = imported_text(&vault, &path);
    assert!(text.contains("type: \"raw\""), "{text}");
    assert!(text.contains("title: \"Legacy readme\""), "{text}");
    assert!(text.contains("Arbitrary text."), "{text}");
    // No section headings are invented for a shape-free import.
    assert!(!text.contains("## Summary"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_with_flag_on_conformant_doc_is_unchanged_noop() {
    let vault = init_vault("import-backfill-noop");
    let doc = doc::create_doc(&vault, "doc", "Existing", None).unwrap();
    let before = fs::read(&doc.path).unwrap();

    let outcome = doc::import_doc_opts(
        &vault,
        &doc.path,
        doc::ImportOptions {
            dry_run: false,
            skeleton_only: true,
            raw: false,
        },
    )
    .unwrap();
    assert!(
        matches!(outcome, doc::ImportOutcome::AlreadyNote { .. }),
        "a conformant doc with nothing to backfill stays a no-op: {outcome:?}"
    );
    assert_eq!(
        fs::read(&doc.path).unwrap(),
        before,
        "no-op must not rewrite the file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_dry_run_with_backfill_flag_reports_without_writing() {
    let vault = init_vault("import-backfill-dry");
    let path = vault.docs_dir().join("dry.md");
    let body = "# Dry\n\nBody.\n";
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&path, body).unwrap();
    let before = fs::read(&path).unwrap();

    let outcome = doc::import_doc_opts(
        &vault,
        &path,
        doc::ImportOptions {
            dry_run: true,
            skeleton_only: true,
            raw: false,
        },
    )
    .unwrap();
    let doc::ImportOutcome::Converted { sections_added, .. } = outcome else {
        panic!("dry-run still reports the pending import: {outcome:?}");
    };
    assert!(
        !sections_added.is_empty(),
        "dry-run reports the sections that would be added: {sections_added:?}"
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        before,
        "dry-run must not write the file"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// doc import: partial/unknown frontmatter fallback
// ---------------------------------------------------------------------------

/// The text of an imported document, resolved by stem because a placed
/// type relocates the file under its base during the import.
fn imported_text(vault: &Vault, source: &std::path::Path) -> String {
    let stem = source
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .expect("foreign fixture stem");
    let imported = doc::read_doc(vault, stem).expect("imported doc resolves");
    fs::read_to_string(imported.path).expect("imported doc text")
}

/// Import the file at `path` (created by the caller) and re-parse it.
fn import_and_parse(
    vault: &Vault,
    path: &std::path::Path,
) -> (doc::ImportOutcome, parse::Document) {
    let outcome = doc::import_doc(vault, path, false).unwrap();
    let text = imported_text(vault, path);
    let parsed = parse::Document::parse(&text).unwrap();
    (outcome, parsed)
}

#[test]
fn import_unknown_type_falls_back_to_default_and_preserves_original() {
    let vault = init_vault("import-unknown-type");
    let path = vault.docs_dir().join("unknown.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(
        &path,
        "---\ntype: foobar\ntitle: Strange\n---\n\n# Strange\n\nBody.\n",
    )
    .unwrap();

    let (outcome, parsed) = import_and_parse(&vault, &path);
    let doc::ImportOutcome::Converted {
        added,
        sections_added,
        doc_type,
        ..
    } = outcome
    else {
        panic!("unknown-type doc must import: {outcome:?}");
    };
    assert_eq!(doc_type, "doc", "fallback to the schema default type");
    assert_eq!(sections_added, [] as [std::string::String; 0]);
    let fm = parsed.frontmatter.as_ref().expect("frontmatter");
    assert_eq!(fm_str(fm, "type"), "doc", "type rewritten to the fallback");
    assert_eq!(
        fm_str(fm, "original_type"),
        "foobar",
        "the original type survives verbatim"
    );
    assert!(
        added.contains(&"original_type".to_string()),
        "report lists the preserved type: {added:?}"
    );

    // The fallback doc validates against the schema.
    let schema = nask_core::schema::builtin_schema();
    nask_core::schema::validate_doc(&schema, "doc", fm).unwrap();
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_research_note_without_category_defaults_to_projects() {
    let vault = init_vault("import-research-category");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    // research-note with type but no category: the locked convention
    // defaults the category to `projects`.
    let missing = vault.docs_dir().join("research-note.md");
    fs::write(
        &missing,
        "---\ntype: research-note\ntitle: No Category\n---\n\n# No Category\n\nBody.\n",
    )
    .unwrap();
    let (outcome, parsed) = import_and_parse(&vault, &missing);
    let doc::ImportOutcome::Converted { added, .. } = outcome else {
        panic!("category-less research note must import: {outcome:?}");
    };
    let fm = parsed.frontmatter.as_ref().expect("frontmatter");
    assert_eq!(fm_str(fm, "category"), "projects", "default category");
    assert!(
        added.contains(&"category".to_string()),
        "report lists the added category: {added:?}"
    );
    let schema = nask_core::schema::builtin_schema();
    nask_core::schema::validate_doc(&schema, "research-note", fm).unwrap();

    // An explicit category is preserved, not overwritten.
    let explicit = vault.docs_dir().join("explicit.md");
    fs::write(
        &explicit,
        "---\ntype: research-note\ntitle: With Category\ncategory: standards\n---\n\n# With Category\n\nBody.\n",
    )
    .unwrap();
    let (outcome, parsed) = import_and_parse(&vault, &explicit);
    let doc::ImportOutcome::Converted { added, .. } = outcome else {
        panic!("explicit-category note must import: {outcome:?}");
    };
    assert_eq!(
        fm_str(
            parsed.frontmatter.as_ref().expect("frontmatter"),
            "category"
        ),
        "standards",
        "explicit category preserved"
    );
    assert!(
        !added.contains(&"category".to_string()),
        "no category rewrite when present: {added:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// doc import: cheap-first no-op detection + validate-on-convert
// ---------------------------------------------------------------------------

#[test]
fn import_noop_path_skips_full_validation_when_fields_present() {
    let vault = init_vault("import-noop-validate");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    // A field-complete doc whose mandatory custom field is missing (a
    // tool-written doc left behind by a later schema change — here
    // research-note without its mandatory `category`). Under
    // validate-on-convert the no-op path is the cheap field-presence
    // check only — the full schema validation gates the CONVERT path,
    // not the no-op path. The missing mandatory field still surfaces
    // through `nask lint` / `nask doctor`. Stale content_hash/word_count
    // keys do not affect the decision.
    let frontmatter = "---\ntype: research-note\ntitle: Drifted\nid: NASK-drft\n\
                       created: 2026-08-08T00:00:00Z\nupdated: 2026-08-08T00:00:00Z\n\
                       content_hash: sha256:stale\nword_count: 3\n";
    let body = "# Drifted\n\nBody.\n";
    let path = vault.docs_dir().join("drifted.md");
    fs::write(&path, format!("{frontmatter}---\n\n{body}")).unwrap();

    let outcome = doc::import_doc(&vault, &path, false).unwrap();
    assert!(
        matches!(outcome, doc::ImportOutcome::AlreadyNote { .. }),
        "hash-consistent doc is a no-op even with a missing mandatory \
         custom field (validate-on-convert): {outcome:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_converted_doc_still_fails_loudly_on_schema_error() {
    // Validate-on-convert keeps the loud gate on the CONVERT path: a
    // doc that converts (stale derived fields force the rewrite) but
    // whose declared type still misses a mandatory field after the
    // conversion must error, never silently no-op.
    let vault = init_vault("import-convert-validate");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    // adr declares `status` mandatory; the conversion path does not
    // fabricate it, so the final validation must fail loudly.
    let path = vault.docs_dir().join("adr.md");
    fs::write(
        &path,
        "---\ntype: adr\ntitle: Decision One\nstatus: accepted\n---\n\n# Decision One\n\nBody.\n",
    )
    .unwrap();
    // All mandatory fields present → converts cleanly.
    let outcome = doc::import_doc(&vault, &path, false).unwrap();
    assert!(
        matches!(outcome, doc::ImportOutcome::Converted { .. }),
        "complete adr imports: {outcome:?}"
    );

    // Now strip the mandatory `status` — the stale (missing) field makes
    // the derived fields mismatch, so the conversion proceeds and the
    // final validation must reject it loudly.
    let broken = vault.docs_dir().join("broken.md");
    fs::write(
        &broken,
        "---\ntype: adr\ntitle: Decision Two\n---\n\n# Decision Two\n\nBody.\n",
    )
    .unwrap();
    let error = doc::import_doc(&vault, &broken, false)
        .expect_err("conversion of an invalid adr must error loudly");
    assert!(
        matches!(error, DocError::Schema(SchemaError::MissingMandatory(ref field)) if field == "status"),
        "expected the missing-mandatory status error, got: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_matrix_typed_type_missing_category_missing_unknown_all_validate() {
    let vault = init_vault("import-matrix");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let cases: Vec<(&str, &str)> = vec![
        // Typed, complete.
        (
            "typed.md",
            "---\ntype: research-note\ntitle: Typed\ncategory: standards\n---\n\n# Typed\n\nBody.\n",
        ),
        // Type missing → fallback to the default type.
        (
            "type-missing.md",
            "---\ntitle: Type Missing\n---\n\n# Type Missing\n\nBody.\n",
        ),
        // research-note with type but no category → default category.
        (
            "category-missing.md",
            "---\ntype: research-note\ntitle: Category Missing\n---\n\n# Category Missing\n\nBody.\n",
        ),
        // Unknown type → fallback + original preserved.
        (
            "unknown-type.md",
            "---\ntype: custom-thing\ntitle: Unknown\n---\n\n# Unknown\n\nBody.\n",
        ),
    ];
    let schema = nask_core::schema::builtin_schema();
    for (name, content) in cases {
        let path = vault.docs_dir().join(name);
        fs::write(&path, content).unwrap();
        let outcome = doc::import_doc(&vault, &path, false).unwrap();
        let doc::ImportOutcome::Converted { doc_type, .. } = outcome else {
            panic!("{name} must convert");
        };
        assert!(
            schema.doc_types.contains_key(&doc_type),
            "{name}: resolved type {doc_type} must be declared"
        );
        let text = imported_text(&vault, &path);
        let parsed = parse::Document::parse(&text).unwrap();
        nask_core::schema::validate_doc(
            &schema,
            &doc_type,
            parsed.frontmatter.as_ref().expect("frontmatter"),
        )
        .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
    fs::remove_dir_all(&vault.root).ok();
}

// doc category get/set
// ---------------------------------------------------------------------------

#[test]
fn category_get_returns_category_and_set_moves_file() {
    let vault = init_vault("category-move");
    let doc = doc::create_doc_with(
        &vault,
        "research-note",
        "Category Move",
        None,
        Some("standards"),
    )
    .unwrap();
    assert_eq!(
        doc.path,
        vault.docs_dir().join("research/standards/category-move.md")
    );
    assert_eq!(
        doc::doc_category(&vault, "category-move").unwrap(),
        "standards"
    );

    // Set moves the file into docs/research/<category>/ keeping the
    // filename, updates the frontmatter, and refreshes the auto fields.
    let change = doc::set_doc_category(&vault, "category-move", "projects").unwrap();
    assert_eq!(change.from, doc.path);
    assert_eq!(
        change.to,
        vault.docs_dir().join("research/projects/category-move.md")
    );
    assert!(change.to.is_file(), "moved file exists");
    assert!(!change.from.exists(), "old path gone");

    let moved = doc::read_doc(&vault, "category-move").unwrap();
    assert_eq!(moved.field_str("category").as_deref(), Some("projects"));
    // The moved file carries no derived keys (content_hash/word_count).
    let text = fs::read_to_string(&change.to).unwrap();
    assert!(!text.contains("content_hash"), "{text}");
    assert!(!text.contains("word_count"), "{text}");
    assert_eq!(
        doc::doc_category(&vault, "category-move").unwrap(),
        "projects",
        "get works after the move"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_set_same_category_is_noop() {
    let vault = init_vault("category-noop");
    doc::create_doc_with(&vault, "research-note", "Stable", None, Some("projects")).unwrap();
    let change = doc::set_doc_category(&vault, "stable", "projects").unwrap();
    assert_eq!(change.from, change.to, "no-op when already in the category");
    assert!(
        doc::set_doc_category(&vault, "stable", "projects")
            .unwrap()
            .to
            .is_file()
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_set_keeps_wikilinks_resolving() {
    let vault = init_vault("category-links");
    doc::create_doc_with(&vault, "research-note", "Target", None, Some("old")).unwrap();
    let linker = doc::create_doc(&vault, "doc", "Linker", None).unwrap();
    // The linker wikilinks the target by stem.
    let text = fs::read_to_string(&linker.path).unwrap();
    let with_link = text.replace("## Related", "## Related\n\n- [[target]]\n");
    doc::write_doc_text(&vault, "linker", &with_link).unwrap();
    // A second inbound file links the target by its vault-root path — the
    // class that would otherwise go stale silently.
    let path_linker = write_doc_at(
        &vault,
        "docs/notes/path-linker.md",
        "NASK-pathlnk",
        "Path Linker",
        Some("[Target](docs/research/old/target.md)"),
    );

    let change = doc::set_doc_category(&vault, "target", "new").expect("move across categories");
    assert_ne!(change.from, change.to);

    // Graph resolution is stem-based: the wikilink still resolves after
    // the move.
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.resolves("target"),
        "stem wikilink must keep resolving after the move"
    );
    assert!(
        graph.resolves("docs/research/new/target.md"),
        "new path resolves too"
    );
    // The path-form inbound link is rewritten to the moved file's own
    // relative destination, so it resolves exactly (no stale path left).
    let rewritten = fs::read_to_string(&path_linker).unwrap();
    assert!(
        rewritten.contains("- [Target](../research/new/target.md)"),
        "the path-form inbound link must be rewritten: {rewritten}"
    );
    assert!(
        !graph
            .dangling_links("docs/notes/path-linker.md")
            .contains(&"docs/research/old/target.md".to_string()),
        "no stale path link may remain"
    );
    assert!(
        link_findings(&lint_doc(&vault, &path_linker)).is_empty(),
        "the rewritten inbound file must lint clean: {:?}",
        lint_doc(&vault, &path_linker)
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_tools_reject_wrong_types_and_unsafe_categories() {
    let vault = init_vault("category-errors");
    doc::create_doc(&vault, "doc", "Plain Doc", None).unwrap();
    let note = doc::create_doc_with(&vault, "research-note", "Note", None, Some("a")).unwrap();
    let note_id = note.field_str("id").unwrap();

    // Category operations are research-note-only (loud error otherwise).
    match doc::doc_category(&vault, "plain-doc") {
        Err(DocError::CategoryType(ty)) => assert_eq!(ty, "doc"),
        other => panic!("expected CategoryType, got {other:?}"),
    }
    match doc::set_doc_category(&vault, "plain-doc", "x") {
        Err(DocError::CategoryType(ty)) => assert_eq!(ty, "doc"),
        other => panic!("expected CategoryType, got {other:?}"),
    }

    // Unsafe category names are loud errors: empty, path separators,
    // traversal, hidden dirs.
    for bad in ["", "a/b", "a\\b", "..", ".hidden", "a..b", "a b"] {
        assert!(
            doc::set_doc_category(&vault, &note_id, bad).is_err(),
            "category {bad:?} must be rejected"
        );
    }
    // The note is untouched after the failed sets.
    assert!(note.path.is_file());
    assert_eq!(
        doc::doc_category(&vault, &note_id).unwrap(),
        "a",
        "category unchanged after rejected sets"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_set_target_exists_errors() {
    let vault = init_vault("category-collision");
    let note = doc::create_doc_with(&vault, "research-note", "Collide", None, Some("one")).unwrap();
    let note_id = note.field_str("id").unwrap();
    // A second file with the same filename in the target category
    // (distinct content — the create path would reject a slug collision;
    // resolving by the unique id finds the real note).
    let target = vault
        .docs_dir()
        .join("research/two")
        .join(note.path.file_name().unwrap());
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(
        &target,
        "---\ntitle: Other\nid: NASK-other\n---\n\n# Other\n",
    )
    .unwrap();

    match doc::set_doc_category(&vault, &note_id, "two") {
        Err(DocError::Exists(path)) => {
            assert_eq!(path, nask_core::graph::vault_relative_path(&vault, &target));
        }
        other => panic!("expected Exists, got {other:?}"),
    }
    // The original file is untouched.
    assert!(note.path.is_file());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn concurrent_category_moves_into_one_category_keep_one_name() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let root = nask_core::test_support::scratch_path(format!(
        "nask-doc-category-race-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let vault = Vault::init(&root, "NASK").unwrap();
    let alpha =
        doc::create_doc_with(&vault, "research-note", "Pooled Move", None, Some("cat-a")).unwrap();
    let bravo =
        doc::create_doc_with(&vault, "research-note", "Pooled Move", None, Some("cat-b")).unwrap();
    let alpha_text = fs::read_to_string(&alpha.path).unwrap();
    let bravo_text = fs::read_to_string(&bravo.path).unwrap();
    let alpha_token = doc::read_doc(&vault, &alpha.path.display().to_string())
        .unwrap()
        .version();
    let bravo_token = doc::read_doc(&vault, &bravo.path.display().to_string())
        .unwrap()
        .version();

    let start = Arc::new(Barrier::new(2));
    let callers = [
        (alpha.path.clone(), alpha_token),
        (bravo.path.clone(), bravo_token),
    ]
    .into_iter()
    .map(|(path, token)| {
        let root = root.clone();
        let start = Arc::clone(&start);
        thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            start.wait();
            doc::set_doc_category_checked(&vault, &path.display().to_string(), &token, "target")
        })
    })
    .collect::<Vec<_>>();
    let results: Vec<Result<doc::CategoryChange, DocError>> = callers
        .into_iter()
        .map(|caller| caller.join().expect("caller thread"))
        .collect();

    let target = vault.docs_dir().join("research/target/pooled-move.md");
    let wins: Vec<&doc::CategoryChange> = results
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .collect();
    let losses: Vec<&DocError> = results
        .iter()
        .filter_map(|result| result.as_ref().err())
        .collect();
    assert_eq!(wins.len(), 1, "exactly one move may land: {results:?}");
    assert_eq!(losses.len(), 1, "the other must refuse loudly: {results:?}");
    assert_eq!(
        wins[0].to, target,
        "the winner lands in the target category"
    );
    match losses[0] {
        DocError::Exists(path) => {
            assert_eq!(
                path.as_str(),
                nask_core::graph::vault_relative_path(&vault, &target),
                "the refusal names the occupied path"
            );
        }
        other => panic!("expected a loud Exists, got {other:?}"),
    }

    // Both files present: the winner moved, the loser is at its source.
    assert!(target.is_file(), "one file at the contested name");
    let alpha_gone = !alpha.path.exists();
    let bravo_gone = !bravo.path.exists();
    assert_ne!(alpha_gone, bravo_gone, "exactly one source file was moved");
    let (winner_id, loser_path, loser_text) = if alpha_gone {
        (alpha.field_str("id").unwrap(), &bravo.path, &bravo_text)
    } else {
        (bravo.field_str("id").unwrap(), &alpha.path, &alpha_text)
    };
    assert!(
        loser_path.is_file(),
        "the loser is still at its source path"
    );
    assert_eq!(
        fs::read_to_string(loser_path).unwrap(),
        *loser_text,
        "the loser's bytes are intact"
    );
    let moved = fs::read_to_string(&target).unwrap();
    assert!(
        moved.contains("category: \"target\""),
        "the moved file carries the new category: {moved}"
    );
    assert!(
        moved.contains(winner_id.as_str()),
        "the moved file keeps the winner's identity"
    );
    fs::remove_dir_all(&root).ok();
}

/// One mover's report: which op it was, the doc's source path, and
/// whether it landed (`Ok`) or refused loudly (`Err`).
type MoverOutcome = (&'static str, std::path::PathBuf, Result<(), DocError>);

/// A vault with two mutually linked docs and `linkers` further files that
/// link to A. Returns the vault and the two docs' source paths.
fn mutually_linked_move_vault(
    linkers: usize,
) -> (
    Vault,
    std::path::PathBuf,
    std::path::PathBuf,
    Vec<std::path::PathBuf>,
) {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-doc-move-deadlock-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let vault = Vault::init(&root, "NASK").unwrap();
    let alpha = write_doc_at(
        &vault,
        "docs/deadlock-a.md",
        "NASK-dlka01",
        "Deadlock A",
        Some("[B](research/cat-z/deadlock-b.md)"),
    );
    let bravo = write_research_note_at(
        &vault,
        "docs/research/cat-z/deadlock-b.md",
        "NASK-dlkb02",
        "Deadlock B",
        "cat-z",
        Some("[A](../../deadlock-a.md)"),
    );
    let mut linker_paths = Vec::with_capacity(linkers);
    for index in 0..linkers {
        linker_paths.push(write_doc_at(
            &vault,
            &format!("docs/linker-{index:02}.md"),
            &format!("NASK-dlkl{index:02}"),
            &format!("Linker {index:02}"),
            Some("[A](deadlock-a.md)"),
        ));
    }
    (vault, alpha, bravo, linker_paths)
}

/// The vault-relative, `/`-separated node path the graph reports for an
/// absolute path.
fn graph_path(vault: &Vault, path: &std::path::Path) -> String {
    path.strip_prefix(&vault.root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

/// The dangling links whose source is a file a transaction planned and
/// committed: every source outside the set of docs a landed move
/// relocated. A file that a concurrent move relocates between the graph
/// scan and the plan read is dropped from the other transaction's plan,
/// so a link out of that file can stay stale while both operations
/// report success — a separate defect, not a failure of the transaction
/// under test. Every other source is a file the landed transaction
/// planned and committed, where a dangling link is this test's failure.
fn dangling_in_committed_files(
    dangling: &[(String, String)],
    relocated: &BTreeSet<String>,
) -> Vec<(String, String)> {
    dangling
        .iter()
        .filter(|(source, _)| !relocated.contains(source))
        .cloned()
        .collect()
}

/// Assert the property the move transaction guarantees: no link dangles
/// in a file it planned and committed.
fn assert_no_dangling_in_committed_files(
    dangling: &[(String, String)],
    relocated: &BTreeSet<String>,
) {
    let offending = dangling_in_committed_files(dangling, relocated);
    assert!(
        offending.is_empty(),
        "a link in a file the transaction planned and committed must resolve: {offending:?}"
    );
}

/// Assert the pair's landing split: at least one move landed, every loser
/// refused loudly and kept its source bytes, and no link dangles in a file
/// the landed transaction planned and committed.
fn assert_move_pair_outcome(
    vault: &Vault,
    alpha: &std::path::Path,
    bravo: &std::path::Path,
    linkers: &[std::path::PathBuf],
    before: &BTreeMap<std::path::PathBuf, String>,
    outcomes: &[MoverOutcome],
) {
    let landed = outcomes
        .iter()
        .filter(|(_, _, result)| result.is_ok())
        .count();
    assert!(landed >= 1, "at least one move must land: {outcomes:?}");
    for (label, source, result) in outcomes {
        let Err(error) = result else {
            continue;
        };
        let loud = matches!(
            error,
            DocError::NotFound(_)
                | DocError::Precondition(_)
                | DocError::Exists(_)
                | DocError::InboundIncomplete { .. }
        );
        assert!(loud, "{label} must lose loudly, got {error:?}");
        assert!(
            source.is_file(),
            "{label} lost but left its source path ({} missing)",
            source.display()
        );
    }

    let renamed = vault.docs_dir().join("deadlock-a2.md");
    let moved = vault.docs_dir().join("research/cat-y/deadlock-b.md");
    let rename_landed = outcomes
        .iter()
        .any(|(label, _, result)| *label == "rename" && result.is_ok());
    let category_landed = outcomes
        .iter()
        .any(|(label, _, result)| *label == "category" && result.is_ok());
    if rename_landed {
        assert!(renamed.is_file(), "the rename landed at its destination");
        assert!(!alpha.exists(), "the rename left no copy at the source");
    } else {
        assert!(alpha.is_file(), "the aborted rename kept its source");
        // The linkers belong to the rename's inbound set alone, so an
        // aborted rename leaves every one of them byte-identical — the
        // proof that it wrote nothing before it refused.
        for linker in linkers {
            assert_eq!(
                fs::read_to_string(linker).unwrap(),
                before[linker],
                "the aborted rename leaves its inbound files byte-identical: {}",
                linker.display()
            );
        }
        if !category_landed {
            assert_eq!(
                fs::read_to_string(alpha).unwrap(),
                before[alpha],
                "the aborted rename wrote nothing to its source"
            );
            assert_eq!(
                fs::read_to_string(bravo).unwrap(),
                before[bravo],
                "the aborted rename wrote nothing to the other inbound doc"
            );
        }
    }
    if category_landed {
        assert!(
            moved.is_file(),
            "the category move landed at its destination"
        );
        assert!(
            !bravo.exists(),
            "the category move left no copy at the source"
        );
    } else {
        assert!(bravo.is_file(), "the aborted move kept its source");
    }

    // Whatever the split, a link in a file the transaction planned and
    // committed must resolve: an aborted op writes nothing, and a landed
    // op repoints every inbound link it planned before it moves. The one
    // exclusion is the doc a landed move relocated — a concurrent move
    // can drop that file from the other plan, which is the separate
    // stale-plan defect and not this change's contract.
    let mut relocated = BTreeSet::new();
    if rename_landed {
        relocated.insert(graph_path(vault, &renamed));
    }
    if category_landed {
        relocated.insert(graph_path(vault, &moved));
    }
    let graph = nask_core::graph::build_vault_graph(vault).unwrap();
    assert_no_dangling_in_committed_files(&graph.dangling(), &relocated);
}

/// A rename of A and a category move of B, where each doc links to the
/// other, are the ABBA pair: the rename's inbound batch names B and the
/// category move's inbound batch names A, so taking the batch keys in plan
/// order after the source key acquires the same two file keys in opposite
/// orders. The transaction acquires its whole file-key set in one ascending
/// pass instead, so the pair serialises.
///
/// A deadlocked op blocks in `flock` with no timeout, so this test cannot
/// `join()`: each mover reports over a channel and a receive timeout fails
/// the test rather than hanging the binary. This is the repetition-based
/// regression signal; the deterministic proof of the acquisition order is
/// the `transaction_file_keys` unit test.
#[test]
fn concurrent_rename_and_category_on_mutually_linked_docs_do_not_deadlock() {
    use std::sync::mpsc;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use std::time::Duration;

    let (vault, alpha, bravo, linkers) = mutually_linked_move_vault(32);
    // The pre-move bytes of both docs and every linker: an aborted move
    // must leave all of them untouched.
    let mut before: BTreeMap<std::path::PathBuf, String> = BTreeMap::new();
    for path in linkers.iter().chain([&alpha, &bravo]) {
        before.insert(path.clone(), fs::read_to_string(path).unwrap());
    }
    let alpha_token = doc::read_doc(&vault, &alpha.display().to_string())
        .unwrap()
        .version();
    let bravo_token = doc::read_doc(&vault, &bravo.display().to_string())
        .unwrap()
        .version();

    let (sender, receiver) = mpsc::channel::<MoverOutcome>();
    let start = Arc::new(Barrier::new(2));
    let rename = {
        let root = vault.root.clone();
        let start = Arc::clone(&start);
        let sender = sender.clone();
        let alpha = alpha.clone();
        thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            start.wait();
            let result = doc::doc_rename_checked(
                &vault,
                &alpha.display().to_string(),
                "deadlock-a2",
                &alpha_token,
            )
            .map(|_| ());
            sender.send(("rename", alpha, result)).ok();
        })
    };
    let category = {
        let root = vault.root.clone();
        let start = Arc::clone(&start);
        let sender = sender.clone();
        let bravo = bravo.clone();
        thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            start.wait();
            let result = doc::set_doc_category_checked(
                &vault,
                &bravo.display().to_string(),
                &bravo_token,
                "cat-y",
            )
            .map(|_| ());
            sender.send(("category", bravo, result)).ok();
        })
    };
    drop(sender);

    let mut outcomes: Vec<MoverOutcome> = Vec::new();
    for _ in 0..2 {
        match receiver.recv_timeout(Duration::from_secs(30)) {
            Ok(outcome) => outcomes.push(outcome),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("deadlock: a move blocked in flock past the 30 s bound");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("a mover thread panicked before reporting");
            }
        }
    }
    rename.join().expect("rename thread");
    category.join().expect("category thread");

    assert_move_pair_outcome(&vault, &alpha, &bravo, &linkers, &before, &outcomes);
    fs::remove_dir_all(&vault.root).ok();
}

/// The narrowed assertion must still fail on a dangling link in a file the
/// landed transaction planned and committed: the pair's linkers are planned
/// by both transactions and never moved, so a dangling link out of one is
/// exactly that class.
#[test]
#[should_panic(expected = "planned and committed must resolve")]
fn move_pair_link_assertion_rejects_a_dangling_link_in_a_planned_file() {
    let mut relocated = BTreeSet::new();
    relocated.insert("docs/deadlock-a2.md".to_string());
    let dangling = vec![("docs/linker-00.md".to_string(), "deadlock-a".to_string())];
    assert_no_dangling_in_committed_files(&dangling, &relocated);
}

/// A link out of the doc a landed move relocated is the separate
/// stale-plan defect, so the narrowed assertion ignores it; the pair test
/// then reports only the property this change guarantees.
#[test]
fn move_pair_link_assertion_ignores_a_relocated_source() {
    let mut relocated = BTreeSet::new();
    relocated.insert("docs/research/cat-y/deadlock-b.md".to_string());
    let dangling = vec![(
        "docs/research/cat-y/deadlock-b.md".to_string(),
        "deadlock-a".to_string(),
    )];
    assert_no_dangling_in_committed_files(&dangling, &relocated);
}

/// The no-op control for the ordered pass: A links to B by an unambiguous
/// stem wikilink, so the category move's rewrite of A is byte-identical and
/// A drops out of the move's plan. The two ops then touch disjoint file
/// keys and must both succeed — the ordered pass must not turn a no-op
/// inbound entry into a false rejection.
#[test]
fn rename_and_category_with_a_noop_rewrite_both_succeed() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let root =
        nask_core::test_support::scratch_path(format!("nask-doc-move-noop-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let vault = Vault::init(&root, "NASK").unwrap();
    let alpha = write_doc_at(
        &vault,
        "docs/noop-a.md",
        "NASK-noopa1",
        "Noop A",
        Some("[[noop-b]]"),
    );
    let bravo = write_research_note_at(
        &vault,
        "docs/research/cat-z/noop-b.md",
        "NASK-noopb2",
        "Noop B",
        "cat-z",
        None,
    );
    for index in 0..8 {
        write_doc_at(
            &vault,
            &format!("docs/noop-linker-{index:02}.md"),
            &format!("NASK-noopl{index:02}"),
            &format!("Noop Linker {index:02}"),
            Some("[A](noop-a.md)"),
        );
    }
    let alpha_token = doc::read_doc(&vault, &alpha.display().to_string())
        .unwrap()
        .version();
    let bravo_token = doc::read_doc(&vault, &bravo.display().to_string())
        .unwrap()
        .version();

    let start = Arc::new(Barrier::new(2));
    let rename = {
        let root = root.clone();
        let start = Arc::clone(&start);
        thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            start.wait();
            doc::doc_rename_checked(
                &vault,
                &alpha.display().to_string(),
                "noop-a2",
                &alpha_token,
            )
        })
    };
    let category = {
        let root = root.clone();
        let start = Arc::clone(&start);
        thread::spawn(move || {
            let vault = Vault::discover(&root).expect("discover vault");
            start.wait();
            doc::set_doc_category_checked(
                &vault,
                &bravo.display().to_string(),
                &bravo_token,
                "cat-y",
            )
        })
    };
    let renamed = rename.join().expect("rename thread");
    let moved = category.join().expect("category thread");
    assert!(
        renamed.is_ok(),
        "the rename must land despite the no-op inbound entry: {renamed:?}"
    );
    assert!(
        moved.is_ok(),
        "the category move must land despite the no-op inbound entry: {moved:?}"
    );
    assert!(
        vault.docs_dir().join("knowledge/noop-a2.md").is_file(),
        "the renamed doc is at its destination"
    );
    assert!(
        vault.docs_dir().join("research/cat-y/noop-b.md").is_file(),
        "the moved doc is at its destination"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    let dangling = graph.dangling();
    assert!(
        dangling.is_empty(),
        "no link may dangle after the pair: {dangling:?}"
    );
    fs::remove_dir_all(&root).ok();
}

/// Write a research-note carrying a hand-written complex (sequence) key —
/// a frontmatter entry the canonical re-render is lossy for. `category`
/// is `None` for the absent-field variant.
fn write_complex_key_research_note_at(
    vault: &Vault,
    rel: &str,
    id: &str,
    title: &str,
    category: Option<&str>,
) -> std::path::PathBuf {
    let path = vault.root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let category = category.map_or_else(String::new, |category| {
        format!("category: \"{category}\"\n")
    });
    let text = format!(
        "---\nid: {id}\ntype: research-note\ntitle: {title}\n{category}\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n\
         y: [{{? [c, d]: w}}]\n---\n\n## {title}\n\nbody\n"
    );
    fs::write(&path, text).unwrap();
    path
}

#[test]
fn category_set_lossy_refusal_leaves_zero_side_effects() {
    // A research-note whose frontmatter cannot ride the canonical
    // re-render (a complex key) refuses the category update. The refusal
    // must fire BEFORE any side effect: no inbound rewrite, no move, the
    // bytes untouched. The retry cannot complete either — it must
    // surface the refusal again, never a silent Ok.
    let vault = init_vault("category-lossy-refusal");
    let note = write_complex_key_research_note_at(
        &vault,
        "docs/research/projects/stale-note.md",
        "NASK-fm0500",
        "Stale Note",
        Some("projects"),
    );
    let inbound = write_doc_at(
        &vault,
        "docs/notes/linker.md",
        "NASK-ink001",
        "Linker",
        Some("[Stale Note](docs/research/projects/stale-note.md)"),
    );
    let note_before = fs::read_to_string(&note).unwrap();
    let inbound_before = fs::read_to_string(&inbound).unwrap();

    let err = doc::set_doc_category(&vault, "NASK-fm0500", "other")
        .expect_err("the lossy rewrite is refused");
    assert!(
        err.to_string().contains("the canonical render is lossy"),
        "the refusal names the lossy gate: {err}"
    );
    assert!(note.is_file(), "a refused move must not relocate the file");
    assert!(
        !vault
            .docs_dir()
            .join("research/other/stale-note.md")
            .exists(),
        "the destination must not exist after a refusal"
    );
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        note_before,
        "a refusal must leave the doc bytes byte-identical"
    );
    assert_eq!(
        fs::read_to_string(&inbound).unwrap(),
        inbound_before,
        "a refusal must leave every inbound file byte-identical"
    );
    assert_eq!(
        doc::doc_category(&vault, "NASK-fm0500").unwrap(),
        "projects",
        "the frontmatter category is unchanged"
    );

    // The retry: the same lossy render refuses again — loudly, with the
    // same zero side effects, never a path-only Ok.
    let retry = doc::set_doc_category(&vault, "NASK-fm0500", "other");
    assert!(retry.is_err(), "the retry must not report Ok: {retry:?}");
    assert!(note.is_file(), "the retry must not move the file");
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        note_before,
        "the retry must leave the bytes byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_set_lossy_refusal_with_absent_category_leaves_zero_side_effects() {
    // The absent-`category` variant: the refusal must not relocate the
    // doc into the target category with the mandatory field absent, and
    // the retry must stay loud.
    let vault = init_vault("category-lossy-absent");
    let note = write_complex_key_research_note_at(
        &vault,
        "docs/research/projects/no-cat-note.md",
        "NASK-fm0600",
        "No Cat Note",
        None,
    );
    let before = fs::read_to_string(&note).unwrap();

    let err = doc::set_doc_category(&vault, "NASK-fm0600", "other")
        .expect_err("the lossy rewrite is refused");
    assert!(
        err.to_string().contains("the canonical render is lossy"),
        "the refusal names the lossy gate: {err}"
    );
    assert!(note.is_file(), "a refused move must not relocate the file");
    assert!(
        !vault
            .docs_dir()
            .join("research/other/no-cat-note.md")
            .exists(),
        "the destination must not exist after a refusal"
    );
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        before,
        "a refusal must leave the bytes byte-identical"
    );
    assert!(
        matches!(
            doc::doc_category(&vault, "NASK-fm0600"),
            Err(DocError::Schema(SchemaError::MissingMandatory(field))) if field == "category"
        ),
        "the absent category stays absent: {:?}",
        doc::doc_category(&vault, "NASK-fm0600")
    );

    let retry = doc::set_doc_category(&vault, "NASK-fm0600", "other");
    assert!(retry.is_err(), "the retry must not report Ok: {retry:?}");
    assert!(note.is_file(), "the retry must not move the file");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_set_retry_completes_a_stale_category_at_the_target_path() {
    // A doc already sitting at the target path with a STALE category must
    // have the op genuinely completed (the frontmatter written) — the
    // path alone must never short-circuit to Ok.
    let vault = init_vault("category-retry-completes");
    let note = write_research_note_at(
        &vault,
        "docs/research/other/stale-note.md",
        "NASK-fm0700",
        "Stale Note",
        "projects",
        None,
    );
    let change = doc::set_doc_category(&vault, "NASK-fm0700", "other")
        .expect("the retry writes the frontmatter");
    assert_eq!(change.from, note, "the file does not move");
    assert_eq!(change.to, note);
    assert!(note.is_file());
    assert_eq!(
        doc::doc_category(&vault, "NASK-fm0700").unwrap(),
        "other",
        "the retry genuinely completes the frontmatter update"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_set_checked_retry_completes_a_stale_category_at_the_target_path() {
    // The checked sibling keeps its version-token semantics: a stale
    // category at the target path is genuinely written under the token,
    // never short-circuited to Ok.
    let vault = init_vault("category-checked-retry");
    let note = write_research_note_at(
        &vault,
        "docs/research/other/stale-note.md",
        "NASK-fm0800",
        "Stale Note",
        "projects",
        None,
    );
    let token = file_version(&note);
    let change = doc::set_doc_category_checked(&vault, "NASK-fm0800", &token, "other")
        .expect("the checked retry writes the frontmatter");
    assert_eq!(change.from, note, "the file does not move");
    assert_eq!(change.to, note);
    assert_eq!(
        doc::doc_category(&vault, "NASK-fm0800").unwrap(),
        "other",
        "the checked retry genuinely completes the frontmatter update"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_set_checked_lossy_refusal_leaves_zero_side_effects() {
    // The checked sibling's refusal: the lossy rewrite must fire before
    // any side effect, so nothing is written and nothing moves. The
    // inbound file makes the claim non-vacuous: an early refusal leaves it
    // byte-identical, while a post-batch refusal rewrites it and reports a
    // partial move.
    let vault = init_vault("category-checked-lossy");
    let note = write_complex_key_research_note_at(
        &vault,
        "docs/research/projects/lossy-note.md",
        "NASK-fm0900",
        "Lossy Note",
        Some("projects"),
    );
    let inbound = write_doc_at(
        &vault,
        "docs/notes/linker.md",
        "NASK-ink900",
        "Linker",
        Some("[Lossy Note](docs/research/projects/lossy-note.md)"),
    );
    let before = fs::read_to_string(&note).unwrap();
    let inbound_before = fs::read_to_string(&inbound).unwrap();
    let tree_before = snapshot_tree(&vault.root);
    let token = file_version(&note);
    let err = doc::set_doc_category_checked(&vault, "NASK-fm0900", &token, "other")
        .expect_err("the lossy rewrite is refused");
    assert!(
        err.to_string().contains("the canonical render is lossy"),
        "the refusal names the lossy gate: {err}"
    );
    assert!(note.is_file(), "a refused move must not relocate the file");
    assert!(
        !vault
            .docs_dir()
            .join("research/other/lossy-note.md")
            .exists(),
        "the destination must not exist after a refusal"
    );
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        before,
        "a refusal must leave the bytes byte-identical"
    );
    assert_eq!(
        fs::read_to_string(&inbound).unwrap(),
        inbound_before,
        "a refusal must leave every inbound file byte-identical"
    );
    assert_eq!(
        snapshot_tree(&vault.root),
        tree_before,
        "a refusal writes nothing: the tree is byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// The post-move frontmatter write must land on the MOVED file, never on a
// same-filename doc in another category (stem re-resolution takes an
// arbitrary first match in readdir order).
#[test]
fn category_set_does_not_touch_duplicate_stem_doc() {
    let vault = init_vault("category-stem-clash");
    // Two research notes with the SAME title in different categories are
    // both allowed: create checks collisions only within one subdir, so
    // the filenames collide while the files do not.
    let alpha = doc::create_doc_with(
        &vault,
        "research-note",
        "Same Stem Doc",
        None,
        Some("alpha"),
    )
    .unwrap();
    let beta =
        doc::create_doc_with(&vault, "research-note", "Same Stem Doc", None, Some("beta")).unwrap();
    assert_eq!(
        alpha.path,
        vault.docs_dir().join("research/alpha/same-stem-doc.md")
    );
    assert_eq!(
        beta.path,
        vault.docs_dir().join("research/beta/same-stem-doc.md")
    );
    let alpha_id = alpha.field_str("id").unwrap();
    let beta_id = beta.field_str("id").unwrap();
    assert_ne!(alpha_id, beta_id, "distinct ids");
    let alpha_text_before = fs::read_to_string(&alpha.path).unwrap();

    // Move the beta doc to gamma (resolving by the unique id). The
    // frontmatter write must go to the moved file.
    let change = doc::set_doc_category(&vault, &beta_id, "gamma").unwrap();
    assert_eq!(
        change.to,
        vault.docs_dir().join("research/gamma/same-stem-doc.md")
    );
    assert!(!beta.path.exists(), "beta file moved away");

    // The moved file: new category, its own id.
    let moved = doc::read_doc(&vault, &change.to.display().to_string()).unwrap();
    assert_eq!(moved.field_str("category").as_deref(), Some("gamma"));
    assert_eq!(moved.field_str("id").as_deref(), Some(beta_id.as_str()));

    // The alpha file is untouched: byte-identical content, its own id,
    // category still alpha — no overwrite, no shared id.
    assert_eq!(
        fs::read_to_string(&alpha.path).unwrap(),
        alpha_text_before,
        "same-stem doc must not be overwritten"
    );
    let alpha_now = doc::read_doc(&vault, &alpha.path.display().to_string()).unwrap();
    assert_eq!(
        alpha_now.field_str("id").as_deref(),
        Some(alpha_id.as_str())
    );
    assert_eq!(alpha_now.field_str("category").as_deref(), Some("alpha"));

    // Ids stay unique: each id resolves to exactly its own file.
    assert_eq!(doc::read_doc(&vault, &beta_id).unwrap().path, change.to);
    assert_eq!(doc::read_doc(&vault, &alpha_id).unwrap().path, alpha.path);
    assert_ne!(
        doc::read_doc(&vault, &beta_id).unwrap().path,
        doc::read_doc(&vault, &alpha_id).unwrap().path
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// nask.yaml doc_types: overrides drive the effective schema
// ---------------------------------------------------------------------------

/// Overwrite the vault's nask.yaml, appending the given override block
/// after the minimal version/prefix header.
fn write_nask_yaml(vault: &Vault, extra: &str) {
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        format!("version: \"1\"\nprefix: NASK\n{extra}"),
    )
    .unwrap();
}

/// Lint one doc, returning its findings.
fn lint_doc(vault: &Vault, path: &std::path::Path) -> Vec<nask_core::lint::Finding> {
    let schema = doc::load_schema(vault).unwrap();
    let rules = nask_core::lint::vault_markdown_rules(vault);
    let (graph, machine, layout, issues, trashed, links) =
        nask_core::lint::lint_context(vault).expect("lint context");
    let input = nask_core::lint::LintInput {
        vault,
        placement: nask_core::config::PlacementTable::load(vault),
        register: nask_core::target::RegisterSnapshot::load(vault),
        schema: &schema,
        conformance: &vault.conformance_config(),
        doc_sections: &vault.doc_sections_config().expect("doc sections config"),
        rules: &rules,
        graph: &graph,
        machine: machine.as_ref(),
        layout: &layout,
        issues: &issues,
        trashed: &trashed,
        links: &links,
        blocks_mode: nask_core::lint::BlockParserMode::Heuristic,
    };
    let report = nask_core::lint::lint_file(&input, path).expect("lint doc");
    report.findings
}

/// The SECTIONS findings of a lint run.
fn sections_findings(findings: &[nask_core::lint::Finding]) -> Vec<&nask_core::lint::Finding> {
    findings
        .iter()
        .filter(|finding| finding.rule == "SECTIONS")
        .collect()
}

#[test]
fn doc_create_sections_follow_doc_types_override() {
    // A doc_types override for `doc` replaces the built-in sections — a
    // created doc whose body satisfies the override (but not the built-in
    // manifest) lints clean, and a doc missing the override's section is
    // flagged for exactly that.
    let vault = init_vault("doc-types-override");
    write_nask_yaml(
        &vault,
        r#"doc_types:
  doc:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "Summary"
        kind: required
"#,
    );

    // Satisfies the override (Summary present); the built-in's Context /
    // Details / Related are absent — no finding under the override.
    let ok = doc::create_doc_with(
        &vault,
        "doc",
        "Overridden",
        Some("# Overridden\n\n## Summary\n\nok\n"),
        None,
    )
    .unwrap();
    let ok_findings = lint_doc(&vault, &ok.path);
    assert!(
        sections_findings(&ok_findings).is_empty(),
        "override-satisfying doc must lint clean under the override: {ok_findings:?}"
    );

    // Missing the override's Summary → flagged. The built-in Context
    // requirement is NOT enforced (replace, not merge).
    let bad = doc::create_doc_with(
        &vault,
        "doc",
        "Missing Summary",
        Some("# Missing Summary\n\n## Context\n\nok\n"),
        None,
    )
    .unwrap();
    let bad_findings = lint_doc(&vault, &bad.path);
    let sections = sections_findings(&bad_findings);
    assert!(
        sections.iter().any(|finding| finding
            .message
            .contains("missing required section: Summary")),
        "override section must be enforced: {bad_findings:?}"
    );
    for builtin in ["Context", "Details", "Related"] {
        assert!(
            !sections
                .iter()
                .any(|finding| finding.message.contains(builtin)),
            "built-in requirement {builtin} must not be enforced: {bad_findings:?}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_create_other_types_keep_builtin_manifests() {
    // Overriding `doc` must not disturb other types — `decision` still
    // enforces its built-in required sections.
    let vault = init_vault("doc-types-other");
    write_nask_yaml(
        &vault,
        r#"doc_types:
  doc:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "Summary"
        kind: required
"#,
    );

    let decision = doc::create_doc_with(
        &vault,
        "decision",
        "Decision X",
        Some("# Decision X\n\n## Context\n\nok\n"),
        None,
    )
    .unwrap();
    let findings = lint_doc(&vault, &decision.path);
    let sections = sections_findings(&findings);
    assert!(
        sections.iter().any(|finding| finding
            .message
            .contains("missing required section: Decision")),
        "built-in decision manifest must still be enforced: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn load_schema_new_doc_type_override_registers() {
    // An override naming a type the built-in schema does not declare
    // REGISTERS A NEW DOC TYPE: create-time loud errors and doctor pairing
    // checks replace the typo guard.
    let vault = init_vault("doc-types-new");
    write_nask_yaml(
        &vault,
        "doc_types:\n  incident:\n    fields:\n      title:\n        kind: mandatory\n",
    );
    let schema = doc::load_schema(&vault).expect("new type must load");
    assert!(
        schema.doc_types.contains_key("incident"),
        "new type must be in the effective schema"
    );
    // The built-in types stay untouched.
    assert!(schema.doc_types.contains_key("decision"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn load_schema_malformed_doc_types_override_errors() {
    // A malformed override manifest errors loudly, naming the offending
    // type and key.
    let vault = init_vault("doc-types-malformed");
    write_nask_yaml(
        &vault,
        "doc_types:\n  doc:\n    fields:\n      title:\n        kind: solid\n",
    );
    let err = doc::load_schema(&vault).expect_err("malformed override");
    let msg = err.to_string();
    assert!(msg.contains("config error"), "{msg}");
    assert!(msg.contains("doc_types.doc"), "{msg}");
    assert!(msg.contains("kind"), "{msg}");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// `doc create --field key=value`: repeatable flag, first-`=` split,
// pass-through for undeclared keys, reserved-key rejection, wins over
// template defaults, declared field_type enforcement
// ---------------------------------------------------------------------------

#[test]
fn doc_create_field_sets_frontmatter_and_undeclared_passes_through() {
    let vault = init_vault("field");
    let doc = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Fielded",
        None,
        None,
        &[
            ("owner".to_string(), Value::String("alice".to_string())),
            ("sprint".to_string(), Value::from(12)),
        ],
    )
    .unwrap();
    let fm = doc.doc.frontmatter.as_ref().unwrap();
    assert_eq!(fm_str(fm, "owner"), "alice");
    assert_eq!(
        fm.get(Value::String("sprint".to_string())),
        Some(&Value::from(12))
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_create_field_reserved_key_rejected_loudly() {
    let vault = init_vault("field-reserved");
    for key in ["id", "type", "title", "created", "updated"] {
        let err = doc::create_doc_with_fields(
            &vault,
            "doc",
            "Fielded",
            None,
            None,
            &[(key.to_string(), Value::String("x".to_string()))],
        )
        .expect_err("reserved key must be rejected");
        let msg = err.to_string();
        assert!(msg.contains(key), "{msg}");
        assert!(msg.contains("reserved"), "{msg}");
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_create_break_bearing_field_key_round_trips() {
    // A U+2028/U+2029-bearing field key rides the same escaped
    // double-quoted scalar the string values use, so the create lands a
    // readable file and the key reads back byte-identically — instead of
    // leaving an unparseable file behind while the call errors.
    let vault = init_vault("field-break-key");
    let docs_before = nask_core::index::markdown_files(&vault, &vault.docs_dir()).unwrap();
    let key = "a\u{2028}b".to_string();
    let doc = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Break key",
        None,
        None,
        &[(key.clone(), Value::String("v".to_string()))],
    )
    .expect("a break-bearing key must render parseably");
    assert!(doc.path.exists(), "the create lands the file");
    let text = fs::read_to_string(&doc.path).unwrap();
    assert!(
        text.contains("\"a\\u2028b\": \"v\""),
        "the key rides the escaped double-quoted scalar:\n{text}"
    );
    let reread = doc::read_doc(&vault, &doc.path.display().to_string()).unwrap();
    assert_eq!(
        reread
            .doc
            .frontmatter
            .as_ref()
            .expect("frontmatter present")
            .get(Value::String(key)),
        Some(&Value::String("v".to_string())),
        "the escaped key reads back byte-identically"
    );

    // The same class escapes at every mapping depth: a nested key
    // carrying U+2029 must render and round-trip too.
    let mut nested = Mapping::new();
    nested.insert(
        Value::String("a\u{2029}b".to_string()),
        Value::String("nested".to_string()),
    );
    let nested_doc = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Nested break key",
        None,
        None,
        &[("x".to_string(), Value::Mapping(nested))],
    )
    .expect("a nested break-bearing key must render parseably");
    let nested_reread = doc::read_doc(&vault, &nested_doc.path.display().to_string()).unwrap();
    let x = nested_reread
        .doc
        .frontmatter
        .as_ref()
        .expect("frontmatter present")
        .get(Value::String("x".to_string()))
        .cloned()
        .expect("the nested field persists");
    assert_eq!(
        x.as_mapping()
            .and_then(|mapping| mapping.get(Value::String("a\u{2029}b".to_string()))),
        Some(&Value::String("nested".to_string())),
        "the nested escaped key reads back byte-identically"
    );
    assert_eq!(
        nask_core::index::markdown_files(&vault, &vault.docs_dir())
            .unwrap()
            .len(),
        docs_before.len() + 2,
        "exactly the two new docs land"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_create_unparseable_render_is_refused_with_zero_bytes() {
    // A render the parser refuses — a complex (sequence) YAML key
    // serialises to a mangled entry — must be refused BEFORE any byte
    // lands: never write the unparseable file and report afterwards.
    let vault = init_vault("field-refused-render");
    let docs_before = nask_core::index::markdown_files(&vault, &vault.docs_dir()).unwrap();
    let complex = serde_yaml::from_str::<Value>("? [a, b]\n: v").unwrap();
    let err = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Complex key",
        None,
        None,
        &[("x".to_string(), complex)],
    )
    .expect_err("a render that cannot parse is refused");
    assert_eq!(
        nask_core::index::markdown_files(&vault, &vault.docs_dir()).unwrap(),
        docs_before,
        "zero bytes: a refused create leaves the docs tree unchanged"
    );
    let message = err.to_string();
    assert!(
        message.contains("refusing to write"),
        "the refusal is loud: {message}"
    );
    assert!(
        message.contains("the canonical render does not parse"),
        "the refusal names the parse gate: {message}"
    );
    assert!(
        matches!(err, DocError::Parse(_)),
        "the refusal rides the parse error surface: {err:?}"
    );

    // Positive control: an ordinary create still works and round-trips.
    let ok = doc::create_doc_with_fields(&vault, "doc", "Ordinary", None, None, &[]).unwrap();
    assert!(ok.path.exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_create_lossy_render_is_refused_with_zero_bytes() {
    // A frontmatter VALUE whose canonical render is lossy but still
    // parses — a nested non-scalar key restructures the entry silently —
    // must be refused before any byte lands. Parseability alone is not
    // the create contract: the constructed mapping IS the source, so the
    // render must re-parse to that exact mapping (the equality contract
    // the frontmatter mutators already enforce on their rewrite paths).
    let vault = init_vault("field-refused-lossy");
    let docs_before = nask_core::index::markdown_files(&vault, &vault.docs_dir()).unwrap();
    let mut complex = Mapping::new();
    complex.insert(
        Value::Sequence(vec![
            Value::String("c".to_string()),
            Value::String("d".to_string()),
        ]),
        Value::String("w".to_string()),
    );
    let lossy = Value::Sequence(vec![Value::Mapping(complex)]);
    let err = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Lossy nested",
        None,
        None,
        &[("y".to_string(), lossy)],
    )
    .expect_err("a parseable-but-lossy render is refused");
    assert_eq!(
        nask_core::index::markdown_files(&vault, &vault.docs_dir()).unwrap(),
        docs_before,
        "zero bytes: a refused create leaves the docs tree unchanged"
    );
    let message = err.to_string();
    assert!(
        message.contains("refusing to write"),
        "the refusal is loud: {message}"
    );
    assert!(
        message.contains("the canonical render is lossy"),
        "the refusal names the lossy gate: {message}"
    );
    assert!(
        matches!(err, DocError::Parse(_)),
        "the refusal rides the parse error surface: {err:?}"
    );

    // Positive control: an ordinary create still works and round-trips.
    let ok = doc::create_doc_with_fields(&vault, "doc", "Ordinary", None, None, &[]).unwrap();
    assert!(ok.path.exists());
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// `doc frontmatter set` / `set-json` reserved-key + id-format guard:
// the create-time guard mirrored on the frontmatter-set paths — reserved
// keys (id/type/title/created/updated) rejected loudly, id values
// validated against the `PREFIX-xxxxxx` shape, and legitimate user keys
// left settable.
// ---------------------------------------------------------------------------

#[test]
fn frontmatter_set_reserved_key_rejected_loudly() {
    let vault = init_vault("fm-set-reserved");
    for key in ["id", "type", "title", "created", "updated"] {
        // The `id` key needs a well-formed id value: the format check
        // fires before the reserved check, so a malformed value is an
        // id-format error, not a reserved-key one.
        let value = if key == "id" {
            Value::String("NASK-abc123".to_string())
        } else {
            Value::String("x".to_string())
        };
        let err = doc::validate_frontmatter_set_key(&vault, key, &value)
            .expect_err("reserved key must be rejected");
        let msg = err.to_string();
        assert!(msg.contains(key), "{msg}");
        assert!(msg.contains("reserved"), "{msg}");
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn frontmatter_set_id_format_validated_before_reserved_check() {
    let vault = init_vault("fm-set-id-format");
    // A well-formed generated-style id is still reserved (tool-managed).
    let err =
        doc::validate_frontmatter_set_key(&vault, "id", &Value::String("NASK-abc123".to_string()))
            .expect_err("id is reserved");
    assert!(err.to_string().contains("reserved"), "{err}");
    // Any other shape is an id-format error: no prefix, wrong suffix
    // length, uppercase (non-base36) suffix, and an over-long suffix.
    for bad in ["abc", "NASK-abc12", "NASK-ABCDEF", "NASK-abc1234"] {
        let err = doc::validate_frontmatter_set_key(&vault, "id", &Value::String(bad.to_string()))
            .expect_err("malformed id must be rejected");
        let msg = err.to_string();
        assert!(msg.contains("invalid id format"), "{msg}");
        assert!(msg.contains("NASK-xxxxxx"), "{msg}");
    }
    // A non-string id value is a format error too.
    let err = doc::validate_frontmatter_set_key(&vault, "id", &Value::from(42))
        .expect_err("non-string id must be rejected");
    assert!(err.to_string().contains("invalid id format"), "{err}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn frontmatter_set_legitimate_keys_pass() {
    let vault = init_vault("fm-set-ok");
    doc::validate_frontmatter_set_key(&vault, "owner", &Value::String("alice".to_string()))
        .expect("custom key passes");
    doc::validate_frontmatter_set_key(&vault, "sprint", &Value::from(12))
        .expect("number value passes");
    doc::validate_frontmatter_set_key(
        &vault,
        "tags",
        &Value::Sequence(vec![Value::String("a".to_string())]),
    )
    .expect("list value passes");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_create_field_overrides_template_default() {
    // The built-in `doc` template carries `status: "draft"` and
    // `author: "<name-or-role>"` in its frontmatter; --field values must
    // win over both (declared and undeclared template defaults).
    let vault = init_vault("field-template");
    let doc = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Fielded",
        None,
        None,
        &[
            ("status".to_string(), Value::String("active".to_string())),
            ("author".to_string(), Value::String("alice".to_string())),
        ],
    )
    .unwrap();
    let fm = doc.doc.frontmatter.as_ref().unwrap();
    assert_eq!(fm_str(fm, "status"), "active");
    assert_eq!(fm_str(fm, "author"), "alice");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_create_field_fills_declared_mandatory_field() {
    // A newly declared mandatory field is fillable via --field, with no
    // template edit needed. (Overrides apply to base-manifest types only —
    // `doc` here — per the shallow-replace model.)
    let vault = init_vault("field-mandatory");
    write_nask_yaml(
        &vault,
        r"doc_types:
  doc:
    fields:
      title:
        kind: mandatory
      owner:
        kind: mandatory
        field_type: string
",
    );
    // Without --field → loud missing-mandatory error (existing behavior).
    let err = doc::create_doc_with_fields(&vault, "doc", "Widget", None, None, &[])
        .expect_err("missing mandatory");
    assert!(
        err.to_string().contains("missing mandatory field: owner"),
        "{err}"
    );

    // With --field → creates, and the value lands in the frontmatter.
    let doc = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Widget",
        None,
        None,
        &[("owner".to_string(), Value::String("alice".to_string()))],
    )
    .unwrap();
    assert_eq!(
        fm_str(doc.doc.frontmatter.as_ref().unwrap(), "owner"),
        "alice"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_create_field_declared_type_mismatch_loud() {
    let vault = init_vault("field-type");
    write_nask_yaml(
        &vault,
        r"doc_types:
  doc:
    fields:
      title:
        kind: mandatory
      owner:
        kind: mandatory
        field_type: string
",
    );
    // An int for a declared string field → loud error.
    let err = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Widget",
        None,
        None,
        &[("owner".to_string(), Value::from(42))],
    )
    .expect_err("type mismatch");
    let msg = err.to_string();
    assert!(msg.contains("owner"), "{msg}");
    assert!(msg.contains("string"), "{msg}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_create_field_value_set_mismatch_loud() {
    let vault = init_vault("field-enum");
    write_nask_yaml(
        &vault,
        r"doc_types:
  doc:
    fields:
      title:
        kind: mandatory
      status:
        kind: optional
        enum_values: [draft, active]
",
    );
    // An in-set value is accepted and lands in the frontmatter.
    let doc = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Widget",
        None,
        None,
        &[("status".to_string(), Value::String("active".to_string()))],
    )
    .expect("an in-set value is accepted");
    assert_eq!(
        fm_str(doc.doc.frontmatter.as_ref().unwrap(), "status"),
        "active"
    );

    // An out-of-set value is rejected at write time, naming the field,
    // the value, and the allowed set.
    let err = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Bogus status",
        None,
        None,
        &[("status".to_string(), Value::String("archived".to_string()))],
    )
    .expect_err("an out-of-set value must be rejected");
    let msg = err.to_string();
    assert!(msg.contains("status"), "{msg}");
    assert!(
        msg.contains("archived"),
        "the rejection names the value: {msg}"
    );
    assert!(
        msg.contains("draft") && msg.contains("active"),
        "the rejection names the allowed set: {msg}"
    );

    // A non-string value can never satisfy a string set.
    let err = doc::create_doc_with_fields(
        &vault,
        "doc",
        "Number status",
        None,
        None,
        &[("status".to_string(), Value::from(42))],
    )
    .expect_err("a non-string value must be rejected");
    assert!(err.to_string().contains("status"), "{err}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn display_title_falls_back_to_h1_then_stem() {
    // The presentation title of a doc — frontmatter `title` → first body
    // H1 → file stem — the same fallback order the graph nodes, the index,
    // and the unimported listing use, so a manifest-title-optional doc
    // never renders an empty title in `doc list`, `doc links`, or the MCP
    // doc_links result.
    let vault = init_vault("display-title");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(vault.docs_dir().join("titleless.md"), titleless_doc_text()).unwrap();
    let doc = doc::read_doc(&vault, "docs/titleless.md").unwrap();
    assert_eq!(
        doc::display_title(&doc),
        "Title from body H1 only",
        "a title-less doc displays its first H1"
    );

    fs::write(
        vault.docs_dir().join("stem-only.md"),
        "---\nid: NASK-ab13\ntype: doc\ncreated: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\nNo headings here.\n",
    )
    .unwrap();
    let doc = doc::read_doc(&vault, "docs/stem-only.md").unwrap();
    assert_eq!(
        doc::display_title(&doc),
        "stem-only",
        "no H1 either → the file stem"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// manifest-driven title classification — a doc whose type manifest
// declares `title: {kind: optional}` classifies without a frontmatter
// title; graph labels and the index fall back to the first body heading
// ---------------------------------------------------------------------------

/// A title-less doc body + frontmatter (auto fields only) — the
/// half-state fixture.
const fn titleless_doc_text() -> &'static str {
    "---\nid: NASK-ab12\ntype: doc\ncreated: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n# Title from body H1 only\n\nSome body.\n"
}

#[test]
fn title_optional_manifest_classifies_titleless_doc() {
    let vault = init_vault("title-optional");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let path = vault.docs_dir().join("titleless.md");
    fs::write(&path, titleless_doc_text()).unwrap();

    // Control: with the default manifest (title mandatory) the same doc
    // is unimported.
    let schema = doc::load_schema(&vault).unwrap();
    assert!(
        doc::nask_doc_problem(&schema, &path).unwrap().is_some(),
        "title-mandatory manifest must reject a title-less doc"
    );

    // With title optional, the doc classifies and lists as a nask doc.
    write_nask_yaml(
        &vault,
        "doc_types:\n  doc:\n    fields:\n      title:\n        kind: optional\n",
    );
    let schema = doc::load_schema(&vault).unwrap();
    assert!(
        doc::nask_doc_problem(&schema, &path).unwrap().is_none(),
        "title-optional manifest must classify a title-less doc"
    );
    let report = doc::list_docs(&vault, None).unwrap();
    assert!(
        report.docs.iter().any(|doc| doc.path == path),
        "the title-less doc must list as imported: {:?}",
        report
            .docs
            .iter()
            .map(|doc| doc.path.display().to_string())
            .collect::<Vec<_>>()
    );
    assert!(
        report.unimported.is_empty(),
        "no unimported docs expected: {:?}",
        report.unimported
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn title_optional_graph_label_falls_back_to_h1() {
    let vault = init_vault("title-graph");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(vault.docs_dir().join("titleless.md"), titleless_doc_text()).unwrap();
    write_nask_yaml(
        &vault,
        "doc_types:\n  doc:\n    fields:\n      title:\n        kind: optional\n",
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    let node = graph
        .nodes()
        .iter()
        .find(|node| node.path == "docs/titleless.md")
        .expect("title-less doc must be a graph node");
    assert_eq!(
        node.title.as_deref(),
        Some("Title from body H1 only"),
        "graph label must fall back to the first H1"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// doc_types rejects kind: auto on user-declared fields — the same loud
// rejection issue_fields applies; the reserved auto names
// (id/created/updated) stay allowed (they ARE tool-maintained) and the
// built-in schema keeps its injection path
// ---------------------------------------------------------------------------

#[test]
fn doc_types_override_auto_kind_rejected_loudly() {
    // A user declaring a doc field `kind: auto` would get a silent no-op:
    // the field is never injected, never enforced. The error must name the
    // doc_types.<type>.fields.<name> path.
    let vault = init_vault("doc-types-auto");
    write_nask_yaml(
        &vault,
        "doc_types:\n  doc:\n    fields:\n      owner:\n        kind: auto\n",
    );
    let err = doc::load_schema(&vault).expect_err("kind: auto must be rejected");
    let msg = err.to_string();
    assert!(msg.contains("config error"), "{msg}");
    assert!(msg.contains("doc_types.doc.fields.owner"), "{msg}");
    assert!(msg.contains("auto"), "{msg}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_types_override_auto_kind_allowed_on_reserved_auto_names() {
    // The rejection targets USER fields only: the reserved auto names
    // (id/created/updated) are tool-maintained, so declaring them as
    // kind: auto is semantically consistent with the injection and
    // stays accepted.
    let vault = init_vault("doc-types-auto-reserved");
    write_nask_yaml(
        &vault,
        "doc_types:\n  doc:\n    fields:\n      id:\n        kind: auto\n",
    );
    let schema = doc::load_schema(&vault).unwrap();
    for name in ["id", "created", "updated"] {
        assert_eq!(
            schema.doc_types["doc"].fields[name].kind,
            nask_core::schema::FieldKind::Auto,
            "{name} must stay auto on the overridden type"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn builtin_schema_injects_auto_fields_without_declaring_them() {
    // The built-in manifest never declares kind: auto — the auto fields
    // are injected at parse time. The doc_types rejection must not
    // touch this path: the built-in schema still parses and every type
    // still carries id/created/updated as auto.
    let schema_text = fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/schemas/default.yaml"),
    )
    .unwrap();
    assert!(
        !schema_text.contains("kind: auto"),
        "the built-in manifest must not declare kind: auto"
    );
    let schema = nask_core::schema::parse_schema(&schema_text).unwrap();
    assert!(!schema.doc_types.is_empty(), "built-in types parsed");
    for doc_type in schema.doc_types.values() {
        for name in ["id", "created", "updated"] {
            assert_eq!(
                doc_type.fields[name].kind,
                nask_core::schema::FieldKind::Auto,
                "{name} must be injected on every built-in type"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Move-seam inbound rewrite alignment.
//
// Both the rename seam and the category-move seam rewrite every inbound
// file to that file's OWN relative destination, computed through the one
// writer formatter. The inbound match covers the canonical relative form,
// the vault-root form, and the unambiguous stem form. The rewrite batch is
// all-or-nothing: one stale inbound token blocks the operation and no
// inbound file is written.
// ---------------------------------------------------------------------------

/// Write a conformant `doc` document at a vault-relative path, creating
/// parents. `related` is an optional `## Related` list entry.
fn write_doc_at(
    vault: &Vault,
    rel: &str,
    id: &str,
    title: &str,
    related: Option<&str>,
) -> std::path::PathBuf {
    let path = vault.root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let entry = related.map_or_else(String::new, |link| format!("- {link}\n"));
    let text = format!(
        "---\nid: {id}\ntype: doc\ntitle: {title}\ncreated: 2026-01-01T00:00:00Z\n\
         updated: 2026-01-01T00:00:00Z\n---\n\n# {title}\n\n## Summary\n\nsummary\n\n\
         ## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\n{entry}"
    );
    fs::write(&path, text).unwrap();
    path
}

/// Write a conformant `research-note` at a vault-relative path, creating
/// parents. `related` is an optional `## Related` list entry.
fn write_research_note_at(
    vault: &Vault,
    rel: &str,
    id: &str,
    title: &str,
    category: &str,
    related: Option<&str>,
) -> std::path::PathBuf {
    let path = vault.root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let entry = related.map_or_else(String::new, |link| format!("- {link}\n"));
    let text = format!(
        "---\nid: {id}\ntype: research-note\ntitle: {title}\ncategory: {category}\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         ## {title}\n\n### Summary\n\nsummary\n\n### Research Questions\n\nquestions\n\n\
         ### Methodology\n\nmethod\n\n### Findings\n\nfindings\n\n### Recommendations\n\n\
         recommendations\n\n### Trade-offs\ntrade-offs\n\n### Open Questions\n\nopen\n\n\
         ### Sources\n\nsources\n\n## Related\n\n{entry}"
    );
    fs::write(&path, text).unwrap();
    path
}

/// The SHA-256 version token of a file's current bytes.
fn file_version(path: &std::path::Path) -> String {
    nask_core::edit_batch::version_for(&fs::read_to_string(path).unwrap())
}

/// The lint findings that concern links (the defect class under test).
fn link_findings(findings: &[nask_core::lint::Finding]) -> Vec<&nask_core::lint::Finding> {
    findings
        .iter()
        .filter(|finding| {
            matches!(
                finding.rule.as_str(),
                "MARKDOWN-LINK" | "RELTARGET" | "RELATED" | "WIKILINK"
            )
        })
        .collect()
}

#[test]
fn rename_rewrites_each_inbound_file_to_its_own_relative_destination() {
    // A rename must rewrite each inbound markdown link to the destination
    // computed from that file's own directory — a bare new stem
    // (`new-stem.md`) only resolves file-relative for an inbound file at
    // the docs root and never satisfies the canonical source-relative
    // form the lint requires.
    //
    // Two inbound files in DIFFERENT directories must each receive the
    // destination computed from their OWN directory, with the label and
    // the fragment preserved.
    let vault = init_vault("rename-inbound-relative");
    let target = write_doc_at(
        &vault,
        "docs/adr/ADR-0002-other-adr.md",
        "NASK-adr002",
        "Other ADR",
        None,
    );
    // Inbound A: the vault-root form, carrying a fragment.
    let inbound_a = write_doc_at(
        &vault,
        "docs/research/tooling/source-note.md",
        "NASK-src001",
        "Source Note",
        Some("[Other ADR](docs/adr/ADR-0002-other-adr.md#details)"),
    );
    // Inbound B: the legacy bare-stem form, from another directory.
    let inbound_b = write_doc_at(
        &vault,
        "docs/notes/peer.md",
        "NASK-peer01",
        "Peer",
        Some("[Other ADR](ADR-0002-other-adr.md)"),
    );

    let new_path = doc::doc_rename_checked(
        &vault,
        &target.display().to_string(),
        "other-adr-renamed",
        &file_version(&target),
    )
    .expect("rename must succeed");
    assert_eq!(
        new_path,
        vault.docs_dir().join("knowledge/other-adr-renamed.md")
    );

    let a = fs::read_to_string(&inbound_a).unwrap();
    assert!(
        a.contains("- [Other ADR](../../knowledge/other-adr-renamed.md#details)"),
        "the nested inbound file must get its own relative destination, \
         label and fragment preserved: {a}"
    );
    let b = fs::read_to_string(&inbound_b).unwrap();
    assert!(
        b.contains("- [Other ADR](../knowledge/other-adr-renamed.md)"),
        "the second directory must get a different destination: {b}"
    );
    assert_ne!(
        "../../knowledge/other-adr-renamed.md", "../knowledge/other-adr-renamed.md",
        "the fixture must exercise two distinct destinations"
    );

    // Both rewritten links resolve to the renamed doc.
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    let backlinks = graph.backlinks("docs/knowledge/other-adr-renamed.md");
    for source in ["docs/research/tooling/source-note.md", "docs/notes/peer.md"] {
        assert!(
            backlinks.contains(&source.to_string()),
            "the rewritten link from {source} must resolve: {backlinks:?}"
        );
    }

    // The tool's own lint accepts what the rename wrote.
    for path in [&inbound_a, &inbound_b] {
        let findings = lint_doc(&vault, path);
        assert!(
            link_findings(&findings).is_empty(),
            "a rename must leave every inbound file lint-clean: {findings:?}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rename_rewrites_an_inbound_link_whose_label_carries_a_masked_bracket() {
    // The label's `]` sits inside a code span (and, in the second file,
    // inside an HTML comment), so the raw first-`]` scan finds a bracket
    // that is not the link's close bracket. The span scanner must locate
    // the close bracket through the same masked scan the extractor uses;
    // otherwise the rename skips the rewrite, moves the file anyway, and
    // leaves the inbound link dangling.
    let vault = init_vault("rename-masked-label-bracket");
    let target = write_doc_at(&vault, "docs/renameme.md", "NASK-ren001", "Rename Me", None);
    let code_span = write_doc_at(
        &vault,
        "docs/inbound-code.md",
        "NASK-inb001",
        "Inbound Code",
        Some("[`a]b`](./renameme.md)"),
    );
    let comment = write_doc_at(
        &vault,
        "docs/inbound-comment.md",
        "NASK-inb002",
        "Inbound Comment",
        Some("[a<!-- ] -->b](./renameme.md)"),
    );

    let new_path = doc::doc_rename_checked(
        &vault,
        &target.display().to_string(),
        "renamed",
        &file_version(&target),
    )
    .expect("rename must succeed");
    assert_eq!(new_path, vault.docs_dir().join("knowledge/renamed.md"));

    let code_text = fs::read_to_string(&code_span).unwrap();
    assert!(
        code_text.contains("- [`a]b`](./knowledge/renamed.md)"),
        "the code-span label's masked `]` must not derail the rewrite: {code_text}"
    );
    let comment_text = fs::read_to_string(&comment).unwrap();
    assert!(
        comment_text.contains("- [a<!-- ] -->b](./knowledge/renamed.md)"),
        "the comment label's masked `]` must not derail the rewrite: {comment_text}"
    );

    // Both rewritten links resolve to the renamed doc, and the tool's own
    // lint accepts what the rename wrote.
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    let backlinks = graph.backlinks("docs/knowledge/renamed.md");
    for source in ["docs/inbound-code.md", "docs/inbound-comment.md"] {
        assert!(
            backlinks.contains(&source.to_string()),
            "the rewritten link from {source} must resolve: {backlinks:?}"
        );
    }
    for path in [&code_span, &comment] {
        let findings = lint_doc(&vault, path);
        assert!(
            link_findings(&findings).is_empty(),
            "a rename must leave every inbound file lint-clean: {findings:?}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rename_rewrites_outside_links_but_never_the_managed_comments_span() {
    // A comment body is verbatim content: the rename's inbound rewrite
    // edits links in the document region only. A file inbound through an
    // outside link keeps its span link byte-identical — the same
    // treatment a span-only-link file gets (which is not inbound at all,
    // so it is never planned) — independent of the file's other content.
    let vault = init_vault("rename-span-verbatim");
    let target = write_doc_at(&vault, "docs/renameme.md", "NASK-ren003", "Rename Me", None);
    let section = nask_core::comment::comment_add(
        "",
        "See [[renameme]] for details.",
        "Alice <alice@example.com>",
        "2026-10-12T20:13:32Z",
        None,
    )
    .unwrap()
    .text;

    let outside = write_doc_at(
        &vault,
        "docs/inbound-outside.md",
        "NASK-inb004",
        "Inbound Outside",
        Some("[[renameme]]"),
    );
    let text = fs::read_to_string(&outside).unwrap();
    fs::write(&outside, format!("{text}\n{section}")).unwrap();

    let span_only = write_doc_at(
        &vault,
        "docs/inbound-span-only.md",
        "NASK-inb005",
        "Inbound Span Only",
        None,
    );
    let text = fs::read_to_string(&span_only).unwrap();
    fs::write(&span_only, format!("{text}\n{section}")).unwrap();
    let span_only_before = fs::read_to_string(&span_only).unwrap();

    let new_path = doc::doc_rename_checked(
        &vault,
        &target.display().to_string(),
        "renamed",
        &file_version(&target),
    )
    .expect("rename must succeed");
    assert_eq!(new_path, vault.docs_dir().join("knowledge/renamed.md"));

    let outside_text = fs::read_to_string(&outside).unwrap();
    assert!(
        outside_text.contains("- [[renamed]]"),
        "the outside link is rewritten: {outside_text}"
    );
    assert!(
        outside_text.contains("See [[renameme]] for details."),
        "the span link stays verbatim: {outside_text}"
    );
    assert_eq!(
        fs::read_to_string(&span_only).unwrap(),
        span_only_before,
        "a span-only-link file is never rewritten"
    );

    // The rewritten outside link resolves; the span link was never a
    // graph edge, so it is untouched and out of the graph.
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph
            .backlinks("docs/knowledge/renamed.md")
            .contains(&"docs/inbound-outside.md".to_string()),
        "the rewritten outside link resolves: {:?}",
        graph.backlinks("docs/knowledge/renamed.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rename_leaves_an_id_form_wikilink_byte_identical() {
    // A rewrite is a relocation, not a re-identification: an id-spelled
    // reference keeps spelling the id, because the frontmatter id is the
    // one address a move does not change. Replacing it with the new stem
    // would trade the durable address for a name the next rename changes
    // again.
    let vault = init_vault("rename-id-form");
    let target = write_doc_at(
        &vault,
        "docs/id-target.md",
        "NASK-idt001",
        "Id Target",
        None,
    );
    let linker = write_doc_at(
        &vault,
        "docs/id-linker.md",
        "NASK-idl001",
        "Id Linker",
        None,
    );
    let with_links = "- [[NASK-idt001]]\n- [[NASK-idt001|the target]]\n";
    let text = fs::read_to_string(&linker).unwrap();
    fs::write(&linker, format!("{text}{with_links}")).unwrap();
    let before = fs::read_to_string(&linker).unwrap();

    let new_path = doc::doc_rename_checked(
        &vault,
        &target.display().to_string(),
        "id-target2",
        &file_version(&target),
    )
    .expect("rename must succeed");

    assert_eq!(
        fs::read_to_string(&linker).unwrap(),
        before,
        "an id-spelled reference is left byte-identical, alias included"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph
            .backlinks(&graph_path(&vault, &new_path))
            .contains(&"docs/id-linker.md".to_string()),
        "the untouched id reference still resolves to the moved doc: {:?}",
        graph.backlinks(&graph_path(&vault, &new_path))
    );
    assert!(
        link_findings(&lint_doc(&vault, &linker)).is_empty(),
        "the untouched reference lints clean: {:?}",
        lint_doc(&vault, &linker)
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_move_rewrites_a_path_form_self_reference_and_lands_the_category() {
    // The moved document is in its own rewrite set, so the category move's
    // final write must carry the rewritten body: a final write built from
    // the pre-rewrite source either loses the rewrite (tokenless) or fails
    // its own version check after the file has already moved (checked).
    let vault = init_vault("category-self-path");
    let note = write_research_note_at(
        &vault,
        "docs/research/tooling/self-note.md",
        "NASK-slf001",
        "Self Note",
        "tooling",
        Some("[[docs/research/tooling/self-note]]"),
    );

    let change = doc::set_doc_category_checked(
        &vault,
        &note.display().to_string(),
        &file_version(&note),
        "projects",
    )
    .expect("a checked category move of a self-referencing doc must succeed");

    assert_eq!(
        change.to,
        vault.docs_dir().join("research/projects/self-note.md")
    );
    assert!(change.to.is_file(), "the document moved");
    assert!(!note.exists(), "no copy is left at the source");
    assert_eq!(
        doc::doc_category(&vault, &change.to.display().to_string()).unwrap(),
        "projects",
        "the category field landed with the move"
    );
    let moved = fs::read_to_string(&change.to).unwrap();
    assert!(
        moved.contains("[[docs/research/projects/self-note]]"),
        "the self reference moved with the document: {moved}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.resolve_target("docs/research/projects/self-note"),
        Some("docs/research/projects/self-note.md"),
        "the rewritten self reference resolves at the destination"
    );
    assert!(
        graph
            .dangling_links("docs/research/projects/self-note.md")
            .is_empty(),
        "no reference in the moved body dangles: {:?}",
        graph.dangling_links("docs/research/projects/self-note.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn tokenless_category_move_preserves_the_self_rewrite() {
    // The tokenless arm's contract is last-writer-wins, not
    // pre-rewrite-wins: its final write must carry the bytes the batch
    // just wrote, self rewrite included.
    let vault = init_vault("category-self-tokenless");
    let note = write_research_note_at(
        &vault,
        "docs/research/tooling/self-note.md",
        "NASK-slf002",
        "Self Note",
        "tooling",
        Some("[[docs/research/tooling/self-note]]"),
    );

    let change = doc::set_doc_category(&vault, &note.display().to_string(), "projects")
        .expect("a tokenless category move of a self-referencing doc must succeed");

    let moved = fs::read_to_string(&change.to).unwrap();
    assert!(
        moved.contains("[[docs/research/projects/self-note]]"),
        "the tokenless final write must preserve the self rewrite: {moved}"
    );
    assert!(
        !moved.contains("[[docs/research/tooling/self-note]]"),
        "the stale self spelling is not written back: {moved}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_move_with_a_self_reference_aborts_without_touching_the_source() {
    // The forced failure leaves no partial state: the source is neither
    // moved nor rewritten, and no inbound file is written.
    let vault = init_vault("category-self-abort");
    let note = write_research_note_at(
        &vault,
        "docs/research/tooling/self-note.md",
        "NASK-slf003",
        "Self Note",
        "tooling",
        Some("[[docs/research/tooling/self-note]]"),
    );
    let inbound = write_doc_at(
        &vault,
        "docs/inbound-note.md",
        "NASK-inb003",
        "Inbound Note",
        Some("[Self Note](docs/research/tooling/self-note.md)"),
    );
    let source_before = fs::read_to_string(&note).unwrap();
    let inbound_before = fs::read_to_string(&inbound).unwrap();

    let plan = doc::move_plan_for_test(
        &vault,
        "docs/research/tooling/self-note.md",
        "docs/research/projects/self-note.md",
    )
    .expect("the plan must build");
    assert!(
        plan.rewrites.iter().any(|(address, _, _, _)| matches!(
            address,
            doc::InboundRewrite::Doc(path) if path == &note
        )),
        "the self entry must be in the plan"
    );
    fs::write(
        &inbound,
        inbound_before.replace("Self Note", "Externally edited"),
    )
    .unwrap();

    let error = doc::set_doc_category_checked_with_plan_for_test(
        &vault,
        &note.display().to_string(),
        &file_version(&note),
        "projects",
        plan,
    )
    .expect_err("a stale inbound token must abort the move");
    assert!(
        matches!(error, DocError::Precondition(_)),
        "expected the precondition class, got: {error:?}"
    );
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        source_before,
        "the abort leaves the source byte-identical (self rewrite included)"
    );
    assert!(note.is_file(), "the source did not move");
    assert!(
        !vault
            .docs_dir()
            .join("research/projects/self-note.md")
            .exists(),
        "no destination is written"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_move_leaves_an_id_form_wikilink_byte_identical() {
    // The category move keeps the stem, so nothing about an id-spelled
    // reference may change either: the identity class survives a move
    // that never touched the name.
    let vault = init_vault("category-id-form");
    write_research_note_at(
        &vault,
        "docs/research/tooling/id-note.md",
        "NASK-idn001",
        "Id Note",
        "tooling",
        None,
    );
    let linker = write_doc_at(
        &vault,
        "docs/id-linker.md",
        "NASK-idl002",
        "Id Linker",
        None,
    );
    let text = fs::read_to_string(&linker).unwrap();
    fs::write(&linker, format!("{text}- [[NASK-idn001]]\n")).unwrap();
    let before = fs::read_to_string(&linker).unwrap();

    doc::set_doc_category(&vault, "id-note", "projects").expect("move must succeed");

    assert_eq!(
        fs::read_to_string(&linker).unwrap(),
        before,
        "an id-spelled reference survives a category move byte-identically"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph
            .backlinks("docs/research/projects/id-note.md")
            .contains(&"docs/id-linker.md".to_string()),
        "the untouched id reference resolves at the new location"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rename_aborts_when_the_new_stem_would_leave_a_self_reference_ambiguous() {
    // A stem the destination would share with surviving documents names no
    // document at all. The moved body's own reference would land as a bare
    // ambiguous stem while the report claimed nothing was broken, so the
    // plan refuses the move before its first write.
    let vault = init_vault("rename-self-stem-collision");
    let target = write_doc_at(
        &vault,
        "docs/collision-target.md",
        "NASK-col001",
        "Collision Target",
        Some("[[collision-target]]"),
    );
    let bar_b = write_doc_at(&vault, "docs/b/bar.md", "NASK-bar001", "Bar B", None);
    let bar_c = write_doc_at(&vault, "docs/c/bar.md", "NASK-bar002", "Bar C", None);
    let source_before = fs::read_to_string(&target).unwrap();
    let b_before = fs::read_to_string(&bar_b).unwrap();
    let c_before = fs::read_to_string(&bar_c).unwrap();

    let error = doc::doc_rename_checked(
        &vault,
        &target.display().to_string(),
        "bar",
        &file_version(&target),
    )
    .expect_err("a shared destination stem must abort the move");

    assert!(
        matches!(
            &error,
            DocError::InboundIncomplete { path, class, .. }
                if path == "docs/collision-target.md" && *class == doc::InboundClass::Unmatched
        ),
        "the abort names the moved document, got: {error:?}"
    );
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        source_before,
        "the source is byte-identical after the abort"
    );
    assert!(
        !vault.docs_dir().join("bar.md").exists(),
        "no destination is written"
    );
    assert_eq!(fs::read_to_string(&bar_b).unwrap(), b_before);
    assert_eq!(fs::read_to_string(&bar_c).unwrap(), c_before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rename_aborts_when_an_inbound_stem_reference_would_become_ambiguous() {
    // The same rule from another file: a stem-class inbound reference
    // rewritten to a shared stem names nothing after the move.
    let vault = init_vault("rename-inbound-stem-collision");
    let target = write_doc_at(
        &vault,
        "docs/rename-me.md",
        "NASK-ren002",
        "Rename Me",
        None,
    );
    let linker = write_doc_at(
        &vault,
        "docs/linker.md",
        "NASK-lnk002",
        "Linker",
        Some("[[rename-me]]"),
    );
    write_doc_at(&vault, "docs/b/bar.md", "NASK-bar003", "Bar B", None);
    write_doc_at(&vault, "docs/c/bar.md", "NASK-bar004", "Bar C", None);
    let source_before = fs::read_to_string(&target).unwrap();
    let linker_before = fs::read_to_string(&linker).unwrap();

    let error = doc::doc_rename_checked(
        &vault,
        &target.display().to_string(),
        "bar",
        &file_version(&target),
    )
    .expect_err("an inbound reference that would become ambiguous must abort the move");

    assert!(
        matches!(
            &error,
            DocError::InboundIncomplete { path, class, .. }
                if path == "docs/linker.md" && *class == doc::InboundClass::Unmatched
        ),
        "the abort names the inbound file, got: {error:?}"
    );
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        source_before,
        "the source is byte-identical after the abort"
    );
    assert_eq!(
        fs::read_to_string(&linker).unwrap(),
        linker_before,
        "the inbound file is byte-identical after the abort"
    );
    assert!(
        !vault.docs_dir().join("bar.md").exists(),
        "no destination is written"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rename_requalifies_a_path_qualified_wikilink() {
    // A path-qualified target is the disambiguation the ambiguity report
    // recommends. Rewriting it to a bare stem once the destination shares
    // its stem with two other documents silently retargets the reference,
    // so the rewrite keeps the qualifier and moves it.
    let vault = init_vault("rename-path-form");
    let foo = write_doc_at(&vault, "docs/a/foo.md", "NASK-foo001", "Foo", None);
    write_doc_at(&vault, "docs/b/bar.md", "NASK-bar001", "Bar B", None);
    write_doc_at(&vault, "docs/c/bar.md", "NASK-bar002", "Bar C", None);
    let linker = write_doc_at(
        &vault,
        "docs/linker.md",
        "NASK-lnk001",
        "Linker",
        Some("[[docs/a/foo]]"),
    );

    let new_path = doc::doc_rename_checked(
        &vault,
        &foo.display().to_string(),
        "bar",
        &file_version(&foo),
    )
    .expect("rename must succeed");
    assert_eq!(new_path, vault.docs_dir().join("knowledge/bar.md"));

    let rewritten = fs::read_to_string(&linker).unwrap();
    assert!(
        rewritten.contains("- [[docs/knowledge/bar]]"),
        "the qualifier moves with the document: {rewritten}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.resolve_target("docs/knowledge/bar"),
        Some("docs/knowledge/bar.md"),
        "the rewritten qualifier names the renamed document, not a shared stem"
    );
    assert!(
        graph
            .backlinks("docs/knowledge/bar.md")
            .contains(&"docs/linker.md".to_string()),
        "the rewritten reference resolves to the renamed document: {:?}",
        graph.backlinks("docs/knowledge/bar.md")
    );
    let findings = lint_doc(&vault, &linker);
    assert!(
        !findings
            .iter()
            .any(|finding| finding.rule == "AMBIGUOUS-WIKILINK"),
        "a qualified reference is not an ambiguous stem: {findings:?}"
    );
    assert!(
        link_findings(&findings).is_empty(),
        "the rewritten reference lints clean: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A docs-tree document whose frontmatter carries an id but none of the
/// auto fields the graph's span mask keys on: its `## Comments` section is
/// therefore an ordinary graph edge to the scanner, while the resolver
/// still serves the file as a managed doc whose span is verbatim. The
/// disagreement is exactly the class the classification must name rather
/// than drop.
fn write_span_referencing_doc(
    vault: &Vault,
    rel: &str,
    id: &str,
    title: &str,
) -> std::path::PathBuf {
    let path = vault.root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let section = nask_core::comment::comment_add(
        "",
        "See [[span-target]] for details.",
        "Alice <alice@example.com>",
        "2026-10-12T20:13:32Z",
        None,
    )
    .unwrap()
    .text;
    fs::write(
        &path,
        format!("---\nid: {id}\ntype: doc\ntitle: {title}\n---\n\n# {title}\n\n{section}"),
    )
    .unwrap();
    path
}

/// Rename `docs/span-target.md` to `span-target2` and return the report the
/// CLI and MCP transports build, over the plan's own account.
fn span_target_report(vault: &Vault) -> nask_core::graph::RenameReport {
    let target = vault.root.join("docs/span-target.md");
    let pre_text = doc::read_doc(vault, &target.display().to_string())
        .unwrap()
        .doc
        .to_markdown();
    let outcome = doc::doc_rename_checked_reporting(
        vault,
        "docs/span-target.md",
        "span-target2",
        &file_version(&target),
    )
    .expect("the move must land");
    nask_core::graph::rename_report(
        vault,
        &target,
        &outcome.path,
        nask_core::graph::RenameCoverage {
            rewritten: &outcome.rewritten,
            skipped: &outcome.skipped,
            managed_write: outcome.managed_write,
            register: None,
            stale_forward_targets: &[],
        },
        &pre_text,
    )
}

/// A marker-complete docs-tree doc whose body carries `body` above a
/// managed `## Comments` section carrying `reference` verbatim.
fn write_managed_comments_doc(
    vault: &Vault,
    rel: &str,
    id: &str,
    body: Option<&str>,
    reference: &str,
) -> std::path::PathBuf {
    let path = vault.root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let section = nask_core::comment::comment_add(
        "",
        reference,
        "Alice <alice@example.com>",
        "2026-10-12T20:13:32Z",
        None,
    )
    .unwrap()
    .text;
    let body = body.map_or_else(String::new, |body| format!("{body}\n\n"));
    fs::write(
        &path,
        format!(
            "---\nid: {id}\ntype: doc\ntitle: Comments Span\ncreated: 2026-01-01T00:00:00Z\n\
             updated: 2026-01-01T00:00:00Z\n---\n\n# Comments Span\n\n## Summary\n\ns\n\n\
             ## Context\n\nc\n\n## Details\n\nd\n\n{body}{section}"
        ),
    )
    .unwrap();
    path
}

/// [`write_managed_comments_doc`] with no writable-body content.
fn write_comments_span_doc(
    vault: &Vault,
    rel: &str,
    id: &str,
    reference: &str,
) -> std::path::PathBuf {
    write_managed_comments_doc(vault, rel, id, None, reference)
}

/// Append a managed `## Comments` section carrying `reference` to an
/// already-written docs-tree doc.
fn append_comment_section(path: &std::path::Path, reference: &str) {
    let section = nask_core::comment::comment_add(
        "",
        reference,
        "Alice <alice@example.com>",
        "2026-10-12T20:13:32Z",
        None,
    )
    .unwrap()
    .text;
    let text = fs::read_to_string(path).unwrap();
    fs::write(path, format!("{text}\n{section}")).unwrap();
}

/// Register a repository-authored `AGENTS.md` whose `## Comments` section
/// carries `reference`: the span is unowned, so its links are graph edges
/// and ordinary content.
fn write_registered_comments_doc(vault: &Vault, reference: &str) -> std::path::PathBuf {
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  AGENTS.md: raw\n"),
    )
    .unwrap();
    let agents = vault.root.join("AGENTS.md");
    fs::write(
        &agents,
        format!(
            "---\ntype: raw\n---\n\n# Agent guide\n\n## Notes\n\nn\n\n\
             ## Comments\n\n{reference}\n"
        ),
    )
    .unwrap();
    agents
}

#[test]
fn an_id_reference_inside_a_masked_comment_span_is_preserved() {
    // The class decides before the span: an id-spelled reference needs no
    // rewrite, so a managed span cannot turn it into a stale reference.
    // The graph masks the span, so such a link is neither planned nor
    // counted — 0/0 with every byte intact.
    let vault = init_vault("id-in-masked-span");
    write_doc_at(
        &vault,
        "docs/span-target.md",
        "NASK-spn001",
        "Span Target",
        None,
    );
    let linker = write_comments_span_doc(
        &vault,
        "docs/id-linker.md",
        "NASK-idl001",
        "See [[NASK-spn001]] here.",
    );
    let before = fs::read(&linker).unwrap();

    let report = span_target_report(&vault);

    assert_eq!(
        (report.files_resolved, report.files_unresolved),
        (0, 0),
        "an id in a masked span is neither resolved nor unresolved: {report:?}"
    );
    assert!(report.all_resolved, "the move is clean: {report:?}");
    assert_eq!(
        fs::read(&linker).unwrap(),
        before,
        "the file is byte-identical"
    );
    let moved = doc::read_doc(&vault, "NASK-spn001").expect("the id resolves after the move");
    assert_eq!(
        moved.path,
        vault.docs_dir().join("knowledge/span-target2.md"),
        "the id is the durable address"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_id_reference_inside_an_authored_comments_section_is_preserved() {
    // A registered file owns no managed span, so its `## Comments` is
    // ordinary content and its links are graph edges. The id class still
    // decides: the reference is preserved, not rewritten.
    let vault = init_vault("id-in-authored-comments");
    write_doc_at(
        &vault,
        "docs/span-target.md",
        "NASK-spn001",
        "Span Target",
        None,
    );
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  AGENTS.md: raw\n"),
    )
    .unwrap();
    let agents = vault.root.join("AGENTS.md");
    fs::write(
        &agents,
        "---\ntype: raw\n---\n\n# Agent guide\n\n## Notes\n\nn\n\n## Comments\n\nSee [[NASK-spn001]] here.\n",
    )
    .unwrap();
    let before = fs::read(&agents).unwrap();

    let report = span_target_report(&vault);

    assert_eq!(
        (report.files_resolved, report.files_unresolved),
        (0, 0),
        "an id in authored comments is preserved: {report:?}"
    );
    assert!(report.all_resolved, "{report:?}");
    assert_eq!(
        fs::read(&agents).unwrap(),
        before,
        "the file is byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_registered_files_authored_comments_reference_is_rewritten_while_a_managed_span_is_not() {
    // The same rule from the other side: a relocatable reference in a
    // registered file's authored `## Comments` IS rewritten (its span is
    // unowned), while a docs-tree doc's managed span keeps the old
    // spelling and is reported unresolved.
    let vault = init_vault("register-authored-comments");
    write_doc_at(
        &vault,
        "docs/span-target.md",
        "NASK-spn001",
        "Span Target",
        None,
    );
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  AGENTS.md: raw\n"),
    )
    .unwrap();
    let agents = vault.root.join("AGENTS.md");
    fs::write(
        &agents,
        "---\ntype: raw\n---\n\n# Agent guide\n\n## Notes\n\nn\n\n## Comments\n\nSee [[docs/span-target]] here.\n",
    )
    .unwrap();
    let managed = write_comments_span_doc(
        &vault,
        "docs/span-linker.md",
        "NASK-spl001",
        "See [[span-target]] here.",
    );

    let report = span_target_report(&vault);

    let agents_text = fs::read_to_string(&agents).unwrap();
    assert!(
        agents_text.contains("[[docs/knowledge/span-target2]]"),
        "the registered file's authored comment is rewritten: {agents_text}"
    );
    assert!(
        fs::read_to_string(&managed)
            .unwrap()
            .contains("[[span-target]]"),
        "the docs-tree managed span is never rewritten"
    );
    assert_eq!(
        report.files_resolved, 1,
        "the registered file resolves: {report:?}"
    );
    assert_eq!(
        report.files_unresolved, 1,
        "the managed span is reported: {report:?}"
    );
    assert!(
        !report.all_resolved,
        "a stale protected reference fails the report"
    );
    assert_eq!(report.unresolved, vec!["docs/span-linker.md".to_string()]);
    fs::remove_dir_all(&vault.root).ok();
}

/// A live issue whose Description carries `body` and whose managed comment
/// thread carries `comment`.
fn write_issue_with_comment(
    vault: &Vault,
    title: &str,
    body: Option<&str>,
    comment: Option<&str>,
) -> std::path::PathBuf {
    let mut issue = nask_core::issue::create_issue(vault, title, body).unwrap();
    if let Some(comment) = comment {
        issue
            .add_comment(comment, "alice", "2026-10-12T20:13:32Z", None)
            .unwrap();
    }
    nask_core::issue::write_issue(vault, &issue).unwrap()
}

#[test]
fn an_issue_comment_reference_is_seen_and_reported_unresolved() {
    // The issue writer replaces the Description body alone, so a reference
    // in the managed comment thread can never be rewritten. The probe must
    // still SEE it: the report names the issue and the move fails its own
    // link check, with the comment left byte-identical.
    let vault = init_vault("issue-comment-only");
    write_doc_at(
        &vault,
        "docs/span-target.md",
        "NASK-spn001",
        "Span Target",
        None,
    );
    let issue_path = write_issue_with_comment(
        &vault,
        "Comment linker",
        None,
        Some("See [[span-target]] in the thread."),
    );
    let before = fs::read(&issue_path).unwrap();

    let report = span_target_report(&vault);

    assert_eq!(
        (report.files_resolved, report.files_unresolved),
        (0, 1),
        "the issue comment is one unresolved file: {report:?}"
    );
    assert!(!report.all_resolved, "the move fails its link check");
    assert_eq!(report.unresolved.len(), 1);
    assert!(
        report.unresolved[0].starts_with("issues/"),
        "the unresolved file is the issue: {report:?}"
    );
    assert_eq!(
        fs::read(&issue_path).unwrap(),
        before,
        "the comment is byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_mixed_issue_reports_one_resolved_and_one_unresolved() {
    // The non-exclusive account: the issue's Description reference is
    // rewritten (resolved) and its comment reference is protected
    // (unresolved) — the same file is in both lists.
    let vault = init_vault("issue-mixed");
    write_doc_at(
        &vault,
        "docs/span-target.md",
        "NASK-spn001",
        "Span Target",
        None,
    );
    write_issue_with_comment(
        &vault,
        "Mixed linker",
        Some("See [[span-target]] in the description."),
        Some("See [[span-target]] in the thread."),
    );

    let report = span_target_report(&vault);

    assert_eq!(
        (report.files_resolved, report.files_unresolved),
        (1, 1),
        "one file, both lists: {report:?}"
    );
    assert!(!report.all_resolved);
    assert!(
        report.unresolved[0].starts_with("issues/"),
        "the mixed issue is named once: {report:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_id_spelled_issue_comment_is_not_reported() {
    // The id class decides before the span: a comment naming the document
    // by id needs no rewrite, so it is neither planned nor unresolved.
    let vault = init_vault("issue-id-comment");
    write_doc_at(
        &vault,
        "docs/span-target.md",
        "NASK-spn001",
        "Span Target",
        None,
    );
    let issue_path = write_issue_with_comment(
        &vault,
        "Id commenter",
        None,
        Some("See [[NASK-spn001]] in the thread."),
    );
    let before = fs::read(&issue_path).unwrap();

    let report = span_target_report(&vault);

    assert_eq!(
        (report.files_resolved, report.files_unresolved),
        (0, 0),
        "an id comment is in neither list: {report:?}"
    );
    assert!(report.all_resolved, "{report:?}");
    assert_eq!(fs::read(&issue_path).unwrap(), before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_preserved_reference_decides_the_class_over_a_comment_span_one() {
    // One file, two references: an id-spelled one the move keeps, and one
    // inside a managed comment span the rewrite never touches. The classes
    // are disjoint by a fixed decision order, so the file is `Preserved` —
    // and every byte of it survives the move.
    let vault = init_vault("inbound-classification-mixed");
    write_doc_at(
        &vault,
        "docs/span-target.md",
        "NASK-spn001",
        "Span Target",
        None,
    );
    let mixed = write_span_referencing_doc(
        &vault,
        "docs/mixed-linker.md",
        "NASK-mix001",
        "Mixed Linker",
    );
    // The id-spelled reference goes in the writable body, above the
    // comment section: a reference appended after it would sit inside the
    // same managed span and prove nothing about precedence.
    let text = fs::read_to_string(&mixed).unwrap();
    let (body, comments) = text
        .split_once("## Comments")
        .expect("the fixture carries a managed comment section");
    fs::write(
        &mixed,
        format!("{body}## Related\n\n- [[NASK-spn001]]\n\n## Comments{comments}"),
    )
    .unwrap();
    let before = fs::read(&mixed).unwrap();

    let classification =
        doc::inbound_classification_for_test(&vault, "docs/span-target.md", "docs/span-target2.md")
            .expect("the classification must build");
    let class_of = |path: &str| {
        *classification
            .iter()
            .find_map(|(reported, class)| (reported == path).then_some(class))
            .unwrap_or_else(|| panic!("{path} must be classified: {classification:?}"))
    };
    assert_eq!(
        class_of("docs/mixed-linker.md"),
        doc::InboundClass::Preserved,
        "a preserved reference decides the class, not the comment-span one"
    );

    doc::doc_rename_checked(
        &vault,
        "docs/span-target.md",
        "span-target2",
        &file_version(&vault.root.join("docs/span-target.md")),
    )
    .expect("a preserved file is a named exception, so the move lands");
    assert_eq!(
        fs::read(&mixed).unwrap(),
        before,
        "the preserved file keeps every byte, comment span included"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn inbound_classification_names_every_reported_path() {
    // Every path the graph reports is classified exactly once: the plan's
    // covered set plus the named exceptions account for the whole inbound
    // set, so nothing can leave it silently.
    let vault = init_vault("inbound-classification");
    write_doc_at(
        &vault,
        "docs/span-target.md",
        "NASK-spn001",
        "Span Target",
        None,
    );
    // Planned: a stem reference the move relocates.
    write_doc_at(
        &vault,
        "docs/planned-linker.md",
        "NASK-pln001",
        "Planned Linker",
        Some("[[span-target]]"),
    );
    // Preserved: an id reference the move leaves alone.
    let preserved = write_doc_at(
        &vault,
        "docs/id-linker.md",
        "NASK-idl003",
        "Id Linker",
        None,
    );
    let text = fs::read_to_string(&preserved).unwrap();
    fs::write(&preserved, format!("{text}- [[NASK-spn001]]\n")).unwrap();
    // Protected: the only reference sits in a managed comment span.
    write_span_referencing_doc(
        &vault,
        "docs/span-only-linker.md",
        "NASK-spl001",
        "Span Only Linker",
    );
    // Archived: a closed record whose body names the document.
    let archived =
        nask_core::issue::create_issue(&vault, "Archived linker", Some("[[span-target]]")).unwrap();
    let mut record = nask_core::issue::read_issue(&vault, &archived.id).unwrap();
    record.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    nask_core::issue::write_issue(&vault, &record).unwrap();
    nask_core::archive::archive_closed_issues(&vault, &[], false).unwrap();

    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    let reported = graph.inbound_files("docs/span-target.md");
    let classification =
        doc::inbound_classification_for_test(&vault, "docs/span-target.md", "docs/span-target2.md")
            .expect("the classification must build");

    assert_eq!(
        classification
            .iter()
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>(),
        reported,
        "the classification covers exactly the reported set"
    );
    let class_of = |path: &str| {
        *classification
            .iter()
            .find_map(|(reported, class)| (reported == path).then_some(class))
            .unwrap_or_else(|| panic!("{path} must be classified: {classification:?}"))
    };
    assert_eq!(
        class_of("docs/planned-linker.md"),
        doc::InboundClass::Planned
    );
    assert_eq!(class_of("docs/id-linker.md"), doc::InboundClass::Preserved);
    assert_eq!(
        class_of("docs/span-only-linker.md"),
        doc::InboundClass::Protected
    );
    let archived_path = reported
        .iter()
        .find(|path| path.contains(".archive/"))
        .unwrap_or_else(|| panic!("the archived record must be reported: {reported:?}"));
    assert_eq!(class_of(archived_path), doc::InboundClass::Archived);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_comment_span_reference_is_protected_and_left_byte_identical() {
    // A managed comment body is verbatim content the rewrite never
    // touches. A file whose only reference to the moved document sits
    // inside that span is a named exception, not a dropped entry: the move
    // lands and every byte of the file survives.
    let vault = init_vault("rename-span-protected");
    let target = write_doc_at(
        &vault,
        "docs/span-target.md",
        "NASK-spn002",
        "Span Target",
        None,
    );
    let protected = write_span_referencing_doc(
        &vault,
        "docs/span-only-linker.md",
        "NASK-spl002",
        "Span Only Linker",
    );
    let before = fs::read_to_string(&protected).unwrap();

    let new_path = doc::doc_rename_checked(
        &vault,
        &target.display().to_string(),
        "span-target2",
        &file_version(&target),
    )
    .expect("a protected reference must not block the move");

    assert_eq!(
        fs::read_to_string(&protected).unwrap(),
        before,
        "the managed span stays byte-identical"
    );
    assert!(
        new_path.is_file(),
        "the move landed despite the protected reference"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_protected_span_reference_is_counted_unresolved_by_the_report() {
    // The move may not rewrite verbatim comment content, so the reference
    // it leaves behind still names the old stem. The report must not claim
    // a clean move: the file is counted among the unresolved ones, the
    // report fails, and the notice names it.
    let vault = init_vault("rename-span-report");
    let target = write_doc_at(
        &vault,
        "docs/span-target.md",
        "NASK-spn003",
        "Span Target",
        None,
    );
    let protected = write_span_referencing_doc(
        &vault,
        "docs/span-only-linker.md",
        "NASK-spl003",
        "Span Only Linker",
    );
    let before = fs::read_to_string(&protected).unwrap();
    let pre_text = fs::read_to_string(&target).unwrap();

    let outcome = doc::doc_rename_checked_reporting(
        &vault,
        &target.display().to_string(),
        "span-target2",
        &file_version(&target),
    )
    .expect("a protected reference must not block the move");

    assert_eq!(
        fs::read_to_string(&protected).unwrap(),
        before,
        "the managed span stays byte-identical"
    );
    assert_eq!(
        outcome.skipped,
        vec!["docs/span-only-linker.md".to_string()],
        "the plan names the file whose reference it may not rewrite"
    );
    let report = nask_core::graph::rename_report(
        &vault,
        &target,
        &outcome.path,
        nask_core::graph::RenameCoverage {
            rewritten: &outcome.rewritten,
            skipped: &outcome.skipped,
            managed_write: outcome.managed_write,
            register: None,
            stale_forward_targets: &[],
        },
        &pre_text,
    );
    assert_eq!(
        report.files_resolved, 0,
        "the protected file does not resolve back"
    );
    assert_eq!(
        report.files_unresolved, 1,
        "the protected file is counted among the unresolved ones"
    );
    assert_eq!(
        report.unresolved,
        vec!["docs/span-only-linker.md".to_string()]
    );
    assert!(!report.all_resolved, "the report must fail the link check");
    assert!(
        nask_core::graph::rename_verification_notice(&vault, &outcome.path, &report)
            .is_some_and(|notice| notice.contains("docs/span-only-linker.md")),
        "the notice names the file the caller must look at"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_reference_inside_a_real_managed_comment_is_counted_unresolved() {
    // A marker-complete document's managed `## Comments` span is masked by
    // the graph, so its reference never reaches the inbound set. The move
    // may not rewrite verbatim comment content, so the report must find the
    // file by probing and count it among the unresolved ones.
    let vault = init_vault("rename-masked-comment");
    let target = doc::create_doc_with(&vault, "doc", "Masked Target", None, None)
        .expect("create the moved doc");
    let linker = doc::create_doc_with(&vault, "doc", "Masked Linker", None, None)
        .expect("create the linker");
    let section = nask_core::comment::comment_add(
        "",
        "See [[masked-target]] for details.",
        "Alice <alice@example.com>",
        "2026-10-12T20:13:32Z",
        None,
    )
    .expect("build the comment section")
    .text;
    let text = fs::read_to_string(&linker.path).unwrap();
    fs::write(&linker.path, format!("{text}\n{section}")).unwrap();

    let linker_rel = nask_core::graph::vault_relative_path(&vault, &linker.path);
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        !graph
            .inbound_files("docs/masked-target.md")
            .contains(&linker_rel),
        "the fixture must be masked out of the graph's inbound set"
    );

    let pre_text = fs::read_to_string(&target.path).unwrap();
    let outcome = doc::doc_rename_checked_reporting(
        &vault,
        &target.path.display().to_string(),
        "masked-target2",
        &file_version(&target.path),
    )
    .expect("a masked comment reference must not block the move");
    assert_eq!(
        outcome.skipped,
        vec![linker_rel.clone()],
        "the probe names the masked file"
    );
    let report = nask_core::graph::rename_report(
        &vault,
        &target.path,
        &outcome.path,
        nask_core::graph::RenameCoverage {
            rewritten: &outcome.rewritten,
            skipped: &outcome.skipped,
            managed_write: outcome.managed_write,
            register: None,
            stale_forward_targets: &[],
        },
        &pre_text,
    );
    assert_eq!(
        report.files_unresolved, 1,
        "the masked reference is counted among the unresolved files"
    );
    assert_eq!(report.unresolved, vec![linker_rel]);
    assert!(!report.all_resolved, "the report must fail the link check");
    assert!(
        rename_notice_names(
            &vault,
            &outcome.path,
            &report,
            "docs/knowledge/masked-linker.md",
        ),
        "the notice names the file whose comment still points at the old stem"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Whether the verification notice names `path` — a small readability
/// helper so the fixtures above assert one thing per line.
fn rename_notice_names(
    vault: &nask_core::vault::Vault,
    to: &std::path::Path,
    report: &nask_core::graph::RenameReport,
    path: &str,
) -> bool {
    nask_core::graph::rename_verification_notice(vault, to, report)
        .is_some_and(|notice| notice.contains(path))
}

// ---------------------------------------------------------------------------
// Category-arm verification report
// ---------------------------------------------------------------------------

/// The research note the category-arm matrix moves from `tooling` to
/// `projects`.
fn write_category_target(vault: &Vault) -> std::path::PathBuf {
    write_research_note_at(
        vault,
        "docs/research/tooling/span-target.md",
        "NASK-cat001",
        "Span Target",
        "tooling",
        None,
    )
}

/// Move the matrix's research note to the `projects` category through the
/// one element pipeline both frontends route to, and return the
/// verification report the outcome carries.
fn category_move_report(vault: &Vault) -> nask_core::graph::RenameReport {
    move_note_to_category(vault, "docs/research/tooling/span-target.md", "projects")
}

/// The report's stated invariant, asserted at every row: a report that
/// could not finish its own verification never claims resolution.
fn assert_report_invariant(report: &nask_core::graph::RenameReport) {
    assert_eq!(
        report.all_resolved,
        report.files_unresolved == 0 && report.verification_incomplete.is_none(),
        "all_resolved must mirror the unresolved count and completeness: {report:?}"
    );
}

#[test]
fn a_protected_reference_on_the_category_path_stays_byte_identical() {
    // The report names the file; the file itself is untouched — a managed
    // `## Comments` span is verbatim content the move may never rewrite,
    // so the path-spelled reference survives at its old spelling while the
    // move lands.
    let vault = init_vault("category-report-protected");
    write_category_target(&vault);
    let linker = write_comments_span_doc(
        &vault,
        "docs/span-only-linker.md",
        "NASK-spl010",
        "See [[docs/research/tooling/span-target]] for details.",
    );
    let before = fs::read(&linker).unwrap();

    let report = category_move_report(&vault);

    assert!(!report.all_resolved, "the report fails its link check");
    assert_eq!(
        fs::read(&linker).unwrap(),
        before,
        "the managed span stays byte-identical"
    );
    assert!(
        vault
            .docs_dir()
            .join("research/projects/span-target.md")
            .is_file(),
        "the move landed despite the protected reference"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_category_arm_reports_the_reference_states_non_exclusively() {
    // Table-driven over the reachable states of the non-exclusive
    // account: the same table both frontends present. A protected-only
    // file is unresolved alone; a mixed doc and a mixed issue are each in
    // both lists; an id-spelled reference is in neither.
    struct Row {
        name: &'static str,
        fixture: fn(&Vault),
        resolved: usize,
        unresolved: usize,
        clean: bool,
    }
    let rows = [
        Row {
            name: "protected-only",
            fixture: |vault| {
                write_category_target(vault);
                write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl011",
                    "See [[docs/research/tooling/span-target]] for details.",
                );
            },
            resolved: 0,
            unresolved: 1,
            clean: false,
        },
        Row {
            name: "mixed doc",
            fixture: |vault| {
                write_category_target(vault);
                write_doc_at(
                    vault,
                    "docs/planned-linker.md",
                    "NASK-pln011",
                    "Planned Linker",
                    Some("[Span Target](docs/research/tooling/span-target.md)"),
                );
                write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl012",
                    "See [[docs/research/tooling/span-target]] for details.",
                );
            },
            resolved: 1,
            unresolved: 1,
            clean: false,
        },
        Row {
            name: "mixed issue",
            fixture: |vault| {
                write_category_target(vault);
                write_issue_with_comment(
                    vault,
                    "Mixed linker",
                    Some("See [[docs/research/tooling/span-target]] in the description."),
                    Some("See [[docs/research/tooling/span-target]] in the thread."),
                );
            },
            resolved: 1,
            unresolved: 1,
            clean: false,
        },
        Row {
            name: "id-only",
            fixture: |vault| {
                write_category_target(vault);
                let linker = write_doc_at(
                    vault,
                    "docs/id-linker.md",
                    "NASK-idl011",
                    "Id Linker",
                    Some("- [[NASK-cat001]]"),
                );
                assert!(linker.is_file(), "the id-linked file exists");
            },
            resolved: 0,
            unresolved: 0,
            clean: true,
        },
    ];
    for row in rows {
        let vault = init_vault(&format!("category-matrix-{}", row.name.replace(' ', "-")));
        (row.fixture)(&vault);

        let report = category_move_report(&vault);
        assert_category_report_row(&report, row.name, row.resolved, row.unresolved, row.clean);
        fs::remove_dir_all(&vault.root).ok();
    }
}

/// One matrix row's assertions: the non-exclusive counts, the all-resolved
/// flag, the stated invariant, and the named-file rule.
fn assert_category_report_row(
    report: &nask_core::graph::RenameReport,
    name: &str,
    resolved: usize,
    unresolved: usize,
    clean: bool,
) {
    assert_eq!(
        (report.files_resolved, report.files_unresolved),
        (resolved, unresolved),
        "{name}: {report:?}"
    );
    assert_eq!(report.all_resolved, clean, "{name}: {report:?}");
    assert_report_invariant(report);
    if clean {
        assert!(
            report.unresolved.is_empty(),
            "{name}: an id reference appears in neither list: {report:?}"
        );
    } else {
        assert!(
            !report.unresolved.is_empty(),
            "{name}: the report names the files to look at: {report:?}"
        );
    }
}

/// The bytes of a file before the move, for a row that must stay
/// byte-identical afterwards.
type Snapshot = (std::path::PathBuf, Vec<u8>);

fn snapshot(path: &std::path::Path) -> Snapshot {
    (path.to_path_buf(), fs::read(path).unwrap())
}

/// One row of the reference-state matrix: its fixture, the report values
/// the move must produce, the file the notice may name, and any
/// row-specific post-move assertion.
struct ReferenceRow {
    name: &'static str,
    fixture: fn(&Vault) -> Vec<Snapshot>,
    resolved: usize,
    unresolved: usize,
    named: Option<&'static str>,
    after: Option<fn(&Vault)>,
}

/// Assert one row against its report: the non-exclusive counts, the
/// invariant, the notice rule (a clean account carries none and a failed
/// one names exactly the files the move invalidates), and the
/// byte-identity of every snapshotted file.
fn assert_reference_row(
    vault: &Vault,
    row: &ReferenceRow,
    snapshots: &[Snapshot],
    report: &nask_core::graph::RenameReport,
    to: &std::path::Path,
    notice: Option<String>,
) {
    assert_eq!(
        (report.files_resolved, report.files_unresolved),
        (row.resolved, row.unresolved),
        "{}: {report:?}",
        row.name
    );
    assert_eq!(
        report.all_resolved,
        row.unresolved == 0,
        "{}: {report:?}",
        row.name
    );
    assert_report_invariant(report);
    if let Some(named) = row.named {
        assert_eq!(
            report.unresolved,
            vec![named.to_string()],
            "{}: the report names the invalidated file alone: {report:?}",
            row.name
        );
        let notice =
            notice.unwrap_or_else(|| panic!("{}: a failed account must carry a notice", row.name));
        assert!(
            notice.contains(named),
            "{}: the notice names {named}: {notice}",
            row.name
        );
        for (path, _) in snapshots {
            let rel = nask_core::graph::vault_relative_path(vault, path);
            if rel != named {
                assert!(
                    !notice.contains(&rel),
                    "{}: the notice names only the move's invalidated files, not {rel}: {notice}",
                    row.name
                );
            }
        }
        assert!(to.is_file(), "{}: the move landed", row.name);
    } else {
        assert!(
            report.unresolved.is_empty(),
            "{}: neither list names the file: {report:?}",
            row.name
        );
        assert!(
            notice.is_none(),
            "{}: a clean account carries no notice: {notice:?}",
            row.name
        );
    }
    for (path, bytes) in snapshots {
        assert_eq!(
            fs::read(path).unwrap(),
            *bytes,
            "{}: {} stays byte-identical",
            row.name,
            path.display()
        );
    }
    if let Some(after) = row.after {
        after(vault);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "the row table is the acceptance matrix itself; splitting it would separate each fixture from the account it asserts"
)]
#[test]
fn the_category_arm_preserves_every_reference_the_move_leaves_valid() {
    // Written form first: a reference whose post-move spelling is identical
    // to what it already says is preserved — inside a managed span or not.
    // Only a reference the move would actually change is protected, so a
    // category move (which never changes the stem) reports no unresolved
    // file for a stem-spelled span reference.
    let rows = [
        ReferenceRow {
            name: "stem in a managed span",
            fixture: |vault| {
                write_category_target(vault);
                let linker = write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl101",
                    "See [[span-target]] for details.",
                );
                vec![snapshot(&linker)]
            },
            resolved: 0,
            unresolved: 0,
            named: None,
            after: Some(|vault| {
                let graph = nask_core::graph::build_vault_graph(vault).unwrap();
                assert_eq!(
                    graph.resolve_target("span-target"),
                    Some("docs/research/projects/span-target.md"),
                    "the stem still resolves at the destination"
                );
                assert!(
                    graph.dangling_links("docs/span-only-linker.md").is_empty(),
                    "the untouched reference does not dangle: {:?}",
                    graph.dangling_links("docs/span-only-linker.md")
                );
            }),
        },
        ReferenceRow {
            name: "stem in an unmasked span",
            fixture: |vault| {
                write_category_target(vault);
                let registered = write_registered_comments_doc(vault, "See [[span-target]] here.");
                vec![snapshot(&registered)]
            },
            resolved: 0,
            unresolved: 0,
            named: None,
            after: Some(|vault| {
                let graph = nask_core::graph::build_vault_graph(vault).unwrap();
                assert_eq!(
                    graph.resolve_target("span-target"),
                    Some("docs/research/projects/span-target.md"),
                    "the authored comment's reference still resolves"
                );
                assert!(
                    graph.dangling_links("AGENTS.md").is_empty(),
                    "the authored comment does not dangle: {:?}",
                    graph.dangling_links("AGENTS.md")
                );
            }),
        },
        ReferenceRow {
            name: "path in a managed span",
            fixture: |vault| {
                write_category_target(vault);
                let linker = write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl102",
                    "See [[docs/research/tooling/span-target]] for details.",
                );
                vec![snapshot(&linker)]
            },
            resolved: 0,
            unresolved: 1,
            named: Some("docs/span-only-linker.md"),
            after: None,
        },
        ReferenceRow {
            name: "id in a managed span",
            fixture: |vault| {
                write_category_target(vault);
                let linker = write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl103",
                    "See [[NASK-cat001]] for details.",
                );
                vec![snapshot(&linker)]
            },
            resolved: 0,
            unresolved: 0,
            named: None,
            after: Some(|vault| {
                let note = doc::read_doc(vault, "NASK-cat001").unwrap();
                assert_eq!(
                    note.path,
                    vault.docs_dir().join("research/projects/span-target.md"),
                    "the id is the durable address"
                );
            }),
        },
        ReferenceRow {
            name: "relative markdown link in a managed span",
            fixture: |vault| {
                write_category_target(vault);
                let linker = write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl104",
                    "[Span Target](research/tooling/span-target.md)",
                );
                vec![snapshot(&linker)]
            },
            resolved: 0,
            unresolved: 1,
            named: Some("docs/span-only-linker.md"),
            after: None,
        },
        ReferenceRow {
            name: "body path link and a span stem link",
            fixture: |vault| {
                write_category_target(vault);
                write_managed_comments_doc(
                    vault,
                    "docs/mixed-linker.md",
                    "NASK-mix101",
                    Some("- [[docs/research/tooling/span-target]]"),
                    "See [[span-target]] for details.",
                );
                vec![]
            },
            resolved: 1,
            unresolved: 0,
            named: None,
            after: Some(|vault| {
                let text = fs::read_to_string(vault.root.join("docs/mixed-linker.md")).unwrap();
                assert!(
                    text.contains("[[docs/research/projects/span-target]]"),
                    "the body link is relocated: {text}"
                );
                assert!(
                    text.contains("[[span-target]]"),
                    "the span keeps its still-valid stem spelling: {text}"
                );
                let graph = nask_core::graph::build_vault_graph(vault).unwrap();
                assert!(
                    graph.dangling_links("docs/mixed-linker.md").is_empty(),
                    "{:?}",
                    graph.dangling_links("docs/mixed-linker.md")
                );
            }),
        },
        ReferenceRow {
            name: "self stem in the moved document's own span",
            fixture: |vault| {
                let note = write_category_target(vault);
                append_comment_section(&note, "See [[span-target]] for details.");
                vec![]
            },
            resolved: 0,
            unresolved: 0,
            named: None,
            after: Some(|vault| {
                let moved = vault.docs_dir().join("research/projects/span-target.md");
                let text = fs::read_to_string(&moved).unwrap();
                assert!(
                    text.contains("See [[span-target]] for details."),
                    "the span is not rewritten: {text}"
                );
                let graph = nask_core::graph::build_vault_graph(vault).unwrap();
                assert!(
                    graph
                        .dangling_links("docs/research/projects/span-target.md")
                        .is_empty(),
                    "{:?}",
                    graph.dangling_links("docs/research/projects/span-target.md")
                );
            }),
        },
        ReferenceRow {
            name: "external URL in a managed span",
            fixture: |vault| {
                write_category_target(vault);
                let linker = write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl105",
                    "[Example](https://example.com/span-target)",
                );
                vec![snapshot(&linker)]
            },
            resolved: 0,
            unresolved: 0,
            named: None,
            after: Some(|vault| {
                let graph = nask_core::graph::build_vault_graph(vault).unwrap();
                assert!(
                    graph.dangling_links("docs/span-only-linker.md").is_empty(),
                    "an external URL is not a graph edge: {:?}",
                    graph.dangling_links("docs/span-only-linker.md")
                );
            }),
        },
        ReferenceRow {
            name: "span reference already in its post-move written form",
            fixture: |vault| {
                let note = write_category_target(vault);
                append_comment_section(&note, "[Self](./span-target.md)");
                vec![]
            },
            resolved: 0,
            unresolved: 0,
            named: None,
            after: Some(|vault| {
                let moved = vault.docs_dir().join("research/projects/span-target.md");
                let text = fs::read_to_string(&moved).unwrap();
                assert!(
                    text.contains("[Self](./span-target.md)"),
                    "the no-op reference keeps its spelling: {text}"
                );
                let graph = nask_core::graph::build_vault_graph(vault).unwrap();
                assert!(
                    graph
                        .dangling_links("docs/research/projects/span-target.md")
                        .is_empty(),
                    "{:?}",
                    graph.dangling_links("docs/research/projects/span-target.md")
                );
            }),
        },
    ];
    for row in rows {
        let vault = init_vault(&format!(
            "category-written-form-{}",
            row.name.replace(' ', "-")
        ));
        let snapshots = (row.fixture)(&vault);

        let report = category_move_report(&vault);
        let to = vault.docs_dir().join("research/projects/span-target.md");
        let notice = nask_core::graph::move_verification_notice(&vault, &to, &report);
        assert_reference_row(&vault, &row, &snapshots, &report, &to, notice);
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "the row table is the acceptance matrix itself; splitting it would separate each fixture from the account it asserts"
)]
#[test]
fn the_rename_arm_protects_every_reference_the_move_invalidates() {
    // The same rule from the rename side: the stem and the path both
    // change, so every non-id reference the move would rewrite is
    // protected by a managed span and reported — at the destination when
    // the file that travels is the moved document itself.
    let rows = [
        ReferenceRow {
            name: "stem in a managed span",
            fixture: |vault| {
                write_doc_at(
                    vault,
                    "docs/span-target.md",
                    "NASK-spn101",
                    "Span Target",
                    None,
                );
                let linker = write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl111",
                    "See [[span-target]] here.",
                );
                vec![snapshot(&linker)]
            },
            resolved: 0,
            unresolved: 1,
            named: Some("docs/span-only-linker.md"),
            after: None,
        },
        ReferenceRow {
            name: "path in a managed span",
            fixture: |vault| {
                write_doc_at(
                    vault,
                    "docs/span-target.md",
                    "NASK-spn101",
                    "Span Target",
                    None,
                );
                let linker = write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl112",
                    "See [[docs/span-target]] here.",
                );
                vec![snapshot(&linker)]
            },
            resolved: 0,
            unresolved: 1,
            named: Some("docs/span-only-linker.md"),
            after: None,
        },
        ReferenceRow {
            name: "id in a managed span",
            fixture: |vault| {
                write_doc_at(
                    vault,
                    "docs/span-target.md",
                    "NASK-spn101",
                    "Span Target",
                    None,
                );
                let linker = write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl113",
                    "See [[NASK-spn101]] here.",
                );
                vec![snapshot(&linker)]
            },
            resolved: 0,
            unresolved: 0,
            named: None,
            after: Some(|vault| {
                let moved = doc::read_doc(vault, "NASK-spn101").unwrap();
                assert_eq!(
                    moved.path,
                    vault.docs_dir().join("knowledge/span-target2.md"),
                    "the id is the durable address"
                );
            }),
        },
        ReferenceRow {
            name: "relative markdown link in a managed span",
            fixture: |vault| {
                write_doc_at(
                    vault,
                    "docs/span-target.md",
                    "NASK-spn101",
                    "Span Target",
                    None,
                );
                let linker = write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl114",
                    "[Span Target](span-target.md)",
                );
                vec![snapshot(&linker)]
            },
            resolved: 0,
            unresolved: 1,
            named: Some("docs/span-only-linker.md"),
            after: None,
        },
        ReferenceRow {
            name: "self stem in the moved document's own span",
            fixture: |vault| {
                let target = write_doc_at(
                    vault,
                    "docs/span-target.md",
                    "NASK-spn101",
                    "Span Target",
                    None,
                );
                append_comment_section(&target, "See [[span-target]] here.");
                vec![]
            },
            resolved: 0,
            unresolved: 1,
            named: Some("docs/knowledge/span-target2.md"),
            after: Some(|vault| {
                let text =
                    fs::read_to_string(vault.docs_dir().join("knowledge/span-target2.md")).unwrap();
                assert!(
                    text.contains("See [[span-target]] here."),
                    "the span is not rewritten: {text}"
                );
            }),
        },
        ReferenceRow {
            name: "external URL in a managed span",
            fixture: |vault| {
                write_doc_at(
                    vault,
                    "docs/span-target.md",
                    "NASK-spn101",
                    "Span Target",
                    None,
                );
                let linker = write_comments_span_doc(
                    vault,
                    "docs/span-only-linker.md",
                    "NASK-spl115",
                    "[Example](https://example.com/span-target)",
                );
                vec![snapshot(&linker)]
            },
            resolved: 0,
            unresolved: 0,
            named: None,
            after: None,
        },
        ReferenceRow {
            name: "span reference whose written form changes",
            fixture: |vault| {
                let target = write_doc_at(
                    vault,
                    "docs/span-target.md",
                    "NASK-spn101",
                    "Span Target",
                    None,
                );
                append_comment_section(&target, "[Self](./span-target.md)");
                vec![]
            },
            resolved: 0,
            unresolved: 1,
            named: Some("docs/knowledge/span-target2.md"),
            after: Some(|vault| {
                let text =
                    fs::read_to_string(vault.docs_dir().join("knowledge/span-target2.md")).unwrap();
                assert!(
                    text.contains("[Self](./span-target.md)"),
                    "the span keeps the old spelling: {text}"
                );
            }),
        },
    ];
    for row in rows {
        let vault = init_vault(&format!(
            "rename-written-form-{}",
            row.name.replace(' ', "-")
        ));
        let snapshots = (row.fixture)(&vault);

        let report = span_target_report(&vault);
        let to = vault.docs_dir().join("knowledge/span-target2.md");
        let notice = nask_core::graph::rename_verification_notice(&vault, &to, &report);
        assert_reference_row(&vault, &row, &snapshots, &report, &to, notice);
        assert!(to.is_file(), "{}: the rename landed", row.name);
        assert!(
            !vault.root.join("docs/span-target.md").exists(),
            "{}: the source is gone",
            row.name
        );
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[test]
fn the_written_form_rule_moves_only_the_no_op_reference_out_of_the_protected_class() {
    // The generalised rule can only reclassify a reference the move would
    // leave byte-identical. On a category move that is the stem-spelled
    // span reference (the stem never changes); on a rename nothing but an
    // id is a no-op. Every other membership is exactly what the
    // address-class rule decided, and the planned set does not move.
    let vault = init_vault("written-form-precedence");
    write_category_target(&vault);
    write_comments_span_doc(
        &vault,
        "docs/stem-linker.md",
        "NASK-wfr001",
        "See [[span-target]] here.",
    );
    write_comments_span_doc(
        &vault,
        "docs/path-linker.md",
        "NASK-wfr002",
        "See [[docs/research/tooling/span-target]] here.",
    );
    write_doc_at(
        &vault,
        "docs/body-linker.md",
        "NASK-wfr003",
        "Body Linker",
        Some("[[docs/research/tooling/span-target]]"),
    );

    let category = doc::move_plan_for_test(
        &vault,
        "docs/research/tooling/span-target.md",
        "docs/research/projects/span-target.md",
    )
    .unwrap();
    assert_eq!(
        category.planned(),
        vec!["docs/body-linker.md".to_string()],
        "the body reference is the only rewrite"
    );
    assert_eq!(
        category.skipped(),
        vec![
            "docs/path-linker.md".to_string(),
            "docs/stem-linker.md".to_string()
        ],
        "the scan names every span-referencing candidate, unread"
    );
    assert_eq!(
        doc::protected_candidates_confirmed_for_test(
            &vault,
            "docs/research/tooling/span-target.md",
            "docs/research/projects/span-target.md",
            &category.skipped(),
        )
        .unwrap(),
        vec!["docs/path-linker.md".to_string()],
        "the path-spelled span reference is the only protected one at emission"
    );

    let rename = doc::move_plan_for_test(
        &vault,
        "docs/research/tooling/span-target.md",
        "docs/research/tooling/span-target2.md",
    )
    .unwrap();
    assert_eq!(
        rename.planned(),
        vec!["docs/body-linker.md".to_string()],
        "a rename changes the path for the same single rewrite"
    );
    assert_eq!(
        rename.skipped(),
        vec![
            "docs/path-linker.md".to_string(),
            "docs/stem-linker.md".to_string()
        ],
        "the scan names the same candidates"
    );
    assert_eq!(
        doc::protected_candidates_confirmed_for_test(
            &vault,
            "docs/research/tooling/span-target.md",
            "docs/research/tooling/span-target2.md",
            &rename.skipped(),
        )
        .unwrap(),
        vec![
            "docs/path-linker.md".to_string(),
            "docs/stem-linker.md".to_string()
        ],
        "a rename changes the stem, so the stem-spelled span reference stays protected"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_archived_record_is_not_counted_by_the_category_report() {
    // An archived record's links are frozen history: the move cannot
    // rewrite them, and the report must not count them as a stale inbound
    // reference.
    let vault = init_vault("category-report-archived");
    write_category_target(&vault);
    let archived = nask_core::issue::create_issue(
        &vault,
        "Archived linker",
        Some("[[docs/research/tooling/span-target]]"),
    )
    .unwrap();
    let mut record = nask_core::issue::read_issue(&vault, &archived.id).unwrap();
    record.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    nask_core::issue::write_issue(&vault, &record).unwrap();
    nask_core::archive::archive_closed_issues(&vault, &[], false).unwrap();

    let report = category_move_report(&vault);

    assert_eq!(
        (report.files_resolved, report.files_unresolved),
        (0, 0),
        "an archived record is not a live inbound file: {report:?}"
    );
    assert!(report.all_resolved, "{report:?}");
    assert_report_invariant(&report);
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_category_move_whose_destination_becomes_unreadable_reports_a_degraded_verification() {
    // The report's own enrichment is best effort: a move that committed
    // and then lost read access to its destination returns the report,
    // degraded through `verification_incomplete`, and never claims the
    // inbound references resolved.
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("category-report-degraded");
    let note = doc::create_doc_with(
        &vault,
        "research-note",
        "Landed Note",
        None,
        Some("projects"),
    )
    .expect("create research note");
    let version = note.version();
    let ops = [nask_core::element_ops::ElementOp::CategorySet(
        nask_core::element_ops::CategorySetOp {
            category: "tooling".to_string(),
        },
    )];
    let outcome = nask_core::unified::edit_elements_with_move_hook_for_test(
        &vault,
        &note.path.display().to_string(),
        &version,
        &ops,
        &|phase, landed| {
            if phase == doc::MovePhase::DestinationWritten {
                let mut permissions = fs::metadata(landed).unwrap().permissions();
                permissions.set_mode(0o000);
                fs::set_permissions(landed, permissions).unwrap();
            }
        },
    )
    .expect("a landed move must not fail because its destination became unreadable");
    let report = outcome
        .verification
        .expect("a committed move still carries its report");
    let landed = vault.docs_dir().join("research/tooling/landed-note.md");
    let mut permissions = fs::metadata(&landed).unwrap().permissions();
    permissions.set_mode(0o644);
    fs::set_permissions(&landed, permissions).unwrap();

    assert!(
        report.verification_incomplete.is_some(),
        "the degraded report states why it could not finish: {report:?}"
    );
    assert!(!report.all_resolved, "{report:?}");
    assert_report_invariant(&report);
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_rename_that_cannot_read_its_landed_destination_reports_the_partial_move() {
    // The inbound batch commits before the move, so a failure after the
    // move is a partial effect, not a rejection: the document is at its new
    // path and the caller needs the phases, the paths, and a retry token.
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("rename-partial-read");
    let target = write_doc_at(
        &vault,
        "docs/partial-target.md",
        "NASK-prt001",
        "Partial Target",
        None,
    );
    write_doc_at(
        &vault,
        "docs/partial-linker.md",
        "NASK-prl001",
        "Partial Linker",
        Some("[[partial-target]]"),
    );
    let error = doc::doc_rename_checked_with_move_hook_for_test(
        &vault,
        &target.display().to_string(),
        "partial-target2",
        &file_version(&target),
        &|landed| {
            let mut permissions = fs::metadata(landed).unwrap().permissions();
            permissions.set_mode(0o000);
            fs::set_permissions(landed, permissions).unwrap();
        },
    )
    .expect_err("the confirmation read cannot succeed on an unreadable destination");

    let doc::DocError::PartialMove(partial) = error else {
        panic!("a post-commit read failure must report as a partial move: {error:?}");
    };
    assert_eq!(partial.from, target, "the pre-move path is carried");
    assert_eq!(
        partial.to,
        vault.docs_dir().join("knowledge/partial-target2.md"),
        "the destination is carried"
    );
    assert_eq!(
        partial.completed,
        vec![doc::MovePhase::InboundRewrites, doc::MovePhase::Moved],
        "the inbound rewrite and the move completed; a rename writes no destination text, \
         so the destination-write phase is never claimed"
    );
    assert!(
        partial.version.is_none(),
        "an unreadable destination yields no retry token"
    );
    assert!(
        partial.committed(),
        "the move committed: the file is at its new path"
    );
    let notice = partial.notice();
    assert!(
        notice.contains("completed: inbound_rewrites, moved")
            && !notice.contains("destination_written"),
        "the notice names the phases the rename actually completed: {notice}"
    );
    assert!(
        notice.contains("version could not be read"),
        "the notice states the missing retry token: {notice}"
    );
    let report = partial.report();
    assert!(report.committed && !report.complete);
    assert_eq!(report.completed, partial.completed);
    assert_eq!(
        report.inbound,
        doc::InboundProgress {
            written: 1,
            planned: 1
        },
        "the batch's observed progress is carried"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_category_move_succeeds_when_its_destination_becomes_unreadable_after_the_write() {
    // The transaction's last fallible step is the final write. Once it has
    // committed, the move is complete: the landed text and token travel
    // with the change, so a destination another process makes unreadable
    // afterwards cannot turn a finished move into a reported failure.
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("category-landed-unreadable");
    let note = doc::create_doc_with(
        &vault,
        "research-note",
        "Landed Note",
        None,
        Some("projects"),
    )
    .expect("create research note");
    let version = note.version();
    let ops = [nask_core::element_ops::ElementOp::CategorySet(
        nask_core::element_ops::CategorySetOp {
            category: "tooling".to_string(),
        },
    )];
    let outcome = nask_core::unified::edit_elements_with_move_hook_for_test(
        &vault,
        &note.path.display().to_string(),
        &version,
        &ops,
        &|phase, landed| {
            if phase == doc::MovePhase::DestinationWritten {
                let mut permissions = fs::metadata(landed).unwrap().permissions();
                permissions.set_mode(0o000);
                fs::set_permissions(landed, permissions).unwrap();
            }
        },
    )
    .expect("a landed move must not fail because its destination became unreadable");

    let landed = vault.docs_dir().join("research/tooling/landed-note.md");
    assert!(landed.is_file(), "the move landed");
    assert!(!note.path.exists(), "the source is gone");
    let mut permissions = fs::metadata(&landed).unwrap().permissions();
    permissions.set_mode(0o644);
    fs::set_permissions(&landed, permissions).unwrap();
    assert_eq!(
        doc::doc_category(&vault, &landed.display().to_string())
            .expect("the destination carries the category the move wrote"),
        "tooling"
    );
    let reread = doc::read_doc(&vault, &landed.display().to_string()).unwrap();
    assert_eq!(
        outcome.result.version,
        reread.version(),
        "the carried token is the landed token, computed without a post-commit read"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_batch_failure_before_any_write_is_an_ordinary_rejection() {
    // The write phase's first file fails: nothing was rewritten, both files
    // are byte-identical to their pre-move text, and the failure is a
    // rejection — not a partial, because no write committed.
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("category-batch-first-write");
    let note = doc::create_doc_with(
        &vault,
        "research-note",
        "First Write",
        None,
        Some("projects"),
    )
    .expect("create research note");
    let inbound = write_doc_at(
        &vault,
        "docs/zz-inbound/inbound.md",
        "NASK-fw0001",
        "Inbound",
        Some("[note](../research/projects/first-write.md)"),
    );
    let before_doc = fs::read_to_string(&note.path).unwrap();
    let before_inbound = fs::read_to_string(&inbound).unwrap();
    let notes_dir = inbound.parent().unwrap().to_path_buf();
    let mut permissions = fs::metadata(&notes_dir).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&notes_dir, permissions).unwrap();

    let error = doc::set_doc_category_checked(
        &vault,
        &note.path.display().to_string(),
        &note.version(),
        "tooling",
    )
    .expect_err("the inbound write cannot land in a read-only directory");

    let mut permissions = fs::metadata(&notes_dir).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&notes_dir, permissions).unwrap();

    assert!(
        !matches!(error, DocError::PartialMove(_)),
        "no write committed, so the failure is an ordinary rejection: {error:?}"
    );
    assert_eq!(
        fs::read_to_string(&note.path).unwrap(),
        before_doc,
        "the document did not move"
    );
    assert_eq!(
        fs::read_to_string(&inbound).unwrap(),
        before_inbound,
        "the inbound file is byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_batch_failure_after_one_write_carries_the_observed_progress() {
    // The second file's write fails: the first file is really rewritten on
    // disk, so the failure is a partial whose `written` count is the
    // observed one, with no completed phase (no commit point was reached).
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("category-batch-second-write");
    let note = doc::create_doc_with(
        &vault,
        "research-note",
        "Second Write",
        None,
        Some("projects"),
    )
    .expect("create research note");
    let first = write_doc_at(
        &vault,
        "docs/a-inbound.md",
        "NASK-sw0001",
        "A Inbound",
        Some("[note](research/projects/second-write.md)"),
    );
    let second = write_doc_at(
        &vault,
        "docs/zz-inbound/z-inbound.md",
        "NASK-sw0002",
        "Z Inbound",
        Some("[note](../research/projects/second-write.md)"),
    );
    let before_doc = fs::read_to_string(&note.path).unwrap();
    let before_second = fs::read_to_string(&second).unwrap();
    let notes_dir = second.parent().unwrap().to_path_buf();
    let mut permissions = fs::metadata(&notes_dir).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&notes_dir, permissions).unwrap();

    let error = doc::set_doc_category_checked(
        &vault,
        &note.path.display().to_string(),
        &note.version(),
        "tooling",
    )
    .expect_err("the second inbound write cannot land in a read-only directory");

    let mut permissions = fs::metadata(&notes_dir).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&notes_dir, permissions).unwrap();

    let DocError::PartialMove(partial) = error else {
        panic!("one committed write makes the failure a partial: {error:?}");
    };
    assert_eq!(
        partial.report().inbound,
        doc::InboundProgress {
            written: 1,
            planned: 2
        },
        "the observed write count is carried"
    );
    assert!(
        partial.completed.is_empty(),
        "no phase committed: the move never started"
    );
    assert!(
        partial.committed(),
        "a committed inbound write is an effect"
    );
    let rewritten_first = fs::read_to_string(&first).unwrap();
    assert!(
        !rewritten_first.contains("[[second-write]]")
            && !rewritten_first.contains("research/projects/second-write.md"),
        "the first inbound file really was rewritten: {rewritten_first}"
    );
    assert_eq!(
        fs::read_to_string(&second).unwrap(),
        before_second,
        "the failed file is byte-identical"
    );
    assert_eq!(
        fs::read_to_string(&note.path).unwrap(),
        before_doc,
        "the document did not move"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_category_move_whose_destination_directory_cannot_be_created_reports_the_batch() {
    // The batch committed, then the destination directory could not be
    // created: the inbound rewrite is a real effect and the reported phase
    // list says exactly that.
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("category-landing-dir");
    let note = doc::create_doc_with(
        &vault,
        "research-note",
        "Landing Dir",
        None,
        Some("projects"),
    )
    .expect("create research note");
    let inbound = write_doc_at(
        &vault,
        "docs/zz-inbound/inbound.md",
        "NASK-ld0001",
        "Inbound",
        Some("[note](../research/projects/landing-dir.md)"),
    );
    let research = vault.docs_dir().join("research");
    let mut permissions = fs::metadata(&research).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&research, permissions).unwrap();

    let error = doc::set_doc_category_checked(
        &vault,
        &note.path.display().to_string(),
        &note.version(),
        "tooling",
    )
    .expect_err("the category directory cannot be created under a read-only parent");

    let mut permissions = fs::metadata(&research).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&research, permissions).unwrap();

    let DocError::PartialMove(partial) = error else {
        panic!("a committed batch makes the failure a partial: {error:?}");
    };
    assert_eq!(
        partial.completed,
        vec![doc::MovePhase::InboundRewrites],
        "the batch committed; the move never ran"
    );
    assert_eq!(
        partial.report().inbound,
        doc::InboundProgress {
            written: 1,
            planned: 1
        },
        "the whole batch committed"
    );
    assert!(
        !fs::read_to_string(&inbound)
            .unwrap()
            .contains("research/projects/landing-dir.md"),
        "the inbound rewrite is a real effect"
    );
    assert!(note.path.is_file(), "the document did not move");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_zero_effect_category_failure_is_an_ordinary_rejection() {
    // The typed partial channel states an effect that happened. A failure
    // before any write — no inbound rewrite committed, nothing moved — is
    // an ordinary rejection and must not wear the partial marker.
    let vault = init_vault("category-zero-effect");
    let note = doc::create_doc_with(&vault, "research-note", "Zero Note", None, Some("projects"))
        .expect("create research note");
    let before = fs::read_to_string(&note.path).unwrap();
    // The destination "directory" is a regular file: the landing cannot
    // create it, and nothing was written before that point.
    fs::write(vault.docs_dir().join("research/tooling"), "occupied\n").unwrap();

    let error = doc::set_doc_category(&vault, &note.path.display().to_string(), "tooling")
        .expect_err("the destination directory cannot be created");
    assert!(
        !matches!(error, doc::DocError::PartialMove(_)),
        "a zero-effect failure is an ordinary rejection: {error:?}"
    );
    assert_eq!(
        fs::read_to_string(&note.path).unwrap(),
        before,
        "the source is byte-identical"
    );
    assert!(
        !vault
            .docs_dir()
            .join("research/tooling/zero-note.md")
            .exists(),
        "no destination exists"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_zero_effect_rename_failure_is_an_ordinary_rejection() {
    use std::os::unix::fs::PermissionsExt;

    // The filesystem move cannot land (the destination directory is
    // read-only) and there are no inbound files, so no write committed
    // anywhere: the failure is a rejection, not a partial move.
    let vault = init_vault("rename-zero-effect");
    let target = write_doc_at(
        &vault,
        "docs/zero-target.md",
        "NASK-ze0001",
        "Zero Target",
        None,
    );
    let before = fs::read_to_string(&target).unwrap();
    let token = file_version(&target);
    let landing = vault.docs_dir().join("knowledge");
    fs::create_dir_all(&landing).unwrap();
    let mode = fs::metadata(&landing).unwrap().permissions().mode();
    let mut permissions = fs::metadata(&landing).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&landing, permissions).unwrap();
    let error = doc::doc_rename_checked(
        &vault,
        &target.display().to_string(),
        "zero-target2",
        &token,
    )
    .expect_err("the read-only destination directory refuses the move");
    let mut permissions = fs::metadata(&landing).unwrap().permissions();
    permissions.set_mode(mode);
    fs::set_permissions(&landing, permissions).unwrap();

    assert!(
        !matches!(error, doc::DocError::PartialMove(_)),
        "a zero-effect failure is an ordinary rejection: {error:?}"
    );
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        before,
        "the source is byte-identical"
    );
    assert!(
        !landing.join("zero-target2.md").exists(),
        "no destination exists"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_composed_category_final_write_failure_reports_its_full_phase_row() {
    // The c27 §3.2 row: an inbound rewrite commits, the move lands, and the
    // final category write is refused. The phase list must name both
    // observed commits and no more, the destination must be present
    // without its new category, and the retry token must be the
    // destination's current bytes.
    let vault = init_vault("category-partial-composed");
    let note = doc::create_doc_with(
        &vault,
        "research-note",
        "Composed Note",
        None,
        Some("projects"),
    )
    .expect("create research note");
    write_doc_at(
        &vault,
        "docs/composed-linker.md",
        "NASK-cpl001",
        "Composed Linker",
        Some("[[docs/research/projects/composed-note]]"),
    );
    let destination = vault.docs_dir().join("research/tooling/composed-note.md");
    let error = doc::set_doc_category_checked_with_move_hook_for_test(
        &vault,
        &note.path.display().to_string(),
        &note.version(),
        "tooling",
        &|phase, landed| {
            assert_eq!(phase, doc::MovePhase::Moved, "the hook runs at the move");
            // A writer that bypasses the vault's locks changes the landed
            // bytes between the move and the checked write: the write's
            // version check must refuse, after the move.
            let text = fs::read_to_string(landed).unwrap();
            fs::write(landed, text.replace("Composed Note", "Changed Note")).unwrap();
        },
    )
    .expect_err("the final checked write must refuse the stale destination");

    let doc::DocError::PartialMove(partial) = error else {
        panic!("a post-move write failure must report as a partial move: {error:?}");
    };
    assert_eq!(
        partial.completed,
        vec![doc::MovePhase::InboundRewrites, doc::MovePhase::Moved],
        "the rewrite and the move committed; the refused write did not"
    );
    assert_eq!(
        partial.report().inbound,
        doc::InboundProgress {
            written: 1,
            planned: 1
        },
        "the committed inbound rewrite is carried"
    );
    assert_eq!(partial.from, note.path, "the pre-move path is carried");
    assert_eq!(partial.to, destination, "the destination is carried");
    assert!(!note.path.exists(), "the source is gone");
    assert!(destination.is_file(), "the file is at its destination");
    let landed = fs::read_to_string(&destination).unwrap();
    assert!(
        !landed.contains("category: tooling"),
        "the refused write left no category behind: {landed}"
    );
    assert_eq!(
        partial.version.as_deref(),
        Some(nask_core::edit_batch::version_for(&landed).as_str()),
        "the retry token is the destination's current bytes"
    );
    let linker = fs::read_to_string(vault.docs_dir().join("composed-linker.md")).unwrap();
    assert!(
        linker.contains("[[docs/research/tooling/composed-note]]"),
        "the inbound rewrite committed: {linker}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_category_move_whose_final_write_is_refused_reports_the_partial_move() {
    // The category arm moves the file before it writes the category-updated
    // text. A stale destination at that point is a partial effect: the move
    // landed, the frontmatter write did not, and the retry token is the
    // token the caller must re-read.
    let vault = init_vault("category-partial-write");
    let note = doc::create_doc_with(
        &vault,
        "research-note",
        "Partial Note",
        None,
        Some("projects"),
    )
    .expect("create research note");
    let error = doc::set_doc_category_checked_with_move_hook_for_test(
        &vault,
        &note.path.display().to_string(),
        &note.version(),
        "tooling",
        &|phase, landed| {
            assert_eq!(phase, doc::MovePhase::Moved, "the hook runs at the move");
            // A writer that bypasses the vault's locks changes the landed
            // bytes between the move and the checked write: the write's
            // version check must refuse, after the move. The replacement
            // stays a valid doc, so the retry token is readable.
            let text = fs::read_to_string(landed).unwrap();
            fs::write(landed, text.replace("Partial Note", "Changed Note")).unwrap();
        },
    )
    .expect_err("the final checked write must refuse the stale destination");

    let doc::DocError::PartialMove(partial) = error else {
        panic!("a post-move write failure must report as a partial move: {error:?}");
    };
    assert_eq!(partial.from, note.path);
    assert_eq!(
        partial.to,
        vault.docs_dir().join("research/tooling/partial-note.md"),
        "the destination is carried"
    );
    assert_eq!(
        partial.completed,
        vec![doc::MovePhase::Moved],
        "the move completed; no rewrite ran and the destination write did not"
    );
    assert_eq!(
        partial.report().inbound,
        doc::InboundProgress {
            written: 0,
            planned: 0
        },
        "a move with no inbound files reports an empty batch"
    );
    assert!(
        partial.to.is_file(),
        "the file is at its destination — the partial state is real"
    );
    assert!(
        partial.version.is_some(),
        "the landed destination's token is the retry token"
    );
    let notice = partial.notice();
    assert!(
        notice.contains("completed: moved"),
        "the notice names the completed phases: {notice}"
    );
    assert!(
        !notice.contains("destination_written"),
        "the refused write is not claimed: {notice}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_code_fenced_reference_is_never_rewritten_and_never_blocks_the_move() {
    // A fenced example is content, not a reference: the graph never sees it
    // as an edge, so the file is not in the inbound set, the move lands,
    // and every byte of the fenced file survives.
    let vault = init_vault("rename-code-fence");
    let target = write_doc_at(
        &vault,
        "docs/fenced-target.md",
        "NASK-fnc001",
        "Fenced Target",
        None,
    );
    let fenced = write_doc_at(
        &vault,
        "docs/example-notes.md",
        "NASK-exm001",
        "Example Notes",
        None,
    );
    let text = fs::read_to_string(&fenced).unwrap();
    fs::write(
        &fenced,
        format!("{text}```markdown\n- [[fenced-target]]\n```\n"),
    )
    .unwrap();
    let before = fs::read_to_string(&fenced).unwrap();

    let new_path = doc::doc_rename_checked(
        &vault,
        &target.display().to_string(),
        "fenced-target2",
        &file_version(&target),
    )
    .expect("a fenced reference must not block the move");

    assert!(new_path.is_file(), "the move landed");
    assert_eq!(
        fs::read_to_string(&fenced).unwrap(),
        before,
        "a fenced example is never rewritten"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_vanished_inbound_file_aborts_the_move_before_any_write() {
    // The plan is built from one graph scan and read file by file. A file
    // a concurrent move relocated between the two is neither rewritable
    // nor repairable: dropping it lands the move with a stale link behind
    // it and two operations reporting success.
    let vault = init_vault("rename-vanished-inbound");
    let target = write_doc_at(
        &vault,
        "docs/vanish-target.md",
        "NASK-van001",
        "Vanish Target",
        None,
    );
    let stayed = write_doc_at(
        &vault,
        "docs/stayed-linker.md",
        "NASK-sty001",
        "Stayed Linker",
        Some("[[vanish-target]]"),
    );
    let vanished = write_doc_at(
        &vault,
        "docs/vanished-linker.md",
        "NASK-vnl001",
        "Vanished Linker",
        Some("[[vanish-target]]"),
    );
    let stayed_before = fs::read_to_string(&stayed).unwrap();
    let destination = vault.docs_dir().join("vanish-target2.md");

    let error = doc::doc_rename_checked_with_hook_for_test(
        &vault,
        &target.display().to_string(),
        "vanish-target2",
        &file_version(&target),
        &|| {
            fs::remove_file(&vanished).expect("the fixture removes the inbound file mid-plan");
        },
    )
    .expect_err("a vanished inbound file must abort the move");

    assert!(
        matches!(
            &error,
            DocError::InboundIncomplete { path, .. } if path == "docs/vanished-linker.md"
        ),
        "the abort names the vanished file, got: {error:?}"
    );
    assert!(target.is_file(), "the document stays at its original path");
    assert!(!destination.exists(), "no destination is written");
    assert_eq!(
        fs::read_to_string(&stayed).unwrap(),
        stayed_before,
        "no inbound file is written on abort"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_inbound_file_with_no_matching_reference_aborts_the_move() {
    // The complement: the file is still there but no longer carries the
    // reference the graph saw. Writing the move would leave the link stale
    // and claim success, so the plan refuses to be completed.
    let vault = init_vault("rename-unmatched-inbound");
    let target = write_doc_at(
        &vault,
        "docs/unmatched-target.md",
        "NASK-unm001",
        "Unmatched Target",
        None,
    );
    let stayed = write_doc_at(
        &vault,
        "docs/stayed-linker.md",
        "NASK-sty002",
        "Stayed Linker",
        Some("[[unmatched-target]]"),
    );
    let drifted = write_doc_at(
        &vault,
        "docs/drifted-linker.md",
        "NASK-dft001",
        "Drifted Linker",
        Some("[[unmatched-target]]"),
    );
    let stayed_before = fs::read_to_string(&stayed).unwrap();
    let destination = vault.docs_dir().join("unmatched-target2.md");

    let error = doc::doc_rename_checked_with_hook_for_test(
        &vault,
        &target.display().to_string(),
        "unmatched-target2",
        &file_version(&target),
        &|| {
            let text = fs::read_to_string(&drifted).unwrap();
            fs::write(
                &drifted,
                text.replace("[[unmatched-target]]", "[[somewhere-else]]"),
            )
            .unwrap();
        },
    )
    .expect_err("an inbound file with no matching reference must abort the move");

    assert!(
        matches!(
            &error,
            DocError::InboundIncomplete { path, .. } if path == "docs/drifted-linker.md"
        ),
        "the abort names the file it could not match, got: {error:?}"
    );
    assert!(target.is_file(), "the document stays at its original path");
    assert!(!destination.exists(), "no destination is written");
    assert_eq!(
        fs::read_to_string(&stayed).unwrap(),
        stayed_before,
        "no inbound file is written on abort"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rename_rewrites_the_moved_documents_own_self_link() {
    // A document that links to itself is the one inbound file a rename
    // cannot leave alone: the move changes the address its own reference
    // spells, so the body travels with the rewritten link. The report is
    // a truthfulness surface too — it may not claim the rename left
    // nothing to resolve while the tool's own lint flags the dangling
    // reference.
    let vault = init_vault("rename-self-link");
    let doc = write_doc_at(
        &vault,
        "docs/selfy-doc.md",
        "NASK-self01",
        "Selfy Doc",
        Some("[[selfy-doc]]"),
    );

    let new_path = doc::doc_rename_checked(
        &vault,
        &doc.display().to_string(),
        "selfy-doc2",
        &file_version(&doc),
    )
    .expect("rename must succeed");

    let moved = fs::read_to_string(&new_path).unwrap();
    assert!(
        moved.contains("- [[selfy-doc2]]"),
        "the moved body must carry the rewritten self-link: {moved}"
    );
    assert!(
        !moved.contains("[[selfy-doc]]"),
        "the stale self-link must be gone: {moved}"
    );

    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling_links("docs/selfy-doc2.md").is_empty(),
        "the moved document's own reference must resolve: {:?}",
        graph.dangling_links("docs/selfy-doc2.md")
    );
    assert!(
        link_findings(&lint_doc(&vault, &new_path)).is_empty(),
        "the moved document must lint clean: {:?}",
        lint_doc(&vault, &new_path)
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rename_emits_the_moved_documents_own_links_from_its_destination() {
    // A relative markdown self-link is written against the directory the
    // file reads from, but the rewritten body is written to the
    // DESTINATION: the emitted destination must be computed from where the
    // body will live. Emitting against the source directory leaves the
    // link pointing at a file the move has just vacated.
    let vault = init_vault("rename-self-emit-source");
    let doc = write_doc_at(
        &vault,
        "docs/a/nested-selfy.md",
        "NASK-nest01",
        "Nested Selfy",
        Some("[Self](./nested-selfy.md)"),
    );

    let new_path = doc::doc_rename_checked(
        &vault,
        &doc.display().to_string(),
        "nested-selfy2",
        &file_version(&doc),
    )
    .expect("rename must succeed");
    assert_eq!(
        new_path,
        vault.docs_dir().join("knowledge/nested-selfy2.md")
    );

    let moved = fs::read_to_string(&new_path).unwrap();
    assert!(
        moved.contains("- [Self](./nested-selfy2.md)"),
        "the self-link is emitted from the destination directory: {moved}"
    );

    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.md_link_names_path(
            "./nested-selfy2.md",
            "docs/knowledge/nested-selfy2.md",
            "docs/knowledge/nested-selfy2.md"
        ),
        "the emitted destination names the moved document from its new directory"
    );
    assert!(
        graph
            .dangling_links("docs/knowledge/nested-selfy2.md")
            .is_empty(),
        "no reference in the moved body dangles: {:?}",
        graph.dangling_links("docs/knowledge/nested-selfy2.md")
    );
    assert!(
        link_findings(&lint_doc(&vault, &new_path)).is_empty(),
        "the moved document must lint clean: {:?}",
        lint_doc(&vault, &new_path)
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_move_rewrites_inbound_links_to_the_moved_files_destination() {
    // The category move relocates the file and updates its frontmatter, so
    // it must rewrite inbound links too — otherwise the stored vault-root
    // path goes stale, and the link is broken in editors while the graph's
    // tolerant resolution hides it.
    let vault = init_vault("category-inbound-rewrite");
    write_research_note_at(
        &vault,
        "docs/research/tooling/drift-note.md",
        "NASK-drift1",
        "Drift Note",
        "tooling",
        None,
    );
    let inbound = write_doc_at(
        &vault,
        "docs/adr/ADR-0002-path-drift-adr.md",
        "NASK-adr003",
        "Path Drift ADR",
        Some("[Drift Note](docs/research/tooling/drift-note.md)"),
    );
    // Precondition: the vault-root form is the legacy warning class.
    assert!(
        link_findings(&lint_doc(&vault, &inbound))
            .iter()
            .any(|finding| finding.rule == "RELTARGET"),
        "the fixture must start from the legacy vault-root form"
    );

    let change = doc::set_doc_category(&vault, "drift-note", "projects").expect("move");
    assert_eq!(
        change.to,
        vault.docs_dir().join("research/projects/drift-note.md")
    );

    let text = fs::read_to_string(&inbound).unwrap();
    assert!(
        text.contains("- [Drift Note](../research/projects/drift-note.md)"),
        "the category move must rewrite the inbound link to the moved \
         file's own relative destination: {text}"
    );

    // The moved doc and its inbound file both lint clean afterwards.
    assert!(
        link_findings(&lint_doc(&vault, &change.to)).is_empty(),
        "the moved doc must lint clean: {:?}",
        lint_doc(&vault, &change.to)
    );
    assert!(
        link_findings(&lint_doc(&vault, &inbound)).is_empty(),
        "the inbound file must lint clean: {:?}",
        lint_doc(&vault, &inbound)
    );
    // The rewritten link resolves to the moved doc.
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph
            .backlinks("docs/research/projects/drift-note.md")
            .contains(&"docs/adr/ADR-0002-path-drift-adr.md".to_string()),
        "the rewritten inbound link must resolve to the moved doc"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_move_rewrites_an_inbound_link_whose_label_carries_a_masked_bracket() {
    // Same masked-`]` label shape through the category-move seam.
    let vault = init_vault("category-masked-label-bracket");
    write_research_note_at(
        &vault,
        "docs/research/tooling/drift-note.md",
        "NASK-drift1",
        "Drift Note",
        "tooling",
        None,
    );
    let inbound = write_doc_at(
        &vault,
        "docs/notes/inbound.md",
        "NASK-inb003",
        "Inbound",
        Some("[`a]b`](../research/tooling/drift-note.md)"),
    );

    let change = doc::set_doc_category(&vault, "drift-note", "projects").expect("move");
    assert_eq!(
        change.to,
        vault.docs_dir().join("research/projects/drift-note.md")
    );

    let text = fs::read_to_string(&inbound).unwrap();
    assert!(
        text.contains("- [`a]b`](../research/projects/drift-note.md)"),
        "the code-span label's masked `]` must not derail the rewrite: {text}"
    );
    // The rewritten link resolves to the moved doc, and the tool's own
    // lint accepts what the move wrote.
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph
            .backlinks("docs/research/projects/drift-note.md")
            .contains(&"docs/notes/inbound.md".to_string()),
        "the rewritten inbound link must resolve to the moved doc"
    );
    assert!(
        link_findings(&lint_doc(&vault, &inbound)).is_empty(),
        "the inbound file must lint clean: {:?}",
        lint_doc(&vault, &inbound)
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A vault whose content trees are configured away from the defaults
/// (`paths: {docs: notes, issues: board}`) — the layout the move seams
/// must classify and rewrite inbound links under.
fn init_custom_layout_vault(name: &str) -> Vault {
    let dir = temp_dir(name);
    let _seeded = Vault::init(&dir, "NASK").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    Vault::discover(&dir).unwrap()
}

#[test]
fn rename_rewrites_inbound_links_under_a_custom_layout() {
    // The inbound set and the per-file rewrite are classified against the
    // CONFIGURED content roots, exactly as the lint classifies them. Under
    // `paths: {docs: notes, issues: board}` a markdown inbound link must
    // still count: otherwise the rename rewrites nothing, reports success,
    // and leaves every inbound link stale and the vault lint-dirty.
    let vault = init_custom_layout_vault("rename-inbound-custom-layout");
    let target = write_doc_at(
        &vault,
        "notes/target-doc.md",
        "NASK-tgt001",
        "Target Doc",
        None,
    );
    // Inbound A: the canonical source-relative form.
    let inbound_a = write_doc_at(
        &vault,
        "notes/inbound-a.md",
        "NASK-inb001",
        "Inbound A",
        Some("[Target](./target-doc.md)"),
    );
    // Inbound B: the vault-root form, spelled under the configured root.
    let inbound_b = write_doc_at(
        &vault,
        "notes/inbound-b.md",
        "NASK-inb002",
        "Inbound B",
        Some("[Target](notes/target-doc.md)"),
    );

    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph.inbound_files("notes/target-doc.md"),
        vec![
            "notes/inbound-a.md".to_string(),
            "notes/inbound-b.md".to_string()
        ],
        "both inbound forms must count under the configured docs root"
    );

    let pre_text = fs::read_to_string(&target).unwrap();
    let new_path = doc::doc_rename_checked(
        &vault,
        &target.display().to_string(),
        "target-renamed",
        &file_version(&target),
    )
    .expect("rename must succeed");
    assert_eq!(
        new_path,
        vault.docs_dir().join("knowledge/target-renamed.md")
    );

    // The post-rename report must re-parse the renamed doc under the
    // configured layout: resolving the vault-relative key against the docs
    // root a second time (`notes/notes/...`) would report `reparse:
    // failed` for a healthy doc.
    let report = nask_core::graph::rename_report(
        &vault,
        &target,
        &new_path,
        nask_core::graph::RenameCoverage::rewritten_only(&[
            "notes/inbound-a.md".to_string(),
            "notes/inbound-b.md".to_string(),
        ]),
        &pre_text,
    );
    assert!(
        report.reparse_ok,
        "the renamed doc must re-parse under a custom layout: {report:?}"
    );
    assert!(
        report.all_resolved,
        "every rewritten inbound link must resolve: {report:?}"
    );

    for path in [&inbound_a, &inbound_b] {
        let text = fs::read_to_string(path).unwrap();
        assert!(
            text.contains("- [Target](./knowledge/target-renamed.md)"),
            "every inbound file must be rewritten to its own relative \
             destination: {text}"
        );
    }

    // Both rewritten links resolve, and the tool's own lint accepts what
    // the rename wrote.
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    let backlinks = graph.backlinks("notes/knowledge/target-renamed.md");
    for source in ["notes/inbound-a.md", "notes/inbound-b.md"] {
        assert!(
            backlinks.contains(&source.to_string()),
            "the rewritten link from {source} must resolve: {backlinks:?}"
        );
    }
    for path in [&inbound_a, &inbound_b] {
        let findings = lint_doc(&vault, path);
        assert!(
            link_findings(&findings).is_empty(),
            "a custom-layout rename must leave every inbound file lint-clean: {findings:?}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rename_resolves_a_vault_relative_spelling_under_a_custom_layout() {
    // The read surface resolves a doc's vault-relative spelling under a
    // custom docs root; `doc rename` — the argument-resolution entry
    // point — must resolve the same spelling instead of joining the
    // docs root a second time (`notes/notes/target-doc.md`).
    let vault = init_custom_layout_vault("rename-vault-relative-arg");
    let target = write_doc_at(
        &vault,
        "notes/target-doc.md",
        "NASK-tgt002",
        "Target Doc",
        None,
    );

    let read = doc::read_doc(&vault, "notes/target-doc.md")
        .expect("the vault-relative spelling must resolve on the read surface");
    assert_eq!(read.path, target);

    let new_path = doc::doc_rename_checked(
        &vault,
        "notes/target-doc.md",
        "target-renamed",
        &file_version(&target),
    )
    .expect("doc rename must resolve the vault-relative spelling under a custom layout");
    assert_eq!(
        new_path,
        vault.docs_dir().join("knowledge/target-renamed.md")
    );
    assert!(
        vault
            .docs_dir()
            .join("knowledge/target-renamed.md")
            .is_file(),
        "the rename must move the doc to the new stem"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_move_rewrites_inbound_links_under_a_custom_layout() {
    // The category move shares the rewrite cycle, so it must classify the
    // inbound set under the configured content roots too: otherwise the
    // moved file keeps a stale inbound link and the vault goes lint-dirty.
    let vault = init_custom_layout_vault("category-inbound-custom-layout");
    write_research_note_at(
        &vault,
        "notes/research/tooling/drift-note.md",
        "NASK-drift1",
        "Drift Note",
        "tooling",
        None,
    );
    let inbound = write_doc_at(
        &vault,
        "notes/adr/ADR-0002-path-drift-adr.md",
        "NASK-adr003",
        "Path Drift ADR",
        Some("[Drift Note](notes/research/tooling/drift-note.md)"),
    );

    let change = doc::set_doc_category(&vault, "drift-note", "projects").expect("move");
    assert_eq!(
        change.to,
        vault.docs_dir().join("research/projects/drift-note.md")
    );

    let text = fs::read_to_string(&inbound).unwrap();
    assert!(
        text.contains("- [Drift Note](../research/projects/drift-note.md)"),
        "a custom-layout category move must rewrite the inbound link: {text}"
    );
    assert!(
        link_findings(&lint_doc(&vault, &inbound)).is_empty(),
        "the inbound file must lint clean: {:?}",
        lint_doc(&vault, &inbound)
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph
            .backlinks("notes/research/projects/drift-note.md")
            .contains(&"notes/adr/ADR-0002-path-drift-adr.md".to_string()),
        "the rewritten inbound link must resolve to the moved doc"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn rename_preserves_an_unmanaged_inbound_files_bytes() {
    // A plain-Markdown file (no nask frontmatter — the vault's
    // `unimported` state) is not nask's to manage: the inbound rewrite
    // must repoint its link WITHOUT injecting managed frontmatter or a
    // managed History block. Only the URI bytes may change.
    let vault = init_vault("rename-unmanaged-inbound");
    let target =
        doc::create_doc(&vault, "doc", "Target Doc", Some("# Target Doc\n\nbody\n")).unwrap();
    let plain = vault.docs_dir().join("plain/notes.md");
    fs::create_dir_all(plain.parent().unwrap()).unwrap();
    fs::write(
        &plain,
        "# Plain notes\n\n[Target](docs/target-doc.md)\n\n- keep me\n",
    )
    .unwrap();
    let before = fs::read_to_string(&plain).unwrap();

    doc::doc_rename_checked(
        &vault,
        &target.path.display().to_string(),
        "target-renamed",
        &file_version(&target.path),
    )
    .expect("rename must succeed");

    let after = fs::read_to_string(&plain).unwrap();
    assert_eq!(
        after,
        before.replace("docs/target-doc.md", "../knowledge/target-renamed.md"),
        "the unmanaged file must be byte-identical apart from the rewritten URI"
    );
    assert!(
        !after.contains("updated:"),
        "no managed frontmatter may be injected: {after}"
    );
    assert!(
        !after.contains("<details>"),
        "no managed History block may be injected: {after}"
    );

    // A foreign file that DOES carry its own frontmatter (another tool's
    // metadata, no nask fields) is equally unmanaged: the frontmatter
    // block must survive byte-for-byte and only the URI may change.
    let foreign = vault.docs_dir().join("plain/foreign.md");
    fs::write(
        &foreign,
        "---\ntitle: Foreign tool metadata\n---\n\n# Foreign\n\n[Target](../knowledge/target-renamed.md)\n",
    )
    .unwrap();
    doc::doc_rename_checked(
        &vault,
        &vault
            .docs_dir()
            .join("knowledge/target-renamed.md")
            .display()
            .to_string(),
        "target-renamed-again",
        &file_version(&vault.docs_dir().join("knowledge/target-renamed.md")),
    )
    .expect("second rename must succeed");
    assert_eq!(
        fs::read_to_string(&foreign).unwrap(),
        "---\ntitle: Foreign tool metadata\n---\n\n# Foreign\n\n[Target](../knowledge/target-renamed-again.md)\n",
        "a foreign frontmatter block must survive byte-for-byte"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A registered file is a graph node, so it can be the source of an
/// inbound rewrite for the first time in this band. The rewrite must touch
/// exactly the URI bytes: no managed frontmatter, no History block, and a
/// stale frontmatter block survives verbatim — the file is the user's.
#[test]
fn a_rename_rewrites_only_the_uri_in_a_registered_inbound_file() {
    let vault = init_vault("rename-registered-inbound");
    let target =
        doc::create_doc(&vault, "doc", "Target Doc", Some("# Target Doc\n\nbody\n")).unwrap();
    let readme = vault.root.join("README.md");
    fs::write(
        &readme,
        "---\ntitle: Repository front door\nmaintainer: someone\n---\n\n\
         # Front door\n\nSee [the doc](./docs/target-doc.md) and [web](https://example.com).\n\n\
         - keep me\n",
    )
    .unwrap();
    register_raw_keys(&vault, &["README.md"]);
    let before = fs::read_to_string(&readme).unwrap();

    doc::doc_rename_checked(
        &vault,
        &target.path.display().to_string(),
        "target-renamed",
        &file_version(&target.path),
    )
    .expect("rename must succeed");

    let after = fs::read_to_string(&readme).unwrap();
    assert_eq!(
        after,
        before.replace("./docs/target-doc.md", "./docs/knowledge/target-renamed.md"),
        "only the URI bytes of the registered file may change"
    );
    assert!(
        after.starts_with("---\ntitle: Repository front door\nmaintainer: someone\n---\n"),
        "the frontmatter block survives byte-for-byte: {after}"
    );
    assert!(
        !after.contains("updated:") && !after.contains("<details>"),
        "no managed frontmatter or History block may be injected: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// An ambiguous wikilink binds nothing, so a rename of either candidate
/// never rewrites it: the guess the graph used to make is not committed to
/// disk.
#[test]
fn a_rename_does_not_rewrite_an_ambiguous_wikilink() {
    let vault = init_vault("rename-ambiguous-wikilink");
    let guides = vault.docs_dir().join("guides/README.md");
    fs::create_dir_all(guides.parent().unwrap()).unwrap();
    fs::write(
        &guides,
        "---\nid: NASK-guide01\ntype: doc\ntitle: Guides readme\n---\n\n# Guides readme\n",
    )
    .unwrap();
    // The registered file sorts AFTER the docs-tree one, so a first-match
    // stem bind would pick the docs file and rewrite on its rename.
    let registered = vault.root.join("zzz/README.md");
    fs::create_dir_all(registered.parent().unwrap()).unwrap();
    fs::write(&registered, "# Registered readme\n").unwrap();
    register_raw_keys(&vault, &["zzz/README.md"]);
    let linker = vault.docs_dir().join("b.md");
    fs::write(
        &linker,
        "---\nid: NASK-b00001\ntype: doc\ntitle: B\n---\n\n# B\n\nSee [[README]].\n",
    )
    .unwrap();
    let before = fs::read_to_string(&linker).unwrap();

    doc::doc_rename_checked(
        &vault,
        &guides.display().to_string(),
        "guides-home",
        &file_version(&guides),
    )
    .expect("rename must succeed");

    assert_eq!(
        fs::read_to_string(&linker).unwrap(),
        before,
        "an ambiguous wikilink must never be rewritten"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn unmanaged_inbound_rewrite_aborts_on_a_stale_token() {
    // The byte-preserving raw writer takes the same all-or-nothing
    // contract as the doc writer: a stale token on an unmanaged inbound
    // file writes nothing.
    let vault = init_vault("unmanaged-inbound-stale");
    let plain = vault.docs_dir().join("plain/notes.md");
    fs::create_dir_all(plain.parent().unwrap()).unwrap();
    fs::write(&plain, "# Plain notes\n\n[Target](docs/target-doc.md)\n").unwrap();
    let before = fs::read_to_string(&plain).unwrap();

    let rewrites = vec![(
        doc::InboundRewrite::PlainMarkdown(plain.clone()),
        "sha256:stale-token".to_string(),
        "# Plain notes\n\n[Target](../target-renamed.md)\n".to_string(),
        "docs/plain/notes.md".to_string(),
    )];
    let err = doc::apply_inbound_rewrites_for_test(&vault, &rewrites)
        .expect_err("a stale unmanaged inbound token must block the batch");
    assert!(
        matches!(err, DocError::Precondition(_)),
        "expected the precondition class, got: {err:?}"
    );
    assert_eq!(
        fs::read_to_string(&plain).unwrap(),
        before,
        "an unmanaged inbound file must not be written when the batch aborts"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn inbound_rewrite_batch_writes_nothing_when_an_inbound_token_is_stale() {
    // The rewrite batch must be all-or-nothing: committing per file would
    // leave the FIRST inbound file rewritten when the SECOND file's token
    // is stale — the caller is told the move was blocked while one inbound
    // link is already repointed at a path that does not exist.
    let vault = init_vault("inbound-abort-atomic");
    let first = doc::create_doc(&vault, "doc", "Inbound A", Some("# Inbound A\n\nbody\n")).unwrap();
    let second =
        doc::create_doc(&vault, "doc", "Inbound B", Some("# Inbound B\n\nbody\n")).unwrap();
    let first_before = fs::read_to_string(&first.path).unwrap();
    let second_before = fs::read_to_string(&second.path).unwrap();

    let plan = vec![
        (
            doc::InboundRewrite::Doc(first.path.clone()),
            file_version(&first.path),
            "# Inbound A\n\nrewritten\n".to_string(),
            graph_path(&vault, &first.path),
        ),
        (
            doc::InboundRewrite::Doc(second.path.clone()),
            file_version(&second.path),
            "# Inbound B\n\nrewritten\n".to_string(),
            graph_path(&vault, &second.path),
        ),
    ];
    // An external mutation of the SECOND file invalidates its captured
    // token between the snapshot and the commit.
    fs::write(&second.path, second_before.replace("body", "external edit")).unwrap();

    let err = doc::apply_inbound_rewrites_for_test(&vault, &plan)
        .expect_err("a stale inbound token must block the batch");
    assert!(
        matches!(err, DocError::Precondition(_)),
        "expected the precondition class, got: {err:?}"
    );
    assert_eq!(
        fs::read_to_string(&first.path).unwrap(),
        first_before,
        "no inbound file may be written when the batch aborts"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn category_move_aborts_on_a_stale_inbound_token_and_writes_nothing() {
    // The category move runs the same all-or-nothing rewrite cycle as the
    // rename: a stale inbound token blocks the move with NO inbound file
    // written and the doc left where it was.
    let vault = init_vault("category-inbound-abort");
    let note = write_research_note_at(
        &vault,
        "docs/research/tooling/drift-note.md",
        "NASK-drift1",
        "Drift Note",
        "tooling",
        None,
    );
    let inbound_a = write_doc_at(
        &vault,
        "docs/notes/a.md",
        "NASK-ina001",
        "Inbound A",
        Some("[Drift Note](docs/research/tooling/drift-note.md)"),
    );
    let inbound_b = write_doc_at(
        &vault,
        "docs/notes/b.md",
        "NASK-inb001",
        "Inbound B",
        Some("[Drift Note](docs/research/tooling/drift-note.md)"),
    );
    let a_before = fs::read_to_string(&inbound_a).unwrap();

    // The plan the move builds, captured before an external mutation of
    // the second inbound file invalidates its token.
    let plan = doc::move_plan_for_test(
        &vault,
        "docs/research/tooling/drift-note.md",
        "docs/research/projects/drift-note.md",
    )
    .expect("plan must build");
    assert_eq!(plan.rewrites.len(), 2, "both inbound files must be planned");
    let b_before = fs::read_to_string(&inbound_b).unwrap();
    fs::write(&inbound_b, b_before.replace("Drift Note", "edited")).unwrap();

    let err = doc::set_doc_category_checked_with_plan_for_test(
        &vault,
        "drift-note",
        &file_version(&note),
        "projects",
        plan,
    )
    .expect_err("a stale inbound token must block the move");
    assert!(
        matches!(err, DocError::Precondition(_)),
        "expected the precondition class, got: {err:?}"
    );

    // No inbound file was written — the first one included.
    assert_eq!(
        fs::read_to_string(&inbound_a).unwrap(),
        a_before,
        "no inbound file may be written when the move aborts"
    );
    // The doc never moved and its category is unchanged.
    assert!(note.is_file(), "the doc must stay at its original path");
    assert!(
        !vault
            .docs_dir()
            .join("research/projects/drift-note.md")
            .exists(),
        "the destination must not exist on abort"
    );
    assert_eq!(doc::doc_category(&vault, "drift-note").unwrap(), "tooling");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// doc import overwrite path caller version + graph-aware doc_rename seam.
//
// Contract:
// - doc_import requires a caller-supplied --version ONLY when the
//   overwrite path rewrites an existing nask doc (frontmatter drift
//   detected). The fresh-conversion path (foreign md → nask doc) needs
//   no caller version because the freshly generated artifact IS the
//   version. No force-style bypass exists for new creation.
// - doc_rename requires a caller-supplied --version (same read-then-edit
//   loop), resolves all inbound wikilinks/markdown_links atomically,
//   rewrites them in a single per-file versioned batch, and verifies
//   every rewritten link still resolves. Duplicate-stem docs bind the
//   rename to the exact path the caller named.
//
// Cases covered:
// - import overwrite rejects missing version.
// - import overwrite rejects stale version before write.
// - import overwrite with fresh version succeeds + advances version.
// - import fresh-conversion path needs no caller version.
// - doc_rename rejects missing version.
// - doc_rename rejects stale version before write.
// - doc_rename succeeds, rewrites every inbound link atomically,
//   verifies every rewritten link resolves.
// - doc_rename binds to exact path under duplicate stems.
// - doc_rename with no inbound links succeeds and returns the new path.

/// Trash destroys the register-carried identity and nothing inside nask can
/// bring it back, so `delete` and `restore` refuse a register entry by
/// name, before the version gate and before any trash scan. The file is
/// left byte-identical.
#[test]
fn registered_target_refuses_delete_and_restore_naming_the_register() {
    let vault = init_vault("registered-delete-restore");
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    // Every spelling names the same register entry: the bare stem, the
    // `.md` name and the explicit path. An absent version token must not
    // mask the refusal — the operation is inadmissible, not stale.
    for spelling in ["README", "README.md", "./README.md"] {
        let error = doc::delete_doc_checked(&vault, spelling, "").unwrap_err();
        assert!(
            error.to_string().contains("registered file"),
            "delete {spelling:?} names the register: {error}"
        );
        let error = doc::delete_doc(&vault, spelling).unwrap_err();
        assert!(
            error.to_string().contains("registered file"),
            "the tokenless seam names the register for {spelling:?}: {error}"
        );
        let error = doc::restore_doc(&vault, spelling).unwrap_err();
        assert!(
            error.to_string().contains("registered file"),
            "restore {spelling:?} names the register: {error}"
        );
    }
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "delete and restore left the file byte-identical"
    );
    assert!(path.is_file(), "the file is still in place");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "restore left the file byte-identical"
    );
}

/// `doc import` on a register key reports `already managed` instead of the
/// "not an importable markdown file under docs/" miss: the file is already
/// managed by the hand-written entry. Nothing is written and the bytes are
/// unchanged.
#[test]
fn importing_a_register_key_reports_already_managed() {
    let vault = init_vault("registered-import");
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    // The raw input names the register before the import path resolution
    // can retarget it under `docs/`.
    assert!(nask_core::target::registered_reference(&vault, "README.md"));

    let schema = doc::load_schema(&vault).unwrap();
    let outcome =
        doc::import_doc_opts_with_schema(&vault, &path, doc::ImportOptions::default(), &schema)
            .unwrap();
    assert_eq!(
        outcome,
        doc::ImportOutcome::AlreadyManaged,
        "the core seam reports the register entry, not a docs-tree miss"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the import leaves the file byte-identical"
    );
}

/// One shared stem is one loud ambiguity, and the path spellings are the
/// escapes. A docs-tree `README.md` beside a registered root `README.md`
/// makes the bare name — with or without its suffix — ambiguous, while
/// `docs/README.md` names the docs document (delete removes it, restore
/// brings it back) and `./README.md` names the register entry (delete
/// refuses it). The registered file is byte-identical throughout.
#[test]
fn a_shared_register_stem_is_ambiguous_and_the_paths_are_the_escapes() {
    let vault = init_vault("register-shared-stem");
    fs::write(vault.root.join("README.md"), "# Root readme\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    // A docs-tree document whose stem is the register key's stem.
    let created = doc::create_doc(&vault, "doc", "Nested readme", None).unwrap();
    let nested = vault.docs_dir().join("README.md");
    fs::rename(&created.path, &nested).unwrap();

    for spelling in ["README", "README.md"] {
        let error = doc::read_doc(&vault, spelling).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("ambiguous"),
            "`{spelling}` is one loud ambiguity: {message}"
        );
        assert!(message.contains("README.md"), "{message}");
    }

    // The delete and restore belts answer the same pair with the resolver's
    // own ambiguity: the candidate list and the two paths that address each
    // file are the escape, so a register clause here would hide both.
    for spelling in ["README", "README.md"] {
        for error in [
            doc::delete_doc(&vault, spelling).unwrap_err(),
            doc::delete_doc_checked(&vault, spelling, "sha256:stale").unwrap_err(),
            doc::restore_doc(&vault, spelling).unwrap_err(),
        ] {
            let message = error.to_string();
            assert!(
                matches!(error, DocError::Resolve(_)),
                "`{spelling}` surfaces the resolution error: {message}"
            );
            assert!(
                message.contains("ambiguous"),
                "`{spelling}` keeps the ambiguity loud: {message}"
            );
            assert!(
                !message.contains("registered file"),
                "the register clause does not replace the candidates: {message}"
            );
            assert!(message.contains("README.md"), "{message}");
        }
    }

    // The issue belts ask their own family's resolver, so a doc-only pair is
    // a family miss there, not an ambiguity: the suffixed spelling still
    // names the register entry the issue surface refuses.
    let error = nask_core::issue::delete_issue(&vault, "README.md").unwrap_err();
    assert!(
        error.to_string().contains("registered file"),
        "the issue surface refuses the register spelling: {error}"
    );

    // The docs document is named by its path: delete removes it from the
    // docs tree and restore brings it back.
    let destination = doc::delete_doc(&vault, "docs/README.md").unwrap();
    assert!(
        destination.starts_with(vault.docs_dir().join(".trash")),
        "the docs-tree document is the one deleted: {}",
        destination.display()
    );
    assert!(!nested.exists(), "the docs-tree file moved to the trash");
    assert!(
        vault.root.join("README.md").is_file(),
        "the registered file is untouched"
    );
    let restored = doc::restore_doc(&vault, "README.md").unwrap();
    assert_eq!(restored, nested, "the docs-tree file comes back");

    // The register entry is named by its path, and the delete refuses it.
    let error = doc::delete_doc(&vault, "./README.md").unwrap_err();
    assert!(
        error.to_string().contains("registered file"),
        "the root path names the register: {error}"
    );
    assert!(vault.root.join("README.md").is_file());
    fs::remove_dir_all(&vault.root).ok();
}

/// The register fallback replaces only a genuine miss. When the trash holds
/// two documents whose shared stem the reference names, the ambiguity and
/// its candidates stay visible: the register clause must not answer a
/// restore the doc side never resolved to one file.
#[test]
fn a_register_key_miss_does_not_mask_a_trash_ambiguity() {
    let vault = init_vault("register-ambiguity");
    fs::write(vault.root.join("README.md"), "# Root readme\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    // Two documents share the stem `README` in different directories, so
    // deleting both lands two trashed files whose base stem is `README`.
    for directory in ["a", "b"] {
        let created =
            doc::create_doc(&vault, "doc", &format!("Nested readme {directory}"), None).unwrap();
        fs::create_dir_all(vault.docs_dir().join(directory)).unwrap();
        fs::rename(
            &created.path,
            vault.docs_dir().join(directory).join("README.md"),
        )
        .unwrap();
    }
    doc::delete_doc(&vault, "docs/a/README.md").unwrap();
    doc::delete_doc(&vault, "docs/b/README.md").unwrap();

    let error = doc::restore_doc(&vault, "README.md").unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("is ambiguous"),
        "the trash ambiguity is reported: {message}"
    );
    assert!(
        !message.contains("registered file"),
        "the register clause does not replace the candidates: {message}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The delete belt decides membership on the target the delete acts on —
/// the doc family — not on the wider kind-agnostic resolution. A register
/// key whose stem is a live issue id is refused as a register entry: a
/// wider family answers the issue, lets the delete through, and the
/// doc-side resolution would then trash the registered file.
#[test]
fn a_register_key_whose_stem_is_a_live_issue_id_still_refuses_delete() {
    let vault = init_vault("register-issue-collision");
    let issue = nask_core::issue::create_issue(&vault, "Collision", None).unwrap();
    let key = format!("{}.md", issue.id);
    let path = vault.root.join(&key);
    let before = "# Managed readme\n";
    fs::write(&path, before).unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  {key}: raw\n"),
    )
    .unwrap();

    let error = doc::delete_doc(&vault, &key).unwrap_err();
    assert!(
        error.to_string().contains("registered file"),
        "the bare key names the register: {error}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "delete left the file byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The relocation gates ride the widening: the merge that makes a registered
// file reachable as a doc also refuses every operation whose shipped
// destination would move it into the docs tree.
// ---------------------------------------------------------------------------

/// A rename of a registered target now moves within the register,
/// rewrites the entry and repairs the inbound links. Empty and stale
/// tokens still refuse before any write.
#[test]
fn a_registered_target_renames_within_the_register_and_rewrites_the_entry() {
    let vault = init_vault("registered-rename");
    write_doc_at(
        &vault,
        "docs/knowledge/linker.md",
        "NASK-rmk001",
        "Linker",
        Some("[Readme](../../README.md)"),
    );
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();
    register_raw_keys(&vault, &["README.md"]);

    let current = doc::read_doc(&vault, "README.md").unwrap();
    let version = current.version();
    let config_before = config_text(&vault);
    for (token, required) in [("", true), ("sha256:stale", false)] {
        let error =
            doc::doc_rename_checked(&vault, "README.md", "contributing", token).unwrap_err();
        assert!(
            matches!(
                error,
                DocError::Precondition(
                    nask_core::mutation::PreconditionError::Required { .. }
                ) if required
            ) || matches!(
                error,
                DocError::Precondition(
                    nask_core::mutation::PreconditionError::Failed { .. }
                ) if !required
            ),
            "the token check fires before any move: {error:?}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        assert!(path.is_file(), "no move on a refused token");
        assert_eq!(config_text(&vault), config_before, "no config write");
    }

    let outcome = doc::doc_rename_checked_reporting(&vault, "README.md", "contributing", &version)
        .expect("the registered rename is served");
    assert_eq!(outcome.path, vault.root.join("contributing.md"));
    assert!(!path.exists(), "the old path is gone");
    assert_eq!(
        fs::read_to_string(&outcome.path).unwrap(),
        before,
        "the file bytes are unchanged"
    );
    assert_eq!(
        declared_type_of(&vault, "contributing.md").as_deref(),
        Some("raw")
    );
    assert_eq!(
        declared_type_of(&vault, "README.md"),
        None,
        "the old key is removed from the register"
    );
    assert!(
        outcome.register.declares("contributing.md"),
        "the returned snapshot is the post-rewrite view"
    );
    assert!(
        !outcome.register.declares("README.md"),
        "the returned snapshot no longer names the old key"
    );
    let linker = vault.docs_dir().join("knowledge/linker.md");
    let text = fs::read_to_string(&linker).unwrap();
    assert!(
        text.contains("[Readme](../../contributing.md)"),
        "the inbound markdown link is repaired: {text}"
    );
    assert!(
        !vault.docs_dir().join("contributing.md").exists(),
        "nothing landed in the docs tree"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling_links("docs/knowledge/linker.md").is_empty(),
        "{:?}",
        graph.dangling_links("docs/knowledge/linker.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// `doc rename --path` on a registered file addresses the destination key
/// directly and rewrites the register entry to it.
#[test]
fn a_registered_target_rename_with_path_moves_and_rewrites_the_register() {
    let vault = init_vault("registered-rename-path");
    write_doc_at(
        &vault,
        "docs/knowledge/linker.md",
        "NASK-rmk002",
        "Linker",
        Some("[Readme](../../README.md)"),
    );
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();
    register_raw_keys(&vault, &["README.md"]);
    let version = doc::read_doc(&vault, "README.md").unwrap().version();

    let outcome = doc::doc_rename_checked_reporting_with_destination(
        &vault,
        "README.md",
        None,
        Some("CONTRIBUTING.md"),
        &version,
    )
    .expect("the registered rename with --path is served");
    assert_eq!(outcome.path, vault.root.join("CONTRIBUTING.md"));
    assert!(!path.exists());
    assert_eq!(fs::read_to_string(&outcome.path).unwrap(), before);
    assert_eq!(
        declared_type_of(&vault, "CONTRIBUTING.md").as_deref(),
        Some("raw")
    );
    assert_eq!(declared_type_of(&vault, "README.md"), None);
    let linker = vault.docs_dir().join("knowledge/linker.md");
    let text = fs::read_to_string(&linker).unwrap();
    assert!(
        text.contains("[Readme](../../CONTRIBUTING.md)"),
        "the inbound markdown link is repaired: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Crash point (a): after the move and before the register set, the old key
/// is stale, doctor reports it with its declared type, and the file is
/// present at its new path. The failure is reported as a partial move with
/// the completed phases.
#[test]
fn a_crash_after_the_move_leaves_the_old_key_stale_and_doctor_reports_it() {
    let vault = init_vault("registered-rename-crash-a");
    write_doc_at(
        &vault,
        "docs/knowledge/linker.md",
        "NASK-cra001",
        "Linker",
        Some("[Readme](../../README.md)"),
    );
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n").unwrap();
    register_raw_keys(&vault, &["README.md"]);
    let version = doc::read_doc(&vault, "README.md").unwrap().version();
    let error = doc::doc_rename_checked_with_hooks_for_test(
        &vault,
        "README.md",
        Some("contributing"),
        None,
        &version,
        doc::RenameHooks {
            after_move: Some(&|_landed| Err(DocError::Config("simulated crash".to_string()))),
            ..doc::RenameHooks::default()
        },
    )
    .expect_err("the simulated crash aborts the rename");
    let DocError::PartialMove(partial) = error else {
        panic!("a failure after the move reports a partial move: {error:?}");
    };
    assert_eq!(
        partial.completed,
        vec![doc::MovePhase::InboundRewrites, doc::MovePhase::Moved]
    );
    assert!(partial.register_move, "the register condition is stated");
    let landed = vault.root.join("contributing.md");
    assert!(landed.is_file(), "the file sits at its new path");
    assert!(!readme.exists(), "the old path is empty");
    assert_eq!(
        declared_type_of(&vault, "README.md").as_deref(),
        Some("raw")
    );
    assert_eq!(
        declared_type_of(&vault, "contributing.md"),
        None,
        "the new key was never set"
    );
    let findings = nask_core::config::managed_path_findings(&vault);
    assert_eq!(
        findings.len(),
        1,
        "exactly the old key is stale: {findings:?}"
    );
    assert_eq!(findings[0].key, "README.md");
    assert_eq!(findings[0].declared_type, "raw");
    assert_eq!(findings[0].rule, "MANAGED-STALE");
    let notice = partial.notice();
    assert!(notice.contains("old key is stale"), "{notice}");
    assert!(notice.contains("doctor"), "points at doctor: {notice}");
    fs::remove_dir_all(&vault.root).ok();
}

/// Crash point (b): between the register set and the remove, both entries
/// exist, doctor reports exactly one stale (the old key), and the file
/// resolves at its new path.
#[test]
fn a_crash_between_register_set_and_remove_leaves_both_entries_with_one_stale() {
    let vault = init_vault("registered-rename-crash-b");
    write_doc_at(
        &vault,
        "docs/knowledge/linker.md",
        "NASK-crb001",
        "Linker",
        Some("[Readme](../../README.md)"),
    );
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n").unwrap();
    register_raw_keys(&vault, &["README.md"]);
    let version = doc::read_doc(&vault, "README.md").unwrap().version();
    let error = doc::doc_rename_checked_with_hooks_for_test(
        &vault,
        "README.md",
        Some("contributing"),
        None,
        &version,
        doc::RenameHooks {
            after_register_set: Some(&|_landed| {
                Err(DocError::Config("simulated crash after set".to_string()))
            }),
            ..doc::RenameHooks::default()
        },
    )
    .expect_err("the simulated crash aborts the rename");
    let DocError::PartialMove(partial) = error else {
        panic!("a failure after the set reports a partial move: {error:?}");
    };
    assert_eq!(
        partial.completed,
        vec![
            doc::MovePhase::InboundRewrites,
            doc::MovePhase::Moved,
            doc::MovePhase::RegisterSet
        ]
    );
    assert!(partial.register_move);
    assert_eq!(
        declared_type_of(&vault, "README.md").as_deref(),
        Some("raw")
    );
    assert_eq!(
        declared_type_of(&vault, "contributing.md").as_deref(),
        Some("raw"),
        "both entries exist at the crash point"
    );
    let findings = nask_core::config::managed_path_findings(&vault);
    assert_eq!(findings.len(), 1, "exactly one stale entry: {findings:?}");
    assert_eq!(findings[0].key, "README.md");
    assert_eq!(findings[0].declared_type, "raw");
    assert_eq!(findings[0].rule, "MANAGED-STALE");
    let landed = vault.root.join("contributing.md");
    assert!(landed.is_file());
    let read = doc::read_doc(&vault, &landed.display().to_string())
        .expect("the file resolves at its new path");
    assert_eq!(read.field_str("title"), None);
    let notice = partial.notice();
    assert!(notice.contains("both entries"), "{notice}");
    assert!(notice.contains("old key is stale"), "{notice}");
    assert!(notice.contains("doctor"), "{notice}");
    fs::remove_dir_all(&vault.root).ok();
}

/// Strip control: remove-then-set performs the remove first, so a crash at
/// the same seam leaves an unmanaged file and no register entry at all —
/// the row (b) assertion (both entries exist) fails, proving the order is
/// pinned rather than incidental.
#[test]
fn the_strip_control_remove_then_set_leaves_no_entry_and_fails_row_b() {
    let vault = init_vault("registered-rename-strip-control");
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n").unwrap();
    register_raw_keys(&vault, &["README.md"]);
    let version = doc::read_doc(&vault, "README.md").unwrap().version();
    let error = doc::doc_rename_checked_with_hooks_for_test(
        &vault,
        "README.md",
        Some("contributing"),
        None,
        &version,
        doc::RenameHooks {
            after_register_set: Some(&|_landed| {
                Err(DocError::Config("strip control crash".to_string()))
            }),
            reverse_register_order: true,
            ..doc::RenameHooks::default()
        },
    )
    .expect_err("the strip-control crash aborts");
    assert!(matches!(error, DocError::PartialMove(_)), "{error:?}");
    let landed = vault.root.join("contributing.md");
    assert!(landed.is_file(), "the moved file exists");
    assert_eq!(declared_type_of(&vault, "README.md"), None);
    assert_eq!(declared_type_of(&vault, "contributing.md"), None);
    let findings = nask_core::config::managed_path_findings(&vault);
    assert!(
        findings.is_empty(),
        "no entry at all — the unmanaged file the admissible order forbids: {findings:?}"
    );
    let row_b_both_entries = declared_type_of(&vault, "README.md").is_some()
        && declared_type_of(&vault, "contributing.md").is_some();
    assert!(
        !row_b_both_entries,
        "row (b) must fail under remove-then-set"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Lock order: the config lock is acquired last, after the directory, file
/// and issue keys, holds across set then remove, blocks a concurrent config
/// writer, and self-deadlocks nothing (the single-hold helper re-acquires no
/// nested lock).
#[test]
fn the_register_rewrite_takes_the_config_lock_terminal_and_blocks_another_writer() {
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;
    use std::time::Duration;

    let vault = init_vault("registered-rename-lock-order");
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n").unwrap();
    register_raw_keys(&vault, &["README.md"]);
    let version = doc::read_doc(&vault, "README.md").unwrap().version();
    let canonical_root = fs::canonicalize(&vault.root).unwrap();
    let config_key = format!("path:{}", canonical_root.join(".nask/nask.yaml").display());
    let source_key = format!("path:{}", canonical_root.join("README.md").display());
    let dest_key = format!("path:{}", canonical_root.join("contributing.md").display());
    let dir_key = format!("path:{}", canonical_root.display());
    let writer_handle: Arc<Mutex<Option<thread::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    let writer_result: Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));
    let handle_slot = Arc::clone(&writer_handle);
    let result_slot = Arc::clone(&writer_result);
    let root_for_hook = vault.root.clone();
    let hook = move |_landed: &std::path::Path| -> Result<(), DocError> {
        let hook_vault =
            Vault::discover(&root_for_hook).map_err(|e| DocError::Config(e.to_string()))?;
        for key in [&config_key, &source_key, &dest_key, &dir_key] {
            assert!(
                nask_core::edit_batch::key_is_held(&hook_vault, key)
                    .map_err(|e| DocError::Config(e.to_string()))?,
                "key {key} must be held at the register seam"
            );
        }
        let writer_vault = hook_vault;
        let (sender, receiver) = mpsc::channel();
        let result_for_thread = Arc::clone(&result_slot);
        let handle = thread::spawn(move || {
            let outcome =
                nask_core::config_edit::set_managed_path(&writer_vault, "other.md", "raw", &[]);
            *result_for_thread.lock().unwrap() = Some(outcome.is_ok());
            let _ = sender.send(());
        });
        let blocked = matches!(
            receiver.recv_timeout(Duration::from_millis(150)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        assert!(
            blocked,
            "a config writer must block while the terminal config lock is held"
        );
        *handle_slot.lock().unwrap() = Some(handle);
        Ok(())
    };
    doc::doc_rename_checked_with_hooks_for_test(
        &vault,
        "README.md",
        Some("contributing"),
        None,
        &version,
        doc::RenameHooks {
            after_register_set: Some(&hook),
            ..doc::RenameHooks::default()
        },
    )
    .expect("the registered rename completes with no self-deadlock");
    let handle = writer_handle
        .lock()
        .unwrap()
        .take()
        .expect("the hook spawned the config writer");
    handle.join().expect("writer thread");
    assert_eq!(
        *writer_result.lock().unwrap(),
        Some(true),
        "the blocked config writer completes after the transaction releases the lock"
    );
    assert_eq!(
        declared_type_of(&vault, "contributing.md").as_deref(),
        Some("raw")
    );
    assert_eq!(declared_type_of(&vault, "README.md"), None);
    fs::remove_dir_all(&vault.root).ok();
}

/// A registered rename whose destination resolves to the file's current
/// path is a no-op: the same path and version, no move, no config write.
#[test]
fn a_registered_rename_to_its_current_path_is_a_no_op() {
    let vault = init_vault("registered-rename-noop");
    let readme = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&readme, before).unwrap();
    register_raw_keys(&vault, &["README.md"]);
    let version = doc::read_doc(&vault, "README.md").unwrap().version();
    let config_before = config_text(&vault);

    let outcome = doc::doc_rename_checked_reporting_with_destination(
        &vault,
        "README.md",
        None,
        Some("./README.md"),
        &version,
    )
    .expect("a path resolving to the current path is a no-op");
    assert_eq!(outcome.path, readme);
    assert_eq!(outcome.version, version);
    assert_eq!(fs::read_to_string(&readme).unwrap(), before);
    assert_eq!(config_text(&vault), config_before, "no config write");
    assert_eq!(
        declared_type_of(&vault, "README.md").as_deref(),
        Some("raw")
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A failed register set patch after the move stops the rewrite before the
/// old key is removed: the old key stays declared, the new key is absent,
/// no register-set phase is recorded, and the notice states the old-key
/// stale condition.
#[cfg(unix)]
#[test]
fn a_failed_register_set_patch_stops_before_the_old_key_is_removed() {
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("registered-rename-set-fail");
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n").unwrap();
    register_raw_keys(&vault, &["README.md"]);
    let version = doc::read_doc(&vault, "README.md").unwrap().version();
    let config_before = config_text(&vault);
    // The lock directory stays writable; making its parent read-only blocks
    // the atomic config write after the move has landed.
    fs::create_dir_all(vault.root.join(".nask/locks")).unwrap();
    let nask_dir = vault.root.join(".nask");
    let mut permissions = fs::metadata(&nask_dir).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&nask_dir, permissions).unwrap();

    let result = doc::doc_rename_checked_reporting_with_destination(
        &vault,
        "README.md",
        Some("contributing"),
        None,
        &version,
    );

    let mut permissions = fs::metadata(&nask_dir).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&nask_dir, permissions).unwrap();

    let error = result.expect_err("the config write fails after the move");
    let DocError::PartialMove(partial) = error else {
        panic!("a failure after the move reports a partial move: {error:?}");
    };
    assert_eq!(partial.completed, vec![doc::MovePhase::Moved]);
    assert!(partial.register_move, "the register condition is stated");
    let landed = vault.root.join("contributing.md");
    assert!(landed.is_file(), "the file sits at its new path");
    assert!(!readme.exists(), "the old path is empty");
    assert_eq!(
        declared_type_of(&vault, "README.md").as_deref(),
        Some("raw"),
        "the old key was never removed"
    );
    assert_eq!(
        declared_type_of(&vault, "contributing.md"),
        None,
        "the new key was never set"
    );
    assert_eq!(
        config_text(&vault),
        config_before,
        "no config patch committed"
    );
    let notice = partial.notice();
    assert!(notice.contains("old key is stale"), "{notice}");
    assert!(notice.contains("nask vault doctor"), "{notice}");
    fs::remove_dir_all(&vault.root).ok();
}

/// Build a vault with an old document, inbound link forms, a protected
/// managed span, a comments-only span and an archived record, then perform
/// the user move the command repairs.
#[allow(clippy::too_many_lines)]
fn repair_links_fixture(
    name: &str,
) -> (
    Vault,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let vault = init_vault(name);
    write_doc_at(
        &vault,
        "docs/knowledge/other.md",
        "NASK-oth001",
        "Other",
        None,
    );
    let old = write_doc_at(&vault, "docs/knowledge/old.md", "NASK-old001", "Old", None);
    let old_text = fs::read_to_string(&old).unwrap();
    fs::write(
        &old,
        format!("{old_text}\nSee [Self](../knowledge/old.md) and [Other](other.md).\n"),
    )
    .unwrap();
    let linker = write_doc_at(
        &vault,
        "docs/notes/linker.md",
        "NASK-lnk001",
        "Linker",
        None,
    );
    let linker_text = fs::read_to_string(&linker).unwrap();
    fs::write(
        &linker,
        format!(
            "{linker_text}\n- [Old](../knowledge/old.md)\n\
             - [OldRoot](docs/knowledge/old.md)\n\
             - [[docs/knowledge/old]]\n\
             - [[old]]\n\
             - [[NASK-old001]]\n"
        ),
    )
    .unwrap();
    let protected_doc = write_doc_at(
        &vault,
        "docs/knowledge/protected.md",
        "NASK-prt002",
        "Protected",
        None,
    );
    let protected_text = fs::read_to_string(&protected_doc).unwrap();
    fs::write(
        &protected_doc,
        format!(
            "{protected_text}\n## History\n\n- 2026-01-01T00:00:00Z updated: see \
             [Old](../knowledge/old.md)\n"
        ),
    )
    .unwrap();
    let comments_doc = write_doc_at(
        &vault,
        "docs/knowledge/comments.md",
        "NASK-cmt002",
        "Comments",
        None,
    );
    let comments_text = fs::read_to_string(&comments_doc).unwrap();
    fs::write(
        &comments_doc,
        format!("{comments_text}\n## Comments\n\nSee [OldC](../knowledge/old.md)\n"),
    )
    .unwrap();

    fs::write(
        vault.root.join("docs/notes/plain.md"),
        "Plain notes see [Old](../knowledge/old.md) and [[docs/knowledge/old]].\n",
    )
    .unwrap();
    let readme = vault.root.join("README.md");
    fs::write(
        &readme,
        "# Readme\n\nRegistered body sees [Old](docs/knowledge/old.md) and \
         [[docs/knowledge/old]].\n",
    )
    .unwrap();
    register_raw_keys(&vault, &["README.md"]);

    let issue = nask_core::issue::create_issue(
        &vault,
        "Archived linker",
        Some("See [Old](docs/knowledge/old.md)"),
    )
    .unwrap();
    let issue_path = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();
    let line = nask_core::archive::archive_line(&issue).unwrap();
    let archive_dir = vault.issues_dir().join(".archive");
    fs::create_dir_all(&archive_dir).unwrap();
    fs::write(archive_dir.join("closed.jsonl"), format!("{line}\n")).unwrap();
    fs::remove_file(&issue_path).unwrap();

    let new = vault.root.join("docs/other/new.md");
    fs::create_dir_all(new.parent().unwrap()).unwrap();
    fs::rename(&old, &new).unwrap();
    (vault, old, new, linker)
}

/// `doc repair-links --dry-run` plans the vanished-source rewrites, reports
/// the emitted destinations and writes nothing.
#[test]
fn repair_links_dry_run_prints_the_plan_and_writes_nothing() {
    let (vault, _old, new, linker) = repair_links_fixture("repair-dry-run");
    let before_new = fs::read_to_string(&new).unwrap();
    let before_linker = fs::read_to_string(&linker).unwrap();
    let report =
        doc::repair_links_checked(&vault, "docs/knowledge/old.md", "docs/other/new.md", true)
            .expect("the vanished-source plan is built");
    assert!(report.dry_run);
    assert!(!report.applied, "a dry run applies nothing");
    assert_eq!(fs::read_to_string(&new).unwrap(), before_new);
    assert_eq!(fs::read_to_string(&linker).unwrap(), before_linker);
    assert!(
        report
            .rewritten
            .iter()
            .any(|entry| entry.source == "docs/notes/linker.md"),
        "the linker is in the plan: {:?}",
        report.rewritten
    );
    let linker_plan = report
        .rewritten
        .iter()
        .find(|entry| entry.source == "docs/notes/linker.md")
        .unwrap();
    for destination in ["../other/new.md", "[[docs/other/new]]", "[[new]]"] {
        assert!(
            linker_plan
                .destinations
                .iter()
                .any(|entry| entry.contains(destination)),
            "the plan names destination {destination}: {:?}",
            linker_plan.destinations
        );
    }
    assert!(
        !linker_plan
            .destinations
            .iter()
            .any(|entry| entry.contains("NASK-old001")),
        "id-form wikilinks emit no destination: {:?}",
        linker_plan.destinations
    );
    for source in ["docs/notes/plain.md", "README.md"] {
        assert!(
            report.rewritten.iter().any(|entry| entry.source == source),
            "the verbatim {source} source is in the plan: {:?}",
            report.rewritten
        );
    }
    for source in ["docs/knowledge/protected.md", "docs/knowledge/comments.md"] {
        assert!(
            report.skipped.iter().any(|entry| entry == source),
            "protected references are reported ({source}): {:?}",
            report.skipped
        );
    }
    assert!(
        report
            .archived
            .iter()
            .any(|source| source.contains("closed.jsonl#")),
        "archived records are reported as skipped: {:?}",
        report.archived
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Applying `doc repair-links` rewrites Markdown and wikilink path/stem
/// forms, preserves id-form links and protected managed spans, rewrites
/// the moved body's self-link against its current location without
/// re-anchoring its forward links, skips archived records, and leaves the
/// vault lint-clean.
#[test]
fn repair_links_applies_the_vanished_source_rewrites_and_preserves_the_exceptions() {
    let (vault, _old, new, linker) = repair_links_fixture("repair-apply");
    let protected = vault.docs_dir().join("knowledge/protected.md");
    let protected_before = fs::read_to_string(&protected).unwrap();
    let archive = vault.issues_dir().join(".archive/closed.jsonl");
    let archive_before = fs::read_to_string(&archive).unwrap();

    let report =
        doc::repair_links_checked(&vault, "docs/knowledge/old.md", "docs/other/new.md", false)
            .expect("the repair applies");
    assert!(report.applied);
    let linker_text = fs::read_to_string(&linker).unwrap();
    assert!(
        linker_text.contains("[Old](../other/new.md)"),
        "canonical relative form rewritten: {linker_text}"
    );
    assert!(
        linker_text.contains("[OldRoot](../other/new.md)"),
        "vault-root form normalised to canonical relative: {linker_text}"
    );
    assert!(
        linker_text.contains("[[docs/other/new]]"),
        "wikilink path form rewritten: {linker_text}"
    );
    assert!(
        linker_text.contains("[[new]]"),
        "wikilink stem form rewritten: {linker_text}"
    );
    assert!(
        linker_text.contains("[[NASK-old001]]"),
        "id-form wikilink is durable and preserved: {linker_text}"
    );
    let moved_text = fs::read_to_string(&new).unwrap();
    assert!(
        moved_text.contains("[Self](./new.md)"),
        "the moved body's self-link is rewritten against its current location: {moved_text}"
    );
    assert!(
        moved_text.contains("[Other](other.md)"),
        "forward links are not re-anchored by repair-links: {moved_text}"
    );
    let plain_text = fs::read_to_string(vault.root.join("docs/notes/plain.md")).unwrap();
    assert!(
        plain_text.contains("[Old](../other/new.md)") && plain_text.contains("[[docs/other/new]]"),
        "the plain-Markdown source is rewritten verbatim: {plain_text}"
    );
    let readme_text = fs::read_to_string(vault.root.join("README.md")).unwrap();
    assert!(
        readme_text.starts_with("# Readme\n\nRegistered body sees [Old](./docs/other/new.md)")
            && readme_text.contains("[[docs/other/new]]"),
        "the registered source is rewritten verbatim: {readme_text}"
    );
    assert!(
        !readme_text.contains("## History"),
        "the registered source receives no managed sections: {readme_text}"
    );
    assert_eq!(
        fs::read_to_string(&protected).unwrap(),
        protected_before,
        "a protected History link is never rewritten"
    );
    assert_eq!(
        fs::read_to_string(&archive).unwrap(),
        archive_before,
        "an archived record is skipped"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling_links("docs/notes/linker.md").is_empty(),
        "{:?}",
        graph.dangling_links("docs/notes/linker.md")
    );
    let findings = lint_doc(&vault, &linker);
    assert!(
        link_findings(&findings).is_empty(),
        "the rewritten linker lints clean: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Refusals: a live moved-from, a missing moved-to, an equal pair, and a
/// malformed path all refuse before any write.
#[test]
fn repair_links_refuses_live_source_missing_destination_equal_pair_and_bad_grammar() {
    let vault = init_vault("repair-refusals");
    let live = write_doc_at(
        &vault,
        "docs/knowledge/live.md",
        "NASK-live01",
        "Live",
        None,
    );
    let error = doc::repair_links_checked(
        &vault,
        "docs/knowledge/live.md",
        "docs/knowledge/other.md",
        true,
    )
    .expect_err("a live moved-from is refused");
    let message = error.to_string();
    assert!(message.contains("live"), "{message}");
    assert!(
        message.contains("doc rename") || message.contains("doc category set"),
        "the refusal names the live-move commands: {message}"
    );
    assert!(live.is_file());

    let existing = write_doc_at(
        &vault,
        "docs/knowledge/existing.md",
        "NASK-exi001",
        "Existing",
        None,
    );
    let error = doc::repair_links_checked(&vault, "docs/knowledge/old.md", "missing/file.md", true)
        .expect_err("a missing moved-to is refused");
    assert!(error.to_string().contains("does not exist"), "{error}");

    let error = doc::repair_links_checked(
        &vault,
        "docs/knowledge/old.md",
        "./docs/knowledge/old.md",
        true,
    )
    .expect_err("an equal pair is refused");
    assert!(error.to_string().contains("same path"), "{error}");

    for bad in [
        "../escape.md",
        "/absolute.md",
        "docs/back\\slash.md",
        "docs/dir/",
    ] {
        for (from, to) in [
            (bad, "docs/knowledge/existing.md"),
            ("docs/knowledge/existing.md", bad),
        ] {
            let error = doc::repair_links_checked(&vault, from, to, true)
                .expect_err("the grammar refuses the input");
            assert!(!error.to_string().is_empty(), "{from} -> {to}: {error}");
        }
    }
    assert!(existing.is_file());
    fs::remove_dir_all(&vault.root).ok();
}

/// A vanished-source repair refuses before writing when an emitted
/// destination would not resolve to the moved document unambiguously after
/// the move: a colliding destination stem is named with the source and
/// every source stays byte-identical.
#[test]
fn repair_links_refuses_a_colliding_destination_stem_before_any_write() {
    let vault = init_vault("repair-colliding-stem");
    write_doc_at(&vault, "docs/knowledge/new.md", "NASK-new001", "New", None);
    let old = write_doc_at(&vault, "docs/knowledge/old.md", "NASK-old001", "Old", None);
    let linker = write_doc_at(
        &vault,
        "docs/notes/linker.md",
        "NASK-lnk001",
        "Linker",
        Some("[[old]]"),
    );
    let new = vault.root.join("docs/other/new.md");
    fs::create_dir_all(new.parent().unwrap()).unwrap();
    fs::rename(&old, &new).unwrap();
    let linker_before = fs::read_to_string(&linker).unwrap();
    let new_before = fs::read_to_string(&new).unwrap();

    let error =
        doc::repair_links_checked(&vault, "docs/knowledge/old.md", "docs/other/new.md", false)
            .expect_err("the ambiguous emitted stem refuses the repair");
    let message = error.to_string();
    assert!(
        message.contains("docs/notes/linker.md"),
        "names the source: {message}"
    );
    assert!(
        message.contains("unambiguously resolve"),
        "names the ambiguity: {message}"
    );
    assert!(message.contains("nothing was written"), "{message}");
    assert_eq!(
        fs::read_to_string(&linker).unwrap(),
        linker_before,
        "the source is byte-identical"
    );
    assert_eq!(
        fs::read_to_string(&new).unwrap(),
        new_before,
        "the moved file is byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A `--moved-to` outside the vault's content roots is refused before any
/// write when an emitted destination cannot resolve to it: the source is
/// named with the ambiguity and every source stays byte-identical.
#[test]
fn repair_links_refuses_a_moved_to_outside_the_content_roots() {
    let vault = init_vault("repair-outside-roots");
    let old = write_doc_at(&vault, "docs/knowledge/old.md", "NASK-old001", "Old", None);
    let linker = write_doc_at(
        &vault,
        "docs/notes/linker.md",
        "NASK-lnk001",
        "Linker",
        Some("- [Old](../knowledge/old.md)\n- [[old]]\n"),
    );
    let new = vault.root.join("notes/new.md");
    fs::create_dir_all(new.parent().unwrap()).unwrap();
    fs::rename(&old, &new).unwrap();
    let linker_before = fs::read_to_string(&linker).unwrap();
    let new_before = fs::read_to_string(&new).unwrap();

    let error = doc::repair_links_checked(&vault, "docs/knowledge/old.md", "notes/new.md", false)
        .expect_err("a destination outside the content roots cannot receive rewrites");
    let message = error.to_string();
    assert!(
        message.contains("docs/notes/linker.md"),
        "names the source: {message}"
    );
    assert!(
        message.contains("unambiguously resolve"),
        "names the ambiguity: {message}"
    );
    assert!(
        message.contains("content roots"),
        "names the cause: {message}"
    );
    assert_eq!(
        fs::read_to_string(&linker).unwrap(),
        linker_before,
        "the source is byte-identical"
    );
    assert_eq!(
        fs::read_to_string(&new).unwrap(),
        new_before,
        "the moved file is byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A write-phase failure in `doc repair-links` reports the repair's own
/// partial notice — the moved-to path, its version, and the file progress —
/// never the move-shaped notice with an unreadable retry token.
#[cfg(unix)]
#[test]
fn repair_links_reports_a_partial_rewrite_with_a_repair_specific_notice() {
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("repair-partial-write");
    let old = write_doc_at(&vault, "docs/knowledge/old.md", "NASK-old001", "Old", None);
    fs::create_dir_all(vault.root.join("docs/notes")).unwrap();
    fs::write(
        vault.root.join("docs/notes/a-linker.md"),
        "See [Old](../knowledge/old.md) and [[old]].\n",
    )
    .unwrap();
    let blocked_dir = vault.root.join("docs/notes/zzz");
    fs::create_dir_all(&blocked_dir).unwrap();
    fs::write(
        blocked_dir.join("b-linker.md"),
        "See [Old](../knowledge/old.md) and [[old]].\n",
    )
    .unwrap();
    let new = vault.root.join("docs/other/new.md");
    fs::create_dir_all(new.parent().unwrap()).unwrap();
    fs::rename(&old, &new).unwrap();
    let blocked_before = fs::read_to_string(blocked_dir.join("b-linker.md")).unwrap();

    let mut permissions = fs::metadata(&blocked_dir).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&blocked_dir, permissions).unwrap();
    let result =
        doc::repair_links_checked(&vault, "docs/knowledge/old.md", "docs/other/new.md", false);
    let mut permissions = fs::metadata(&blocked_dir).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&blocked_dir, permissions).unwrap();

    let error = result.expect_err("the second write fails after the first committed");
    let DocError::RepairLinksPartial(partial) = error else {
        panic!("a repair write failure reports a repair-specific partial: {error:?}");
    };
    assert_eq!(partial.moved_to, "docs/other/new.md");
    assert_eq!(partial.inbound.written, 1);
    assert_eq!(partial.inbound.planned, 2);
    assert!(
        partial
            .version
            .as_deref()
            .is_some_and(|version| version.starts_with("sha256:")),
        "the moved-to version token is carried: {:?}",
        partial.version
    );
    let notice = partial.notice();
    assert!(
        notice.contains("the repair did not complete"),
        "repair-specific wording: {notice}"
    );
    assert!(notice.contains("1 of 2"), "{notice}");
    assert!(notice.contains("docs/other/new.md"), "{notice}");
    assert!(
        !notice.contains("the move did not complete"),
        "never the move-shaped notice: {notice}"
    );
    assert!(
        !notice.contains("  "),
        "the notice carries no whitespace run: {notice}"
    );
    let first = fs::read_to_string(vault.root.join("docs/notes/a-linker.md")).unwrap();
    assert!(
        first.contains("[Old](../other/new.md)") && first.contains("[[new]]"),
        "the first source was rewritten: {first}"
    );
    assert_eq!(
        fs::read_to_string(blocked_dir.join("b-linker.md")).unwrap(),
        blocked_before,
        "the blocked source stays byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Applying `doc repair-links` when no file links the vanished path is a
/// plan-only no-op: `applied: false`, `rewritten` empty, and no file
/// written or rewritten.
#[test]
fn repair_links_with_no_rewrites_reports_not_applied_and_writes_nothing() {
    let vault = init_vault("repair-no-rewrites");
    let old = write_doc_at(&vault, "docs/knowledge/old.md", "NASK-old001", "Old", None);
    let new = vault.root.join("docs/other/new.md");
    fs::create_dir_all(new.parent().unwrap()).unwrap();
    fs::rename(&old, &new).unwrap();
    let new_before = fs::read_to_string(&new).unwrap();

    let report =
        doc::repair_links_checked(&vault, "docs/knowledge/old.md", "docs/other/new.md", false)
            .expect("a vanished source with no inbound links plans cleanly");
    assert!(!report.applied, "an empty rewrite plan applies nothing");
    assert_eq!(report.rewritten, Vec::new());
    assert_eq!(
        fs::read_to_string(&new).unwrap(),
        new_before,
        "the moved file is untouched"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A remove-patch write failure after the set committed reports the
/// completed `register_set` phase without `register_removed`, leaves both
/// entries with the old key stale, and states the condition in the notice.
#[cfg(unix)]
#[test]
fn a_failed_register_remove_patch_reports_register_set_and_leaves_both_entries() {
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("registered-rename-remove-fail");
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n").unwrap();
    register_raw_keys(&vault, &["README.md"]);
    let version = doc::read_doc(&vault, "README.md").unwrap().version();
    let nask_dir = vault.root.join(".nask");
    let root_for_hook = vault.root.clone();
    // The set patch writes normally; the hook then makes the config
    // directory read-only so the remove patch's write fails after set.
    let hook = move |_landed: &std::path::Path| -> Result<(), DocError> {
        let dir = root_for_hook.join(".nask");
        let mut permissions = fs::metadata(&dir).map_err(DocError::Io)?.permissions();
        permissions.set_mode(0o555);
        fs::set_permissions(&dir, permissions).map_err(DocError::Io)?;
        Ok(())
    };
    let result = doc::doc_rename_checked_with_hooks_for_test(
        &vault,
        "README.md",
        Some("contributing"),
        None,
        &version,
        doc::RenameHooks {
            after_register_set: Some(&hook),
            ..doc::RenameHooks::default()
        },
    );
    let mut permissions = fs::metadata(&nask_dir).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&nask_dir, permissions).unwrap();

    let error = result.expect_err("the remove patch fails after the set committed");
    let DocError::PartialMove(partial) = error else {
        panic!("a failed remove patch reports a partial move: {error:?}");
    };
    assert_eq!(
        partial.completed,
        vec![doc::MovePhase::Moved, doc::MovePhase::RegisterSet]
    );
    assert!(!partial.completed.contains(&doc::MovePhase::RegisterRemoved));
    assert!(partial.register_move);
    let landed = vault.root.join("contributing.md");
    assert!(landed.is_file());
    assert!(!readme.exists());
    assert_eq!(
        declared_type_of(&vault, "README.md").as_deref(),
        Some("raw")
    );
    assert_eq!(
        declared_type_of(&vault, "contributing.md").as_deref(),
        Some("raw"),
        "both entries exist after the failed remove"
    );
    let findings = nask_core::config::managed_path_findings(&vault);
    assert_eq!(
        findings.len(),
        1,
        "exactly the old key is stale: {findings:?}"
    );
    assert_eq!(findings[0].key, "README.md");
    assert_eq!(findings[0].rule, "MANAGED-STALE");
    let notice = partial.notice();
    assert!(notice.contains("both entries"), "{notice}");
    assert!(notice.contains("old key is stale"), "{notice}");
    assert!(notice.contains("nask vault doctor"), "{notice}");
    fs::remove_dir_all(&vault.root).ok();
}

/// A rename may not cross the content-root boundary in either direction:
/// both refusals name the two routes and the three explicit remedies, and
/// nothing is moved or written.
#[test]
fn rename_across_the_content_root_boundary_is_refused_naming_both_routes_and_remedies() {
    let vault = init_vault("rename-boundary");
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n\nBody prose.\n").unwrap();
    register_raw_keys(&vault, &["README.md"]);
    let note = write_doc_at(
        &vault,
        "docs/knowledge/note.md",
        "NASK-bnd001",
        "Note",
        None,
    );
    let config_before = config_text(&vault);

    let readme_version = doc::read_doc(&vault, "README.md").unwrap().version();
    let error = doc::doc_rename_checked_reporting_with_destination(
        &vault,
        "README.md",
        None,
        Some("docs/readme.md"),
        &readme_version,
    )
    .expect_err("an inward boundary crossing is refused");
    let message = error.to_string();
    assert!(
        message.contains("register"),
        "names the source route: {message}"
    );
    assert!(
        message.contains("frontmatter") || message.contains("docs tree"),
        "names the destination route: {message}"
    );
    assert!(message.contains("doc unmanage"), "{message}");
    assert!(message.contains("git mv"), "{message}");
    assert!(message.contains("doc import"), "{message}");
    assert!(!message.contains("NASK-"), "no tracker id: {message}");
    assert!(!message.contains("A4"), "no band letter: {message}");
    assert!(readme.is_file(), "the registered file stays put");
    assert!(!vault.docs_dir().join("readme.md").exists());
    assert_eq!(config_text(&vault), config_before);
    assert_eq!(
        declared_type_of(&vault, "README.md").as_deref(),
        Some("raw")
    );

    let note_version = doc::read_doc(&vault, &note.display().to_string())
        .unwrap()
        .version();
    let error = doc::doc_rename_checked_reporting_with_destination(
        &vault,
        &note.display().to_string(),
        None,
        Some("note-out.md"),
        &note_version,
    )
    .expect_err("an outward boundary crossing is refused");
    let message = error.to_string();
    assert!(
        message.contains("frontmatter") || message.contains("docs tree"),
        "{message}"
    );
    assert!(message.contains("register"), "{message}");
    assert!(message.contains("doc unmanage"), "{message}");
    assert!(message.contains("git mv"), "{message}");
    assert!(message.contains("doc import"), "{message}");
    assert!(note.is_file(), "the docs-tree file stays put");
    assert!(!vault.root.join("note-out.md").exists());
    assert_eq!(config_text(&vault), config_before);
    fs::remove_dir_all(&vault.root).ok();
}

/// `doc rename --path` on a docs-tree document lands at the named path
/// verbatim: no type directory is imposed and no sub-path re-home
/// happens; a no-op path is a no-op; the grammar refuses directories.
#[test]
fn a_docs_tree_rename_with_path_lands_verbatim_and_validates_its_destination() {
    let vault = init_vault("rename-path-docs-tree");
    let source = write_doc_at(&vault, "docs/knowledge/a.md", "NASK-rp0001", "A", None);
    let version = doc::read_doc(&vault, &source.display().to_string())
        .unwrap()
        .version();

    let error = doc::doc_rename_checked_reporting_with_destination(
        &vault,
        &source.display().to_string(),
        None,
        Some("docs/other/"),
        &version,
    )
    .expect_err("a directory destination is refused");
    assert!(
        error.to_string().contains("file") || error.to_string().contains(".md"),
        "the refusal names the file requirement: {error}"
    );
    assert!(source.is_file());

    let error = doc::doc_rename_checked_reporting_with_destination(
        &vault,
        &source.display().to_string(),
        None,
        Some("../escape.md"),
        &version,
    )
    .expect_err("the grammar refuses `..`");
    assert!(error.to_string().contains(".."), "{error}");
    assert!(source.is_file());

    let error = doc::doc_rename_checked_reporting_with_destination(
        &vault,
        &source.display().to_string(),
        Some("renamed"),
        Some("docs/other/renamed.md"),
        &version,
    )
    .expect_err("both destinations are refused");
    assert!(error.to_string().contains("not both"), "{error}");
    assert!(source.is_file());

    let error = doc::doc_rename_checked_reporting_with_destination(
        &vault,
        &source.display().to_string(),
        None,
        None,
        &version,
    )
    .expect_err("a missing destination is refused");
    assert!(error.to_string().contains("needs a destination"), "{error}");
    assert!(source.is_file());

    let noop = doc::doc_rename_checked_reporting_with_destination(
        &vault,
        &source.display().to_string(),
        None,
        Some("./docs/knowledge/a.md"),
        &version,
    )
    .expect("a path resolving to the current path is a no-op");
    assert_eq!(noop.path, source);
    assert_eq!(noop.rewritten, Vec::<String>::new());

    #[cfg(unix)]
    {
        let dangling = vault.docs_dir().join("other/dangling.md");
        fs::create_dir_all(dangling.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(vault.docs_dir().join("other/does-not-exist.md"), &dangling)
            .unwrap();
        let error = doc::doc_rename_checked_reporting_with_destination(
            &vault,
            &source.display().to_string(),
            None,
            Some("docs/other/dangling.md"),
            &version,
        )
        .expect_err("a dangling symlink leaf is refused");
        let message = error.to_string();
        assert!(
            message.contains("symlink"),
            "the refusal names the symlink: {message}"
        );
        assert!(source.is_file(), "the source stays put");
        assert!(
            fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the dangling symlink leaf is untouched"
        );
    }

    let landed = doc::doc_rename_checked_reporting_with_destination(
        &vault,
        &source.display().to_string(),
        None,
        Some("docs/other/deep/renamed.md"),
        &version,
    )
    .expect("an explicit docs-tree destination lands verbatim");
    assert_eq!(landed.path, vault.docs_dir().join("other/deep/renamed.md"));
    assert!(landed.path.is_file());
    assert!(!source.exists());
    fs::remove_dir_all(&vault.root).ok();
}

/// Registered destination refusals: case-only key move, declared key,
/// existing leaf, gitignored leaf, storage, issues tree, and a symlinked
/// component — each before any write, naming the rule.
#[test]
fn a_registered_rename_refuses_inadmissible_destinations_before_any_write() {
    let vault = init_vault("registered-rename-dest-rules");
    let readme = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&readme, before).unwrap();
    fs::write(vault.root.join("occupied.md"), "# Occupied\n").unwrap();
    fs::write(vault.root.join("Existing.md"), "# Existing\n").unwrap();
    let has_git = git_available();
    if has_git {
        git_init(&vault.root);
        fs::write(vault.root.join(".gitignore"), "ignored.md\n").unwrap();
    }
    fs::create_dir_all(vault.root.join("real-dir")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(vault.root.join("occupied.md"), vault.root.join("link.md")).unwrap();
        symlink(vault.root.join("real-dir"), vault.root.join("linked-dir")).unwrap();
    }
    register_raw_keys(&vault, &["README.md", "other.md"]);
    let version = doc::read_doc(&vault, "README.md").unwrap().version();
    let config_before = config_text(&vault);

    let mut cases = vec![
        ("readme.md", "ASCII case"),
        ("other.md", "already managed"),
        ("occupied.md", "already exists"),
        ("existing.md", "ASCII case"),
        ("occupied.md/renamed.md", "ancestor"),
        (".nask/renamed.md", "storage"),
        ("issues/renamed.md", "issues tree"),
    ];
    if has_git {
        cases.push(("ignored.md", "gitignored"));
    }
    #[cfg(unix)]
    {
        cases.push(("link.md", "symlink"));
        cases.push(("linked-dir/renamed.md", "symlink"));
    }
    for (destination, needle) in cases {
        let error = doc::doc_rename_checked_reporting_with_destination(
            &vault,
            "README.md",
            None,
            Some(destination),
            &version,
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains(needle),
            "{destination}: expected `{needle}` in {message}"
        );
        assert!(readme.is_file(), "{destination}: the source stays put");
        assert_eq!(fs::read_to_string(&readme).unwrap(), before);
        assert_eq!(
            config_text(&vault),
            config_before,
            "{destination}: no config write"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// `doc category set` refuses a registered target by membership, ahead of
/// the version gate and ahead of the research-note check: a registered
/// file has no category or group, and its location is its identity.
#[test]
fn a_registered_target_refuses_category_moves_before_the_type_check() {
    let vault = init_vault("registered-category");
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    for spelling in ["README", "README.md", "./README.md"] {
        let error = doc::set_doc_category(&vault, spelling, "projects").unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("doc category set does not apply to a registered file"),
            "{spelling}: {message}"
        );
        assert!(message.contains("no category or group"), "{message}");
        assert!(message.contains("its path is its identity"), "{message}");
        assert!(
            !message.contains("research-note"),
            "the type check did not run: {message}"
        );
    }
    let error = doc::set_doc_category_checked(&vault, "README.md", "", "projects").unwrap_err();
    assert!(
        error.to_string().contains("registered file"),
        "the checked seam refuses before the version gate: {error}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the refused move left the file byte-identical"
    );
    assert!(path.is_file());
    fs::remove_dir_all(&vault.root).ok();
}

/// The nested collision errors on every write surface without touching
/// either file: the bare spellings are one loud ambiguity, so `edit` and
/// `doc rename` refuse before writing or moving anything.
#[test]
fn a_collision_refuses_edit_and_rename_without_touching_either_file() {
    let vault = init_vault("registered-collision-writes");
    let root = vault.root.join("README.md");
    fs::create_dir_all(vault.docs_dir().join("guides")).unwrap();
    let nested = vault.docs_dir().join("guides/README.md");
    fs::write(&root, "# Root readme\n\nRoot prose.\n").unwrap();
    fs::write(&nested, "# Nested readme\n\nNested prose.\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();
    let root_before = fs::read_to_string(&root).unwrap();
    let nested_before = fs::read_to_string(&nested).unwrap();

    for spelling in ["README", "README.md"] {
        let error = doc::doc_rename_checked(&vault, spelling, "contributing", "")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("ambiguous"),
            "rename {spelling:?} errors on the pair: {error}"
        );
        assert!(
            error.contains("guides"),
            "the ambiguity names the nested candidate: {error}"
        );

        let error = nask_core::unified::edit(
            &vault,
            &nask_core::unified::UnifiedEditRequest {
                target: spelling.to_string(),
                version: String::new(),
                operations: vec![nask_core::unified::UnifiedEditOp::section(
                    vec!["Readme".to_string(), "Body".to_string()],
                    "## Body\n\nreplacement\n",
                )],
                dry_run: false,
                include_text: false,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("ambiguous"),
            "edit {spelling:?} errors on the pair: {error}"
        );
    }
    assert_eq!(fs::read_to_string(&root).unwrap(), root_before);
    assert_eq!(fs::read_to_string(&nested).unwrap(), nested_before);
    assert!(!vault.docs_dir().join("contributing.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The listings serve the register: a registered file is a listing entry
// classified by its entry, never an unimported doc.
// ---------------------------------------------------------------------------

/// The `id` a document's frontmatter declares, if any.
fn frontmatter_id(text: &str) -> Option<String> {
    let document = parse::Document::parse(text).ok()?;
    document
        .frontmatter
        .as_ref()?
        .get(Value::String("id".to_string()))?
        .as_str()
        .map(str::to_string)
}

/// Declare `keys` as `raw` entries in the vault's `managed_paths:` block.
fn register_raw_keys(vault: &Vault, keys: &[&str]) {
    let config_path = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    if !config.ends_with('\n') {
        config.push('\n');
    }
    config.push_str("managed_paths:\n");
    for key in keys {
        let _ = writeln!(config, "  {key}: raw");
    }
    fs::write(&config_path, config).unwrap();
}

/// A registered file is served by the doc listing: it lists as a doc with
/// its own path, never under `unimported`, while a frontmatter-less file
/// under the docs tree keeps reporting as unimported.
#[test]
fn a_registered_file_lists_as_a_doc_and_never_as_unimported() {
    let vault = init_vault("registered-listing");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n\nAuthored body.\n").unwrap();
    let legacy = vault.docs_dir().join("legacy.md");
    fs::write(&legacy, "# Legacy\n\nOld body.\n").unwrap();
    register_raw_keys(&vault, &["README.md"]);

    let report = doc::list_docs(&vault, None).unwrap();
    let listed: Vec<&std::path::Path> = report.docs.iter().map(|doc| doc.path.as_path()).collect();
    assert_eq!(
        listed,
        vec![readme.as_path()],
        "the register entry is a doc row with its own path"
    );
    assert_eq!(
        report.unimported.len(),
        1,
        "the docs-tree file keeps its classification: {:?}",
        report.unimported
    );
    assert_eq!(report.unimported[0].path, legacy);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    fs::remove_dir_all(&vault.root).ok();
}

/// The `--type` filter reads the reported type: the entry's declared type
/// serves a registered file, a stale frontmatter block decides neither the
/// classification nor the filter, and docs-tree rows keep filtering by
/// their frontmatter type.
#[test]
fn the_type_filter_reads_the_reported_type_of_a_registered_entry() {
    let vault = init_vault("registered-type-filter");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n\nAuthored body.\n").unwrap();
    let guide = vault.root.join("GUIDE.md");
    fs::write(
        &guide,
        "---\ntype: adr\ntitle: Guide\n---\n\n# Guide\n\nAuthored body.\n",
    )
    .unwrap();
    register_raw_keys(&vault, &["README.md", "GUIDE.md"]);
    let docs_doc = doc::create_doc(&vault, "doc", "Docs Doc", None).unwrap();

    let raw = doc::list_docs(&vault, Some("raw")).unwrap();
    let listed: Vec<&std::path::Path> = raw.docs.iter().map(|doc| doc.path.as_path()).collect();
    assert_eq!(
        listed,
        vec![guide.as_path(), readme.as_path()],
        "the declared type serves both entries, sorted by path"
    );
    assert!(raw.unimported.is_empty(), "{:?}", raw.unimported);

    let adr = doc::list_docs(&vault, Some("adr")).unwrap();
    assert!(
        adr.docs.is_empty(),
        "the stale frontmatter type decides nothing: {:?}",
        adr.docs
            .iter()
            .map(|doc| doc.path.display().to_string())
            .collect::<Vec<_>>()
    );

    let docs = doc::list_docs(&vault, Some("doc")).unwrap();
    assert_eq!(docs.docs.len(), 1, "{:?}", docs.docs);
    assert_eq!(docs.docs[0].path, docs_doc.path);
    fs::remove_dir_all(&vault.root).ok();
}

/// The import id check keeps reading the docs-tree namespace: a registered
/// file's stale frontmatter id claims nothing, while a docs-tree document
/// still claims one.
#[test]
fn the_import_id_check_is_unmoved_by_a_registered_file() {
    let vault = init_vault("registered-import-id");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let readme = vault.root.join("README.md");
    fs::write(
        &readme,
        "---\nid: NASK-rec001\ntype: adr\ntitle: Readme\n\
         created: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n\
         # Readme\n\nAuthored body.\n",
    )
    .unwrap();
    register_raw_keys(&vault, &["README.md"]);

    // A foreign docs-tree file declaring the same id: the register entry
    // does not claim it, so the import keeps the id.
    let foreign = vault.docs_dir().join("note.md");
    fs::write(
        &foreign,
        "---\nid: NASK-rec001\ntype: doc\ntitle: Note\n---\n\n# Note\n",
    )
    .unwrap();
    doc::import_doc(&vault, &foreign, false).unwrap();
    let imported = imported_text(&vault, &foreign);
    assert_eq!(
        frontmatter_id(&imported),
        Some("NASK-rec001".to_string()),
        "the register's stale id claims nothing: {imported}"
    );

    // The docs tree still does: the next file declaring the same id gets a
    // fresh one.
    let second = vault.docs_dir().join("second.md");
    fs::write(
        &second,
        "---\nid: NASK-rec001\ntype: doc\ntitle: Second\n---\n\n# Second\n",
    )
    .unwrap();
    match doc::import_doc(&vault, &second, false).unwrap() {
        doc::ImportOutcome::Converted { added, .. } => assert!(
            added.iter().any(|key| key == "id"),
            "a docs-tree document still claims its id: {added:?}"
        ),
        other => panic!("expected a conversion, got {other:?}"),
    }
    let second_text = imported_text(&vault, &second);
    assert_ne!(
        frontmatter_id(&second_text),
        Some("NASK-rec001".to_string()),
        "the claimed id is replaced: {second_text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// One listing, one spelling: under a symlinked vault root the docs-tree
/// path and the register path both carry the vault's own spelling, and
/// `read` addresses the same file the listing reports.
#[cfg(unix)]
#[test]
fn a_mixed_listing_reports_one_path_spelling_under_a_symlinked_root() {
    use std::os::unix::fs::symlink;

    let vault = init_vault("registered-spelling");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let readme = vault.root.join("README.md");
    fs::write(&readme, "# Readme\n\nAuthored body.\n").unwrap();
    let docs_doc = doc::create_doc(&vault, "doc", "Docs Doc", None).unwrap();
    register_raw_keys(&vault, &["README.md"]);

    let link = vault.root.with_file_name(format!(
        "{}-link",
        vault.root.file_name().unwrap().to_string_lossy()
    ));
    if symlink(&vault.root, &link).is_err() {
        fs::remove_dir_all(&vault.root).ok();
        return;
    }
    let linked = Vault::discover(&link).expect("discover through the link");
    let relative = docs_doc
        .path
        .strip_prefix(&vault.root)
        .expect("the docs doc lives under the vault root")
        .to_path_buf();

    let report = doc::list_docs(&linked, None).unwrap();
    let listed: Vec<&std::path::Path> = report.docs.iter().map(|doc| doc.path.as_path()).collect();
    assert_eq!(
        listed.len(),
        2,
        "the docs doc and the register entry: {listed:?}"
    );
    for path in &listed {
        assert!(
            path.starts_with(&linked.root),
            "one spelling — the vault's own: {}",
            path.display()
        );
    }
    assert!(
        listed
            .iter()
            .any(|path| *path == linked.root.join("README.md")),
        "the register path carries the vault's spelling: {listed:?}"
    );
    assert!(
        listed
            .iter()
            .any(|path| *path == linked.root.join(&relative)),
        "the docs-tree path carries it too: {listed:?}"
    );

    let shown = doc::read_doc(&linked, "README").expect("read serves the register entry");
    assert_eq!(
        shown.path,
        linked.root.join("README.md"),
        "read and the listing agree on the spelling"
    );
    fs::remove_dir_all(&vault.root).ok();
    let _ = fs::remove_file(&link);
}

// ---------------------------------------------------------------------------
// Entry creation: the register route of `doc import`, D6's clauses, the
// ambiguity report, and `doc unmanage`.
// ---------------------------------------------------------------------------

/// Write `relative` under the vault root (creating parents) and return the
/// path.
fn write_tree_file(root: &std::path::Path, relative: &str, body: &str) -> std::path::PathBuf {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, body).unwrap();
    path
}

fn config_text(vault: &Vault) -> String {
    fs::read_to_string(vault.root.join(".nask/nask.yaml")).unwrap()
}

/// Whether git is installed — the ignore clause needs a repository to
/// answer from.
fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// `git init` in the fixture root.
fn git_init(root: &std::path::Path) {
    let status = std::process::Command::new("git")
        .current_dir(root)
        .args(["init", "-q"])
        .status()
        .expect("git init");
    assert!(status.success(), "git init must succeed");
}

/// The known-surface table the config seam validates a candidate against.
fn gating_annotations() -> Vec<nask_core::tool_filter::ToolAnnotation> {
    [("read", false), ("edit", true), ("config_set", false)]
        .into_iter()
        .map(
            |(name, destructive)| nask_core::tool_filter::ToolAnnotation {
                name: name.to_string(),
                destructive,
            },
        )
        .collect()
}

fn register_entry(
    vault: &Vault,
    input: &str,
    requested_type: Option<&str>,
    dry_run: bool,
) -> Result<doc::RegisterImportOutcome, DocError> {
    let target = doc::resolve_import(vault, input).unwrap();
    assert_eq!(
        target.route,
        doc::ImportRoute::Register,
        "{input:?} takes the register route"
    );
    doc::import_register_entry(
        vault,
        &target.path,
        doc::ImportOptions {
            dry_run,
            ..doc::ImportOptions::default()
        },
        requested_type,
        &gating_annotations(),
    )
}

fn declared_type_of(vault: &Vault, key: &str) -> Option<String> {
    nask_core::config::managed_paths_register(&config_text(vault))
        .get(key)
        .map(|entry| entry.declared_type.clone())
}

#[test]
fn importing_a_root_readme_registers_it_as_raw_and_reports_the_route() {
    let vault = init_vault("entry-import-readme");
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();

    // The docs tree is the frontmatter route; the repository root is not
    // under it, so the same op takes the register route and says so.
    assert_eq!(
        doc::resolve_import(&vault, "README.md").unwrap().route,
        doc::ImportRoute::Register
    );

    let outcome = register_entry(&vault, "README.md", None, false).unwrap();
    match outcome {
        doc::RegisterImportOutcome::Registered {
            key,
            declared_type,
            collision,
            ..
        } => {
            assert_eq!(key, "README.md");
            assert_eq!(declared_type, "raw");
            assert!(collision.is_none(), "a unique stem collides with nothing");
        }
        doc::RegisterImportOutcome::AlreadyManaged | doc::RegisterImportOutcome::Updated { .. } => {
            panic!("expected a register entry")
        }
    }
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the imported file is byte-identical"
    );
    assert_eq!(
        declared_type_of(&vault, "README.md").as_deref(),
        Some("raw")
    );
    assert_eq!(
        nask_core::target::register_membership(&vault, &path),
        nask_core::target::RegisterMembership::Registered
    );
    assert_eq!(
        doc::resolve_import(&vault, "README.md").unwrap().route,
        doc::ImportRoute::Register
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn reimporting_the_same_entry_is_a_no_op_reporting_already_managed() {
    let vault = init_vault("entry-reimport");
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();
    register_entry(&vault, "README.md", None, false).unwrap();
    let after_first = config_text(&vault);

    for requested in [None, Some("raw")] {
        let outcome = register_entry(&vault, "README.md", requested, false).unwrap();
        assert_eq!(
            outcome,
            doc::RegisterImportOutcome::AlreadyManaged,
            "the same path with the same type is the idempotent no-op"
        );
    }
    assert_eq!(
        config_text(&vault),
        after_first,
        "a no-op re-import writes nothing"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the file is byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_fresh_import_declares_any_type_the_schema_knows() {
    let vault = init_vault("entry-any-type");
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();

    let outcome = register_entry(&vault, "README.md", Some("readme"), false).unwrap();
    match outcome {
        doc::RegisterImportOutcome::Registered {
            key, declared_type, ..
        } => {
            assert_eq!(key, "README.md");
            assert_eq!(declared_type, "readme");
        }
        other => panic!("expected a register entry, got {other:?}"),
    }
    assert_eq!(
        declared_type_of(&vault, "README.md").as_deref(),
        Some("readme")
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn reimporting_with_a_different_type_updates_the_entry_and_leaves_the_file_untouched() {
    let vault = init_vault("entry-type-change");
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();
    register_entry(&vault, "README.md", None, false).unwrap();

    let outcome = register_entry(&vault, "README.md", Some("readme"), false).unwrap();
    assert_eq!(
        outcome,
        doc::RegisterImportOutcome::Updated {
            key: "README.md".to_string(),
            declared_type: "readme".to_string(),
            previous_type: "raw".to_string(),
        }
    );
    assert_eq!(
        declared_type_of(&vault, "README.md").as_deref(),
        Some("readme"),
        "the entry's literal value is updated"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the file is byte-identical across a type change"
    );
    let outcome = register_entry(&vault, "README.md", Some("readme"), false).unwrap();
    assert_eq!(
        outcome,
        doc::RegisterImportOutcome::AlreadyManaged,
        "the same type again is the idempotent no-op"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_type_change_preserves_comments_and_unrelated_keys_in_the_config() {
    let vault = init_vault("entry-type-change-comments");
    fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
    fs::write(vault.root.join("WEIRD.md"), "# Weird\n").unwrap();
    fs::write(vault.root.join("NOTES.md"), "# Notes\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!(
            "{config}# Keep this comment.\nauthor: kept\nmanaged_paths:\n  README.md: raw\n  \
             WEIRD.md: raw\n  NOTES.md: raw\n"
        ),
    )
    .unwrap();

    register_entry(&vault, "README.md", Some("readme"), false).unwrap();
    let after = fs::read_to_string(&config_path).unwrap();
    assert!(after.contains("# Keep this comment."), "{after}");
    assert!(after.contains("author: kept"), "{after}");
    assert!(after.contains("  README.md: readme"), "{after}");
    assert!(after.contains("  WEIRD.md: raw"), "{after}");
    assert!(after.contains("  NOTES.md: raw"), "{after}");
    let readme = after.find("README.md").unwrap();
    let weird = after.find("WEIRD.md").unwrap();
    let notes = after.find("NOTES.md").unwrap();
    assert!(
        readme < weird && weird < notes,
        "declaration order preserved: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_dry_run_type_change_writes_nothing_and_reports_the_would_be_update() {
    let vault = init_vault("entry-type-change-dry");
    fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
    register_entry(&vault, "README.md", None, false).unwrap();
    let before = config_text(&vault);

    let outcome = register_entry(&vault, "README.md", Some("readme"), true).unwrap();
    assert_eq!(
        outcome,
        doc::RegisterImportOutcome::Updated {
            key: "README.md".to_string(),
            declared_type: "readme".to_string(),
            previous_type: "raw".to_string(),
        }
    );
    assert_eq!(config_text(&vault), before, "a dry run writes nothing");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_unknown_type_on_the_register_route_is_refused_naming_the_valid_types() {
    let vault = init_vault("entry-type-unknown");
    fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
    let error = register_entry(&vault, "README.md", Some("no-such-type"), false)
        .expect_err("an unknown type is refused");
    let message = error.to_string();
    assert!(
        message.contains("unknown doc type: no-such-type"),
        "{message}"
    );
    assert!(message.contains("valid types:"), "{message}");
    assert!(
        nask_core::config::managed_paths_register(&config_text(&vault))
            .get("README.md")
            .is_none(),
        "the refusal wrote no entry"
    );

    register_entry(&vault, "README.md", None, false).unwrap();
    let error = register_entry(&vault, "README.md", Some("no-such-type"), false)
        .expect_err("an unknown type is refused for an existing entry too");
    assert!(error.to_string().contains("unknown doc type: no-such-type"));
    assert_eq!(
        declared_type_of(&vault, "README.md").as_deref(),
        Some("raw"),
        "the existing entry keeps its declared type"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_types_bug_report_config_is_refused_with_the_retired_name_remedy() {
    let vault = init_vault("doc-types-bug-report-retired");
    let config_path = vault.root.join(".nask/nask.yaml");
    let original = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!(
            "{original}doc_types:\n  bug-report:\n    fields:\n      title:\n        \
             kind: mandatory\n"
        ),
    )
    .unwrap();
    let expected = "doc_types.bug-report: \"bug-report\" is a retired doc type name — bug \
                    reports are tracker issues; remove it from .nask/nask.yaml";

    let err = doc::load_schema(&vault).expect_err("the retired override is refused");
    assert!(
        err.to_string().contains(expected),
        "load_schema names the retirement: {err}"
    );
    let err = nask_core::validate::validate_run(
        &vault,
        &nask_core::validate::ValidateOptions {
            paths: &[],
            findings_only: false,
        },
    )
    .expect_err("validate fails while the block is present");
    assert!(err.to_string().contains(expected), "{err}");
    let err = doc::create_doc(&vault, "doc", "Blocked", None).expect_err("create fails");
    assert!(err.to_string().contains(expected), "{err}");
    let err = doc::list_docs(&vault, None).expect_err("list fails");
    assert!(err.to_string().contains(expected), "{err}");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let foreign = vault.docs_dir().join("foreign.md");
    fs::write(&foreign, "# Foreign\n").unwrap();
    let err = doc::import_doc(&vault, &foreign, false).expect_err("import fails");
    assert!(err.to_string().contains(expected), "{err}");
    let err = nask_core::resources::read_resource_uri(&vault, "nask://schema")
        .expect_err("the schema resource fails");
    assert!(err.to_string().contains(expected), "{err}");
    let run = nask_core::doctor::doctor_run(
        &vault,
        &nask_core::doctor::DoctorOptions {
            paths: &[],
            only: &[],
            fix: false,
            dry_run: false,
            skeleton_only: false,
            annotations: &[],
        },
    )
    .unwrap();
    let schema_event = run
        .events
        .iter()
        .find(|event| event.id == "schema")
        .expect("schema check event");
    assert!(
        schema_event
            .lines
            .iter()
            .any(|line| line.starts_with("schema: broken (") && line.contains(expected)),
        "doctor reports schema: broken: {:?}",
        schema_event.lines
    );

    // Recovery: removing the block restores the schema-backed operations.
    fs::write(&config_path, original).unwrap();
    assert!(
        doc::load_schema(&vault)
            .unwrap()
            .doc_types
            .contains_key("doc")
    );
    let created = doc::create_doc(&vault, "doc", "Recovered", None).unwrap();
    assert!(created.path.is_file());
    let run = nask_core::validate::validate_run(
        &vault,
        &nask_core::validate::ValidateOptions {
            paths: &[],
            findings_only: true,
        },
    )
    .expect("validate recovers");
    let recovered = run
        .findings
        .iter()
        .find(|report| report.path.ends_with("recovered.md"));
    assert!(
        recovered.is_none_or(|report| report
            .findings
            .iter()
            .all(|finding| finding.rule != "SCHEMA")),
        "the recovered doc has no schema finding: {recovered:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn disabled_templates_bug_report_config_is_refused_with_the_retired_name_remedy() {
    let vault = init_vault("disabled-templates-bug-report-retired");
    let config_path = vault.root.join(".nask/nask.yaml");
    let original = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{original}disabled_templates:\n  - bug-report\n"),
    )
    .unwrap();
    let expected = "disabled_templates: \"bug-report\" is a retired doc type name — bug reports \
                    are tracker issues; remove it from .nask/nask.yaml";

    let parsed = nask_core::template::disabled_templates_from_config(
        &fs::read_to_string(&config_path).unwrap(),
    )
    .expect_err("the retired name is refused");
    assert!(parsed.to_string().contains(expected), "{parsed}");

    // Blast radius: template-backed doc create without a body override,
    // template-backed issue create, and the resource listing all fail.
    let err = doc::create_doc(&vault, "doc", "Blocked", None).expect_err("create fails");
    assert!(err.to_string().contains(expected), "{err}");
    let err = nask_core::template::resolve_issue_template(&vault, "task")
        .expect_err("issue template resolution fails");
    assert!(err.to_string().contains(expected), "{err}");
    let err = nask_core::resources::resource_listing(&vault).expect_err("listing fails");
    assert!(err.to_string().contains(expected), "{err}");
    let err = nask_core::resources::template_resource_names(
        &vault,
        nask_core::template::TemplateSide::Docs,
    )
    .expect_err("template names fail");
    assert!(err.to_string().contains(expected), "{err}");

    // A body override resolves no template and is unaffected.
    let created = doc::create_doc_with(
        &vault,
        "doc",
        "Body override",
        Some("# Body override\n"),
        None,
    )
    .expect("the body override bypasses template resolution");
    assert!(created.path.is_file());

    // Recovery: removing the entry restores listing and template-backed create.
    fs::write(&config_path, original).unwrap();
    let listing = nask_core::resources::resource_listing(&vault).expect("listing recovers");
    assert!(
        listing
            .iter()
            .any(|entry| entry.uri == "nask://template/docs/doc"),
        "the doc template is listed again"
    );
    let created = doc::create_doc(&vault, "doc", "Recovered", None).expect("create recovers");
    assert!(created.path.is_file());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_type_change_to_a_type_with_a_mandatory_field_succeeds_and_validation_reports_it() {
    let vault = init_vault("entry-type-change-mandatory");
    let config_path = vault.root.join(".nask/nask.yaml");
    let mut config = fs::read_to_string(&config_path).unwrap();
    config.push_str(
        "doc_types:\n  article:\n    fields:\n      title:\n        kind: mandatory\n      \
         owner:\n        kind: mandatory\n",
    );
    fs::write(&config_path, config).unwrap();
    let path = vault.root.join("ARTICLE.md");
    fs::write(&path, "# Article\n\nProse.\n").unwrap();
    register_entry(&vault, "ARTICLE.md", None, false).unwrap();

    let outcome = register_entry(&vault, "ARTICLE.md", Some("article"), false).unwrap();
    assert!(matches!(
        outcome,
        doc::RegisterImportOutcome::Updated { .. }
    ));
    let paths = [path];
    let run = nask_core::validate::validate_run(
        &vault,
        &nask_core::validate::ValidateOptions {
            paths: &paths,
            findings_only: false,
        },
    )
    .unwrap();
    assert!(
        run.violations
            .iter()
            .any(|violation| violation.contains("missing mandatory field: owner")),
        "validation reports the unrepresentable field loudly: {:?}",
        run.violations
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_import_that_shares_a_stem_reports_every_candidate_class_and_the_escapes() {
    let vault = init_vault("entry-stem-collision");
    fs::write(vault.root.join("README.md"), "# Root readme\n").unwrap();
    // A docs-tree document at another depth sharing the stem.
    write_tree_file(&vault.root, "docs/guides/README.md", "# Nested readme\n");
    // Another register key at another depth sharing the stem.
    write_tree_file(&vault.root, "notes/README.md", "# Notes readme\n");
    register_entry(&vault, "notes/README.md", None, false).unwrap();

    let outcome = register_entry(&vault, "README.md", None, false).unwrap();
    let doc::RegisterImportOutcome::Registered { collision, .. } = outcome else {
        panic!("expected a register entry, got {outcome:?}");
    };
    let collision = collision.expect("a shared stem is reported, not refused");
    assert_eq!(collision.stem, "README");
    assert_eq!(
        collision.bare_spelling,
        doc::BareSpelling::Ambiguous,
        "no issue id owns the bare spelling"
    );
    let classes: Vec<doc::StemCandidateClass> =
        collision.candidates.iter().map(|c| c.class).collect();
    assert!(
        classes.contains(&doc::StemCandidateClass::DocsTreeDoc),
        "the docs-tree class is listed: {collision:?}"
    );
    assert!(
        classes.contains(&doc::StemCandidateClass::RegisterKey),
        "the register class is listed: {collision:?}"
    );
    let escapes: Vec<&str> = collision
        .candidates
        .iter()
        .map(|candidate| candidate.escape.as_str())
        .collect();
    assert!(escapes.contains(&"docs/guides/README.md"), "{escapes:?}");
    assert!(escapes.contains(&"./notes/README.md"), "{escapes:?}");
    assert!(
        escapes.contains(&"./README.md"),
        "the importing file is in its own candidate set: {escapes:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_import_whose_stem_is_an_issue_id_reports_the_id_classes_and_the_citation() {
    let vault = init_vault("entry-id-collision");

    // A live issue id.
    let live = nask_core::issue::create_issue(&vault, "Live collision", None).unwrap();
    let live_key = format!("{}.md", live.id);
    fs::write(vault.root.join(&live_key), "# Live id file\n").unwrap();
    let outcome = register_entry(&vault, &live_key, None, false).unwrap();
    let doc::RegisterImportOutcome::Registered { collision, .. } = outcome else {
        panic!("expected a register entry, got {outcome:?}");
    };
    let collision = collision.expect("the live id is a candidate");
    assert_eq!(
        collision.bare_spelling,
        doc::BareSpelling::ResolvesCitation(live.id.clone()),
        "an id leg owns the bare spelling"
    );
    assert!(
        collision.candidates.iter().any(|candidate| candidate.class
            == doc::StemCandidateClass::LiveIssue
            && candidate.reference == live.id),
        "the live id is listed: {collision:?}"
    );
    assert!(
        collision.candidates.iter().any(|candidate| candidate.class
            == doc::StemCandidateClass::RegisterKey
            && candidate.escape == format!("./{live_key}")),
        "the file's own escape is listed: {collision:?}"
    );

    // An archived issue id: close the issue, compact it into the closed
    // archive, and import a file whose stem is the archived id.
    let archived = nask_core::issue::create_issue(&vault, "Archived collision", None).unwrap();
    let mut record = nask_core::issue::read_issue(&vault, &archived.id).unwrap();
    record.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    nask_core::issue::write_issue(&vault, &record).unwrap();
    nask_core::archive::archive_closed_issues(&vault, &[], false).unwrap();
    assert!(
        nask_core::archive::read_closed_archived(&vault, &archived.id)
            .unwrap()
            .is_some(),
        "the record lives in the closed archive"
    );
    let archived_key = format!("{}.md", archived.id);
    fs::write(vault.root.join(&archived_key), "# Archived id file\n").unwrap();
    let outcome = register_entry(&vault, &archived_key, None, false).unwrap();
    let doc::RegisterImportOutcome::Registered { collision, .. } = outcome else {
        panic!("expected a register entry, got {outcome:?}");
    };
    let collision = collision.expect("the archived id is a candidate");
    assert_eq!(
        collision.bare_spelling,
        doc::BareSpelling::ResolvesCitation(archived.id.clone()),
        "the archived id leg owns the bare spelling"
    );
    assert!(
        collision.candidates.iter().any(|candidate| candidate.class
            == doc::StemCandidateClass::ArchivedIssue
            && candidate.reference == archived.id),
        "the archived id is listed: {collision:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn unmanage_removes_the_entry_and_leaves_the_file_byte_identical() {
    let vault = init_vault("entry-unmanage");
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();
    register_entry(&vault, "README.md", None, false).unwrap();

    let report = doc::unmanage_doc(&vault, "README.md", &gating_annotations()).unwrap();
    assert_eq!(report.key, "README.md");
    assert_eq!(report.declared_type, "raw");
    assert_eq!(report.path, path, "the report names the file it left alone");
    assert_eq!(
        nask_core::target::register_membership(&vault, &path),
        nask_core::target::RegisterMembership::Unregistered,
        "the entry is gone"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the file is byte-identical"
    );
    assert!(path.is_file(), "the file is still in place");

    // A second unmanage has no entry to remove.
    let error = doc::unmanage_doc(&vault, "README.md", &gating_annotations()).unwrap_err();
    assert!(
        error.to_string().contains("managed_paths"),
        "the miss names the register: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_imported_entry_is_bounded_by_the_refusal_seam_it_was_created_under() {
    use nask_core::element_ops::{ElementOp, FrontmatterSetOp};

    let vault = init_vault("entry-bounded");
    let path = vault.root.join("README.md");
    let before = "# Readme\n\nBody prose.\n";
    fs::write(&path, before).unwrap();
    register_entry(&vault, "README.md", None, false).unwrap();

    // The gates the register shipped bound the entry the command created:
    // it reads as a doc, lists as a doc, and every write that would give
    // it nask metadata is refused.
    let read = doc::read_doc(&vault, "./README.md").unwrap();
    assert_eq!(read.path, path);
    let listed = doc::list_docs(&vault, None).unwrap();
    assert!(
        listed.docs.iter().any(|row| row.path == path),
        "the listing serves the imported entry"
    );

    let op = ElementOp::FrontmatterSet(FrontmatterSetOp {
        field: "title".to_string(),
        value: "Readme".to_string(),
        string: None,
    });
    let error = nask_core::unified::edit_elements(
        &vault,
        "./README.md",
        "",
        std::slice::from_ref(&op),
        false,
        false,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("registered file"),
        "the frontmatter op is refused: {error}"
    );
    let error = doc::delete_doc(&vault, "./README.md").unwrap_err();
    assert!(
        error.to_string().contains("registered file"),
        "delete is refused: {error}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "every refusal left the file byte-identical"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_register_patch_pins_a_key_whose_stem_contains_a_dot() {
    let vault = init_vault("entry-dotted-stem");
    let path = write_tree_file(&vault.root, "notes/README.v2.md", "# Readme v2\n");

    let outcome = register_entry(&vault, "notes/README.v2.md", None, false).unwrap();
    let doc::RegisterImportOutcome::Registered { key, .. } = outcome else {
        panic!("expected a register entry, got {outcome:?}");
    };
    assert_eq!(key, "notes/README.v2.md");

    // One literal key: the dotted-path splitter would have produced three
    // segments and a nested mapping instead.
    let register = nask_core::config::managed_paths_register(&config_text(&vault));
    assert_eq!(
        register.keys().collect::<Vec<&str>>(),
        vec!["notes/README.v2.md"],
        "the key is stored whole"
    );
    assert_eq!(
        nask_core::target::register_membership(&vault, &path),
        nask_core::target::RegisterMembership::Registered
    );
    let read = doc::read_doc(&vault, "./notes/README.v2.md").unwrap();
    assert_eq!(read.path, path);

    doc::unmanage_doc(&vault, "./notes/README.v2.md", &gating_annotations()).unwrap();
    assert!(
        nask_core::config::managed_paths_register(&config_text(&vault))
            .keys()
            .next()
            .is_none(),
        "the literal key is removed whole"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_refused_entry_import_leaves_no_entry_and_no_half_state() {
    let vault = init_vault("entry-no-half-state");
    write_tree_file(&vault.root, "README.md", "# Readme\n");
    write_tree_file(&vault.root, "notes/README.md", "# Notes readme\n");
    register_entry(&vault, "notes/README.md", None, false).unwrap();
    let before_config = config_text(&vault);

    // A gitignored path: refused at creation, and the register the command
    // already wrote is untouched.
    if !git_available() {
        return;
    }
    git_init(&vault.root);
    fs::write(vault.root.join(".gitignore"), "ignored.md\n").unwrap();
    write_tree_file(&vault.root, "ignored.md", "# Ignored\n");
    let error = register_entry(&vault, "ignored.md", None, false).unwrap_err();
    assert!(
        error.to_string().contains("gitignore"),
        "the refusal names the ignore rule: {error}"
    );
    assert_eq!(
        config_text(&vault),
        before_config,
        "a refused import writes no entry and leaves the existing register intact"
    );
    assert_eq!(
        nask_core::target::register_membership(&vault, &vault.root.join("ignored.md")),
        nask_core::target::RegisterMembership::Unregistered
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn entry_import_refuses_a_path_that_is_not_a_markdown_regular_file() {
    let vault = init_vault("entry-shape");
    let before_config = config_text(&vault);

    // A glob is not a path: one import names one file.
    let error = doc::resolve_import(&vault, "*.md").unwrap_err();
    assert!(
        error.to_string().contains("glob"),
        "the glob refusal names the pattern: {error}"
    );

    // Not a `.md` file.
    write_tree_file(&vault.root, "NOTES.txt", "text\n");
    let error = register_entry(&vault, "NOTES.txt", None, false).unwrap_err();
    assert!(error.to_string().contains(".md"), "{error}");

    // A missing path.
    let target = doc::resolve_import(&vault, "MISSING.md").unwrap_err();
    assert!(target.to_string().contains("MISSING.md"), "{target}");

    // A directory named like a markdown file.
    fs::create_dir_all(vault.root.join("folder.md")).unwrap();
    let error = register_entry(&vault, "folder.md", None, false).unwrap_err();
    assert!(
        error.to_string().contains("directory"),
        "the refusal names the directory: {error}"
    );

    // A file whose ancestor is not a directory.
    write_tree_file(&vault.root, "ancestor", "not a directory\n");
    let error = register_entry(&vault, "ancestor/child.md", None, false).unwrap_err();
    assert!(
        error.to_string().contains("ancestor"),
        "the refusal names the ancestor: {error}"
    );

    assert_eq!(config_text(&vault), before_config, "nothing was written");
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn entry_import_refuses_a_symlinked_component_below_the_root() {
    use std::os::unix::fs::symlink;

    let vault = init_vault("entry-symlink");
    let before_config = config_text(&vault);

    // A symlinked file.
    write_tree_file(&vault.root, "real.md", "# Real\n");
    symlink(vault.root.join("real.md"), vault.root.join("link.md")).unwrap();
    let error = register_entry(&vault, "link.md", None, false).unwrap_err();
    assert!(
        error.to_string().contains("symlink"),
        "the file-level refusal names the symlink: {error}"
    );

    // A file under a symlinked directory.
    write_tree_file(&vault.root, "elsewhere/README.md", "# Elsewhere\n");
    symlink(vault.root.join("elsewhere"), vault.root.join("linked")).unwrap();
    let error = register_entry(&vault, "linked/README.md", None, false).unwrap_err();
    assert!(
        error.to_string().contains("symlink"),
        "the component-level refusal names the symlink: {error}"
    );

    assert_eq!(config_text(&vault), before_config, "nothing was written");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn entry_import_refuses_a_parent_component_and_a_path_outside_the_root() {
    let vault = init_vault("entry-traversal");
    let before_config = config_text(&vault);
    write_tree_file(&vault.root, "notes/README.md", "# Notes\n");

    let error = doc::resolve_import(&vault, "notes/../README.md").unwrap_err();
    assert!(
        error.to_string().contains(".."),
        "the `..` component is refused by name: {error}"
    );

    let outside = nask_core::test_support::scratch_path(format!(
        "nask-entry-outside-{}-outside.md",
        std::process::id()
    ));
    fs::write(&outside, "# Outside\n").unwrap();
    let error = doc::resolve_import(&vault, &outside.display().to_string()).unwrap_err();
    assert!(
        error.to_string().contains("outside the vault root"),
        "an outside path is refused by name: {error}"
    );
    assert_eq!(config_text(&vault), before_config, "nothing was written");
    fs::remove_dir_all(&vault.root).ok();
    let _ = fs::remove_file(&outside);
}

#[test]
fn entry_import_refuses_the_storage_set_and_routes_the_content_roots() {
    let vault = init_vault("entry-storage");
    let before_config = config_text(&vault);
    write_tree_file(&vault.root, "docs/templates/tpl.md", "# Template\n");
    write_tree_file(&vault.root, "docs/.trash/gone.md", "# Gone\n");
    write_tree_file(&vault.root, "issues/.archive/record.md", "# Record\n");
    write_tree_file(&vault.root, ".nask/managed.md", "# Internal\n");

    for (input, expected) in [
        ("docs/templates/tpl.md", "templates"),
        ("docs/.trash/gone.md", "trash"),
        ("issues/.archive/record.md", "archive"),
        (".nask/managed.md", ".nask"),
    ] {
        let error = doc::resolve_import(&vault, input).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains(expected),
            "the storage refusal for {input:?} names {expected:?}: {message}"
        );
    }

    // The issues tree is an issue, never an import.
    let issue = nask_core::issue::create_issue(&vault, "Seed", None).unwrap();
    let issue_path = format!("issues/{}/{}-{}.md", issue.status, issue.id, issue.slug);
    let error = doc::resolve_import(&vault, &issue_path).unwrap_err();
    assert!(
        error.to_string().contains("issue"),
        "the issues tree is refused as an issue: {error}"
    );

    // The docs tree stays the frontmatter route.
    write_tree_file(&vault.root, "docs/guides/guide.md", "# Guide\n");
    assert_eq!(
        doc::resolve_import(&vault, "docs/guides/guide.md")
            .unwrap()
            .route,
        doc::ImportRoute::Frontmatter
    );
    assert_eq!(
        doc::resolve_import(&vault, "guides/guide.md")
            .unwrap()
            .route,
        doc::ImportRoute::Frontmatter,
        "the legacy docs-relative spelling keeps its meaning"
    );

    assert_eq!(config_text(&vault), before_config, "nothing was written");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn entry_import_refuses_a_case_only_twin_of_an_existing_key() {
    let vault = init_vault("entry-case-twin");
    write_tree_file(&vault.root, "README.md", "# Readme\n");
    register_entry(&vault, "README.md", None, false).unwrap();
    let before_config = config_text(&vault);

    write_tree_file(&vault.root, "readme.md", "# Lowercase readme\n");
    let error = register_entry(&vault, "readme.md", None, false).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("ASCII case"),
        "the refusal names the case rule: {message}"
    );
    assert!(message.contains("README.md"), "{message}");
    assert_eq!(
        config_text(&vault),
        before_config,
        "the twin was not registered"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_two_spellings_of_one_stem_are_an_ambiguity_and_the_paths_are_the_legs() {
    let vault = init_vault("entry-two-spellings");
    fs::write(vault.root.join("README.md"), "# Root readme\n").unwrap();
    write_tree_file(&vault.root, "docs/README.md", "# Docs readme\n");

    // A bare name that names two different files is refused, naming both
    // spellings rather than picking one.
    let error = doc::resolve_import(&vault, "README.md").unwrap_err();
    let message = error.to_string();
    assert!(message.contains("two files"), "{message}");
    assert!(message.contains("docs/README.md"), "{message}");

    // The explicit path legs name each file.
    let root = doc::resolve_import(&vault, "./README.md").unwrap();
    assert_eq!(root.path, vault.root.join("README.md"));
    assert_eq!(root.route, doc::ImportRoute::Register);
    let docs = doc::resolve_import(&vault, "docs/README.md").unwrap();
    assert_eq!(docs.path, vault.docs_dir().join("README.md"));
    assert_eq!(docs.route, doc::ImportRoute::Frontmatter);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_dry_run_entry_import_writes_nothing_and_reports_the_state_it_would_create() {
    let vault = init_vault("entry-dry-run");
    fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
    write_tree_file(&vault.root, "docs/guides/README.md", "# Nested\n");
    let before_config = config_text(&vault);

    let outcome = register_entry(&vault, "./README.md", None, true).unwrap();
    let doc::RegisterImportOutcome::Registered { key, collision, .. } = outcome else {
        panic!("a dry run still reports the registration it would write: {outcome:?}");
    };
    assert_eq!(key, "README.md");
    assert_eq!(
        config_text(&vault),
        before_config,
        "a dry run writes no entry"
    );
    assert_eq!(
        nask_core::target::register_membership(&vault, &vault.root.join("README.md")),
        nask_core::target::RegisterMembership::Unregistered
    );
    // The collision is computed against the state the write would create,
    // so the importing file is in its own candidate set.
    let collision = collision.expect("the preview names the collision it would create");
    assert!(
        collision.candidates.iter().any(|candidate| candidate.class
            == doc::StemCandidateClass::RegisterKey
            && candidate.escape == "./README.md"),
        "{collision:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_entry_import_refuses_section_backfill_and_a_content_root_handed_to_it() {
    let vault = init_vault("entry-guards");
    fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
    write_tree_file(&vault.root, "docs/guide.md", "# Guide\n");
    let before_config = config_text(&vault);

    // The body of an in-place file is never written, so a section backfill
    // has nothing to act on.
    let error = doc::import_register_entry(
        &vault,
        &vault.root.join("README.md"),
        doc::ImportOptions {
            skeleton_only: true,
            ..doc::ImportOptions::default()
        },
        None,
        &gating_annotations(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("never written"),
        "the refusal states the reason: {error}"
    );

    // A direct caller cannot register a docs-tree file: that route is the
    // frontmatter import.
    let error = doc::import_register_entry(
        &vault,
        &vault.docs_dir().join("guide.md"),
        doc::ImportOptions::default(),
        None,
        &gating_annotations(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("frontmatter import"),
        "the refusal names the route the path takes: {error}"
    );
    assert_eq!(config_text(&vault), before_config, "nothing was written");
    fs::remove_dir_all(&vault.root).ok();
}

/// Routing is a property of where the file really is: reached through a
/// symlinked vault root, an absolute docs-tree path still takes the
/// frontmatter route and an absolute out-of-root path still takes the
/// register route, with the key in the vault's own spelling.
#[cfg(unix)]
#[test]
fn an_entry_import_routes_by_canonical_location_under_a_symlinked_root() {
    use std::os::unix::fs::symlink;

    let vault = init_vault("entry-linked-root");
    write_tree_file(&vault.root, "README.md", "# Readme\n");
    write_tree_file(&vault.root, "docs/guides/guide.md", "# Guide\n");
    let link = vault.root.with_file_name(format!(
        "{}-link",
        vault.root.file_name().unwrap().to_string_lossy()
    ));
    if symlink(&vault.root, &link).is_err() {
        fs::remove_dir_all(&vault.root).ok();
        return;
    }
    let linked = Vault::discover(&link).expect("discover through the link");

    let docs = linked.docs_dir().join("guides/guide.md");
    let resolved = doc::resolve_import(&linked, &docs.display().to_string()).unwrap();
    assert_eq!(
        resolved.route,
        doc::ImportRoute::Frontmatter,
        "a docs-tree path stays the frontmatter route: {resolved:?}"
    );

    let root_file = linked.root.join("README.md");
    let resolved = doc::resolve_import(&linked, &root_file.display().to_string()).unwrap();
    assert_eq!(resolved.route, doc::ImportRoute::Register);
    let outcome = doc::import_register_entry(
        &linked,
        &resolved.path,
        doc::ImportOptions::default(),
        None,
        &gating_annotations(),
    )
    .unwrap();
    let doc::RegisterImportOutcome::Registered { key, .. } = outcome else {
        panic!("the linked vault registers the file: {outcome:?}");
    };
    assert_eq!(key, "README.md", "the key carries the vault's spelling");

    let _ = fs::remove_file(&link);
    fs::remove_dir_all(&vault.root).ok();
}

/// A file that already carries its own frontmatter block at byte 0 has a
/// second identity: the import refuses it, names the block's first key and
/// both remedies, and writes nothing. The check is position-aware, so a
/// fenced example containing `---` further down is body content.
#[test]
fn entry_import_refuses_a_file_carrying_a_frontmatter_block_at_byte_zero() {
    let vault = init_vault("entry-frontmatter-block");
    let before_config = config_text(&vault);
    let path = write_tree_file(
        &vault.root,
        "FOREIGN.md",
        "---\ntype: doc\ntitle: Foreign\n---\n\n# Body\n",
    );

    let error = doc::import_register_entry(
        &vault,
        &path,
        doc::ImportOptions::default(),
        None,
        &gating_annotations(),
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("frontmatter block at byte 0"),
        "the refusal names the block: {message}"
    );
    assert!(message.contains("type"), "and its first key: {message}");
    assert!(
        message.contains("remove the block") && message.contains("docs tree"),
        "both remedies are named: {message}"
    );
    assert_eq!(config_text(&vault), before_config, "nothing was written");

    // A fenced example is body content, not a frontmatter block.
    let fenced = write_tree_file(
        &vault.root,
        "FENCED.md",
        "# Readme\n\n```yaml\n---\ntype: doc\n---\n```\n",
    );
    let outcome = doc::import_register_entry(
        &vault,
        &fenced,
        doc::ImportOptions::default(),
        None,
        &gating_annotations(),
    )
    .unwrap();
    assert!(
        matches!(outcome, doc::RegisterImportOutcome::Registered { .. }),
        "a fenced example imports: {outcome:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A file whose own name carries a bracket is a file, not a pattern: the
/// path resolves, registers, and round-trips through the config patch with
/// its characters intact.
#[test]
fn a_bracketed_file_name_is_a_path_not_a_pattern() {
    let vault = init_vault("entry-bracketed-name");
    write_tree_file(&vault.root, "NOTE [draft].md", "# Draft note\n");

    let outcome = register_entry(&vault, "NOTE [draft].md", None, false).unwrap();
    let doc::RegisterImportOutcome::Registered { key, .. } = outcome else {
        panic!("a bracketed file name imports: {outcome:?}");
    };
    assert_eq!(
        key, "NOTE [draft].md",
        "the key round-trips through the patch with its characters intact"
    );
    assert_eq!(
        declared_type_of(&vault, "NOTE [draft].md").as_deref(),
        Some("raw")
    );
    assert_eq!(
        nask_core::target::register_membership(&vault, &vault.root.join("NOTE [draft].md")),
        nask_core::target::RegisterMembership::Registered
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The import and unmanage seams: each route's refusal ownership, a stale
// entry as the remedy, and a completed write that never reports failure.
// ---------------------------------------------------------------------------

/// A declared type names an in-place entry's type. A docs-tree file takes
/// its type from its own frontmatter (or the `raw` caliber), so the
/// argument is refused rather than accepted and ignored — and no byte of
/// the file changes.
#[test]
fn a_declared_type_on_the_frontmatter_route_is_refused_not_ignored() {
    let vault = init_vault("fix-frontmatter-type");
    let path = write_tree_file(&vault.root, "docs/guides/guide.md", "# Guide\n\nBody.\n");
    let before = fs::read_to_string(&path).unwrap();

    let error = doc::import_frontmatter_entry(
        &vault,
        &path,
        doc::ImportOptions::default(),
        Some("adr"),
        "",
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("in the docs tree"),
        "the refusal names the route the file takes: {message}"
    );
    assert!(
        message.contains("frontmatter"),
        "and where the type comes from: {message}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        before,
        "the file is byte-identical: no frontmatter was written"
    );

    // Without the argument the route converts as it always did.
    let outcome =
        doc::import_frontmatter_entry(&vault, &path, doc::ImportOptions::default(), None, "")
            .unwrap();
    assert!(matches!(outcome, doc::ImportOutcome::Converted { .. }));
    fs::remove_dir_all(&vault.root).ok();
}

/// `doc unmanage` removes a stale entry in either spelling: the entry is the
/// remedy, so an absent file must not fail containment.
#[test]
fn unmanage_removes_a_stale_entry_in_both_spellings() {
    let vault = init_vault("fix-unmanage-stale");
    write_tree_file(&vault.root, "notes/README.md", "# Notes readme\n");
    register_entry(&vault, "notes/README.md", None, false).unwrap();
    fs::remove_file(vault.root.join("notes/README.md")).unwrap();

    // The absolute spelling of the entry's path, whose file is gone.
    let report = doc::unmanage_doc(
        &vault,
        &vault.root.join("notes/README.md").display().to_string(),
        &gating_annotations(),
    )
    .unwrap();
    assert_eq!(report.key, "notes/README.md");
    assert_eq!(
        nask_core::config::managed_paths_register(&config_text(&vault))
            .keys()
            .next(),
        None,
        "the stale entry is gone"
    );

    // The relative spelling, on a second entry.
    write_tree_file(&vault.root, "GONE.md", "# Gone\n");
    register_entry(&vault, "GONE.md", None, false).unwrap();
    fs::remove_file(vault.root.join("GONE.md")).unwrap();
    let report = doc::unmanage_doc(&vault, "./GONE.md", &gating_annotations()).unwrap();
    assert_eq!(report.key, "GONE.md");
    fs::remove_dir_all(&vault.root).ok();
}

/// The register route refuses a file whose frontmatter opener never closes:
/// the entry would be unreadable on every surface, so it is refused before
/// the write, matching the docs-tree route, and nothing is registered.
#[test]
fn entry_import_refuses_an_unterminated_frontmatter_opener() {
    let vault = init_vault("fix-unterminated");
    let before_config = config_text(&vault);
    let path = write_tree_file(
        &vault.root,
        "UNTERM.md",
        "---\ntitle: Unterminated\n\n# Body\n",
    );

    let error = doc::import_register_entry(
        &vault,
        &path,
        doc::ImportOptions::default(),
        None,
        &gating_annotations(),
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("---"),
        "the refusal names the opener it never closes: {message}"
    );
    assert_eq!(config_text(&vault), before_config, "nothing was registered");
    assert_eq!(
        nask_core::target::register_membership(&vault, &path),
        nask_core::target::RegisterMembership::Unregistered
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A register key whose stem is a docs-tree document's frontmatter id is the
/// third id leg: the bare spelling resolves that citation, and the report
/// names the document and its path escape.
#[test]
fn an_import_whose_stem_is_a_doc_frontmatter_id_reports_the_class() {
    let vault = init_vault("fix-doc-id-leg");
    let created = doc::create_doc(&vault, "doc", "Identity doc", None).unwrap();
    let id = doc::read_doc(&vault, &created.path.display().to_string())
        .unwrap()
        .field_str("id")
        .expect("the created doc carries an id");
    let key = format!("{id}.md");
    fs::write(vault.root.join(&key), "# File named like a doc id\n").unwrap();

    let outcome = register_entry(&vault, &key, None, false).unwrap();
    let doc::RegisterImportOutcome::Registered { collision, .. } = outcome else {
        panic!("expected a register entry, got {outcome:?}");
    };
    let collision = collision.expect("the doc id is a candidate");
    assert_eq!(
        collision.bare_spelling,
        doc::BareSpelling::ResolvesCitation(id),
        "the id leg owns the bare spelling"
    );
    assert!(
        collision.candidates.iter().any(|candidate| {
            candidate.class == doc::StemCandidateClass::DocFrontmatterId
                && candidate.reference == vault_relative(&vault, &created.path)
        }),
        "the doc-id class names the document's path: {collision:?}"
    );
    assert!(
        collision.candidates.iter().any(|candidate| candidate.class
            == doc::StemCandidateClass::RegisterKey
            && candidate.escape == format!("./{key}")),
        "{collision:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A hydrated issue leaves its archive record in place; the live file
/// shadows that record, so the report carries one live candidate and no
/// archived one rather than two rows of the same id.
#[test]
fn a_hydrated_issue_is_one_live_candidate_not_two() {
    let vault = init_vault("fix-hydrated-id");
    let mut issue = nask_core::issue::create_issue(&vault, "Reopened issue", None).unwrap();
    issue.close("done", "2026-08-04T10:00:00Z", false).unwrap();
    nask_core::issue::write_issue(&vault, &issue).unwrap();
    nask_core::archive::hydrate_issues(
        &vault,
        std::slice::from_ref(&issue.id),
        &nask_core::archive::HydrateOptions::default(),
        false,
    )
    .unwrap();

    let key = format!("{}.md", issue.id);
    write_tree_file(&vault.root, &key, "# Named for the issue\n");
    let outcome = register_entry(&vault, &key, None, false).unwrap();
    let doc::RegisterImportOutcome::Registered { collision, .. } = outcome else {
        panic!("expected a register entry, got {outcome:?}");
    };
    let collision = collision.expect("the issue id is a candidate");
    let live: Vec<_> = collision
        .candidates
        .iter()
        .filter(|candidate| candidate.class == doc::StemCandidateClass::LiveIssue)
        .collect();
    let archived: Vec<_> = collision
        .candidates
        .iter()
        .filter(|candidate| candidate.class == doc::StemCandidateClass::ArchivedIssue)
        .collect();
    assert_eq!(live.len(), 1, "one live row: {collision:?}");
    assert!(
        archived.is_empty(),
        "the live file shadows the archive record: {collision:?}"
    );
    assert_eq!(
        live[0].reference, issue.id,
        "the live row names the id: {collision:?}"
    );
    assert_eq!(
        collision.bare_spelling,
        doc::BareSpelling::ResolvesCitation(issue.id.clone()),
        "the live id owns the bare spelling"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Two documents carrying one frontmatter id make the citation ambiguous on
/// every surface, so the report states the ambiguity rather than promising a
/// resolution.
#[test]
fn a_duplicate_doc_id_is_reported_as_ambiguous() {
    let vault = init_vault("fix-duplicate-doc-id");
    let first = doc::create_doc(&vault, "doc", "Dup One", None).unwrap();
    let second = doc::create_doc(&vault, "doc", "Dup Two", None).unwrap();
    let first_doc = doc::read_doc(&vault, &first.path.display().to_string()).unwrap();
    let id = first_doc.field_str("id").expect("the doc carries an id");
    let second_doc = doc::read_doc(&vault, &second.path.display().to_string()).unwrap();
    let second_id = second_doc.field_str("id").expect("the doc carries an id");
    let text = fs::read_to_string(&second.path).unwrap();
    fs::write(
        &second.path,
        text.replacen(&format!("id: \"{second_id}\""), &format!("id: \"{id}\""), 1),
    )
    .unwrap();

    let key = format!("{id}.md");
    write_tree_file(&vault.root, &key, "# Named for the shared id\n");
    let outcome = register_entry(&vault, &key, None, false).unwrap();
    let doc::RegisterImportOutcome::Registered { collision, .. } = outcome else {
        panic!("expected a register entry, got {outcome:?}");
    };
    let collision = collision.expect("the duplicated id is a candidate");
    assert_eq!(
        collision.bare_spelling,
        doc::BareSpelling::Ambiguous,
        "two documents carry the id, so the citation resolves nothing: {collision:?}"
    );
    let doc_ids: Vec<_> = collision
        .candidates
        .iter()
        .filter(|candidate| candidate.class == doc::StemCandidateClass::DocFrontmatterId)
        .collect();
    assert_eq!(doc_ids.len(), 2, "both documents are named: {collision:?}");
    fs::remove_dir_all(&vault.root).ok();
}

/// A key containing a space-hash registers beside an existing entry: the
/// added key is rendered as a quoted YAML scalar, never as a bare word that
/// the parser reads as a value plus a comment.
#[test]
fn a_space_hash_key_registers_beside_an_existing_entry() {
    let vault = init_vault("fix-space-hash-key");
    write_tree_file(&vault.root, "NOTE #2.md", "# Note two\n");
    write_tree_file(&vault.root, "OTHER #3.md", "# Other three\n");

    // The first entry creates the `managed_paths:` mapping; the second one
    // reaches the single-key addition path.
    register_entry(&vault, "NOTE #2.md", None, false).unwrap();
    let outcome = register_entry(&vault, "OTHER #3.md", None, false).unwrap();
    let doc::RegisterImportOutcome::Registered { key, .. } = outcome else {
        panic!("expected a register entry, got {outcome:?}");
    };
    assert_eq!(key, "OTHER #3.md", "the key keeps its characters");
    let register = nask_core::config::managed_paths_register(&config_text(&vault));
    assert_eq!(
        register.keys().collect::<Vec<&str>>(),
        vec!["NOTE #2.md", "OTHER #3.md"],
        "both entries are declared: {register:?}"
    );
    assert_eq!(
        register
            .get("OTHER #3.md")
            .map(|entry| entry.declared_type.as_str()),
        Some("raw")
    );
    assert_eq!(
        nask_core::target::register_membership(&vault, &vault.root.join("OTHER #3.md")),
        nask_core::target::RegisterMembership::Registered
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Every key the writer can emit is removable again: the register stores an
/// escaped or explicit form and the removal addresses the parsed node, so
/// the import's inverse always exists — as the register's first entry and
/// as a later one.
#[test]
fn every_writer_emitted_key_unmanages_in_both_entry_positions() {
    for (label, key) in [
        ("newline", "NEW\nLINE.md"),
        ("carriage return", "CR\rKEY.md"),
        ("tab", "TAB\tNAME.md"),
        ("bom", "BOM\u{feff}B.md"),
        ("noncharacter fffe", "NON\u{fffe}C.md"),
        ("noncharacter ffff", "NON\u{ffff}D.md"),
    ] {
        for later_entry in [false, true] {
            let vault = init_vault("fix-unmanage-any-key");
            if later_entry {
                write_tree_file(&vault.root, "FIRST.md", "# First\n");
                register_entry(&vault, "FIRST.md", None, false).unwrap();
            }
            let path = write_tree_file(&vault.root, key, "# Payload\n");
            let before_file = fs::read_to_string(&path).unwrap();

            let outcome = register_entry(&vault, key, None, false)
                .unwrap_or_else(|error| panic!("{label}/later={later_entry}: {error}"));
            let doc::RegisterImportOutcome::Registered { key: stored, .. } = outcome else {
                panic!("{label}/later={later_entry}: expected a register entry, got {outcome:?}");
            };
            assert_eq!(
                stored, key,
                "{label}/later={later_entry}: the key is stored whole"
            );
            assert_eq!(
                nask_core::target::register_membership(&vault, &path),
                nask_core::target::RegisterMembership::Registered,
                "{label}/later={later_entry}: the entry exists"
            );

            let report = doc::unmanage_doc(&vault, key, &gating_annotations())
                .unwrap_or_else(|error| panic!("{label}/later={later_entry}: {error}"));
            assert_eq!(report.key, key, "{label}/later={later_entry}");
            assert!(
                nask_core::config::managed_paths_register(&config_text(&vault))
                    .get(key)
                    .is_none(),
                "{label}/later={later_entry}: the entry is gone"
            );
            assert_eq!(
                nask_core::target::register_membership(&vault, &path),
                nask_core::target::RegisterMembership::Unregistered,
                "{label}/later={later_entry}: the file is unmanaged"
            );
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                before_file,
                "{label}/later={later_entry}: the file is byte-identical"
            );
            if later_entry {
                assert_eq!(
                    nask_core::config::managed_paths_register(&config_text(&vault))
                        .keys()
                        .collect::<Vec<&str>>(),
                    vec!["FIRST.md"],
                    "{label}/later={later_entry}: the sibling entry survives"
                );
            }
            fs::remove_dir_all(&vault.root).ok();
        }
    }
}

/// The first entry is written as an explicit block scalar, and it stays
/// removable after a later entry joins its block — the spelling the writer
/// chose is no obstacle to the parsed node.
#[test]
fn a_block_scalar_key_unmanages_beside_a_later_entry() {
    let vault = init_vault("fix-block-scalar-sibling");
    let key = "NEW\nLINE.md";
    write_tree_file(&vault.root, key, "# Payload\n");
    register_entry(&vault, key, None, false).unwrap();
    assert!(
        config_text(&vault).contains("? |-"),
        "the first entry is the writer's explicit block scalar"
    );

    write_tree_file(&vault.root, "SECOND.md", "# Second\n");
    register_entry(&vault, "SECOND.md", None, false).unwrap();

    doc::unmanage_doc(&vault, key, &gating_annotations())
        .expect("the block scalar is removable beside a sibling");
    assert_eq!(
        nask_core::config::managed_paths_register(&config_text(&vault))
            .keys()
            .collect::<Vec<&str>>(),
        vec!["SECOND.md"],
        "only the named entry goes"
    );
    doc::unmanage_doc(&vault, "SECOND.md", &gating_annotations()).unwrap();
    assert!(
        !config_text(&vault).contains("managed_paths"),
        "the emptied block goes whole: {}",
        config_text(&vault)
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A key the register stores quoted without an escape stays addressable, so
/// a future spelling list cannot regress the ordinary quoted form.
#[test]
fn a_quoted_but_unescaped_key_stays_addressable() {
    let vault = init_vault("fix-quoted-key");
    write_tree_file(&vault.root, "FIRST.md", "# First\n");
    register_entry(&vault, "FIRST.md", None, false).unwrap();
    write_tree_file(&vault.root, "NOTE #2.md", "# Note\n");
    register_entry(&vault, "NOTE #2.md", None, false).unwrap();
    assert!(
        config_text(&vault).contains("NOTE #2.md'"),
        "the writer quotes the key: {}",
        config_text(&vault)
    );
    doc::unmanage_doc(&vault, "NOTE #2.md", &gating_annotations())
        .expect("the quoted form is addressable");
    assert!(
        !config_text(&vault).contains("NOTE #2.md"),
        "the entry is gone: {}",
        config_text(&vault)
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The printable special-character keys keep their place: each registers
/// beside an existing entry and unmanages again, so the refusal boundary
/// cannot widen without this failing.
#[test]
fn printable_special_keys_still_register_beside_an_entry() {
    let vault = init_vault("fix-printable-keys");
    let long_spaced = format!("{}tail.md", "word ".repeat(24));
    let long_plain = format!("{}.md", "a".repeat(120));
    let keys = [
        "NOTE #2.md",
        "OTHER #3.md",
        "*star.md",
        "-dash.md",
        "!bang.md",
        "%pct.md",
        "@at.md",
        "`tick.md",
        "a:b.md",
        "qu\"ote.md",
        "CHANGELOG.v2.md",
        long_spaced.as_str(),
        long_plain.as_str(),
    ];
    write_tree_file(&vault.root, "FIRST.md", "# First\n");
    register_entry(&vault, "FIRST.md", None, false).unwrap();

    for key in keys {
        write_tree_file(&vault.root, key, "# Special\n");
        let outcome = register_entry(&vault, key, None, false)
            .unwrap_or_else(|error| panic!("{key}: {error}"));
        assert!(
            matches!(outcome, doc::RegisterImportOutcome::Registered { .. }),
            "{key}: {outcome:?}"
        );
        assert_eq!(
            nask_core::config::managed_paths_register(&config_text(&vault))
                .get(key)
                .map(|entry| entry.declared_type.as_str()),
            Some("raw"),
            "{key} is declared"
        );
        let report = doc::unmanage_doc(&vault, key, &gating_annotations())
            .unwrap_or_else(|error| panic!("{key}: {error}"));
        assert_eq!(report.key, key, "{key} unmanages");
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// An unmanage miss names the caller's input once: the register sentence
/// names the key, and the surface names the path it was called with.
#[test]
fn an_unmanage_miss_names_the_input_once() {
    let vault = init_vault("fix-unmanage-miss");
    write_tree_file(&vault.root, "README.md", "# Readme\n");

    let error = doc::unmanage_doc(&vault, "./README.md", &gating_annotations()).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("declares no entry for README.md"),
        "the miss names the key: {message}"
    );
    assert!(
        !message.contains("./README.md"),
        "the caller's input is the surface's to name: {message}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The stale-key answer is deliberate: the import reports the miss, and the
/// loader still reports the stale entry. Every spelling gives the same
/// answer and names the input once.
#[test]
fn importing_a_stale_register_key_reports_the_missing_file() {
    let vault = init_vault("fix-stale-import");
    write_tree_file(&vault.root, "README.md", "# Readme\n");
    register_entry(&vault, "README.md", None, false).unwrap();
    fs::remove_file(vault.root.join("README.md")).unwrap();

    let absolute = vault.root.join("README.md").display().to_string();
    for spelling in ["README.md", "./README.md", absolute.as_str()] {
        let error = doc::resolve_import(&vault, spelling).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("no file at"),
            "{spelling} reports the miss: {message}"
        );
        assert!(
            !message.contains(&format!("doc not found: {spelling}")),
            "{spelling} names the input once: {message}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// The key is derived from the path the filesystem reports, with redundant
/// components dropped: the caller's spelling never reaches the configuration.
#[test]
fn the_register_key_is_derived_canonically_from_the_path() {
    let vault = init_vault("fix-key-derivation");
    write_tree_file(&vault.root, "notes/README.md", "# Notes readme\n");

    for spelling in [
        "notes/README.md",
        "./notes/README.md",
        "notes//README.md",
        "notes/./README.md",
    ] {
        let target = doc::resolve_import(&vault, spelling).unwrap();
        assert_eq!(
            target.route,
            doc::ImportRoute::Register,
            "{spelling} is the register route"
        );
        let outcome = doc::import_register_entry(
            &vault,
            &target.path,
            doc::ImportOptions::default(),
            None,
            &gating_annotations(),
        )
        .unwrap_or_else(|error| panic!("{spelling}: {error}"));
        match outcome {
            doc::RegisterImportOutcome::Registered { key, .. } => {
                assert_eq!(key, "notes/README.md", "{spelling} derives one key");
            }
            doc::RegisterImportOutcome::AlreadyManaged
            | doc::RegisterImportOutcome::Updated { .. } => {}
        }
        assert_eq!(
            nask_core::config::managed_paths_register(&config_text(&vault))
                .keys()
                .collect::<Vec<&str>>(),
            vec!["notes/README.md"],
            "{spelling} never adds a second spelling"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// The collision report is computed after the write, so it cannot be the
/// reason a completed entry reports failure: a docs tree that cannot be
/// walked degrades the report and leaves the entry in place.
#[test]
fn a_failed_collision_report_does_not_fail_the_completed_entry() {
    let vault = init_vault("fix-best-effort-report");
    // A docs tree that is a regular file cannot be walked (ENOTDIR).
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::remove_dir_all(vault.docs_dir()).unwrap();
    fs::write(vault.docs_dir(), "not a directory\n").unwrap();
    write_tree_file(&vault.root, "README.md", "# Readme\n");

    let outcome = register_entry(&vault, "README.md", None, false).unwrap();
    let doc::RegisterImportOutcome::Registered {
        key,
        collision,
        collision_error,
        ..
    } = outcome
    else {
        panic!("expected a register entry, got {outcome:?}");
    };
    assert_eq!(key, "README.md");
    assert!(collision.is_none(), "the report degrades, not the entry");
    assert!(
        collision_error.is_some(),
        "the degradation is stated rather than silent"
    );
    assert_eq!(
        nask_core::target::register_membership(&vault, &vault.root.join("README.md")),
        nask_core::target::RegisterMembership::Registered,
        "the entry is complete"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Two concurrent register patches both land: the config lock is the reason
/// the patch needs no caller version token.
#[test]
fn concurrent_register_patches_keep_every_entry() {
    use std::sync::{Arc, Barrier};

    let vault = init_vault("fix-patch-lock");
    let barrier = Arc::new(Barrier::new(5));
    let keys = ["A.md", "B.md", "C.md", "D.md"];
    let handles: Vec<_> = keys
        .iter()
        .map(|key| {
            let vault = vault.clone();
            let barrier = barrier.clone();
            let key = (*key).to_string();
            std::thread::spawn(move || {
                barrier.wait();
                nask_core::config_edit::set_managed_path(&vault, &key, "raw", &gating_annotations())
            })
        })
        .collect();
    barrier.wait();
    for handle in handles {
        handle
            .join()
            .expect("the racer completes")
            .expect("the patch lands");
    }
    let register = nask_core::config::managed_paths_register(&config_text(&vault));
    let mut landed: Vec<&str> = register.keys().collect();
    landed.sort_unstable();
    assert_eq!(
        landed,
        vec!["A.md", "B.md", "C.md", "D.md"],
        "every concurrent patch survives"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The vault-relative spelling a report names, for assertions.
fn vault_relative(vault: &Vault, path: &std::path::Path) -> String {
    path.strip_prefix(&vault.root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

/// Entry creation derives its storage refusal from the same root-qualified
/// set the resolver and the walks use: a repository-root `templates/x.md`
/// is a registrable document, an `issues/templates/` file routes as an
/// issue, and the docs-root `templates/` tree and the two internal trees
/// stay refused. No register key is silently inert.
#[test]
fn an_entry_route_refuses_exactly_the_root_qualified_storage_set() {
    let vault = init_vault("entry-storage-set");
    write_tree_file(&vault.root, "templates/x.md", "# Root template\n");
    write_tree_file(&vault.root, "issues/templates/it.md", "# Issue template\n");
    write_tree_file(&vault.docs_dir(), "templates/tpl.md", "# Docs template\n");
    write_tree_file(&vault.root, ".nask/note.md", "# Internal\n");
    write_tree_file(&vault.root, ".git/note.md", "# Internal\n");
    write_tree_file(
        &vault.issues_dir(),
        "project/.archive/note.md",
        "# Internal\n",
    );

    let registered = doc::resolve_import(&vault, "./templates/x.md")
        .unwrap_or_else(|error| panic!("a root templates file is registrable: {error}"));
    assert_eq!(registered.route, doc::ImportRoute::Register);

    // The internal trees are root-qualified: a same-named directory further
    // down the tree is ordinary path text.
    write_tree_file(&vault.root, "foo/.nask/y.md", "# Nested internal\n");
    let nested = doc::resolve_import(&vault, "./foo/.nask/y.md")
        .unwrap_or_else(|error| panic!("a nested internals directory is content: {error}"));
    assert_eq!(nested.route, doc::ImportRoute::Register);

    let error = doc::resolve_import(&vault, "issues/templates/it.md")
        .err()
        .unwrap_or_else(|| panic!("an issues templates file is an issue record, not an entry"));
    assert!(
        error.to_string().contains("issues tree"),
        "the refusal is the issues-tree clause, never the storage clause: {error}"
    );

    for (input, component) in [
        ("./docs/templates/tpl.md", "templates"),
        ("./.nask/note.md", ".nask"),
        ("./.git/note.md", ".git"),
        ("./issues/project/.archive/note.md", ".archive"),
    ] {
        let error = doc::resolve_import(&vault, input)
            .err()
            .unwrap_or_else(|| panic!("{input} must be refused"));
        let message = error.to_string();
        assert!(
            message.contains(component),
            "{input} must name the storage component: {message}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Create with a destination: the destination grammar, the two storage
// routes, the entry-boundary refusal set on a create destination, the
// file-then-register order and the ambiguity a created entry reports.
// ---------------------------------------------------------------------------

/// Create one doc through the destination seam with the known-surface
/// annotations the register patch validates against.
fn create_at(
    vault: &Vault,
    doc_type: &str,
    title: &str,
    destination: Option<&str>,
) -> Result<doc::CreatedDoc, DocError> {
    doc::create_doc_with_destination(
        vault,
        doc_type,
        title,
        None,
        None,
        &[],
        destination,
        &gating_annotations(),
    )
}

/// Whether `relative` is declared by the vault's register.
fn is_registered_relative(vault: &Vault, relative: &str) -> bool {
    nask_core::target::register_membership(vault, &vault.root.join(relative))
        == nask_core::target::RegisterMembership::Registered
}

#[test]
fn creating_at_a_repository_root_path_registers_the_file_without_frontmatter() {
    let vault = init_vault("create-root-path");

    let created = create_at(&vault, "raw", "Agent guide", Some("AGENTS.md")).unwrap();

    assert_eq!(created.route, doc::ImportRoute::Register);
    assert_eq!(created.declared_type.as_deref(), Some("raw"));
    assert!(
        created.collision.is_none(),
        "a unique stem collides with nothing"
    );
    let path = vault.root.join("AGENTS.md");
    assert_eq!(created.doc.path, path);
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(
        text, "# Agent guide\n",
        "the raw template body renders into the file"
    );
    assert!(
        !text.starts_with("---"),
        "a registered file carries no frontmatter"
    );
    assert_eq!(
        declared_type_of(&vault, "AGENTS.md").as_deref(),
        Some("raw"),
        "the create records the declared type in the register"
    );
    assert!(is_registered_relative(&vault, "AGENTS.md"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn creating_in_a_hidden_directory_creates_the_directory_and_registers_the_file() {
    let vault = init_vault("create-hidden-path");

    let created = create_at(
        &vault,
        "raw",
        "Pull request",
        Some(".github/PULL_REQUEST_TEMPLATE.md"),
    )
    .unwrap();

    assert_eq!(created.route, doc::ImportRoute::Register);
    let path = vault.root.join(".github/PULL_REQUEST_TEMPLATE.md");
    assert!(path.is_file(), "the hidden directory is created on demand");
    assert_eq!(fs::read_to_string(&path).unwrap(), "# Pull request\n");
    assert_eq!(
        declared_type_of(&vault, ".github/PULL_REQUEST_TEMPLATE.md").as_deref(),
        Some("raw")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_md_destination_names_the_file_and_a_slash_destination_names_the_directory() {
    let vault = init_vault("create-grammar-legs");

    let file = create_at(&vault, "raw", "Plan", Some("notes/PLAN.md")).unwrap();
    assert_eq!(file.doc.path, vault.root.join("notes/PLAN.md"));
    assert_eq!(fs::read_to_string(&file.doc.path).unwrap(), "# Plan\n");
    assert!(is_registered_relative(&vault, "notes/PLAN.md"));

    let directory = create_at(&vault, "raw", "Roadmap", Some("notes/")).unwrap();
    assert_eq!(
        directory.doc.path,
        vault.root.join("notes/roadmap.md"),
        "a directory destination derives the file name from the title"
    );
    assert!(is_registered_relative(&vault, "notes/roadmap.md"));

    for input in ["notes/PLAN", "notes"] {
        let error = create_at(&vault, "raw", "Plan", Some(input))
            .err()
            .unwrap_or_else(|| panic!("{input:?} names neither a file nor a directory"));
        let message = error.to_string();
        assert!(
            message.contains(".md") && message.contains('/') && message.contains(input),
            "{input:?} must be refused by the grammar, naming the value and both spellings: \
             {message}"
        );
    }

    let empty = create_at(&vault, "raw", "Plan", Some(""))
        .expect_err("an empty destination is refused, not read as the vault root");
    assert!(
        empty.to_string().contains("names nothing")
            && empty.to_string().contains("vault-root-relative"),
        "an empty value names nothing and the refusal anchors the spelling: {empty}"
    );
    assert!(
        !vault.root.join("notes/PLAN").exists(),
        "a refused grammar writes nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_destination_that_traverses_or_leaves_the_root_is_refused() {
    let vault = init_vault("create-grammar-escape");

    for input in ["../AGENTS.md", "notes/../../AGENTS.md"] {
        let error = create_at(&vault, "raw", "Agent guide", Some(input))
            .err()
            .unwrap_or_else(|| panic!("{input:?} must be refused"));
        assert!(
            error.to_string().contains(".."),
            "{input:?} is refused by the traversal clause: {error}"
        );
    }
    let absolute = vault.root.join("AGENTS.md");
    let error = create_at(
        &vault,
        "raw",
        "Agent guide",
        Some(&absolute.display().to_string()),
    )
    .expect_err("an absolute destination is refused");
    assert!(
        error.to_string().contains("vault-root-relative"),
        "an absolute destination names no vault-root-relative path: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_docs_tree_destination_stays_the_frontmatter_route_with_no_register_entry() {
    let vault = init_vault("create-docs-path");

    let created = create_at(&vault, "doc", "Plan", Some("docs/guides/PLAN.md")).unwrap();

    assert_eq!(created.route, doc::ImportRoute::Frontmatter);
    assert!(created.declared_type.is_none());
    assert!(created.collision.is_none());
    let path = vault.root.join("docs/guides/PLAN.md");
    assert_eq!(created.doc.path, path);
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.starts_with("---\n"),
        "the frontmatter route writes a nask-authored doc: {text}"
    );
    assert!(
        !config_text(&vault).contains("managed_paths"),
        "a docs-tree create makes no register entry"
    );

    let directory = create_at(&vault, "doc", "Release notes", Some("docs/guides/")).unwrap();
    assert_eq!(
        directory.doc.path,
        vault.root.join("docs/guides/release-notes.md"),
        "a directory destination derives the file name from the title"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_destination_that_already_exists_is_refused_as_exists_and_left_alone() {
    let vault = init_vault("create-path-exists");
    let path = write_tree_file(&vault.root, "AGENTS.md", "# Authored\n");

    let error = create_at(&vault, "raw", "Agent guide", Some("AGENTS.md"))
        .expect_err("an existing destination is refused");

    assert!(
        matches!(error, DocError::Exists(_)),
        "the create path's own Exists refusal: {error}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "# Authored\n");
    assert!(!is_registered_relative(&vault, "AGENTS.md"));
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_symlinked_destination_is_refused_even_when_it_dangles() {
    use std::os::unix::fs::symlink;

    let vault = init_vault("create-path-symlink");
    let target = vault.root.join("AGENTS.md");

    symlink(vault.root.join("does-not-exist.md"), &target).unwrap();
    let error = create_at(&vault, "raw", "Agent guide", Some("AGENTS.md"))
        .expect_err("a dangling symlink is refused");
    assert!(
        error.to_string().contains("symlink"),
        "a dangling destination is refused as a symlink, not written through: {error}"
    );

    fs::remove_file(&target).unwrap();
    let real = write_tree_file(&vault.root, "real.md", "# Real\n");
    symlink(&real, &target).unwrap();
    let error = create_at(&vault, "raw", "Agent guide", Some("AGENTS.md"))
        .expect_err("a symlinked destination is refused");
    assert!(
        error.to_string().contains("symlink"),
        "a symlinked destination is refused: {error}"
    );

    fs::remove_file(&target).unwrap();
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_symlinked_directory_below_the_root_is_refused() {
    use std::os::unix::fs::symlink;

    let vault = init_vault("create-path-symlink-dir");
    fs::create_dir_all(vault.root.join("real")).unwrap();
    symlink(vault.root.join("real"), vault.root.join("linked")).unwrap();

    let error = create_at(&vault, "raw", "Agent guide", Some("linked/AGENTS.md"))
        .expect_err("a symlinked component is refused");

    assert!(
        error.to_string().contains("symlinked component"),
        "the refusal names the linked component: {error}"
    );
    assert!(!vault.root.join("real/AGENTS.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_destination_already_in_the_register_is_refused_as_already_managed() {
    let vault = init_vault("create-path-registered");
    let path = write_tree_file(&vault.root, "README.md", "# Readme\n");
    register_entry(&vault, "README.md", None, false).unwrap();
    let config_before = config_text(&vault);

    let error = create_at(&vault, "raw", "Readme", Some("README.md"))
        .expect_err("a registered destination is refused");

    let message = error.to_string();
    assert!(
        message.contains("already managed"),
        "the refusal is the already-managed class: {message}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "# Readme\n");
    assert_eq!(
        config_text(&vault),
        config_before,
        "no second entry is written"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_destination_inside_the_issues_tree_or_the_storage_set_is_refused() {
    let vault = init_vault("create-path-boundary");

    for (input, needle) in [
        ("issues/note.md", "issues tree"),
        // The storage clause is the root-qualified one and fires first, as
        // it does on the import route.
        ("issues/project/.archive/note.md", ".archive"),
        (".nask/note.md", ".nask"),
        (".git/note.md", ".git"),
        ("docs/templates/tpl.md", "templates"),
        ("docs/.trash/old.md", ".trash"),
    ] {
        let error = create_at(&vault, "raw", "Note", Some(input))
            .err()
            .unwrap_or_else(|| panic!("{input:?} must be refused"));
        let message = error.to_string();
        assert!(
            message.contains(needle),
            "{input:?} must be refused by the boundary rule ({needle}): {message}"
        );
        assert!(!vault.root.join(input).exists(), "{input:?} writes nothing");
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_destination_with_a_file_ancestor_or_a_directory_leaf_is_refused() {
    let vault = init_vault("create-path-shapes");
    write_tree_file(&vault.root, "notes", "not a directory\n");
    fs::create_dir_all(vault.root.join("existing.md")).unwrap();

    let error = create_at(&vault, "raw", "Plan", Some("notes/plan.md"))
        .expect_err("a file ancestor is refused");
    assert!(
        error.to_string().contains("ancestor"),
        "the refusal names the non-directory ancestor: {error}"
    );

    let error = create_at(&vault, "raw", "Plan", Some("notes/"))
        .expect_err("a directory destination below a file is refused");
    assert!(
        error.to_string().contains("ancestor"),
        "the directory leg walks the same components: {error}"
    );

    let error = create_at(&vault, "raw", "Plan", Some("existing.md"))
        .expect_err("a .md destination that names a directory is refused");
    assert!(
        error.to_string().contains("directory"),
        "the refusal names the directory: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_gitignored_destination_is_refused_at_creation() {
    if !git_available() {
        return;
    }
    let vault = init_vault("create-path-ignored");
    git_init(&vault.root);
    fs::write(vault.root.join(".gitignore"), "AGENTS.md\n").unwrap();

    let error = create_at(&vault, "raw", "Agent guide", Some("AGENTS.md"))
        .expect_err("a gitignored destination is refused");

    let message = error.to_string();
    assert!(
        message.contains("gitignored"),
        "the refusal names the ignore rule: {message}"
    );
    assert!(!vault.root.join("AGENTS.md").exists());
    assert!(!config_text(&vault).contains("managed_paths"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_destination_differing_only_by_ascii_case_from_a_registered_key_is_refused() {
    let vault = init_vault("create-path-case");
    let path = write_tree_file(&vault.root, "README.md", "# Readme\n");
    register_entry(&vault, "README.md", None, false).unwrap();
    // A stale key is still a key: the file is gone, the register declares
    // the path, and a create must not add its case variant.
    fs::remove_file(&path).unwrap();

    let error = create_at(&vault, "raw", "Readme", Some("readme.md"))
        .expect_err("a case-only variant is refused");

    let message = error.to_string();
    assert!(
        message.contains("only by ASCII case") && message.contains("README.md"),
        "the refusal names the registered spelling: {message}"
    );
    assert!(!vault.root.join("readme.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_declared_type_is_admitted_on_the_register_route() {
    let vault = init_vault("create-path-type");

    let created = create_at(&vault, "agents", "Agent guide", Some("AGENTS.md"))
        .expect("a declared type is admitted in place");
    assert_eq!(created.declared_type.as_deref(), Some("agents"));
    assert_eq!(
        declared_type_of(&vault, "AGENTS.md").as_deref(),
        Some("agents")
    );
    let body = fs::read_to_string(&created.doc.path).unwrap();
    assert!(
        !body.starts_with("---"),
        "a registered create writes no frontmatter: {body}"
    );
    assert!(body.contains("### Project overview"), "{body}");

    let paths = [vault.root.join("AGENTS.md")];
    let run = nask_core::validate::validate_run(
        &vault,
        &nask_core::validate::ValidateOptions {
            paths: &paths,
            findings_only: false,
        },
    )
    .unwrap();
    assert!(run.violations.is_empty(), "{:?}", run.violations);
    let report = run
        .findings
        .iter()
        .find(|report| report.path == "AGENTS.md")
        .expect("report for the created file");
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.rule != "SECTIONS"),
        "the rendered template satisfies the manifest: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn fields_are_refused_on_the_register_route_because_the_file_carries_no_frontmatter() {
    let vault = init_vault("create-path-fields");

    let error = doc::create_doc_with_destination(
        &vault,
        "raw",
        "Agent guide",
        None,
        None,
        &[("sprint".to_string(), Value::Number(12.into()))],
        Some("AGENTS.md"),
        &gating_annotations(),
    )
    .expect_err("a field has no frontmatter to land in");
    assert!(
        error.to_string().contains("frontmatter"),
        "the refusal names the missing frontmatter: {error}"
    );
    assert!(!vault.root.join("AGENTS.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_body_override_renders_into_the_registered_file() {
    let vault = init_vault("create-path-body");

    let created = doc::create_doc_with_destination(
        &vault,
        "raw",
        "Agent guide",
        Some("# Authored body\n\nProse.\n"),
        None,
        &[],
        Some("AGENTS.md"),
        &gating_annotations(),
    )
    .unwrap();

    assert_eq!(
        fs::read_to_string(&created.doc.path).unwrap(),
        "# Authored body\n\nProse.\n"
    );
    assert!(is_registered_relative(&vault, "AGENTS.md"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_created_entry_reports_a_stem_shared_with_a_docs_tree_document_with_every_escape() {
    let vault = init_vault("create-path-collision");
    write_tree_file(&vault.root, "docs/guides/AGENTS.md", "# Guides agents\n");

    let created = create_at(&vault, "raw", "Agent guide", Some("AGENTS.md")).unwrap();

    let collision = created
        .collision
        .expect("a create that shares a stem reports the consequence");
    assert_eq!(collision.stem, "AGENTS");
    assert_eq!(collision.bare_spelling, doc::BareSpelling::Ambiguous);
    let register = collision
        .candidates
        .iter()
        .find(|candidate| candidate.class == doc::StemCandidateClass::RegisterKey)
        .expect("the created entry is in its own candidate set");
    assert_eq!(register.reference, "AGENTS.md");
    assert_eq!(register.escape, "./AGENTS.md");
    let docs_tree = collision
        .candidates
        .iter()
        .find(|candidate| candidate.class == doc::StemCandidateClass::DocsTreeDoc)
        .expect("the docs-tree document is a candidate");
    assert_eq!(docs_tree.reference, "docs/guides/AGENTS.md");
    assert_eq!(docs_tree.escape, "docs/guides/AGENTS.md");
    assert!(
        vault.root.join("AGENTS.md").is_file(),
        "the create succeeds; the ambiguity is reported, never refused"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_created_entry_reports_a_live_issue_that_owns_the_bare_spelling() {
    let vault = init_vault("create-path-live-issue");
    let issue = nask_core::issue::create_issue(&vault, "Shadow me", Some("body")).unwrap();

    let created = create_at(
        &vault,
        "raw",
        "Issue shadow",
        Some(&format!("{}.md", issue.id)),
    )
    .unwrap();

    let collision = created.collision.expect("the id leg is a candidate class");
    assert_eq!(
        collision.bare_spelling,
        doc::BareSpelling::ResolvesCitation(issue.id.clone()),
        "the bare spelling is the citation, the file is reached by path"
    );
    assert!(
        collision.candidates.iter().any(|candidate| candidate.class
            == doc::StemCandidateClass::LiveIssue
            && candidate.reference == issue.id),
        "the live issue is named as a candidate: {collision:?}"
    );
    assert!(vault.root.join(format!("{}.md", issue.id)).is_file());
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_created_entry_reports_an_archived_issue_that_owns_the_bare_spelling() {
    let vault = init_vault("create-path-archived-issue");
    let mut issue = nask_core::issue::create_issue(&vault, "Archive me", Some("body")).unwrap();
    issue
        .close("done", "2026-08-04T10:00:00Z", false)
        .expect("close should succeed");
    nask_core::issue::write_issue(&vault, &issue).unwrap();

    let created = create_at(
        &vault,
        "raw",
        "Issue shadow",
        Some(&format!("{}.md", issue.id)),
    )
    .unwrap();

    let collision = created
        .collision
        .expect("the archived id leg is a candidate class");
    assert_eq!(
        collision.bare_spelling,
        doc::BareSpelling::ResolvesCitation(issue.id.clone())
    );
    assert!(
        collision.candidates.iter().any(|candidate| candidate.class
            == doc::StemCandidateClass::ArchivedIssue
            && candidate.reference == issue.id),
        "the archived issue is named as a candidate: {collision:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_failed_register_write_leaves_an_unmanaged_file_and_the_import_recovers_it() {
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("create-path-crash");
    let nask_dir = vault.root.join(".nask");
    // The lock directory stays writable so the create reaches the register
    // patch; the patch's atomic write needs `.nask/` itself, which is not.
    fs::create_dir_all(nask_dir.join("locks")).unwrap();
    let mut permissions = fs::metadata(&nask_dir).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&nask_dir, permissions).unwrap();

    // The file write succeeds and the register patch — which needs to write
    // inside `.nask/` — fails: the state a crash between the two writes
    // would leave.
    let error = create_at(&vault, "raw", "Agent guide", Some("AGENTS.md"))
        .expect_err("the register write cannot succeed in a read-only `.nask/`");
    assert!(
        error.to_string().contains("unmanaged"),
        "the failure names the state it leaves and the recovery: {error}"
    );
    let path = vault.root.join("AGENTS.md");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "# Agent guide\n",
        "the file was written before the register entry"
    );
    assert!(!is_registered_relative(&vault, "AGENTS.md"));

    let mut permissions = fs::metadata(&nask_dir).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&nask_dir, permissions).unwrap();

    // The recovery is the idempotent import, which adopts the unmanaged
    // file without touching a byte.
    let outcome = register_entry(&vault, "AGENTS.md", Some("raw"), false).unwrap();
    assert!(
        matches!(outcome, doc::RegisterImportOutcome::Registered { .. }),
        "the import registers the unmanaged file: {outcome:?}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "# Agent guide\n");
    assert!(is_registered_relative(&vault, "AGENTS.md"));
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_docs_tree_create_with_a_destination_reports_its_collision() {
    let vault = init_vault("create-docs-collision");
    write_tree_file(&vault.root, "docs/guides/PLAN.md", "# Existing plan\n");

    let created = create_at(&vault, "doc", "Plan", Some("docs/other/PLAN.md")).unwrap();

    assert_eq!(created.route, doc::ImportRoute::Frontmatter);
    assert_eq!(created.key, "docs/other/PLAN.md");
    let report = created
        .collision
        .expect("the ambiguity report is route-independent");
    assert_eq!(report.stem, "PLAN");
    assert!(
        report.candidates.iter().any(|candidate| candidate.class
            == doc::StemCandidateClass::DocsTreeDoc
            && candidate.reference == "docs/guides/PLAN.md"),
        "the docs-tree sibling is the other candidate: {report:?}"
    );
    assert!(
        report.candidates.iter().any(|candidate| candidate.class
            == doc::StemCandidateClass::DocsTreeDoc
            && candidate.reference == "docs/other/PLAN.md"),
        "the created document is a candidate too: {report:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_docs_tree_md_destination_naming_a_directory_is_refused() {
    let vault = init_vault("create-docs-dir-leaf");
    fs::create_dir_all(vault.root.join("docs/PLAN.md")).unwrap();

    let error = create_at(&vault, "doc", "Plan", Some("docs/PLAN.md"))
        .expect_err("a .md destination that names a directory is refused");

    assert!(
        error.to_string().contains("directory"),
        "the refusal names the directory, on the frontmatter route too: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_docs_tree_destination_that_is_a_symlink_is_refused() {
    use std::os::unix::fs::symlink;

    let vault = init_vault("create-docs-symlink");
    let real = write_tree_file(&vault.root, "docs/real.md", "# Real\n");
    symlink(&real, vault.root.join("docs/PLAN.md")).unwrap();

    let error = create_at(&vault, "doc", "Plan", Some("docs/PLAN.md"))
        .expect_err("a symlinked destination is refused on the frontmatter route too");

    assert!(
        error.to_string().contains("symlink"),
        "the refusal names the link: {error}"
    );
    assert_eq!(fs::read_to_string(&real).unwrap(), "# Real\n");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_destination_outside_the_literal_grammar_is_refused_before_any_write() {
    let vault = init_vault("create-path-key-shape");

    for (input, clause) in [
        ("notes\\PLAN.md", "backslash"),
        ("notes/\u{0}PLAN.md", "control character"),
        ("notes /PLAN.md", "space"),
        ("notes./PLAN.md", "trailing dot"),
    ] {
        let error = create_at(&vault, "raw", "Plan", Some(input))
            .expect_err("a destination the grammar cannot hold is refused");
        let message = error.to_string();
        assert!(
            message.contains(clause),
            "{input:?} must be refused by the grammar, naming the {clause}: {message}"
        );
    }
    assert!(
        !vault.root.join("notes\\PLAN.md").exists() && !vault.root.join("notes /PLAN.md").exists(),
        "a refused destination writes nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_adr_destination_that_names_a_taken_number_is_refused() {
    let vault = init_vault("create-adr-number");
    let first = create_at(&vault, "adr", "First", None).unwrap();
    assert_eq!(
        first
            .doc
            .doc
            .frontmatter
            .as_ref()
            .and_then(|fm| fm.get(Value::String("adr".to_string()))),
        Some(&Value::String("ADR-0001".to_string()))
    );

    let error = create_at(&vault, "adr", "Second", Some("docs/adr/ADR-0001-second.md"))
        .expect_err("a taken ADR number is refused");

    assert!(
        matches!(error, DocError::Exists(_)),
        "the existing ADR is the refusal: {error}"
    );
    assert!(!vault.root.join("docs/adr/ADR-0001-second.md").exists());
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// A directory-changing move re-anchors the moved body's own forward links.
//
// A source-relative markdown destination is read against the directory of
// the file that carries it, so a body that travels has every resolved
// destination re-emitted from its destination through `canonical_relative`
// — in the same body, the same captured version and the same write as any
// self reference. A managed History or Comments span keeps its links
// verbatim, and a move that would silently retarget an unresolved
// destination aborts before its first write.
// ---------------------------------------------------------------------------

/// The `- ` entries a text's `## History` section carries — the observable
/// evidence of how many body-changing writes a file saw.
fn history_entries(text: &str) -> usize {
    let (_, body) = parse::parse_frontmatter(text).expect("the fixture parses");
    let Some((start, end)) = parse::section_by_path(body, &["History"]) else {
        return 0;
    };
    body[start..end]
        .lines()
        .filter(|line| line.trim_start().starts_with("- "))
        .count()
}

/// A text's body — the frontmatter and the byte-0 block excluded.
fn body_of(text: &str) -> &str {
    parse::parse_frontmatter(text)
        .expect("the fixture parses")
        .1
}

/// A research note at `rel` whose `## Related` list carries `links`, one
/// list item each, with the type's shape-satisfying sections above it.
fn write_note_with_links(
    vault: &Vault,
    rel: &str,
    id: &str,
    title: &str,
    category: &str,
    links: &[&str],
) -> std::path::PathBuf {
    let path = vault.root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut entries = String::new();
    for link in links {
        let _ = writeln!(entries, "- {link}");
    }
    let body = format!(
        "## {title}\n\n### Summary\n\nsummary\n\n### Research Questions\n\nquestions\n\n\
         ### Methodology\n\nmethod\n\n### Findings\n\nfindings\n\n### Recommendations\n\n\
         recommendations\n\n### Trade-offs\ntrade-offs\n\n### Open Questions\n\nopen\n\n\
         ### Sources\n\nsources\n\n## Related\n\n{entries}"
    );
    let body = format!("{}\n", body.trim_end());
    fs::write(
        &path,
        format!(
            "---\nid: {id}\ntype: research-note\ntitle: {title}\ncategory: {category}\n\
             created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n{body}"
        ),
    )
    .unwrap();
    path
}

/// Move the research note at `rel` to `category` through the one element
/// pipeline both frontends route to, returning the verification report.
fn try_move_note_to_category(
    vault: &Vault,
    rel: &str,
    category: &str,
) -> Result<nask_core::graph::RenameReport, nask_core::unified::UnifiedEditError> {
    let note = vault.root.join(rel);
    let version = file_version(&note);
    let ops = [nask_core::element_ops::ElementOp::CategorySet(
        nask_core::element_ops::CategorySetOp {
            category: category.to_string(),
        },
    )];
    let outcome = nask_core::unified::edit_elements(
        vault,
        &note.display().to_string(),
        &version,
        &ops,
        false,
        false,
    )?;
    Ok(outcome
        .verification
        .expect("a category move carries its verification report"))
}

/// [`try_move_note_to_category`] for a row whose move must land.
fn move_note_to_category(
    vault: &Vault,
    rel: &str,
    category: &str,
) -> nask_core::graph::RenameReport {
    try_move_note_to_category(vault, rel, category).expect("a category move must land")
}

/// The `DocError` inside a `UnifiedEditError::Docs`, or a panic naming what
/// the seam returned instead.
fn doc_error_of(error: nask_core::unified::UnifiedEditError) -> DocError {
    match error {
        nask_core::unified::UnifiedEditError::Docs(error) => error,
        other => panic!("the move's plan must fail with a doc error: {other:?}"),
    }
}

#[test]
fn a_moved_body_reanchors_its_third_file_links() {
    // The defect: a category move changes the directory, so the moved
    // body's source-relative destination names its OLD neighbour. The
    // moved document carries no self reference, so it is outside the
    // graph's inbound set — the plan appends a synthetic entry for it,
    // written at the old path and carried by the rename.
    let vault = init_vault("reanchor-third-file");
    write_doc_at(
        &vault,
        "docs/research/cat-src/neighbour.md",
        "NASK-nbr001",
        "Neighbour",
        None,
    );
    let note = write_note_with_links(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-rna001",
        "Re-anchoring Note",
        "cat-src",
        &["[Neighbour](neighbour.md)"],
    );

    let plan = doc::move_plan_for_test(
        &vault,
        "docs/research/cat-src/note.md",
        "docs/research/cat-dst/note.md",
    )
    .expect("the plan must build");
    assert!(
        plan.classification
            .iter()
            .all(|(path, _)| path != "docs/research/cat-src/note.md"),
        "a body with no self reference is outside the reported set: {:?}",
        plan.classification
    );
    assert_eq!(
        plan.rewrites.len(),
        1,
        "the synthetic moved-body entry is the plan's only write"
    );
    assert!(
        matches!(
            &plan.rewrites[0].0,
            doc::InboundRewrite::Doc(path) if path == &note
        ),
        "the moved body is written at its old path and carried by the move: {:?}",
        plan.rewrites[0].0
    );

    let report = move_note_to_category(&vault, "docs/research/cat-src/note.md", "cat-dst");
    let moved = vault.docs_dir().join("research/cat-dst/note.md");
    let text = fs::read_to_string(&moved).unwrap();
    assert!(
        text.contains("- [Neighbour](../cat-src/neighbour.md)"),
        "the destination is re-anchored from the new directory: {text}"
    );
    assert_eq!(
        history_entries(&text),
        1,
        "one body-changing write appends one entry: {text}"
    );
    let rel = "docs/research/cat-dst/note.md";
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling_links(rel).is_empty(),
        "every forward link resolves after the move: {:?}",
        graph.dangling_links(rel)
    );
    assert_eq!(
        report.touched,
        vec![rel.to_string()],
        "the moved document is the only touched file: {report:?}"
    );
    assert!(report.all_resolved, "{report:?}");
    assert_eq!(
        report.new_lint_findings, 0,
        "the landed document gains no lint finding: {report:?}"
    );
    assert_eq!(
        (report.files_resolved, report.files_unresolved),
        (0, 0),
        "the moved document's own references are counted in neither direction: {report:?}"
    );
    assert_report_invariant(&report);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_moved_body_with_only_preserved_forward_links_is_written_unchanged() {
    // A destination whose position relative to the body the move leaves
    // alone needs no re-anchoring: no entry, every body byte identical,
    // and no History entry.
    let vault = init_vault("reanchor-preserved");
    write_doc_at(&vault, "docs/other/third.md", "NASK-thd012", "Third", None);
    let note = write_note_with_links(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-rnp001",
        "Preserved Note",
        "cat-src",
        &["[Third](../../other/third.md)"],
    );
    let before = fs::read_to_string(&note).unwrap();

    let plan = doc::move_plan_for_test(
        &vault,
        "docs/research/cat-src/note.md",
        "docs/research/cat-dst/note.md",
    )
    .expect("the plan must build");
    assert!(
        plan.rewrites.is_empty(),
        "a preserved body adds no write: {:?}",
        plan.rewrites.len()
    );
    assert!(plan.skipped().is_empty(), "{:?}", plan.skipped());

    let report = move_note_to_category(&vault, "docs/research/cat-src/note.md", "cat-dst");
    let moved = vault.docs_dir().join("research/cat-dst/note.md");
    let after = fs::read_to_string(&moved).unwrap();
    assert_eq!(
        body_of(&after),
        body_of(&before),
        "a preserved forward link keeps every body byte"
    );
    assert_eq!(
        history_entries(&after),
        0,
        "an unchanged body adds no entry"
    );
    let landed = doc::read_doc(&vault, &moved.display().to_string()).unwrap();
    assert_eq!(
        landed.field_str("updated").as_deref(),
        Some("2026-01-01T00:00:00Z"),
        "a frontmatter-only write keeps the updated stamp"
    );
    assert!(report.all_resolved, "{report:?}");
    assert_report_invariant(&report);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_moved_body_with_no_links_adds_no_rewrite_entry() {
    // A body that owns no markdown link is written zero times: the plan
    // carries the moved-body check for its retarget audit, never a
    // rewrite.
    let vault = init_vault("reanchor-no-links");
    let note = write_note_with_links(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-rnl001",
        "No Links",
        "cat-src",
        &[],
    );
    let before = fs::read_to_string(&note).unwrap();

    let plan = doc::move_plan_for_test(
        &vault,
        "docs/research/cat-src/note.md",
        "docs/research/cat-dst/note.md",
    )
    .expect("the plan must build");
    assert!(plan.rewrites.is_empty(), "{:?}", plan.rewrites.len());
    assert!(plan.skipped().is_empty(), "{:?}", plan.skipped());

    let report = move_note_to_category(&vault, "docs/research/cat-src/note.md", "cat-dst");
    let moved = vault.docs_dir().join("research/cat-dst/note.md");
    let after = fs::read_to_string(&moved).unwrap();
    assert_eq!(
        body_of(&after),
        body_of(&before),
        "the body keeps every byte"
    );
    assert_eq!(history_entries(&after), 0, "no body write, no entry");
    assert!(report.all_resolved, "{report:?}");
    assert_report_invariant(&report);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_moved_body_carries_one_entry_for_a_self_reference_a_forward_link_and_a_protected_copy() {
    // The moved document IS in the graph's inbound set (its self
    // reference names it), and its body also carries a forward link and
    // a protected copy of that link inside the managed `## Comments`
    // span. Both effects compose into ONE entry, one captured version,
    // one write — and the protected copy is named once in the report at
    // the document's destination.
    let vault = init_vault("reanchor-composed");
    write_doc_at(
        &vault,
        "docs/research/cat-src/neighbour.md",
        "NASK-nbr013",
        "Neighbour",
        None,
    );
    let note = write_note_with_links(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-rcm001",
        "Composed Note",
        "cat-src",
        &["[Self](./note.md)", "[Neighbour](neighbour.md)"],
    );
    append_comment_section(&note, "[Neighbour copy](neighbour.md)");

    let plan = doc::move_plan_for_test(
        &vault,
        "docs/research/cat-src/note.md",
        "docs/research/cat-dst/note.md",
    )
    .expect("the plan must build");
    let moved_entries: Vec<&doc::InboundRewrite> = plan
        .rewrites
        .iter()
        .map(|(address, _, _, _)| address)
        .filter(|address| matches!(address, doc::InboundRewrite::Doc(path) if path == &note))
        .collect();
    assert_eq!(
        moved_entries.len(),
        1,
        "one aggregate entry for the moved address, never two"
    );
    assert_eq!(
        plan.rewrites.len(),
        1,
        "the moved address is the plan's only write: {:?}",
        plan.rewrites.len()
    );
    assert!(
        plan.skipped()
            .contains(&"docs/research/cat-src/note.md".to_string()),
        "the protected copy names the file: {:?}",
        plan.skipped()
    );

    let report = move_note_to_category(&vault, "docs/research/cat-src/note.md", "cat-dst");
    let moved = vault.docs_dir().join("research/cat-dst/note.md");
    let text = fs::read_to_string(&moved).unwrap();
    assert!(
        text.contains("- [Self](./note.md)"),
        "the self reference is re-emitted from the destination: {text}"
    );
    assert!(
        text.contains("- [Neighbour](../cat-src/neighbour.md)"),
        "the forward link is re-anchored in the same write: {text}"
    );
    assert!(
        text.contains("[Neighbour copy](neighbour.md)"),
        "the managed comment copy stays byte-identical: {text}"
    );
    assert_eq!(
        history_entries(&text),
        1,
        "one composed write appends exactly one entry: {text}"
    );
    assert_eq!(
        report.unresolved,
        vec!["docs/research/cat-dst/note.md".to_string()],
        "the moved document is named once, at its destination: {report:?}"
    );
    assert_eq!((report.files_resolved, report.files_unresolved), (0, 1));
    assert!(!report.all_resolved, "{report:?}");
    assert_eq!(
        nask_core::graph::move_verification_notice(&vault, &moved, &report),
        Some(
            "the move committed: the document is at docs/research/cat-dst/note.md; these files \
             still carry a reference the move could not rewrite: \
             docs/research/cat-dst/note.md"
                .to_string()
        ),
        "the notice is exact and direction-neutral: it may name the moved document itself"
    );
    assert_report_invariant(&report);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_writable_and_a_protected_link_to_one_target_keep_their_offsets() {
    // Two references to ONE destination: the writable one is re-anchored,
    // the protected copy to its right (later in offset order) stays
    // byte-identical. Neither the label nor the bytes around either link
    // shift into a corrupt state.
    let vault = init_vault("reanchor-offsets");
    write_doc_at(
        &vault,
        "docs/research/cat-src/neighbour.md",
        "NASK-nbr014",
        "Neighbour",
        None,
    );
    let note = write_note_with_links(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-off001",
        "Offsets",
        "cat-src",
        &["[Neighbour](neighbour.md)"],
    );
    append_comment_section(&note, "[Neighbour again](neighbour.md)");

    let report = move_note_to_category(&vault, "docs/research/cat-src/note.md", "cat-dst");
    let moved = vault.docs_dir().join("research/cat-dst/note.md");
    let text = fs::read_to_string(&moved).unwrap();
    assert!(
        text.contains("- [Neighbour](../cat-src/neighbour.md)"),
        "the writable reference is re-anchored: {text}"
    );
    assert!(
        text.contains("[Neighbour again](neighbour.md)"),
        "the protected copy in the same file keeps its spelling: {text}"
    );
    assert_eq!(
        text.matches("../cat-src/neighbour.md").count(),
        1,
        "exactly one of the two references moved: {text}"
    );
    assert_eq!(
        text.matches("](neighbour.md)").count(),
        1,
        "exactly one of the two references kept its bytes: {text}"
    );
    assert_eq!(
        report.unresolved,
        vec!["docs/research/cat-dst/note.md".to_string()],
        "the moved document is named for its protected copy: {report:?}"
    );
    assert_report_invariant(&report);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_destination_that_resolves_differently_after_the_move_aborts_it() {
    // A dead destination the move would make live silently changes what
    // the author's text names. The move refuses before its first write,
    // naming the destination and the file it would come to name.
    let vault = init_vault("reanchor-retarget");
    write_doc_at(
        &vault,
        "docs/research/cat-dst/neighbour.md",
        "NASK-rtr001",
        "Neighbour",
        None,
    );
    let note = write_note_with_links(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-rtr002",
        "Retarget",
        "cat-src",
        &["[Neighbour](neighbour.md)"],
    );
    let before_note = fs::read(&note).unwrap();
    let before_neighbour = fs::read(vault.root.join("docs/research/cat-dst/neighbour.md")).unwrap();

    let error = try_move_note_to_category(&vault, "docs/research/cat-src/note.md", "cat-dst")
        .expect_err("a dead destination the move would make live must abort it");
    let DocError::ReanchorRetargets {
        path,
        uri,
        resolves_to,
    } = doc_error_of(error)
    else {
        panic!("the abort is the typed retarget refusal");
    };
    assert_eq!(path, "docs/research/cat-src/note.md");
    assert_eq!(
        uri, "neighbour.md",
        "the URI is named as the author wrote it"
    );
    assert_eq!(
        resolves_to, "docs/research/cat-dst/neighbour.md",
        "the abort names the file the URI would come to name"
    );
    assert_eq!(
        fs::read(&note).unwrap(),
        before_note,
        "the source is byte-identical"
    );
    assert_eq!(
        fs::read(vault.root.join("docs/research/cat-dst/neighbour.md")).unwrap(),
        before_neighbour,
        "no other file was written"
    );
    assert!(
        !vault.docs_dir().join("research/cat-dst/note.md").exists(),
        "the move never landed"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_dead_destination_the_move_would_make_self_aborts_it() {
    // The self arm of the same audit: a same-directory rename whose dead
    // destination becomes the moved document's own new path.
    let vault = init_vault("reanchor-retarget-self");
    let note = write_doc_at(
        &vault,
        "docs/knowledge/note.md",
        "NASK-rts001",
        "Note",
        None,
    );
    let text = fs::read_to_string(&note).unwrap();
    fs::write(&note, format!("{text}\nSee [Moved](./renamed-note.md).\n")).unwrap();
    let before = fs::read(&note).unwrap();

    let error = doc::doc_rename_checked(
        &vault,
        "docs/knowledge/note.md",
        "renamed-note",
        &file_version(&note),
    )
    .expect_err("a dead destination the move would make self must abort it");
    let DocError::ReanchorRetargets {
        path,
        uri,
        resolves_to,
    } = error
    else {
        panic!("the abort is the typed retarget refusal: {error:?}");
    };
    assert_eq!(path, "docs/knowledge/note.md");
    assert_eq!(uri, "./renamed-note.md");
    assert_eq!(resolves_to, "docs/knowledge/renamed-note.md");
    assert_eq!(
        fs::read(&note).unwrap(),
        before,
        "the source is byte-identical"
    );
    assert!(
        !vault.docs_dir().join("knowledge/renamed-note.md").exists(),
        "the rename never landed"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_moved_body_preserves_a_fragment_and_title_through_each_sibling_category() {
    // A `.md` destination carrying a fragment and a title keeps both
    // byte-stable, and each sibling destination emits the form computed
    // from ITS own directory — never a string shared between them.
    for category in ["cat-dst1", "cat-dst2"] {
        let vault = init_vault(&format!("reanchor-sibling-{category}"));
        write_doc_at(
            &vault,
            "docs/research/cat-src/neighbour.md",
            "NASK-nbr016",
            "Neighbour",
            None,
        );
        write_note_with_links(
            &vault,
            "docs/research/cat-src/note.md",
            "NASK-rfr016",
            "Fragment Note",
            "cat-src",
            &["[Neighbour](neighbour.md#details \"the neighbour\")"],
        );

        let report = move_note_to_category(&vault, "docs/research/cat-src/note.md", category);
        let rel = format!("docs/research/{category}/note.md");
        let text = fs::read_to_string(vault.root.join(&rel)).unwrap();
        assert!(
            text.contains("- [Neighbour](../cat-src/neighbour.md#details \"the neighbour\")"),
            "{category}: the fragment and title survive: {text}"
        );
        let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
        assert!(
            graph.dangling_links(&rel).is_empty(),
            "{category}: {:?}",
            graph.dangling_links(&rel)
        );
        assert!(report.all_resolved, "{category}: {report:?}");
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[test]
fn a_moved_body_reanchors_a_link_to_a_registered_root_file() {
    // A registered root file is a node, so a destination that names it
    // resolves — and its emitted form is computed by `canonical_relative`,
    // because `link_form::emit` leaves a bare name unchanged and would
    // never move `README.md` to `../README.md`.
    let vault = init_vault("reanchor-root-readme");
    fs::write(vault.root.join("README.md"), "# Front door\n").unwrap();
    register_raw_keys(&vault, &["README.md"]);
    let note = write_doc_at(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-root01",
        "Root Linker",
        Some("[Front door](../../../README.md)"),
    );
    let pre_text = doc::read_doc(&vault, &note.display().to_string())
        .unwrap()
        .doc
        .to_markdown();

    let outcome = doc::doc_rename_checked_reporting(
        &vault,
        &note.display().to_string(),
        "root-linker",
        &file_version(&note),
    )
    .expect("the rename must land");
    let report = nask_core::graph::rename_report(
        &vault,
        &note,
        &outcome.path,
        nask_core::graph::RenameCoverage {
            rewritten: &outcome.rewritten,
            skipped: &outcome.skipped,
            managed_write: outcome.managed_write,
            register: None,
            stale_forward_targets: &[],
        },
        &pre_text,
    );

    let text = fs::read_to_string(&outcome.path).unwrap();
    assert!(
        text.contains("- [Front door](../../README.md)"),
        "the root link is emitted from the destination: {text}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling_links("docs/root-linker.md").is_empty(),
        "{:?}",
        graph.dangling_links("docs/root-linker.md")
    );
    assert!(report.all_resolved, "{report:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn managed_history_and_comments_protect_a_reference_while_a_register_entry_does_not() {
    // Protection follows ownership, not the heading name: a link inside a
    // managed `## History` or `## Comments` span is verbatim content the
    // move may not rewrite (and the file is named), while the same link in
    // an unowned register file's `## Comments` is repository-authored
    // content and is re-anchored like any other.
    let vault = init_vault("reanchor-span-ownership");
    write_doc_at(
        &vault,
        "docs/span-target.md",
        "NASK-spn018",
        "Span Target",
        None,
    );
    let history_linker = write_doc_at(
        &vault,
        "docs/history-linker.md",
        "NASK-his018",
        "History Linker",
        None,
    );
    let text = fs::read_to_string(&history_linker).unwrap();
    fs::write(
        &history_linker,
        format!(
            "{text}\n## History\n\n- 2026-01-01T00:00:00Z updated: see [target](span-target.md)\n"
        ),
    )
    .unwrap();
    let comments_linker = write_comments_span_doc(
        &vault,
        "docs/comments-linker.md",
        "NASK-cmt018",
        "See [target](span-target.md) here.",
    );
    let registered = write_registered_comments_doc(&vault, "See [[span-target]] here.");
    let before_history = fs::read(&history_linker).unwrap();
    let before_comments = fs::read(&comments_linker).unwrap();
    let before_registered = fs::read_to_string(&registered).unwrap();

    let report = span_target_report(&vault);

    assert_eq!(
        fs::read(&history_linker).unwrap(),
        before_history,
        "a managed History link is byte-identical"
    );
    assert_eq!(
        fs::read(&comments_linker).unwrap(),
        before_comments,
        "a managed Comments link is byte-identical"
    );
    let after_registered = fs::read_to_string(&registered).unwrap();
    assert!(
        after_registered.contains("[[span-target2]]"),
        "an unowned register file's Comments link is re-anchored: {after_registered}"
    );
    assert_eq!(
        after_registered,
        before_registered.replace("[[span-target]]", "[[span-target2]]"),
        "only the link bytes of the register file change"
    );
    assert_eq!(
        report.unresolved,
        vec![
            "docs/comments-linker.md".to_string(),
            "docs/history-linker.md".to_string()
        ],
        "both managed-span files are named: {report:?}"
    );
    assert_eq!(
        (report.files_resolved, report.files_unresolved),
        (1, 2),
        "the register file resolves back; the two managed spans do not: {report:?}"
    );
    assert!(!report.all_resolved, "{report:?}");
    assert_report_invariant(&report);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_moved_body_leaves_non_vault_destinations_alone() {
    // External, absolute, escaping, archived-record and non-`.md`
    // destinations are outside the vault-link rules: the move leaves
    // every one byte-identical and adds no entry for them.
    let vault = init_vault("reanchor-non-targets");
    let note = write_note_with_links(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-nvt001",
        "Non Targets",
        "cat-src",
        &[
            "[Web](https://example.com/page.md)",
            "[Absolute](/etc/passwd.md)",
            "[Escape](../../../../escape.md)",
            "[Archived](issues/.archive/closed.jsonl#NASK-gone01)",
            "[Not markdown](notes.txt)",
        ],
    );
    let before = fs::read_to_string(&note).unwrap();

    let report = move_note_to_category(&vault, "docs/research/cat-src/note.md", "cat-dst");
    let after = fs::read_to_string(vault.docs_dir().join("research/cat-dst/note.md")).unwrap();

    assert_eq!(
        body_of(&after),
        body_of(&before),
        "every non-vault destination keeps its bytes"
    );
    assert_eq!(history_entries(&after), 0, "no body write, no entry");
    assert!(report.all_resolved, "{report:?}");
    assert_report_invariant(&report);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_moved_body_moved_back_keeps_its_links_with_one_entry_per_body_change() {
    // Out and back: the outbound move changes the destination's
    // resolution, so it writes the body once and appends exactly one
    // History entry. The return trip changes no destination's resolution
    // — the outbound spelling still names the neighbour from the source
    // directory — so it writes nothing, appends no second entry and moves
    // no stamp, while every link still resolves.
    let vault = init_vault("reanchor-round-trip");
    write_doc_at(
        &vault,
        "docs/research/cat-src/neighbour.md",
        "NASK-nbr010",
        "Neighbour",
        None,
    );
    let note = write_note_with_links(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-rrt001",
        "Round Trip",
        "cat-src",
        &["[Neighbour](./neighbour.md)"],
    );
    let original_updated = doc::read_doc(&vault, &note.display().to_string())
        .unwrap()
        .field_str("updated")
        .unwrap();

    let out = move_note_to_category(&vault, "docs/research/cat-src/note.md", "cat-dst");
    let away = vault.docs_dir().join("research/cat-dst/note.md");
    let away_text = fs::read_to_string(&away).unwrap();
    assert!(
        away_text.contains("- [Neighbour](../cat-src/neighbour.md)"),
        "the outbound move re-anchors: {away_text}"
    );
    assert_eq!(history_entries(&away_text), 1, "{away_text}");
    let away_updated = doc::read_doc(&vault, &away.display().to_string())
        .unwrap()
        .field_str("updated")
        .unwrap();

    let back = move_note_to_category(&vault, "docs/research/cat-dst/note.md", "cat-src");
    let back_text = fs::read_to_string(&note).unwrap();
    assert!(
        back_text.contains("- [Neighbour](../cat-src/neighbour.md)"),
        "the return trip keeps the destination the outbound move wrote, and it still \
         resolves: {back_text}"
    );
    assert_eq!(
        history_entries(&back_text),
        1,
        "the return trip is not body-changing, so it appends no entry: {back_text}"
    );
    let landed = doc::read_doc(&vault, &note.display().to_string()).unwrap();
    assert_eq!(
        landed.field_str("updated"),
        Some(away_updated),
        "the return trip does not move the stamp"
    );
    assert_ne!(
        landed.field_str("updated"),
        Some(original_updated),
        "the outbound, body-changing move moved the stamp"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph
            .dangling_links("docs/research/cat-src/note.md")
            .is_empty(),
        "{:?}",
        graph.dangling_links("docs/research/cat-src/note.md")
    );
    assert!(out.all_resolved && back.all_resolved);
    fs::remove_dir_all(&vault.root).ok();
}

/// Make `dir` unreadable-and-unwritable for the duration of `body`, then
/// restore it — the failure-injection shape the permission tests share.
#[cfg(unix)]
fn with_readonly_dir<T>(dir: &std::path::Path, body: impl FnOnce() -> T) -> T {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(dir).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(dir, permissions).unwrap();
    let outcome = body();
    let mut permissions = fs::metadata(dir).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(dir, permissions).unwrap();
    outcome
}

#[cfg(unix)]
#[test]
fn a_failed_forward_rewrite_reports_the_batch_and_the_retry_converges() {
    // The batch's write phase commits the inbound linker and then fails on
    // the moved body itself: the source stays at its old path with the
    // pointer file rewritten, the progress is `1 of 2`, and the retry —
    // with the token the partial reports — converges.
    let vault = init_vault("reanchor-retry-batch");
    let note = write_note_with_links(
        &vault,
        "docs/research/projects/note.md",
        "NASK-rbt001",
        "Batch Retry",
        "projects",
        &["[Neighbour](neighbour.md)"],
    );
    write_doc_at(
        &vault,
        "docs/research/projects/neighbour.md",
        "NASK-nbr021",
        "Neighbour",
        None,
    );
    let linker = write_doc_at(
        &vault,
        "docs/a-linker.md",
        "NASK-lnk021",
        "A Linker",
        Some("[[docs/research/projects/note]]"),
    );
    let before_note = fs::read(&note).unwrap();
    let version = file_version(&note);

    let error = with_readonly_dir(&vault.docs_dir().join("research/projects"), || {
        doc::set_doc_category_checked(&vault, &note.display().to_string(), &version, "tooling")
    })
    .expect_err("the moved body cannot be written in a read-only directory");
    let DocError::PartialMove(partial) = error else {
        panic!("one committed write makes the failure a partial: {error:?}");
    };
    assert_eq!(
        partial.report().inbound,
        doc::InboundProgress {
            written: 1,
            planned: 2
        },
        "the linker committed; the moved body did not"
    );
    assert!(partial.completed.is_empty(), "the move never started");
    assert_eq!(
        fs::read(&note).unwrap(),
        before_note,
        "the source is unchanged"
    );
    assert!(
        fs::read_to_string(&linker)
            .unwrap()
            .contains("docs/research/tooling/note"),
        "the committed half is a real effect"
    );

    let retry_token = partial
        .version
        .clone()
        .expect("the partial carries a token");
    doc::set_doc_category_checked(&vault, &note.display().to_string(), &retry_token, "tooling")
        .expect("the retry converges");
    let moved = vault.docs_dir().join("research/tooling/note.md");
    let text = fs::read_to_string(&moved).unwrap();
    assert!(
        text.contains("- [Neighbour](../projects/neighbour.md)"),
        "the retry re-anchors the moved body: {text}"
    );
    assert_eq!(
        history_entries(&text),
        1,
        "one body write, one entry: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_landing_failure_after_the_forward_rewrite_reports_the_phase_and_the_retry_converges() {
    // The batch committed the moved body's re-anchoring, then the landing
    // failed: the reported phases are `[InboundRewrites]` and the retry,
    // with the carried token, converges on the same body.
    let vault = init_vault("reanchor-retry-landing");
    let note = write_note_with_links(
        &vault,
        "docs/research/projects/note.md",
        "NASK-rlt001",
        "Landing Retry",
        "projects",
        &["[Neighbour](neighbour.md)"],
    );
    write_doc_at(
        &vault,
        "docs/research/projects/neighbour.md",
        "NASK-nbr022",
        "Neighbour",
        None,
    );
    let version = file_version(&note);

    let error = with_readonly_dir(&vault.docs_dir().join("research"), || {
        doc::set_doc_category_checked(&vault, &note.display().to_string(), &version, "tooling")
    })
    .expect_err("the destination directory cannot be created");
    let DocError::PartialMove(partial) = error else {
        panic!("a committed batch makes the failure a partial: {error:?}");
    };
    assert_eq!(
        partial.completed,
        vec![doc::MovePhase::InboundRewrites],
        "the batch committed; the move never ran"
    );
    assert_eq!(
        partial.report().inbound,
        doc::InboundProgress {
            written: 1,
            planned: 1
        }
    );
    assert!(
        fs::read_to_string(&note)
            .unwrap()
            .contains("../projects/neighbour.md"),
        "the batch wrote the body at its old path, re-anchored from the destination"
    );

    let retry_token = partial
        .version
        .clone()
        .expect("the partial carries a token");
    doc::set_doc_category_checked(&vault, &note.display().to_string(), &retry_token, "tooling")
        .expect("the retry converges");
    let moved = vault.docs_dir().join("research/tooling/note.md");
    let text = fs::read_to_string(&moved).unwrap();
    assert!(
        text.contains("- [Neighbour](../projects/neighbour.md)"),
        "the retry lands the already-re-anchored body: {text}"
    );
    assert_eq!(
        history_entries(&text),
        1,
        "one body write, one entry: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn a_failed_final_write_retries_in_place_without_a_second_history_entry() {
    // The batch committed and the file landed; the category write then
    // failed. The phases are `[InboundRewrites, Moved]`, and the retry
    // takes the in-place arm — the file is already at its destination, so
    // only the frontmatter changes and no second History entry appears.
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("reanchor-retry-final");
    let note = write_note_with_links(
        &vault,
        "docs/research/projects/note.md",
        "NASK-rft001",
        "Final Retry",
        "projects",
        &["[Neighbour](neighbour.md)"],
    );
    write_doc_at(
        &vault,
        "docs/research/projects/neighbour.md",
        "NASK-nbr023",
        "Neighbour",
        None,
    );
    let version = file_version(&note);
    let destination_dir = vault.docs_dir().join("research/tooling");

    let error = doc::set_doc_category_checked_with_move_hook_for_test(
        &vault,
        &note.display().to_string(),
        &version,
        "tooling",
        &|phase, landed| {
            if phase == doc::MovePhase::Moved {
                assert!(landed.is_file(), "the file landed before the hook");
                let mut permissions = fs::metadata(landed.parent().unwrap())
                    .unwrap()
                    .permissions();
                permissions.set_mode(0o555);
                fs::set_permissions(landed.parent().unwrap(), permissions).unwrap();
            }
        },
    )
    .expect_err("the final write cannot land in a read-only directory");
    let mut permissions = fs::metadata(&destination_dir).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&destination_dir, permissions).unwrap();

    let DocError::PartialMove(partial) = error else {
        panic!("a committed batch and a landed file make the failure a partial: {error:?}");
    };
    assert_eq!(
        partial.completed,
        vec![doc::MovePhase::InboundRewrites, doc::MovePhase::Moved],
        "the batch committed and the file landed"
    );
    assert!(
        !vault.root.join("docs/research/projects/note.md").exists(),
        "the source moved"
    );
    let landed = destination_dir.join("note.md");
    assert!(landed.is_file(), "the file is at its destination");
    let landed_text = fs::read_to_string(&landed).unwrap();
    assert_eq!(
        history_entries(&landed_text),
        1,
        "the batch's one body write appended one entry: {landed_text}"
    );

    let retry_token = partial
        .version
        .clone()
        .expect("the partial carries a token");
    doc::set_doc_category_checked(
        &vault,
        &landed.display().to_string(),
        &retry_token,
        "tooling",
    )
    .expect("the retry is the in-place arm and completes");
    let retried = fs::read_to_string(&landed).unwrap();
    assert_eq!(
        history_entries(&retried),
        1,
        "the in-place retry adds no second entry: {retried}"
    );
    assert_eq!(
        doc::doc_category(&vault, &landed.display().to_string()).unwrap(),
        "tooling"
    );
    assert!(
        retried.contains("- [Neighbour](../projects/neighbour.md)"),
        "the re-anchored body survives the retry: {retried}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_plain_markdown_body_keeps_every_byte_because_it_never_travels() {
    // A file the vault does not manage declares no type, so it has no type
    // directory: its destination is its own directory and its body never
    // travels. The rename therefore writes no body at all — no frontmatter,
    // no History entry, no URI respelling — and the verbatim writer's
    // URI-only contract is exercised by an inbound plain file instead.
    let vault = init_vault("reanchor-plain-body");
    fs::create_dir_all(vault.docs_dir().join("sub")).unwrap();
    fs::write(vault.docs_dir().join("sub/neighbour.md"), "# Neighbour\n").unwrap();
    let plain = vault.docs_dir().join("sub/note.md");
    fs::write(&plain, "# Note\n\nSee [neighbour](neighbour.md).\n").unwrap();

    let moved = doc::doc_rename_checked(
        &vault,
        "docs/sub/note.md",
        "note-copy",
        &file_version(&plain),
    )
    .expect("a plain docs file renames");
    assert_eq!(moved, vault.docs_dir().join("sub/note-copy.md"));
    let text = fs::read_to_string(&moved).unwrap();
    assert_eq!(
        text, "# Note\n\nSee [neighbour](neighbour.md).\n",
        "the body is byte-identical: the file keeps its directory"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling_links("docs/sub/note-copy.md").is_empty(),
        "{:?}",
        graph.dangling_links("docs/sub/note-copy.md")
    );

    let back = doc::doc_rename_checked(
        &vault,
        "docs/sub/note-copy.md",
        "note",
        &file_version(&moved),
    )
    .expect("the return trip renames back");
    let round_trip = fs::read_to_string(&back).unwrap();
    assert_eq!(
        round_trip, "# Note\n\nSee [neighbour](neighbour.md).\n",
        "the return trip injects no managed block and keeps the resolving form"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling_links("docs/sub/note.md").is_empty(),
        "{:?}",
        graph.dangling_links("docs/note.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_plain_markdown_same_directory_round_trip_keeps_every_byte() {
    // R10's plain half: a plain file has no type directory, so it keeps the
    // directory it sits in and an out-and-back is a pair of same-directory
    // renames. The destination's resolution does not change on either leg,
    // so the body is never written and the returned bytes are the authored
    // ones.
    let vault = init_vault("reanchor-plain-round-trip");
    fs::create_dir_all(vault.docs_dir().join("sub")).unwrap();
    fs::write(vault.docs_dir().join("sub/neighbour.md"), "# Neighbour\n").unwrap();
    let plain = vault.docs_dir().join("note.md");
    let body = "# Note\n\nSee [neighbour](sub/neighbour.md).\n";
    fs::write(&plain, body).unwrap();

    let moved = doc::doc_rename_checked(&vault, "docs/note.md", "note-copy", &file_version(&plain))
        .expect("the outbound rename lands");
    assert_eq!(
        fs::read_to_string(&moved).unwrap(),
        body,
        "no body write on the way out"
    );

    let back = doc::doc_rename_checked(&vault, "docs/note-copy.md", "note", &file_version(&moved))
        .expect("the return rename lands");
    assert_eq!(
        fs::read_to_string(&back).unwrap(),
        body,
        "full-byte identity on the way back"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling_links("docs/note.md").is_empty(),
        "{:?}",
        graph.dangling_links("docs/note.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// G2a review findings: a span-protected reference is reported independently
// of its file's class, the retarget audit reads the author's own dead
// destinations rather than the rewrite's output, and a destination whose
// resolution the move leaves alone keeps the author's spelling.
// ---------------------------------------------------------------------------

#[test]
fn a_file_holding_a_live_reference_and_a_history_reference_is_named() {
    // The file's class is `Planned` (its Related link is rewritten), so a
    // candidate set keyed on the class names nothing — while the History
    // reference the move may not rewrite stays at its old spelling. The
    // report must name the file, not let the rewrite mask the span.
    let vault = init_vault("reanchor-history-candidate");
    write_note_with_links(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-hcn001",
        "History Candidate",
        "cat-src",
        &[],
    );
    let linker = write_doc_at(
        &vault,
        "docs/research/cat-src/linked-note.md",
        "NASK-hcn002",
        "Linked Note",
        Some("[Moved](note.md)"),
    );
    let history_entry =
        "- 2026-01-01T00:00:00Z updated: see [moved](docs/research/cat-src/note.md) here";
    let text = fs::read_to_string(&linker).unwrap();
    fs::write(&linker, format!("{text}\n## History\n\n{history_entry}\n")).unwrap();

    let report = move_note_to_category(&vault, "docs/research/cat-src/note.md", "cat-dst");

    let after = fs::read_to_string(&linker).unwrap();
    assert!(
        after.contains("- [Moved](../cat-dst/note.md)"),
        "the live reference is rewritten: {after}"
    );
    assert!(
        after.contains(history_entry),
        "the History reference stays byte-identical: {after}"
    );
    assert_eq!(
        report.unresolved,
        vec!["docs/research/cat-src/linked-note.md".to_string()],
        "the file carrying the protected reference is named: {report:?}"
    );
    assert_eq!(
        (report.files_resolved, report.files_unresolved),
        (1, 1),
        "the rewritten half resolves and the protected half is named: {report:?}"
    );
    assert!(!report.all_resolved, "{report:?}");
    assert!(
        nask_core::graph::move_verification_notice(
            &vault,
            &vault.docs_dir().join("research/cat-dst/note.md"),
            &report
        )
        .is_some_and(|notice| notice.contains("docs/research/cat-src/linked-note.md")),
        "the notice names the file"
    );
    let findings: Vec<_> = lint_doc(&vault, &linker)
        .into_iter()
        .filter(|finding| finding.rule == "MARKDOWN-LINK")
        .collect();
    assert_eq!(
        findings.len(),
        1,
        "the only link finding left is the protected History reference: {findings:?}"
    );
    assert!(
        findings[0].line > 0
            && after
                .lines()
                .nth(findings[0].line - 1)
                .is_some_and(|line| line == history_entry || line.trim() == history_entry),
        "the remaining finding is the protected line: {findings:?}"
    );
    let moved_lint: Vec<_> = lint_doc(&vault, &vault.docs_dir().join("research/cat-dst/note.md"))
        .into_iter()
        .filter(|finding| finding.rule == "MARKDOWN-LINK")
        .collect();
    assert!(
        moved_lint.is_empty(),
        "the moved document itself lints clean: {moved_lint:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_dead_destination_spelled_as_a_rewritten_links_emitted_form_aborts_the_move() {
    // `[A](x.md)` resolves beside the nested note, and the depth-changing
    // rename emits `./a/x.md`; `[Ghost](./a/x.md)` was dead before the
    // move (`docs/a/a/x.md`) and would resolve to `docs/a/x.md` after it.
    // The emitted spelling must not mask the author's dead reference.
    //
    // The control note without the ghost proves this geometry really
    // emits `./a/x.md`: a sibling category move would preserve its link
    // under the resolution-identity predicate, never emit it.
    let vault = init_vault("reanchor-retarget-emitted");
    write_doc_at(&vault, "docs/research/deep/x.md", "NASK-rte001", "X", None);
    let note = write_doc_at(
        &vault,
        "docs/research/deep/note.md",
        "NASK-rte002",
        "Note",
        None,
    );
    let text = fs::read_to_string(&note).unwrap();
    fs::write(
        &note,
        format!("{text}\nSee [A](x.md) and [Ghost](../research/deep/x.md).\n"),
    )
    .unwrap();
    let before = fs::read(&note).unwrap();

    let error = doc::doc_rename_checked(
        &vault,
        "docs/research/deep/note.md",
        "c",
        &file_version(&note),
    )
    .expect_err("a dead destination the rename would make live must abort it");
    let DocError::ReanchorRetargets {
        path,
        uri,
        resolves_to,
    } = error
    else {
        panic!("the abort is the typed retarget refusal: {error:?}");
    };
    assert_eq!(path, "docs/research/deep/note.md");
    assert_eq!(
        uri, "../research/deep/x.md",
        "the author's spelling is named"
    );
    assert_eq!(resolves_to, "docs/research/deep/x.md");
    assert_eq!(fs::read(&note).unwrap(), before, "nothing was written");
    assert!(
        !vault.docs_dir().join("knowledge/c.md").exists(),
        "the rename never landed"
    );

    let control = write_doc_at(
        &vault,
        "docs/research/deep/note2.md",
        "NASK-rte003",
        "Note Two",
        None,
    );
    let text = fs::read_to_string(&control).unwrap();
    fs::write(&control, format!("{text}\nSee [A](x.md).\n")).unwrap();
    let landed = doc::doc_rename_checked(
        &vault,
        "docs/research/deep/note2.md",
        "d",
        &file_version(&control),
    )
    .expect("an emitted destination alone is proved by identity");
    let after = fs::read_to_string(&landed).unwrap();
    assert!(
        after.contains("See [A](../research/deep/x.md)."),
        "the first link is genuinely emitted as the ghost's spelling: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_rename_reanchors_every_forward_destination_in_one_travelling_body() {
    // Two forward destinations both re-anchor and both grow. Right to
    // left, the second replacement must shift the first recorded
    // emission; a stale span makes the rewrite's own output look like the
    // author's dead text and refuses the move.
    let vault = init_vault("reanchor-two-forward-destinations");
    write_doc_at(&vault, "docs/a/t.md", "NASK-twd001", "T", None);
    write_doc_at(&vault, "docs/a/u.md", "NASK-twd002", "U", None);
    let note = write_doc_at(&vault, "docs/a/note.md", "NASK-twd003", "Note", None);
    let text = fs::read_to_string(&note).unwrap();
    fs::write(&note, format!("{text}\nSee [T](t.md) and [U](u.md).\n")).unwrap();

    let moved = doc::doc_rename_checked(&vault, "docs/a/note.md", "c", &file_version(&note))
        .expect("both forward destinations re-anchor without a false retarget refusal");
    let after = fs::read_to_string(&moved).unwrap();
    assert!(
        after.contains("See [T](../a/t.md) and [U](../a/u.md)."),
        "both links land re-anchored: {after}"
    );
    assert!(
        !vault.docs_dir().join("a/note.md").exists(),
        "the source moved"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling_links("docs/knowledge/c.md").is_empty(),
        "{:?}",
        graph.dangling_links("docs/knowledge/c.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_rename_reanchors_every_self_reference_in_one_travelling_body() {
    // A wikilink replacement to the left of a recorded markdown emission
    // must shift that span; with a stale span the emitted `./c.md` reads
    // as the author's dead destination and the move is refused.
    let vault = init_vault("reanchor-two-self-references");
    let note = write_doc_at(&vault, "docs/a/note.md", "NASK-tsr001", "Note", None);
    let text = fs::read_to_string(&note).unwrap();
    fs::write(
        &note,
        format!("{text}\nSee [[note]] and [Self](./note.md).\n"),
    )
    .unwrap();

    let moved = doc::doc_rename_checked(&vault, "docs/a/note.md", "c", &file_version(&note))
        .expect("both self references re-anchor without a false retarget refusal");
    let after = fs::read_to_string(&moved).unwrap();
    assert!(
        after.contains("[[c]]"),
        "the wikilink follows the new stem: {after}"
    );
    assert!(
        after.contains("[Self](./c.md)"),
        "the markdown self link is emitted: {after}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_dead_destination_spelled_as_the_self_links_emitted_form_aborts_the_rename() {
    // The rename rewrites `[Self](./a.md)` to `./c.md`; the author's
    // `[Future](./c.md)` was dead before the move and would become the
    // moved document itself. The emitted spelling must not mask it.
    let vault = init_vault("reanchor-retarget-self-emitted");
    let note = write_doc_at(&vault, "docs/knowledge/a.md", "NASK-rse001", "A", None);
    let text = fs::read_to_string(&note).unwrap();
    fs::write(
        &note,
        format!("{text}\nSee [Self](./a.md) and [Future](./c.md).\n"),
    )
    .unwrap();
    let before = fs::read(&note).unwrap();

    let error = doc::doc_rename_checked(&vault, "docs/knowledge/a.md", "c", &file_version(&note))
        .expect_err("a dead destination the rename would make self must abort it");
    let DocError::ReanchorRetargets {
        path,
        uri,
        resolves_to,
    } = error
    else {
        panic!("the abort is the typed retarget refusal: {error:?}");
    };
    assert_eq!(path, "docs/knowledge/a.md");
    assert_eq!(uri, "./c.md");
    assert_eq!(resolves_to, "docs/knowledge/c.md");
    assert_eq!(fs::read(&note).unwrap(), before, "nothing was written");
    assert!(
        !vault.docs_dir().join("knowledge/c.md").exists(),
        "the rename never landed"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn an_emitted_spelling_alone_is_not_a_retarget() {
    // The control: the rename rewrites `[Self](./a.md)` to `./c.md`,
    // which is dead when read from the old stem and live from the
    // destination — the audit's trigger shape. The rewrite's own emission
    // is excluded by the span it recorded, so the move lands and the
    // emitted form resolves from the destination.
    let vault = init_vault("reanchor-emitted-control");
    let note = write_doc_at(&vault, "docs/knowledge/a.md", "NASK-rec001", "A", None);
    let text = fs::read_to_string(&note).unwrap();
    fs::write(&note, format!("{text}\nSee [Self](./a.md).\n")).unwrap();

    doc::doc_rename_checked(&vault, "docs/knowledge/a.md", "c", &file_version(&note))
        .expect("an emitted destination is proved by identity");

    let after = fs::read_to_string(vault.docs_dir().join("knowledge/c.md")).unwrap();
    assert!(
        after.contains("See [Self](./c.md)."),
        "the destination is emitted from its own directory: {after}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling_links("docs/c.md").is_empty(),
        "{:?}",
        graph.dangling_links("docs/c.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_same_directory_rename_preserves_every_bare_forward_destination() {
    // A rename that keeps the directory leaves every relative destination
    // meaning exactly what it meant: the bare spelling is the author's and
    // must not be re-spelled, the body must not be written, and no History
    // entry may appear. The same holds one directory down.
    for (name, link) in [
        ("same-dir-preserved", "[B](b.md)"),
        ("same-dir-preserved-sub", "[B](sub/b.md)"),
    ] {
        let vault = init_vault(name);
        write_doc_at(&vault, "docs/knowledge/b.md", "NASK-sdp002", "B", None);
        write_doc_at(
            &vault,
            "docs/knowledge/sub/b.md",
            "NASK-sdp003",
            "Sub B",
            None,
        );
        let a = write_doc_at(&vault, "docs/knowledge/a.md", "NASK-sdp001", "A", None);
        let text = fs::read_to_string(&a).unwrap();
        fs::write(&a, format!("{text}\nSee {link}.\n")).unwrap();
        let before = fs::read_to_string(&a).unwrap();

        let moved = doc::doc_rename_checked(&vault, "docs/knowledge/a.md", "c", &file_version(&a))
            .expect("the rename must land");
        let after = fs::read_to_string(&moved).unwrap();
        assert_eq!(
            body_of(&after),
            body_of(&before),
            "{name}: the body keeps every byte"
        );
        assert_eq!(
            history_entries(&after),
            0,
            "{name}: no body write, no History entry: {after}"
        );
        let landed = doc::read_doc(&vault, &moved.display().to_string()).unwrap();
        assert_eq!(
            landed.field_str("updated").as_deref(),
            Some("2026-01-01T00:00:00Z"),
            "{name}: updated does not move"
        );
        let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
        assert!(
            graph.dangling_links("docs/knowledge/c.md").is_empty(),
            "{name}: {:?}",
            graph.dangling_links("docs/knowledge/c.md")
        );
        fs::remove_dir_all(&vault.root).ok();
    }
}

// ---------------------------------------------------------------------------
// G2c: a move's re-anchored forward targets.
//
// The plan carries the moved body's re-anchored destinations as lock
// addresses — a path, or an issue id — and the transaction revalidates them
// under its holds. A target that moved, was deleted, or is no longer the
// issue it was aborts the move before its first write; a target replaced at
// its path is the same identity and the move lands. Every fixture travels: a
// rename from `docs/research/cat-src/` to the docs root re-anchors its
// destinations, where a rename inside `docs/` would preserve them.
// ---------------------------------------------------------------------------

/// Every file's vault-relative path and bytes, sorted. An aborted move
/// writes no content; it may leave the destination directory it created
/// behind, because the directory is created under its key before the batch
/// whose revalidation aborts. This snapshot is what such a row compares.
fn snapshot_files(root: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    snapshot_tree(root)
        .into_iter()
        .filter_map(|(path, bytes)| bytes.map(|bytes| (path, bytes)))
        .collect()
}

/// Every file's vault-relative path and bytes, sorted, excluding the
/// transaction's own lock scaffolding. A move creates empty lock files under
/// `.nask/locks/`; they are not vault content, so the no-write assertion
/// compares content alone.
fn snapshot_tree(root: &std::path::Path) -> Vec<(String, Option<Vec<u8>>)> {
    fn walk(
        root: &std::path::Path,
        dir: &std::path::Path,
        out: &mut Vec<(String, Option<Vec<u8>>)>,
    ) {
        let mut entries: Vec<std::path::PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            if rel == ".nask/locks" || rel.starts_with(".nask/locks/") {
                continue;
            }
            if path.is_dir() {
                out.push((rel, None));
                walk(root, &path, out);
            } else {
                out.push((rel, Some(fs::read(&path).unwrap())));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

/// A plain doc at `docs/research/cat-src/<stem>.md` whose `## Related` list
/// carries `link`: the body travels on a rename to the docs root, so its
/// source-relative destinations are re-anchored.
fn write_travelling_doc(vault: &Vault, stem: &str, id: &str, link: &str) -> std::path::PathBuf {
    let title = format!("Travelling {stem}");
    write_doc_at(
        vault,
        &format!("docs/research/cat-src/{stem}.md"),
        id,
        &title,
        Some(link),
    )
}

/// The fields of `ReanchorTargetChanged` the rows assert: the moved
/// document, the emitted destination, the target's vault-relative path and
/// the reason clause.
fn expect_reanchor_target_changed(error: DocError) -> (String, String, String, &'static str) {
    match error {
        DocError::ReanchorTargetChanged {
            path,
            uri,
            target,
            reason,
        } => (path, uri, target, reason),
        other => panic!("expected ReanchorTargetChanged, got {other:?}"),
    }
}

#[test]
fn c2_a_forward_target_relocated_between_plan_and_write_aborts_the_rename() {
    let vault = init_vault("g2c-c2");
    let note = write_travelling_doc(&vault, "note", "NASK-g2c002", "[Third](../../third.md)");
    let third = write_doc_at(&vault, "docs/third.md", "NASK-g2c003", "Third", None);
    let version = file_version(&note);
    let relocated = vault.root.join("docs/elsewhere/third.md");
    let before = std::cell::RefCell::new(Vec::new());
    let error = doc::doc_rename_checked_with_hook_for_test(
        &vault,
        &note.display().to_string(),
        "note-two",
        &version,
        &|| {
            fs::create_dir_all(relocated.parent().unwrap()).unwrap();
            fs::rename(&third, &relocated).unwrap();
            *before.borrow_mut() = snapshot_files(&vault.root);
        },
    )
    .expect_err("a relocated forward target must abort the rename");
    let (path, uri, target, reason) = expect_reanchor_target_changed(error);
    assert_eq!(
        path, "docs/research/cat-src/note.md",
        "the abort names the moved document"
    );
    assert_eq!(target, "docs/third.md");
    assert_eq!(reason, "it was moved or deleted");
    assert_eq!(
        uri, "../third.md",
        "the abort names the emitted destination"
    );
    assert_eq!(
        snapshot_files(&vault.root),
        before.into_inner(),
        "the abort writes nothing: the tree matches the snapshot taken after the hook"
    );
    assert!(note.is_file(), "the abort keeps the source");
    assert!(
        !vault.docs_dir().join("note-two.md").exists(),
        "the abort lands nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c3_a_forward_target_deleted_before_the_batch_aborts_the_move() {
    let vault = init_vault("g2c-c3");
    let note = write_travelling_doc(&vault, "note", "NASK-g2c004", "[Third](../../third.md)");
    let third = write_doc_at(&vault, "docs/third.md", "NASK-g2c005", "Third", None);
    let version = file_version(&note);
    let before = std::cell::RefCell::new(Vec::new());
    let error = doc::doc_rename_checked_with_hook_for_test(
        &vault,
        &note.display().to_string(),
        "note-two",
        &version,
        &|| {
            fs::remove_file(&third).unwrap();
            *before.borrow_mut() = snapshot_files(&vault.root);
        },
    )
    .expect_err("a deleted forward target must abort the rename");
    let (_, _, target, reason) = expect_reanchor_target_changed(error);
    assert_eq!(target, "docs/third.md");
    assert_eq!(reason, "it was moved or deleted");
    assert_eq!(
        snapshot_files(&vault.root),
        before.into_inner(),
        "the abort writes nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c6_an_issue_forward_target_whose_id_changed_aborts_the_move() {
    let vault = init_vault("g2c-c6");
    let issue = nask_core::issue::create_issue(&vault, "Forward Issue", Some("body")).unwrap();
    let issue_path = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();
    let issue_rel = graph_path(&vault, &issue_path);
    let link =
        nask_core::link_form::canonical_relative("docs/research/cat-src/note.md", &issue_rel);
    let note = write_travelling_doc(&vault, "note", "NASK-g2c006", &format!("[Issue]({link})"));
    let version = file_version(&note);
    let rewritten = fs::read_to_string(&issue_path)
        .unwrap()
        .replacen(&issue.id, "NASK-g2c999", 1);
    let before = std::cell::RefCell::new(Vec::new());
    let error = doc::doc_rename_checked_with_hook_for_test(
        &vault,
        &note.display().to_string(),
        "note-two",
        &version,
        &|| {
            fs::write(&issue_path, &rewritten).unwrap();
            *before.borrow_mut() = snapshot_files(&vault.root);
        },
    )
    .expect_err("an issue target whose id changed must abort the rename");
    let (_, uri, target, reason) = expect_reanchor_target_changed(error);
    assert_eq!(target, issue_rel);
    assert_eq!(reason, "it is now a different issue");
    assert_eq!(
        uri,
        nask_core::link_form::emit("docs/knowledge/note-two.md", &issue_rel)
    );
    assert_eq!(
        snapshot_files(&vault.root),
        before.into_inner(),
        "the abort writes nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c7_an_issue_forward_target_replaced_at_its_path_aborts_the_move() {
    let vault = init_vault("g2c-c7");
    let issue = nask_core::issue::create_issue(&vault, "Forward Issue", Some("body")).unwrap();
    let issue_path = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();
    let issue_rel = graph_path(&vault, &issue_path);
    let link =
        nask_core::link_form::canonical_relative("docs/research/cat-src/note.md", &issue_rel);
    let note = write_travelling_doc(&vault, "note", "NASK-g2c007", &format!("[Issue]({link})"));
    let version = file_version(&note);
    let replacement = fs::read_to_string(&issue_path)
        .unwrap()
        .replacen(&issue.id, "NASK-g2c777", 1)
        .replacen("Forward Issue", "Replacement Issue", 1);
    let before = std::cell::RefCell::new(Vec::new());
    let error = doc::doc_rename_checked_with_hook_for_test(
        &vault,
        &note.display().to_string(),
        "note-two",
        &version,
        &|| {
            fs::write(&issue_path, &replacement).unwrap();
            *before.borrow_mut() = snapshot_files(&vault.root);
        },
    )
    .expect_err("an issue target replaced at its path must abort the rename");
    let (_, _, target, reason) = expect_reanchor_target_changed(error);
    assert_eq!(target, issue_rel);
    assert_eq!(reason, "it is now a different issue");
    assert_eq!(
        snapshot_files(&vault.root),
        before.into_inner(),
        "the abort writes nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c8_a_path_forward_target_replaced_at_its_path_still_resolves() {
    let vault = init_vault("g2c-c8");
    let note = write_travelling_doc(&vault, "note", "NASK-g2c008", "[Third](../../third.md)");
    let third = write_doc_at(&vault, "docs/third.md", "NASK-g2c003", "Third", None);
    let version = file_version(&note);
    let landed = doc::doc_rename_checked_with_hook_for_test(
        &vault,
        &note.display().to_string(),
        "note-two",
        &version,
        &|| {
            write_doc_at(&vault, "docs/third.md", "NASK-other9", "Occupant", None);
        },
    )
    .expect("path identity is the contract: a replacement at the path is the same target");
    assert_eq!(landed, vault.docs_dir().join("knowledge/note-two.md"));
    let text = fs::read_to_string(&landed).unwrap();
    assert!(
        text.contains("(../third.md)"),
        "the destination is emitted from the new directory: {text}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph
            .resolve_md_uri("docs/knowledge/note-two.md", "../third.md")
            .map(str::to_string),
        Some("docs/third.md".to_string()),
        "the destination resolves to the occupant at the path"
    );
    assert!(
        graph
            .dangling_links("docs/knowledge/note-two.md")
            .is_empty(),
        "no destination dangles from the landed document: {:?}",
        graph.dangling_links("docs/knowledge/note-two.md")
    );
    assert!(third.is_file(), "the occupant stays at the path");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c9_a_forward_target_moved_before_the_scan_is_left_alone() {
    let vault = init_vault("g2c-c9");
    let note = write_travelling_doc(&vault, "note", "NASK-g2c009", "[Gone](../../gone.md)");
    let before = fs::read_to_string(&note).unwrap();
    let landed = doc::doc_rename_checked(
        &vault,
        &note.display().to_string(),
        "note-two",
        &file_version(&note),
    )
    .expect("a destination that resolves to nothing never aborts");
    let text = fs::read_to_string(&landed).unwrap();
    assert!(
        text.contains("[Gone](../../gone.md)"),
        "the dead destination is left byte-identical at that link: {text}"
    );
    assert_eq!(
        body_of(&text),
        body_of(&before),
        "a dead destination plans no write"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c10_a_category_move_revalidates_a_relocated_forward_target() {
    let vault = init_vault("g2c-c10");
    let target = write_doc_at(
        &vault,
        "docs/research/cat-src/third.md",
        "NASK-g2c013",
        "Third",
        None,
    );
    let note = write_research_note_at(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-g2c010",
        "Note",
        "cat-src",
        Some("[Third](third.md)"),
    );
    let plan = doc::move_plan_for_test(
        &vault,
        "docs/research/cat-src/note.md",
        "docs/research/cat-dst/note.md",
    )
    .expect("the plan must build");
    let version = file_version(&note);
    let relocated = vault.root.join("docs/research/cat-src/elsewhere.md");
    fs::rename(&target, &relocated).unwrap();
    let before = snapshot_files(&vault.root);
    let error = doc::set_doc_category_checked_with_plan_for_test(
        &vault,
        &note.display().to_string(),
        &version,
        "cat-dst",
        plan,
    )
    .expect_err("a relocated forward target must abort the category move");
    let (_, _, target_rel, reason) = expect_reanchor_target_changed(error);
    assert_eq!(target_rel, "docs/research/cat-src/third.md");
    assert_eq!(reason, "it was moved or deleted");
    assert_eq!(
        snapshot_files(&vault.root),
        before,
        "the abort writes nothing"
    );
    assert!(note.is_file(), "the abort keeps the source");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c11_the_unchecked_category_arm_revalidates_the_same_target() {
    let vault = init_vault("g2c-c11");
    let target = write_doc_at(
        &vault,
        "docs/research/cat-src/third.md",
        "NASK-g2c014",
        "Third",
        None,
    );
    let note = write_research_note_at(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-g2c011",
        "Note",
        "cat-src",
        Some("[Third](third.md)"),
    );
    let relocated = vault.root.join("docs/research/cat-src/elsewhere.md");
    let before = std::cell::RefCell::new(Vec::new());
    let error = doc::set_doc_category_with_hook_for_test(
        &vault,
        &note.display().to_string(),
        "cat-dst",
        &|| {
            fs::rename(&target, &relocated).unwrap();
            *before.borrow_mut() = snapshot_files(&vault.root);
        },
    )
    .expect_err("the unchecked arm revalidates the same forward target");
    let (_, _, target_rel, reason) = expect_reanchor_target_changed(error);
    assert_eq!(target_rel, "docs/research/cat-src/third.md");
    assert_eq!(reason, "it was moved or deleted");
    assert_eq!(
        snapshot_files(&vault.root),
        before.into_inner(),
        "the abort writes nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c12_an_unchanged_malformed_issue_target_does_not_abort_the_move() {
    let vault = init_vault("g2c-c12");
    fs::create_dir_all(vault.issues_dir().join("open")).unwrap();
    let malformed = vault.issues_dir().join("open/NASK-g2c012.md");
    fs::write(&malformed, "---\nid: NASK-g2c012\n---\n\n# Malformed\n").unwrap();
    let issue_rel = "issues/open/NASK-g2c012.md";
    let link = nask_core::link_form::canonical_relative("docs/research/cat-src/note.md", issue_rel);
    let note = write_travelling_doc(&vault, "note", "NASK-g2c015", &format!("[Issue]({link})"));
    let landed = doc::doc_rename_checked(
        &vault,
        &note.display().to_string(),
        "note-two",
        &file_version(&note),
    )
    .expect("an unchanged issue target whose id reads equal must not abort the move");
    let text = fs::read_to_string(&landed).unwrap();
    let expected = nask_core::link_form::emit("docs/note-two.md", issue_rel);
    assert!(
        text.contains(&expected),
        "the destination is the emitted form ({expected}): {text}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph
            .resolve_md_uri("docs/note-two.md", &expected)
            .map(str::to_string),
        Some(issue_rel.to_string()),
        "the destination resolves to the issue node"
    );
    assert!(
        graph.dangling_links("docs/note-two.md").is_empty(),
        "no destination dangles from the landed document: {:?}",
        graph.dangling_links("docs/note-two.md")
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c14_an_issue_forward_target_whose_id_was_stripped_aborts_the_move() {
    // The Issue class demands the plan-time id, not merely a live file: an
    // id removed in place is "it no longer carries its id". The abort names
    // the moved document, the emitted destination and the target, and
    // writes nothing.
    let vault = init_vault("g2c-c14");
    let issue = nask_core::issue::create_issue(&vault, "Forward Issue", Some("body")).unwrap();
    let issue_path = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();
    let issue_rel = graph_path(&vault, &issue_path);
    let link =
        nask_core::link_form::canonical_relative("docs/research/cat-src/note.md", &issue_rel);
    let note = write_travelling_doc(&vault, "note", "NASK-g2c016", &format!("[Issue]({link})"));
    let version = file_version(&note);
    let stripped = fs::read_to_string(&issue_path)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("id:"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert!(
        !stripped.contains("id:"),
        "the hook strips the frontmatter id: {stripped}"
    );
    let before = std::cell::RefCell::new(Vec::new());
    let error = doc::doc_rename_checked_with_hook_for_test(
        &vault,
        &note.display().to_string(),
        "note-two",
        &version,
        &|| {
            fs::write(&issue_path, &stripped).unwrap();
            *before.borrow_mut() = snapshot_files(&vault.root);
        },
    )
    .expect_err("an issue target that lost its id must abort the rename");
    let (path, uri, target, reason) = expect_reanchor_target_changed(error);
    assert_eq!(path, "docs/research/cat-src/note.md");
    assert_eq!(
        uri,
        nask_core::link_form::emit("docs/knowledge/note-two.md", &issue_rel)
    );
    assert_eq!(target, issue_rel);
    assert_eq!(reason, "it no longer carries its id");
    assert_eq!(
        snapshot_files(&vault.root),
        before.into_inner(),
        "the abort writes nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c19_the_rename_plan_answers_a_source_vanished_after_the_scan() {
    // The plan's synthetic moved-body read runs before the transaction's
    // keys are taken. A source a concurrent move relocated between the
    // graph scan and that read is the same losing interleaving as the
    // post-lock read, and must answer the doc family's typed not-found.
    let vault = init_vault("g2c-c19");
    let note = write_travelling_doc(&vault, "note", "NASK-g2c019", "[Third](../../third.md)");
    write_doc_at(&vault, "docs/third.md", "NASK-g2c020", "Third", None);
    let version = file_version(&note);
    let before = std::cell::RefCell::new(Vec::new());
    let error = doc::doc_rename_checked_with_hook_for_test(
        &vault,
        &note.display().to_string(),
        "note-two",
        &version,
        &|| {
            fs::remove_file(&note).unwrap();
            *before.borrow_mut() = snapshot_files(&vault.root);
        },
    )
    .expect_err("a source vanished before the plan's read must abort the rename");
    assert!(
        matches!(
            &error,
            DocError::NotFound(path)
                if path == &nask_core::graph::vault_relative_path(&vault, &note)
        ),
        "the vanished source is the doc family's typed not-found: {error:?}"
    );
    assert!(
        !error.to_string().contains("parse error") && !error.to_string().contains("io error"),
        "no raw parse/io detail reaches the caller: {error}"
    );
    assert_eq!(
        snapshot_files(&vault.root),
        before.into_inner(),
        "the abort writes nothing"
    );
    assert!(
        !vault.docs_dir().join("note-two.md").exists(),
        "the abort lands nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c20_the_category_plan_answers_a_source_vanished_after_the_scan() {
    let vault = init_vault("g2c-c20");
    let note = write_research_note_at(
        &vault,
        "docs/research/cat-src/note.md",
        "NASK-g2c021",
        "Note",
        "cat-src",
        Some("[Third](third.md)"),
    );
    write_doc_at(
        &vault,
        "docs/research/cat-src/third.md",
        "NASK-g2c022",
        "Third",
        None,
    );
    let before = std::cell::RefCell::new(Vec::new());
    let error = doc::set_doc_category_with_hook_for_test(
        &vault,
        &note.display().to_string(),
        "cat-dst",
        &|| {
            fs::remove_file(&note).unwrap();
            *before.borrow_mut() = snapshot_files(&vault.root);
        },
    )
    .expect_err("a source vanished before the plan's read must abort the category move");
    assert!(
        matches!(
            &error,
            DocError::NotFound(path)
                if path == &nask_core::graph::vault_relative_path(&vault, &note)
        ),
        "the vanished source is the doc family's typed not-found: {error:?}"
    );
    assert!(
        !error.to_string().contains("parse error") && !error.to_string().contains("io error"),
        "no raw parse/io detail reaches the caller: {error}"
    );
    assert_eq!(
        snapshot_files(&vault.root),
        before.into_inner(),
        "the abort writes nothing"
    );
    assert!(
        !vault.docs_dir().join("research/cat-dst/note.md").exists(),
        "the abort lands nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn c15_an_issue_forward_target_deleted_before_the_batch_aborts_as_a_deletion() {
    // The Issue arm's other unreadable state: the file at the plan-time
    // path is gone, so the abort is a deletion. The Path-class deletion row
    // (c3) does not reach this branch — the Issue variant is the one that
    // reads the file to compare the id.
    let vault = init_vault("g2c-c15");
    let issue = nask_core::issue::create_issue(&vault, "Forward Issue", Some("body")).unwrap();
    let issue_path = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();
    let issue_rel = graph_path(&vault, &issue_path);
    let link =
        nask_core::link_form::canonical_relative("docs/research/cat-src/note.md", &issue_rel);
    let note = write_travelling_doc(&vault, "note", "NASK-g2c017", &format!("[Issue]({link})"));
    let version = file_version(&note);
    let before = std::cell::RefCell::new(Vec::new());
    let error = doc::doc_rename_checked_with_hook_for_test(
        &vault,
        &note.display().to_string(),
        "note-two",
        &version,
        &|| {
            fs::remove_file(&issue_path).unwrap();
            *before.borrow_mut() = snapshot_files(&vault.root);
        },
    )
    .expect_err("an issue target deleted before the batch must abort the rename");
    let (path, uri, target, reason) = expect_reanchor_target_changed(error);
    assert_eq!(path, "docs/research/cat-src/note.md");
    assert_eq!(
        uri,
        nask_core::link_form::emit("docs/knowledge/note-two.md", &issue_rel)
    );
    assert_eq!(target, issue_rel);
    assert_eq!(reason, "it was moved or deleted");
    assert_eq!(
        snapshot_files(&vault.root),
        before.into_inner(),
        "the abort writes nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Write a live issue at the status-only home (`issues/open/`) with
/// `project: p` in its frontmatter, so its canonical write location is
/// `issues/p/open/<stem>.md`. Returns its id and the path it starts at.
fn write_project_issue_at_status_only_home(
    vault: &Vault,
    body: &str,
) -> (String, std::path::PathBuf) {
    let issue = nask_core::issue::create_issue(vault, "Inbound Issue", Some(body)).unwrap();
    let path = nask_core::issue::find_issue_path(vault, &issue.id).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let with_project =
        parse::set_frontmatter_key(&text, "project", Value::String("p".to_string())).unwrap();
    fs::write(&path, with_project).unwrap();
    (issue.id, path)
}

/// Write a live issue at `issues/open/` with no `project`, so the status
/// directory it starts in is also its canonical write location. Returns
/// its id and the path it starts at.
fn write_issue_at_open(vault: &Vault, body: &str) -> (String, std::path::PathBuf) {
    let issue = nask_core::issue::create_issue(vault, "Inbound Issue", Some(body)).unwrap();
    let path = nask_core::issue::find_issue_path(vault, &issue.id).unwrap();
    (issue.id, path)
}

#[test]
fn a_relocated_inbound_issue_source_aborts_the_move_before_any_write() {
    // The plan captures the path a body's emitted destinations are computed
    // against, and the preflight compares it with the file's current path
    // and with the path its own writer derives, both under the holds. A
    // live issue is read by id, so a relocation between the graph scan and
    // the lock-held write keeps the version token intact while the file
    // lands in a different directory; without the comparison the body would
    // be written with destinations computed for its old directory.
    //
    // Strip control: removing the emit-source comparison completes the move
    // and leaves the issue at `issues/p/open/` carrying
    // `../../docs/research/infra/r.md` — the form valid from
    // `issues/open/` — where the resolving form from `issues/p/open/` is
    // `../../../docs/research/infra/r.md`. This row goes red; the
    // stationary companion stays green.
    let vault = init_vault("inbound-issue-relocated");
    let note = write_research_note_at(&vault, "docs/r.md", "NASK-hsa101", "R", "notes", None);
    let (issue_id, issue_open) =
        write_project_issue_at_status_only_home(&vault, "[R](../../docs/r.md)");
    let file_name = issue_open.file_name().unwrap().to_str().unwrap().to_owned();
    let issue_project = vault.issues_dir().join("p").join("open").join(&file_name);
    let issue_before = fs::read_to_string(&issue_open).unwrap();
    let note_before = fs::read_to_string(&note).unwrap();

    let plan = doc::move_plan_for_test(&vault, "docs/r.md", "docs/research/infra/r.md")
        .expect("the plan must build");
    assert!(
        plan.rewrites
            .iter()
            .any(|(address, _, _, _)| matches!(address, doc::InboundRewrite::Issue(_))),
        "the live issue is a planned inbound rewrite"
    );

    // The relocation: same bytes, a different directory — the state a
    // concurrent move produces inside the plan-to-write window.
    fs::create_dir_all(issue_project.parent().unwrap()).unwrap();
    fs::rename(&issue_open, &issue_project).unwrap();
    assert_eq!(
        fs::read_to_string(&issue_project).unwrap(),
        issue_before,
        "the relocation changes no bytes, so the version token still matches"
    );

    let version = file_version(&note);
    let Err(error) = doc::set_doc_category_checked_with_plan_for_test(
        &vault,
        &note.display().to_string(),
        &version,
        "infra",
        plan,
    ) else {
        let written = fs::read_to_string(&issue_project).unwrap();
        panic!(
            "a relocated inbound issue source must abort the move before any write, but the \
             move completed and wrote the issue body as: {written:?}"
        );
    };
    let (file, planned, current) = match error {
        DocError::InboundSourceMoved {
            file,
            planned,
            current,
        } => (file, planned, current),
        other => panic!("expected the typed inbound-source abort, got {other:?}"),
    };
    assert_eq!(file, issue_id, "the abort names the file");
    assert_eq!(
        planned,
        format!("issues/open/{file_name}"),
        "the abort names the plan-time location"
    );
    assert_eq!(
        current,
        format!("issues/p/open/{file_name}"),
        "the abort names the current location"
    );
    assert!(note.is_file(), "the source did not move");
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        note_before,
        "the source bytes are untouched"
    );
    assert!(
        !vault.docs_dir().join("research/infra/r.md").exists(),
        "no destination is written"
    );
    assert_eq!(
        fs::read_to_string(&issue_project).unwrap(),
        issue_before,
        "the relocated issue is byte-identical: nothing is retracted after a commit"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_stationary_inbound_issue_source_still_rewrites_and_resolves() {
    // The emit-source comparison must not degrade into a blanket refusal: an
    // issue already at its project home keeps the planned emission base, so
    // the move lands and the destination is emitted from where the body
    // lives — and that destination resolves from there.
    let vault = init_vault("inbound-issue-stationary");
    let note = write_research_note_at(&vault, "docs/r.md", "NASK-hsa102", "R", "notes", None);
    let (_, issue_open) =
        write_project_issue_at_status_only_home(&vault, "[R](../../../docs/r.md)");
    let file_name = issue_open.file_name().unwrap().to_str().unwrap().to_owned();
    let issue_project = vault.issues_dir().join("p").join("open").join(&file_name);
    fs::create_dir_all(issue_project.parent().unwrap()).unwrap();
    fs::rename(&issue_open, &issue_project).unwrap();

    let plan = doc::move_plan_for_test(&vault, "docs/r.md", "docs/research/infra/r.md")
        .expect("the plan must build");
    let landed = doc::set_doc_category_checked_with_plan_for_test(
        &vault,
        &note.display().to_string(),
        &file_version(&note),
        "infra",
        plan,
    )
    .expect("a stationary inbound issue source must not refuse the move");
    let moved_rel = "docs/research/infra/r.md";
    assert_eq!(
        landed.to,
        vault.docs_dir().join("research/infra/r.md"),
        "the move lands"
    );
    let issue_rel = graph_path(&vault, &issue_project);
    let written = fs::read_to_string(&issue_project).unwrap();
    let emitted = nask_core::link_form::emit(&issue_rel, moved_rel);
    assert!(
        written.contains(&format!("]({emitted})")),
        "the body carries the destination emitted from its own directory ({emitted}): {written}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph
            .resolve_md_uri(&issue_rel, &emitted)
            .map(str::to_string),
        Some(moved_rel.to_string()),
        "the written destination resolves to the moved document"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[expect(
    clippy::too_many_lines,
    reason = "one row: the layout verdict, its zero-write account, and the settling recovery that makes the same move land"
)]
#[test]
fn a_stationary_non_canonical_inbound_issue_source_reports_the_layout_verdict() {
    // Nothing moves here: the issue sits at `issues/open/` while its own
    // writer derives `issues/p/open/` from the `project` frontmatter, so the
    // plan's emission base and the writer's landing path differ before any
    // concurrent actor exists. Reporting a move would be false and the
    // "plan again" remedy would re-fire forever; the abort must name the
    // file, its current path and its canonical path, and prescribe settling
    // the location first. Settling it (a versioned issue write that carries
    // the link spelling valid from the canonical home) makes the same move
    // land and resolve.
    //
    // Strip control: removing the canonical-target comparison lets the
    // preflight pass, and the batch's own write relocates the issue while
    // emitting `../../docs/research/infra/r.md` — the form valid from
    // `issues/open/`. This row goes red; the relocated and stationary
    // companion rows stay green.
    let vault = init_vault("inbound-issue-non-canonical");
    let note = write_research_note_at(&vault, "docs/r.md", "NASK-hsa103", "R", "notes", None);
    let (issue_id, issue_open) =
        write_project_issue_at_status_only_home(&vault, "[R](../../docs/r.md)");
    let file_name = issue_open.file_name().unwrap().to_str().unwrap().to_owned();
    let issue_project = vault.issues_dir().join("p").join("open").join(&file_name);
    let issue_before = fs::read_to_string(&issue_open).unwrap();
    let note_before = fs::read_to_string(&note).unwrap();
    assert!(
        !issue_project.exists(),
        "the pre-state is a misplaced issue, not a relocated one"
    );

    let plan = doc::move_plan_for_test(&vault, "docs/r.md", "docs/research/infra/r.md")
        .expect("the plan must build");
    let version = file_version(&note);
    let Err(error) = doc::set_doc_category_checked_with_plan_for_test(
        &vault,
        &note.display().to_string(),
        &version,
        "infra",
        plan,
    ) else {
        panic!("a stationary non-canonical inbound issue source must abort the move");
    };
    let message = error.to_string();
    assert!(
        !message.contains("moved during the operation"),
        "a stationary source must not be reported as moved: {message}"
    );
    assert!(
        message.contains("settle the issue's location"),
        "the remedy settles the issue's location: {message}"
    );
    assert!(
        message.contains("write the issue once"),
        "the write-once remedy settles either variant: {message}"
    );
    assert!(
        message.contains("nask vault doctor fix --only layout"),
        "the layout repair is spelled with its command and area: {message}"
    );
    assert_eq!(
        message.matches("vault doctor fix").count(),
        message
            .matches("nask vault doctor fix --only layout")
            .count(),
        "the message promises no bare `vault doctor fix`: {message}"
    );
    let (file, current, canonical) = match error {
        DocError::InboundSourceNotCanonical {
            file,
            current,
            canonical,
        } => (file, current, canonical),
        other => panic!("expected the layout verdict, got {other:?}"),
    };
    assert_eq!(file, issue_id, "the abort names the file");
    assert_eq!(
        current,
        format!("issues/open/{file_name}"),
        "the abort names the path the file occupies"
    );
    assert_eq!(
        canonical,
        format!("issues/p/open/{file_name}"),
        "the abort names the canonical path"
    );
    assert!(
        issue_open.is_file(),
        "the abort leaves the misplaced issue where it is"
    );
    assert_eq!(
        fs::read_to_string(&issue_open).unwrap(),
        issue_before,
        "the issue is byte-identical: nothing was written"
    );
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        note_before,
        "the source bytes are untouched"
    );
    assert!(
        !vault.docs_dir().join("research/infra/r.md").exists(),
        "no destination is written"
    );
    assert!(
        !issue_project.exists(),
        "the abort does not relocate the issue"
    );

    // The prescribed recovery: settle the issue's location through its own
    // writer, carrying the link spelling valid from the settled home.
    let mut issue = nask_core::issue::read_issue(&vault, &issue_id).unwrap();
    // The token binds to the bytes on disk, so it is captured before the
    // body moves to the form valid from the settled home.
    let issue_version = issue.version();
    issue.body = "[R](../../../docs/r.md)".to_string();
    let settled = nask_core::issue::write_issue_checked(&vault, &issue, &issue_version).unwrap();
    assert_eq!(
        settled, issue_project,
        "the issue write settles the canonical location"
    );
    assert!(!issue_open.exists(), "the stale copy is swept");

    let plan = doc::move_plan_for_test(&vault, "docs/r.md", "docs/research/infra/r.md")
        .expect("the plan must rebuild against the settled tree");
    let landed = doc::set_doc_category_checked_with_plan_for_test(
        &vault,
        &note.display().to_string(),
        &file_version(&note),
        "infra",
        plan,
    )
    .expect("after the issue settles, the same move must land");
    let moved_rel = "docs/research/infra/r.md";
    assert_eq!(landed.to, vault.docs_dir().join("research/infra/r.md"));
    let issue_rel = graph_path(&vault, &issue_project);
    let written = fs::read_to_string(&issue_project).unwrap();
    let emitted = nask_core::link_form::emit(&issue_rel, moved_rel);
    assert!(
        written.contains(&format!("]({emitted})")),
        "the body carries the destination emitted from its own directory ({emitted}): {written}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert_eq!(
        graph
            .resolve_md_uri(&issue_rel, &emitted)
            .map(str::to_string),
        Some(moved_rel.to_string()),
        "the written destination resolves to the moved document"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_same_depth_non_canonical_inbound_issue_source_aborts_with_the_layout_verdict() {
    // A raw same-depth move of a project-less issue to a sibling status
    // directory leaves its frontmatter status behind: the file sits at
    // `issues/blocked/` while the issue's canonical location is
    // `issues/open/`. Both directories sit at the same depth, so a
    // destination emitted from either resolves — but the batch's write
    // would relocate the file, so the canonical comparison must refuse
    // before any write.
    //
    // Strip control: removing the canonical-target comparison lets the
    // preflight pass; the write re-anchors the issue to `issues/open/` and
    // sweeps the moved-to file, and the move completes. This row goes red;
    // the depth-changing layout row and the relocated row stay green.
    let vault = init_vault("inbound-issue-same-depth-layout");
    let note = write_research_note_at(&vault, "docs/r.md", "NASK-hsa104", "R", "notes", None);
    let (issue_id, issue_open) = write_issue_at_open(&vault, "[R](../../docs/r.md)");
    let file_name = issue_open.file_name().unwrap().to_str().unwrap().to_owned();
    let issue_blocked = vault.issues_dir().join("blocked").join(&file_name);
    let issue_before = fs::read_to_string(&issue_open).unwrap();
    let note_before = fs::read_to_string(&note).unwrap();

    // The raw relocation: same depth, same bytes — the writer's landing
    // path stays `issues/open/`, so only the canonical comparison can see
    // that the file is not where its own status places it.
    fs::create_dir_all(issue_blocked.parent().unwrap()).unwrap();
    fs::rename(&issue_open, &issue_blocked).unwrap();
    assert_eq!(
        fs::read_to_string(&issue_blocked).unwrap(),
        issue_before,
        "the raw move changes no bytes"
    );

    let plan = doc::move_plan_for_test(&vault, "docs/r.md", "docs/research/infra/r.md")
        .expect("the plan must build");
    let version = file_version(&note);
    let Err(error) = doc::set_doc_category_checked_with_plan_for_test(
        &vault,
        &note.display().to_string(),
        &version,
        "infra",
        plan,
    ) else {
        panic!("a same-depth non-canonical inbound issue source must abort the move");
    };
    let (file, current, canonical) = match error {
        DocError::InboundSourceNotCanonical {
            file,
            current,
            canonical,
        } => (file, current, canonical),
        other => panic!("expected the layout verdict, got {other:?}"),
    };
    assert_eq!(file, issue_id, "the abort names the file");
    assert_eq!(
        current,
        format!("issues/blocked/{file_name}"),
        "the abort names the path the file occupies"
    );
    assert_eq!(
        canonical,
        format!("issues/open/{file_name}"),
        "the abort names the canonical path"
    );
    assert_eq!(
        fs::read_to_string(&issue_blocked).unwrap(),
        issue_before,
        "the moved-to issue is byte-identical: nothing was written"
    );
    assert!(
        !issue_open.exists(),
        "no copy is written at the canonical path"
    );
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        note_before,
        "the source bytes are untouched"
    );
    assert!(
        !vault.docs_dir().join("research/infra/r.md").exists(),
        "no destination is written"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn a_same_depth_relocated_inbound_issue_source_aborts_as_a_move() {
    // The plan reads a project-less issue at `issues/open/`; a raw
    // same-depth move to `issues/blocked/` between the plan and the write
    // leaves the bytes and the frontmatter status untouched, so the
    // version token still matches and the writer's landing path still
    // equals the emission base. Only the actual-path comparison can see
    // the relocation, and it must refuse before any write: the batch
    // would otherwise re-anchor the file to `issues/open/` mid-move.
    //
    // Strip control: removing the actual-path comparison lets the
    // preflight fall through to the canonical comparison, which passes
    // because the status still says `open`; the write re-anchors the
    // issue and sweeps the moved-to file, and the move completes. This
    // row goes red; the depth-changing relocated row and the layout rows
    // stay green.
    let vault = init_vault("inbound-issue-same-depth-relocated");
    let note = write_research_note_at(&vault, "docs/r.md", "NASK-hsa105", "R", "notes", None);
    let (issue_id, issue_open) = write_issue_at_open(&vault, "[R](../../docs/r.md)");
    let file_name = issue_open.file_name().unwrap().to_str().unwrap().to_owned();
    let issue_blocked = vault.issues_dir().join("blocked").join(&file_name);
    let issue_before = fs::read_to_string(&issue_open).unwrap();
    let note_before = fs::read_to_string(&note).unwrap();

    let plan = doc::move_plan_for_test(&vault, "docs/r.md", "docs/research/infra/r.md")
        .expect("the plan must build");

    // The relocation between the plan and the write: same depth, same
    // bytes — the version token and the landing path both still match.
    fs::create_dir_all(issue_blocked.parent().unwrap()).unwrap();
    fs::rename(&issue_open, &issue_blocked).unwrap();
    assert_eq!(
        fs::read_to_string(&issue_blocked).unwrap(),
        issue_before,
        "the relocation changes no bytes, so the version token still matches"
    );

    let version = file_version(&note);
    let Err(error) = doc::set_doc_category_checked_with_plan_for_test(
        &vault,
        &note.display().to_string(),
        &version,
        "infra",
        plan,
    ) else {
        panic!("a same-depth relocated inbound issue source must abort the move before any write");
    };
    let (file, planned, current) = match error {
        DocError::InboundSourceMoved {
            file,
            planned,
            current,
        } => (file, planned, current),
        other => panic!("expected the typed inbound-source abort, got {other:?}"),
    };
    assert_eq!(file, issue_id, "the abort names the file");
    assert_eq!(
        planned,
        format!("issues/open/{file_name}"),
        "the abort names the plan-time location"
    );
    assert_eq!(
        current,
        format!("issues/blocked/{file_name}"),
        "the abort names the current location"
    );
    assert_eq!(
        fs::read_to_string(&issue_blocked).unwrap(),
        issue_before,
        "the relocated issue is byte-identical: nothing was written"
    );
    assert!(
        !issue_open.exists(),
        "no copy is written at the canonical path"
    );
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        note_before,
        "the source bytes are untouched"
    );
    assert!(
        !vault.docs_dir().join("research/infra/r.md").exists(),
        "no destination is written"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Declared placement at import: a placed type relocates under its base
// ---------------------------------------------------------------------------

#[test]
fn import_relocates_a_placed_type_and_rewrites_inbound_links() {
    let vault = init_vault("import-placement");
    // The inbound link lives in a markdown file already placed in its own
    // family directory, so the emitted destination is a relative walk.
    let linker = vault.docs_dir().join("knowledge/placement-linker.md");
    fs::create_dir_all(linker.parent().unwrap()).unwrap();
    fs::write(&linker, "# Linker\n\n[Brief](../foreign-brief.md)\n").unwrap();
    let foreign = vault.docs_dir().join("foreign-brief.md");
    fs::write(
        &foreign,
        "---\ntype: decision-brief\ntitle: Foreign Brief\n---\n\n# Foreign Brief\n\nBody.\n",
    )
    .unwrap();
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph
            .inbound_files("docs/foreign-brief.md")
            .contains(&nask_core::graph::vault_relative_path(&vault, &linker)),
        "the fixture must be an inbound reference to the foreign file"
    );

    let outcome = doc::import_doc(&vault, &foreign, false).unwrap();
    assert!(
        matches!(outcome, doc::ImportOutcome::Converted { .. }),
        "{outcome:?}"
    );
    let relocated = vault.docs_dir().join("knowledge/foreign-brief.md");
    assert!(relocated.is_file(), "the doc lands under its family");
    assert!(!foreign.exists(), "the source path is gone");
    let imported = doc::read_doc(&vault, "foreign-brief").unwrap();
    assert_eq!(imported.path, relocated);

    // The inbound link is rewritten to the moved file's own destination,
    // and the graph has no dangling reference left.
    let rewritten = fs::read_to_string(&linker).unwrap();
    assert!(
        !rewritten.contains("../foreign-brief.md") && rewritten.contains("foreign-brief.md"),
        "the inbound link is repointed at the moved file: {rewritten}"
    );
    let graph = nask_core::graph::build_vault_graph(&vault).unwrap();
    assert!(
        graph.dangling().is_empty(),
        "no dangling link after the move: {:?}",
        graph.dangling()
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_converts_a_foreign_doc_already_beneath_its_base_in_place() {
    let vault = init_vault("import-below-base");
    let placed = vault.docs_dir().join("knowledge/already-here.md");
    fs::create_dir_all(placed.parent().unwrap()).unwrap();
    fs::write(&placed, "# Already here\n\nPlain body.\n").unwrap();

    let outcome = doc::import_doc(&vault, &placed, false).unwrap();
    assert!(
        matches!(outcome, doc::ImportOutcome::Converted { .. }),
        "{outcome:?}"
    );
    assert!(placed.is_file(), "the file stays where it was");
    let text = fs::read_to_string(&placed).unwrap();
    assert!(text.contains("type: \"doc\""), "{text}");
    assert!(
        !vault.docs_dir().join("knowledge/knowledge").exists(),
        "a file beneath its base is not moved a second level down"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_places_a_conformant_doc_outside_its_base() {
    let vault = init_vault("import-already-note-outside");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let path = vault.docs_dir().join("standing-brief.md");
    let text = "---\nid: \"TEST-brf01\"\ntype: \"decision-brief\"\ntitle: \"Standing Brief\"\ncreated: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n---\n\n# Standing Brief\n\nBody.\n";
    fs::write(&path, text).unwrap();

    let outcome = doc::import_doc(&vault, &path, false).unwrap();
    let doc::ImportOutcome::AlreadyNote {
        expected_base,
        path: final_path,
        relocated_from,
        added: _,
    } = outcome
    else {
        panic!("a conformant doc is an AlreadyNote: {outcome:?}");
    };
    let base = vault.docs_dir().join("knowledge");
    assert_eq!(expected_base.as_deref(), Some(base.as_path()));
    assert_eq!(final_path, base.join("standing-brief.md"));
    assert_eq!(relocated_from.as_deref(), Some(path.as_path()));
    assert!(final_path.is_file(), "the doc lands under its base");
    assert!(!path.exists(), "the source path is vacated");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_of_a_conformant_doc_beneath_its_base_is_a_no_op() {
    let vault = init_vault("import-already-note-beneath");
    let path = vault.docs_dir().join("knowledge/standing-brief.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = "---\nid: \"TEST-brf02\"\ntype: \"decision-brief\"\ntitle: \"Standing Brief\"\ncreated: \"2026-01-01T00:00:00Z\"\nupdated: \"2026-01-01T00:00:00Z\"\n---\n\n# Standing Brief\n\nBody.\n";
    fs::write(&path, text).unwrap();

    let outcome = doc::import_doc(&vault, &path, false).unwrap();
    let doc::ImportOutcome::AlreadyNote {
        expected_base,
        path: final_path,
        relocated_from,
        added: _,
    } = outcome
    else {
        panic!("a conformant doc is an AlreadyNote: {outcome:?}");
    };
    assert_eq!(
        expected_base.as_deref(),
        Some(vault.docs_dir().join("knowledge").as_path())
    );
    assert_eq!(final_path, path);
    assert!(relocated_from.is_none(), "a doc at its base does not move");
    assert!(path.is_file());
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Import relocation: collisions under the transaction's locks, and the
// partial state a move failure after the conversion leaves behind
// ---------------------------------------------------------------------------

/// Append a `doc_types:` block to the fixture's config.
fn append_placement_config(vault: &Vault, block: &str) {
    let mut text = config_text(vault);
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(block);
    fs::write(vault.root.join(".nask/nask.yaml"), text).unwrap();
}

#[test]
fn a_planned_import_collision_refuses_with_the_source_untouched_and_reruns_the_same_way() {
    let vault = init_vault("import-collision-locked");
    append_placement_config(&vault, "doc_types:\n  doc:\n    dir: reference\n");
    let source = vault.docs_dir().join("foreign-note.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    let source_text = "# Foreign Note\n\nBody.\n";
    fs::write(&source, source_text).unwrap();
    // The occupied destination is a DIFFERENT document that already owns
    // the name under the base.
    let occupied = vault.docs_dir().join("reference/foreign-note.md");
    fs::create_dir_all(occupied.parent().unwrap()).unwrap();
    fs::write(&occupied, "# Another Note\n").unwrap();
    // An inbound reference the move would have rewritten.
    let linker = write_doc_at(
        &vault,
        "docs/zz-linker/linker.md",
        "NASK-cl0001",
        "Linker",
        Some("[note](../foreign-note.md)"),
    );
    let linker_before = fs::read_to_string(&linker).unwrap();

    let error = doc::import_doc(&vault, &source, false)
        .expect_err("an occupied placement destination refuses the import");
    let DocError::Exists(named) = error else {
        panic!("the refusal is the destination collision: {error:?}");
    };
    assert_eq!(
        named,
        nask_core::graph::vault_relative_path(&vault, &occupied),
        "the refusal names the destination"
    );
    assert_eq!(
        fs::read_to_string(&source).unwrap(),
        source_text,
        "the conversion write never lands over a refused relocation"
    );
    assert_eq!(
        fs::read_to_string(&occupied).unwrap(),
        "# Another Note\n",
        "the occupying document is untouched"
    );
    assert_eq!(
        fs::read_to_string(&linker).unwrap(),
        linker_before,
        "no inbound rewrite is committed"
    );

    // The re-run is refused the same way: the state is stable, never a
    // half-moved doc a second pass could complete from a new location.
    let error =
        doc::import_doc(&vault, &source, false).expect_err("a re-run is refused the same way");
    let DocError::Exists(named) = error else {
        panic!("the re-run refusal is the same class: {error:?}");
    };
    assert_eq!(
        named,
        nask_core::graph::vault_relative_path(&vault, &occupied)
    );
    assert_eq!(fs::read_to_string(&source).unwrap(), source_text);
    assert_eq!(fs::read_to_string(&linker).unwrap(), linker_before);
    fs::remove_dir_all(&vault.root).ok();
}

#[cfg(unix)]
#[test]
fn an_import_move_failure_after_the_conversion_leaves_the_converted_doc_at_the_source() {
    use std::os::unix::fs::PermissionsExt;

    let vault = init_vault("import-partial-move");
    append_placement_config(&vault, "doc_types:\n  doc:\n    dir: placement/notes\n");
    let source = vault.docs_dir().join("foreign-note.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(&source, "# Foreign Note\n\nBody.\n").unwrap();
    let linker = write_doc_at(
        &vault,
        "docs/zz-linker/linker.md",
        "NASK-pm0001",
        "Linker",
        Some("[note](../foreign-note.md)"),
    );
    // The base's parent exists and cannot be written into, so the
    // destination directory is never created: the move fails after the
    // conversion write and after the inbound batch.
    let placement = vault.docs_dir().join("placement");
    fs::create_dir_all(&placement).unwrap();
    let mut permissions = fs::metadata(&placement).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&placement, permissions).unwrap();

    let error = doc::import_doc(&vault, &source, false)
        .expect_err("an uncreatable destination directory fails the move");

    let mut permissions = fs::metadata(&placement).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&placement, permissions).unwrap();

    let DocError::PartialMove(partial) = error else {
        panic!("a committed batch makes the failure a partial: {error:?}");
    };
    assert_eq!(
        partial.completed,
        vec![doc::MovePhase::InboundRewrites],
        "the inbound batch committed; the move never ran"
    );
    assert_eq!(
        partial.report().inbound,
        doc::InboundProgress {
            written: 1,
            planned: 1
        }
    );
    let converted = fs::read_to_string(&source).unwrap();
    assert!(
        converted.contains("type: \"doc\"") || converted.contains("type: doc"),
        "the conversion landed at the source: {converted}"
    );
    assert!(
        !vault
            .docs_dir()
            .join("placement/notes/foreign-note.md")
            .exists(),
        "no destination bytes exist"
    );
    let rewritten = fs::read_to_string(&linker).unwrap();
    assert!(
        !rewritten.contains("../foreign-note.md"),
        "the committed inbound batch points at the planned destination: {rewritten}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The relocation transaction's guards span the landing
// ---------------------------------------------------------------------------

/// The landing runs under the key set `prepare` acquired: the destination
/// directory's key is still held at the entry of `apply` and again after
/// the rename. The probe is the same non-blocking lock observation the
/// transaction's own unit tests use, so it is deterministic — it reports
/// ownership, never timing.
#[test]
fn the_import_holds_the_transaction_keys_across_the_landing() {
    let vault = init_vault("import-guard-lifetime");
    let source = vault.docs_dir().join("foreign-brief.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(
        &source,
        "---\ntype: decision-brief\ntitle: \"Foreign Brief\"\n---\n\n# Foreign Brief\n",
    )
    .unwrap();
    let base = vault.docs_dir().join("knowledge");
    let probes = std::cell::Cell::new(0usize);

    let outcome = doc::import_doc_with_apply_hook_for_test(&vault, &source, &|target| {
        let directory = target.parent().expect("a destination directory");
        assert_eq!(directory, base.as_path(), "the probe sees the landing");
        assert!(
            nask_core::edit_batch::key_is_held(&vault, &format!("path:{}", directory.display()))
                .unwrap(),
            "the destination directory key must be held at probe {}",
            probes.get() + 1
        );
        probes.set(probes.get() + 1);
    })
    .unwrap();

    assert!(
        matches!(outcome, doc::ImportOutcome::Converted { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        probes.get(),
        2,
        "the probe ran at the entry of the landing and again after the rename"
    );
    assert!(
        vault
            .docs_dir()
            .join("knowledge/foreign-brief.md")
            .is_file(),
        "the doc landed"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Templated section names (T1): create/import skeleton backfill
// ---------------------------------------------------------------------------

/// Write the `probe` override and its paired template (one templated
/// required section rendered from the document title).
fn write_templated_probe(vault: &Vault) {
    write_nask_yaml(
        vault,
        "doc_types:\n  probe:\n    fields:\n      title:\n        kind: mandatory\n    sections:\n      - name: \"What {{ title }} is\"\n        kind: required\n",
    );
    let template = vault.root.join(".nask/templates/docs/probe/probe.md");
    fs::create_dir_all(template.parent().unwrap()).unwrap();
    fs::write(
        &template,
        "---\ntitle: \"{{ title }}\"\ntype: probe\n---\n\n# {{ title }}\n\n## What {{ title }} is\n\n<what>\n",
    )
    .unwrap();
}

#[test]
fn doc_create_with_templated_section_renders_and_lints_clean() {
    let vault = init_vault("templated-create");
    write_templated_probe(&vault);
    let created = doc::create_doc(&vault, "probe", "Acme", None).unwrap();
    let text = fs::read_to_string(&created.path).unwrap();
    assert!(text.contains("## What Acme is"), "{text}");
    let findings = lint_doc(&vault, &created.path);
    assert!(
        sections_findings(&findings).is_empty(),
        "created doc must lint clean: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_skeleton_only_backfills_templated_section_from_frontmatter_title() {
    let vault = init_vault("templated-import");
    write_templated_probe(&vault);
    let path = vault.docs_dir().join("typed-probe.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(
        &path,
        "---\ntype: probe\ntitle: Acme\n---\n\n# Acme\n\nBody.\n",
    )
    .unwrap();
    let outcome = doc::import_doc_opts(
        &vault,
        &path,
        doc::ImportOptions {
            dry_run: false,
            skeleton_only: true,
            raw: false,
        },
    )
    .unwrap();
    let doc::ImportOutcome::Converted { sections_added, .. } = &outcome else {
        panic!("must convert: {outcome:?}");
    };
    let text = imported_text(&vault, &path);
    assert!(text.contains("## What Acme is"), "{text}");
    assert!(
        sections_added.iter().any(|name| name == "What Acme is"),
        "report lists the concrete heading: {sections_added:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn import_skeleton_only_does_not_use_display_title_for_templated_sections() {
    let vault = init_vault("templated-import-no-title");
    write_templated_probe(&vault);
    let path = vault.docs_dir().join("no-title-probe.md");
    fs::create_dir_all(vault.docs_dir()).unwrap();
    // No frontmatter title; the body H1 and file stem are display titles,
    // not the resolution source for a docs-tree doc.
    fs::write(&path, "---\ntype: probe\n---\n\n# Acme\n\nBody.\n").unwrap();
    let _ = doc::import_doc_opts(
        &vault,
        &path,
        doc::ImportOptions {
            dry_run: false,
            skeleton_only: true,
            raw: false,
        },
    )
    .unwrap();
    let text = imported_text(&vault, &path);
    assert!(
        !text.contains("## What Acme is") && !text.contains("## What no-title-probe is"),
        "no display-title fallback for templated sections: {text}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Readme default skeleton (T2)
// ---------------------------------------------------------------------------

#[test]
fn readme_create_renders_the_declared_section_skeleton_and_validates_clean() {
    let vault = init_vault("readme-default");
    write_nask_yaml(&vault, "conformance:\n  strict: true\n");

    for title in ["acme", "nask"] {
        let created = doc::create_doc(&vault, "readme", title, None).unwrap();
        let text = fs::read_to_string(&created.path).unwrap();
        let document = parse::Document::parse(&text).unwrap();
        let headings: Vec<(u8, String)> = parse::flat_headings(&document.body)
            .into_iter()
            .map(|heading| (heading.level, heading.title))
            .collect();
        assert_eq!(
            headings.first(),
            Some(&(1, title.to_string())),
            "H1 renders the title: {text}"
        );
        let h2s: Vec<String> = headings
            .iter()
            .filter(|(level, _)| *level == 2)
            .map(|(_, heading)| heading.clone())
            .collect();
        let declared: Vec<String> = h2s
            .iter()
            .filter(|heading| *heading != "History" && *heading != "Comments")
            .cloned()
            .collect();
        assert_eq!(
            declared,
            vec![
                format!("What {title} is"),
                "Highlights".to_string(),
                "Quick start".to_string(),
                "Documentation".to_string(),
                "Feedback and participation".to_string(),
                "Status".to_string(),
                "Support".to_string(),
                "Licence".to_string(),
            ],
            "created readme headings: {text}"
        );

        let findings = lint_doc(&vault, &created.path);
        assert!(
            sections_findings(&findings).is_empty(),
            "strict readme lint must have no SECTIONS findings: {findings:?}"
        );
        let run = nask_core::validate::validate_run(
            &vault,
            &nask_core::validate::ValidateOptions {
                paths: std::slice::from_ref(&created.path),
                findings_only: false,
            },
        )
        .unwrap();
        assert!(
            run.violations.is_empty(),
            "schema validation must pass: {:?}",
            run.violations
        );
        assert!(
            run.findings
                .iter()
                .all(nask_core::lint::FileReport::is_clean),
            "validate run must be clean: {:?}",
            run.findings
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn readme_validate_accepts_the_en_us_license_spelling() {
    let vault = init_vault("readme-license");
    write_nask_yaml(&vault, "conformance:\n  strict: true\n");
    let created = doc::create_doc(&vault, "readme", "acme", None).unwrap();
    let text = fs::read_to_string(&created.path).unwrap();
    let replaced = text.replacen("## Licence", "## License", 1);
    assert!(
        replaced.contains("## License"),
        "the created doc carries a Licence heading: {text}"
    );
    fs::write(&created.path, &replaced).unwrap();
    let findings = lint_doc(&vault, &created.path);
    assert!(
        sections_findings(&findings).is_empty(),
        "the en-US License spelling must satisfy the Licence declaration: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Rename and the doctor placement repair resolve the same destination
// ---------------------------------------------------------------------------

fn doc_version(vault: &Vault, path: &std::path::Path) -> String {
    doc::read_doc(vault, &path.display().to_string())
        .unwrap()
        .version()
}

fn layout_fix(vault: &Vault) -> nask_core::doctor::DoctorRun {
    let options = nask_core::doctor::DoctorOptions {
        paths: &[],
        only: &[nask_core::doctor::DoctorArea::Layout],
        fix: true,
        dry_run: false,
        skeleton_only: false,
        annotations: &[],
    };
    nask_core::doctor::doctor_run(vault, &options).unwrap()
}

fn write_research_note_without_category(
    vault: &Vault,
    rel: &str,
    id: &str,
    title: &str,
) -> std::path::PathBuf {
    let path = vault.root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = format!(
        "---\nid: {id}\ntype: research-note\ntitle: {title}\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # {title}\n\n### Summary\n\ns\n"
    );
    fs::write(&path, text).unwrap();
    path
}

fn write_adr_note(
    vault: &Vault,
    rel: &str,
    id: &str,
    number: &str,
    title: &str,
) -> std::path::PathBuf {
    let path = vault.root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = format!(
        "---\nid: {id}\ntype: adr\ntitle: {title}\nstatus: accepted\nadr: \"{number}\"\n\
         created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
         # {number}: {title}\n\n## Context\n\nc\n"
    );
    fs::write(&path, text).unwrap();
    path
}

#[test]
fn doctor_and_rename_agree_on_the_research_note_destination_with_category() {
    let rename_vault = init_vault("agree-rename-note-category");
    let doctor_vault = init_vault("agree-doctor-note-category");
    for vault in [&rename_vault, &doctor_vault] {
        write_research_note_at(
            vault,
            "docs/loose.md",
            "NASK-rd0201",
            "Loose",
            "projects",
            None,
        );
    }
    let source = rename_vault.docs_dir().join("loose.md");
    let renamed = doc::doc_rename_checked(
        &rename_vault,
        &source.display().to_string(),
        "settled",
        &doc_version(&rename_vault, &source),
    )
    .expect("rename");
    assert_eq!(
        renamed,
        rename_vault.docs_dir().join("research/projects/settled.md")
    );

    let run = layout_fix(&doctor_vault);
    assert!(run.healthy, "{:?}", run.events);
    let moved = doctor_vault.docs_dir().join("research/projects/loose.md");
    assert!(
        moved.is_file(),
        "the repair lands the note under its category"
    );
    assert!(!doctor_vault.docs_dir().join("loose.md").exists());
    assert_eq!(
        renamed
            .parent()
            .unwrap()
            .strip_prefix(rename_vault.docs_dir()),
        moved
            .parent()
            .unwrap()
            .strip_prefix(doctor_vault.docs_dir()),
        "rename and the repair resolve one directory"
    );
    fs::remove_dir_all(&rename_vault.root).ok();
    fs::remove_dir_all(&doctor_vault.root).ok();
}

#[test]
fn doctor_and_rename_agree_on_the_research_note_destination_without_category() {
    let rename_vault = init_vault("agree-rename-note-bare");
    let doctor_vault = init_vault("agree-doctor-note-bare");
    for vault in [&rename_vault, &doctor_vault] {
        write_research_note_without_category(vault, "docs/loose.md", "NASK-rd0202", "Loose");
    }
    let source = rename_vault.docs_dir().join("loose.md");
    let renamed = doc::doc_rename_checked(
        &rename_vault,
        &source.display().to_string(),
        "settled",
        &doc_version(&rename_vault, &source),
    )
    .expect("rename");
    assert_eq!(renamed, rename_vault.docs_dir().join("research/settled.md"));

    let run = layout_fix(&doctor_vault);
    let layout_check = run
        .events
        .iter()
        .find(|event| {
            event.id == "layout"
                && matches!(event.kind, nask_core::doctor::DoctorEventKind::Check { .. })
        })
        .expect("the layout check is reported");
    assert!(
        matches!(
            layout_check.kind,
            nask_core::doctor::DoctorEventKind::Check { healthy: true, .. }
        ),
        "{layout_check:?}"
    );
    let moved = doctor_vault.docs_dir().join("research/loose.md");
    assert!(
        moved.is_file(),
        "the repair lands the note at the research base"
    );
    assert!(!doctor_vault.docs_dir().join("loose.md").exists());
    assert_eq!(
        renamed
            .parent()
            .unwrap()
            .strip_prefix(rename_vault.docs_dir()),
        moved
            .parent()
            .unwrap()
            .strip_prefix(doctor_vault.docs_dir()),
        "both resolve the research base when no category supplies a sub-path"
    );
    fs::remove_dir_all(&rename_vault.root).ok();
    fs::remove_dir_all(&doctor_vault.root).ok();
}

#[test]
fn doctor_and_rename_agree_on_the_doc_and_adr_destinations() {
    let rename_vault = init_vault("agree-rename-doc-adr");
    let doctor_vault = init_vault("agree-doctor-doc-adr");
    for vault in [&rename_vault, &doctor_vault] {
        write_doc_at(vault, "docs/loose.md", "NASK-rd0203", "Loose", None);
        write_adr_note(
            vault,
            "docs/engineering/ADR-0007-probe.md",
            "NASK-rd0204",
            "ADR-0007",
            "Probe",
        );
    }

    let doc_source = rename_vault.docs_dir().join("loose.md");
    let renamed_doc = doc::doc_rename_checked(
        &rename_vault,
        &doc_source.display().to_string(),
        "settled",
        &doc_version(&rename_vault, &doc_source),
    )
    .expect("doc rename");
    assert_eq!(
        renamed_doc,
        rename_vault.docs_dir().join("knowledge/settled.md")
    );
    let adr_source = rename_vault
        .docs_dir()
        .join("engineering/ADR-0007-probe.md");
    let renamed_adr = doc::doc_rename_checked(
        &rename_vault,
        &adr_source.display().to_string(),
        "probe-renamed",
        &doc_version(&rename_vault, &adr_source),
    )
    .expect("adr rename");
    assert_eq!(
        renamed_adr,
        rename_vault
            .docs_dir()
            .join("adr/ADR-0007-probe-renamed.md")
    );

    let run = layout_fix(&doctor_vault);
    assert!(run.healthy, "{:?}", run.events);
    let moved_doc = doctor_vault.docs_dir().join("knowledge/loose.md");
    let moved_adr = doctor_vault.docs_dir().join("adr/ADR-0007-probe.md");
    assert!(moved_doc.is_file(), "the doc lands under knowledge");
    assert!(moved_adr.is_file(), "the ADR lands under adr");
    assert_eq!(
        renamed_doc
            .parent()
            .unwrap()
            .strip_prefix(rename_vault.docs_dir()),
        moved_doc
            .parent()
            .unwrap()
            .strip_prefix(doctor_vault.docs_dir())
    );
    assert_eq!(
        renamed_adr
            .parent()
            .unwrap()
            .strip_prefix(rename_vault.docs_dir()),
        moved_adr
            .parent()
            .unwrap()
            .strip_prefix(doctor_vault.docs_dir())
    );
    fs::remove_dir_all(&rename_vault.root).ok();
    fs::remove_dir_all(&doctor_vault.root).ok();
}
