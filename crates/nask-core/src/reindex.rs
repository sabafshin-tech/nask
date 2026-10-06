// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Index maintenance surface: the explicit operator reindex verb and the
//! shared staleness classification and hint.
//!
//! The engine (build, open, search, fingerprints) lives in
//! [`crate::index`]; this module is the maintenance surface the frontends
//! serve over it — the `nask vault index rebuild` / `reindex` tool seam
//! and the ONE
//! staleness hint text `doctor`, `vault-info`, and the search paths
//! print. The split keeps the index-engine module
//! (`crates/nask-core/src/index.rs`) byte-identical to HEAD: it is a
//! recorded headzero surface (zero-diff until G3–G7), so new maintenance
//! verbs land here instead.

use std::path::PathBuf;

use crate::index::{Index, IndexError, build, needs_rebuild};
use crate::vault::Vault;

/// The staleness classification of the derived full-text index, the
/// shared surface `doctor` / `vault-info` report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexFreshness {
    /// The index matches the current sources.
    Fresh,
    /// The index directory does not exist (never built, or removed).
    Missing,
    /// The index exists but predates the current sources.
    Stale,
    /// The index directory exists but cannot be opened (corrupt meta or
    /// an unreadable directory). The repair is the same rebuild.
    Unreadable,
}

/// Classify the index's staleness without rebuilding.
///
/// The classification is infallible on purpose: a corrupt index is
/// REBUILDABLE derived state, and the diagnostic surfaces (`doctor`,
/// `vault-info`) must stay available exactly when the index is broken.
/// The raw engine error stays on the search path, which reports it
/// itself; here it collapses into [`IndexFreshness::Unreadable`].
#[must_use]
pub fn freshness(vault: &Vault) -> IndexFreshness {
    match Index::open(vault) {
        Ok(None) => IndexFreshness::Missing,
        Ok(Some(_)) if needs_rebuild(vault) => IndexFreshness::Stale,
        Ok(Some(_)) => IndexFreshness::Fresh,
        Err(_) => IndexFreshness::Unreadable,
    }
}

/// The shared actionable hint for a non-fresh index — the ONE text both
/// frontends print (the doctor / `vault-info` / search staleness
/// surfaces name the explicit `nask vault index rebuild` verb). `None`
/// when fresh.
#[must_use]
pub const fn reindex_hint(freshness: IndexFreshness) -> Option<&'static str> {
    match freshness {
        IndexFreshness::Fresh => None,
        IndexFreshness::Missing => {
            Some("index: not built (run `nask vault index rebuild` to rebuild)")
        }
        IndexFreshness::Stale => Some("index: stale (run `nask vault index rebuild` to rebuild)"),
        IndexFreshness::Unreadable => {
            Some("index: unreadable (run `nask vault index rebuild` to rebuild)")
        }
    }
}

/// One `nask vault index rebuild` run's report: the document count of
/// the rebuilt index, the skipped source files, and the elapsed
/// milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReindexReport {
    /// Documents in the rebuilt index.
    pub documents: u64,
    /// `(path, reason)` pairs for source files skipped during the build.
    pub skipped: Vec<(PathBuf, String)>,
    /// Elapsed rebuild time in milliseconds.
    pub duration_ms: u64,
}

/// The committed index's document count, read under the per-vault
/// index-build flock (the lock discipline).
///
/// `Index::open` creates and flocks `.nask/index/.tantivy-meta.lock`
/// inside the index directory, so the open MUST NOT run while a
/// concurrent builder is inside `build_unlocked`'s `remove_dir_all`: the
/// created lock file would land between the builder's unlink sweep and
/// its `rmdir` (ENOTEMPTY), and an open observing the directory without
/// `meta.json` would report a false zero. Acquiring the same flock the
/// builders hold ([`crate::edit_batch::lock_index_build`] — the lock
/// `crate::index::build`'s critical section takes) closes both holes:
/// while this guard is held, no builder can be inside the directory's
/// remove/replace cycle, so the open sees a complete committed index.
/// The lock order (build flock → tantivy meta lock) matches
/// `build_unlocked`; searches take only the meta lock, so no inverse
/// order exists.
fn committed_document_count(vault: &Vault) -> Result<u64, IndexError> {
    let _flock = crate::edit_batch::lock_index_build(vault)?;
    Ok(Index::open(vault)?.map_or(0, |index| index.doc_count()))
}

/// Rebuild the full-text index from scratch, on demand — the operator
/// reindex verb (`nask vault index rebuild` / the `reindex` tool).
///
/// Unlike [`crate::index::rebuild_if_needed`], the rebuild is FORCED (a
/// fresh index is rebuilt too — the verb's contract is "rebuild now"),
/// which makes it idempotent by construction: the derived state after
/// the run is the same regardless of the starting state. The whole cycle
/// — build → committed count → report — synchronizes on the index
/// machinery's own lock discipline: the build runs under the
/// cross-process index-build flock exactly like [`crate::index::build`],
/// and the post-build count read re-acquires that same flock through
/// `committed_document_count`, so a concurrent builder
/// can never be inside `remove_dir_all` while the count opens the index
/// and concurrent reindex runs and search-path rebuilds serialize.
///
/// # Errors
///
/// The errors of [`crate::index::build`] and [`Index::open`].
pub fn reindex(vault: &Vault) -> Result<ReindexReport, IndexError> {
    let started = std::time::Instant::now();
    let report = build(vault)?;
    let documents = committed_document_count(vault)?;
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(ReindexReport {
        documents,
        skipped: report.skipped,
        duration_ms,
    })
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]

    use std::sync::mpsc;
    use std::time::Duration;

    use super::committed_document_count;
    use crate::vault::Vault;

    #[test]
    fn the_committed_count_read_serializes_on_the_index_build_flock() {
        let dir =
            crate::test_support::scratch_path(format!("nask-reindex-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vault = Vault::init(&dir, "NASK").unwrap();
        crate::doc::create_doc(&vault, "doc", "Seed", Some("body")).unwrap();
        crate::index::build(&vault).unwrap();

        // Hold the per-vault index-build flock — the SAME lock the index
        // machinery's builders hold.
        let guard = crate::edit_batch::lock_index_build(&vault).unwrap();

        let (tx, rx) = mpsc::channel();
        let root = vault.root.clone();
        let handle = std::thread::spawn(move || {
            let vault = Vault::discover(&root).unwrap();
            let count = committed_document_count(&vault).unwrap();
            tx.send(count).unwrap();
        });

        // While the flock is held, the count read must not proceed: an
        // unlocked open would create/flock `.nask/index/.tantivy-meta.lock`
        // while a builder is inside `remove_dir_all`.
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "the committed count must wait for the index-build flock"
        );
        drop(guard);
        let count = rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the count read must complete once the flock is released");
        assert_eq!(count, 1, "the committed index holds the seed document");
        handle.join().unwrap();
        std::fs::remove_dir_all(&vault.root).ok();
    }
}
