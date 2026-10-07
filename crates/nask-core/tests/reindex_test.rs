// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Operator reindex verb tests: the explicit rebuild report and the
//! shared staleness classification/hint surface, over the
//! `nask_core::reindex` maintenance module.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::PathBuf;

use nask_core::doc;
use nask_core::index;
use nask_core::reindex;
use nask_core::vault::Vault;

fn temp_dir(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-reindex-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_vault(name: &str) -> Vault {
    let dir = temp_dir(name);
    Vault::init(&dir, "NASK").unwrap()
}

// ---------------------------------------------------------------------------
// operator reindex verb: explicit rebuild + staleness classification and
// hint. The build itself is [`index::build`]'s forced rebuild; the verb
// adds the report and the shared staleness surface.
// ---------------------------------------------------------------------------

#[test]
fn reindex_rebuilds_a_stale_index_and_reports_items_and_duration() {
    let vault = init_vault("reindex-stale");
    doc::create_doc(&vault, "doc", "Seed", Some("seed body")).unwrap();
    index::build(&vault).unwrap();
    assert_eq!(reindex::freshness(&vault), reindex::IndexFreshness::Fresh);

    doc::create_doc(&vault, "doc", "Late", Some("late body")).unwrap();
    assert_eq!(
        reindex::freshness(&vault),
        reindex::IndexFreshness::Stale,
        "a source write after the build must classify the index stale"
    );

    let report = reindex::reindex(&vault).unwrap();
    assert_eq!(report.documents, 2, "both docs are in the rebuilt index");
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(
        reindex::freshness(&vault),
        reindex::IndexFreshness::Fresh,
        "reindex must leave the index current"
    );
    assert!(
        index::Index::open(&vault).unwrap().unwrap().doc_count() == 2,
        "the on-disk index must carry both documents"
    );
}

#[test]
fn reindex_is_idempotent_and_reports_the_same_item_count() {
    let vault = init_vault("reindex-idempotent");
    doc::create_doc(&vault, "doc", "Only", Some("body")).unwrap();
    let first = reindex::reindex(&vault).unwrap();
    let second = reindex::reindex(&vault).unwrap();
    assert_eq!(first.documents, second.documents, "{first:?} {second:?}");
    assert!(!index::needs_rebuild(&vault));
}

#[test]
fn freshness_classifies_missing_then_fresh_and_hints_name_reindex() {
    let vault = init_vault("reindex-freshness");
    assert_eq!(
        reindex::freshness(&vault),
        reindex::IndexFreshness::Missing,
        "a never-built index is Missing, not Stale"
    );
    assert!(
        reindex::reindex_hint(reindex::IndexFreshness::Missing)
            .unwrap()
            .contains("`nask vault index rebuild`"),
        "the missing hint must name the reindex verb (B3 umbrella path)"
    );

    doc::create_doc(&vault, "doc", "Seed", Some("body")).unwrap();
    reindex::reindex(&vault).unwrap();
    assert_eq!(reindex::freshness(&vault), reindex::IndexFreshness::Fresh);
    assert!(reindex::reindex_hint(reindex::IndexFreshness::Fresh).is_none());
    let stale_hint = reindex::reindex_hint(reindex::IndexFreshness::Stale).unwrap();
    assert!(
        stale_hint.contains("`nask vault index rebuild`"),
        "{stale_hint}"
    );
    assert!(!stale_hint.contains("doctor"), "{stale_hint}");
}

#[test]
fn freshness_classifies_a_corrupt_index_as_unreadable_and_reindex_repairs_it() {
    let vault = init_vault("reindex-corrupt");
    doc::create_doc(&vault, "doc", "Seed", Some("body")).unwrap();
    reindex::reindex(&vault).unwrap();

    // Corrupt the tantivy meta: the index exists but cannot be opened.
    fs::write(vault.index_dir().join("meta.json"), b"garbage not json").unwrap();
    assert_eq!(
        reindex::freshness(&vault),
        reindex::IndexFreshness::Unreadable,
        "a corrupt index must classify as Unreadable, never panic or error"
    );
    assert!(
        reindex::reindex_hint(reindex::IndexFreshness::Unreadable)
            .unwrap()
            .contains("`nask vault index rebuild`"),
        "the unreadable hint must name the reindex verb"
    );

    // The same hint's repair actually repairs: a forced rebuild replaces
    // the corrupt directory.
    reindex::reindex(&vault).unwrap();
    assert_eq!(reindex::freshness(&vault), reindex::IndexFreshness::Fresh);
}

#[test]
fn concurrent_reindex_runs_keep_every_report_and_the_index_sound() {
    // Concurrent reindex, in-process: every concurrent run must complete
    // (no ENOTEMPTY from the post-build count read touching `.nask/index`
    // while a builder holds the index-build flock) and every completed
    // run must report the rebuilt document count (never a false `0`
    // observed mid-`remove_dir_all`).
    let vault = init_vault("reindex-concurrent");
    doc::create_doc(&vault, "doc", "Seed", Some("seed body")).unwrap();
    reindex::reindex(&vault).unwrap();

    let rounds = 10;
    for round in 0..rounds {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let root = vault.root.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let vault = Vault::discover(&root).unwrap();
                    barrier.wait();
                    reindex::reindex(&vault)
                })
            })
            .collect();
        for handle in handles {
            let report = handle
                .join()
                .expect("reindex thread must not panic")
                .unwrap_or_else(|error| {
                    panic!("round {round}: concurrent reindex failed: {error}")
                });
            assert_eq!(
                report.documents, 1,
                "round {round}: a completed reindex must report the rebuilt count"
            );
        }
    }
    assert_eq!(reindex::freshness(&vault), reindex::IndexFreshness::Fresh);
}
