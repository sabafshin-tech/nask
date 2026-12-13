// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Repository-task library (`cargo xtask` tasks) — the pieces the `xtask`
//! binary and its in-workspace tests share.
//!
//! The binary owns the command-line surface and the guide file IO; the
//! man-page pipeline lives in [`manpages`] so
//! `xtask/tests/manpages_freshness_test.rs` can gate the goldens under
//! `cargo test --workspace`. [`repository_root`] is the one root
//! resolution both tasks use.

pub mod manpages;
pub mod placement;

use std::path::{Path, PathBuf};

/// The repository root — the parent of this crate's manifest directory.
///
/// # Errors
///
/// When the crate's manifest directory has no parent (never true for a
/// checkout; a loud guard against a mis-packaged xtask).
pub fn repository_root() -> Result<PathBuf, String> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("xtask: no parent above {}", manifest.display()))
}
