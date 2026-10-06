// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Shared test scratch support: one containment root for every test-created
//! temporary directory, so a test run never sprinkles `nask-*` entries at the
//! temp-dir top level.
//!
//! Contract: scratch directories are unique-named children of
//! `<os temp dir>/nask-test-env` (created owner-only, 0o700 on Unix). Every
//! path handed out by [`scratch_dir`] or [`scratch_path`] is registered for
//! removal on the test thread that created it, so a green run leaves nothing
//! behind and a panicking test still cleans up during unwind. A killed
//! process can outlive the registration; `scripts/gate.sh` prunes aged entries
//! of the root before its test step as the backstop.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

/// The name of the containment root under the OS temp dir.
const ROOT: &str = "nask-test-env";

/// The containment root every test scratch directory lives under:
/// `<os temp dir>/nask-test-env`, created if missing and kept owner-only.
#[must_use]
pub fn scratch_root() -> PathBuf {
    let root = std::env::temp_dir().join(ROOT);
    ensure_root(&root);
    root
}

/// The path `leaf` occupies under the containment root. Nothing is created
/// or removed here; the path is registered for cleanup when the test thread
/// exits, so a file written at it is reaped like a directory.
#[must_use]
pub fn scratch_path(leaf: impl Into<PathBuf>) -> PathBuf {
    let path = scratch_root().join(leaf.into());
    register(path.clone());
    path
}

/// A fresh directory `leaf` under the containment root: any leftover with the
/// same name is cleared first, then the directory is created and registered
/// for cleanup when the test thread exits.
#[must_use]
pub fn scratch_dir(leaf: impl Into<PathBuf>) -> PathBuf {
    let path = scratch_path(leaf);
    let _ = fs::remove_dir_all(&path);
    let _ = fs::create_dir_all(&path);
    path
}

/// Create the containment root if missing, owner-only, tolerating a
/// concurrent creator (the exit code is ignored: a lost race means the
/// directory exists, which is the goal).
fn ensure_root(root: &Path) {
    if !root.is_dir() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let _ = fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(root);
        }
        #[cfg(not(unix))]
        {
            let _ = fs::create_dir_all(root);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(root, fs::Permissions::from_mode(0o700));
    }
}

/// One registered scratch path, removed when its test thread exits.
struct Cleanup {
    path: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if fs::remove_dir_all(&self.path).is_err() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

thread_local! {
    static SCRATCH: RefCell<Vec<Cleanup>> = const { RefCell::new(Vec::new()) };
}

/// Register `path` for removal when the current test thread exits.
fn register(path: PathBuf) {
    SCRATCH.with(|scratch| scratch.borrow_mut().push(Cleanup { path }));
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests unwrap freely")]

    use super::{scratch_dir, scratch_path, scratch_root};
    use std::fs;

    #[test]
    fn scratch_dirs_live_under_the_containment_root() {
        let leaf = format!("nask-test-support-probe-{}", std::process::id());
        let dir = scratch_dir(&leaf);
        assert_eq!(dir, scratch_root().join(&leaf));
        assert_eq!(dir.parent(), Some(scratch_root().as_path()));
        assert!(dir.is_dir(), "the scratch directory is created");
        assert_eq!(scratch_path(&leaf), scratch_root().join(&leaf));
    }

    #[test]
    #[cfg(unix)]
    fn the_containment_root_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(scratch_root()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "the containment root is owner-only");
    }
}
