// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Canonical markdown content-walk exclusion.
//!
//! Contract: the ONE entry predicate every markdown content walk shares —
//! the graph scan ([`crate::graph::scan_vault`] and its stat
//! fingerprint), the index walk ([`crate::index::markdown_files`]), and
//! the doc listing ([`crate::doc::list_docs`]) — so a single file can
//! never be a graph node, an indexed document, and a listed doc in
//! disagreeing combinations.
//!
//! The rule has two clauses. A hidden entry (a name beginning with `.`)
//! is never content: `.trash/` and `.archive/` are covered as
//! dot-directories, along with any other hidden subtree. A path inside one
//! of the resolver's storage trees ([`crate::storage`]) is skipped too —
//! nask's own `.nask/` and `.git/` directories at the vault root, and the
//! docs-root `templates/` tree. `templates` elsewhere is ordinary path
//! text: a file under an `issues/templates/` directory is content, and a
//! repository-root `templates/x.md` may be a managed document.

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::vault::Vault;

/// Whether a directory entry (file or directory) is hidden — its name
/// begins with `.`.
#[must_use]
pub(crate) fn is_hidden_entry(entry: &Path) -> bool {
    entry
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with('.'))
}

/// Whether a directory entry (file or directory) is excluded from nask's
/// markdown content walks: hidden entries via [`is_hidden_entry`], and a
/// path inside one of the resolver's storage trees via
/// [`crate::storage::is_storage_path`]. The resolver's storage set is the
/// authority; this predicate is how the walks derive from it.
#[must_use]
pub(crate) fn excludes_markdown_entry(vault: &Vault, entry: &Path) -> bool {
    is_hidden_entry(entry) || crate::storage::is_storage_path(vault, entry)
}

/// Errors from the shared markdown content walk.
#[derive(Debug, Error)]
pub(crate) enum WalkError {
    /// A directory entry could not be read.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl WalkError {
    /// The underlying I/O failure — each caller maps it into its own
    /// structured error type at the call site (the conversion stays
    /// visible where the caller's variant is chosen).
    #[must_use]
    pub(crate) fn into_io(self) -> std::io::Error {
        match self {
            Self::Io(source) => source,
        }
    }
}

/// THE recursive markdown walk: collect every `.md` file
/// under `dir` into `out`, skipping entries
/// [`excludes_markdown_entry`] refuses. `vault` supplies the storage roots
/// the predicate is qualified against. The recursion lives here ONCE — the
/// graph scan, the index walk, and the doc listing all call it and map
/// [`WalkError`] into their own error type, so a new walk policy
/// (exclusion, extension, root guard) lands in one place.
///
/// A missing or non-directory `dir` yields an empty list. Entries are
/// visited in `read_dir` order — every caller that needs a stable order
/// sorts afterwards, exactly as the per-surface walks did.
pub(crate) fn collect_markdown(vault: &Vault, dir: &Path) -> Result<Vec<PathBuf>, WalkError> {
    let mut out = Vec::new();
    collect_markdown_into(vault, dir, &mut out)?;
    Ok(out)
}

/// The recursion half of [`collect_markdown`].
fn collect_markdown_into(
    vault: &Vault,
    dir: &Path,
    out: &mut Vec<PathBuf>,
) -> Result<(), WalkError> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if excludes_markdown_entry(vault, &path) {
            continue;
        }
        if path.is_dir() {
            collect_markdown_into(vault, &path, out)?;
        } else if path.extension().is_some_and(|extension| extension == "md") {
            out.push(path);
        }
    }
    Ok(())
}
