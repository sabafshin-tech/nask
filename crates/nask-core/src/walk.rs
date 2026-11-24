// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Canonical markdown content-walk exclusion.
//!
//! Contract: the ONE exclusion rule every markdown content walk shares —
//! the graph scan ([`crate::graph::scan_vault`] and its stat
//! fingerprint), the index walk ([`crate::index::markdown_files`]), and
//! the doc listing ([`crate::doc::list_docs`]) — so a single file can
//! never be a graph node, an indexed document, and a listed doc in
//! disagreeing combinations.
//!
//! The rule: a hidden entry (a name beginning with `.`) and a `templates`
//! path component are never content. `.trash/` and `.archive/` are covered
//! as dot-directories, along with any other hidden subtree; `templates/`
//! is the resolver's storage tree ([`crate::target`]'s storage-path guard
//! and its doc/issue registry walks treat it as non-content), so the walk
//! excludes it at any depth below a content root. A file the walk excludes
//! is a file `read` and `edit` refuse — one rule, every surface.

use std::path::{Path, PathBuf};

use thiserror::Error;

/// Whether a directory entry (file or directory) is excluded from
/// nask's markdown content walks: hidden entries — names beginning with
/// `.` — and a `templates` component are excluded, everything else is
/// content. The resolver's storage denylist
/// ([`crate::target`]'s `rejected_storage_path`, [`crate::doc`]'s
/// ignored-component set) is the authority; this predicate is how the
/// walks derive from it.
#[must_use]
pub(crate) fn excludes_markdown_entry(entry: &Path) -> bool {
    entry.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.starts_with('.') || name == "templates"
    })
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
/// under `dir` into `out`, skipping hidden entries and `templates`
/// trees via [`excludes_markdown_entry`]. The recursion lives here ONCE — the
/// graph scan, the index walk, and the doc listing all call it and map
/// [`WalkError`] into their own error type, so a new walk policy
/// (exclusion, extension, root guard) lands in one place.
///
/// A missing or non-directory `dir` yields an empty list. Entries are
/// visited in `read_dir` order — every caller that needs a stable order
/// sorts afterwards, exactly as the per-surface walks did.
pub(crate) fn collect_markdown(dir: &Path) -> Result<Vec<PathBuf>, WalkError> {
    let mut out = Vec::new();
    collect_markdown_into(dir, &mut out)?;
    Ok(out)
}

/// The recursion half of [`collect_markdown`].
fn collect_markdown_into(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), WalkError> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if excludes_markdown_entry(&path) {
            continue;
        }
        if path.is_dir() {
            collect_markdown_into(&path, out)?;
        } else if path.extension().is_some_and(|extension| extension == "md") {
            out.push(path);
        }
    }
    Ok(())
}
