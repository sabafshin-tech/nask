// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Author identity resolution for history and comment entries.
//!
//! The chain is fixed: `NASK_ACTOR` env → vault config (`author:` in
//! `.nask/nask.yaml`) → git identity (`git config user.name`, with the
//! email appended when configured). There is NO OS-user fallback — when
//! nothing resolves, [`resolve`] returns a loud [`AuthorError::Unresolved`]
//! instead of silently attributing work to the login user.
//!
//! The same chain drives the actor of every tool-managed history entry
//! (subtask checklists) and every doc comment, so attributions are
//! deterministic across machines: CI sets `NASK_ACTOR`, a vault pins its
//! `author:`, and local repos fall back to their git identity.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use thiserror::Error;

use crate::vault::Vault;

/// Errors from author resolution.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum AuthorError {
    /// No stage of the chain produced a non-empty identity.
    #[error(
        "no author identity: set NASK_ACTOR, add `author:` to .nask/nask.yaml, \
         or configure git user.name (git config user.name)"
    )]
    Unresolved,
}

/// Resolve the acting author for history/comment entries.
///
/// Resolution order: the `NASK_ACTOR` environment variable, then the
/// vault config `author:` key, then the git identity in the vault root
/// (`git config user.name`, with `<email>` appended when configured).
/// The OS-user environment (`USER`/`USERNAME`) is never consulted.
///
/// # Errors
///
/// [`AuthorError::Unresolved`] when every stage fails to produce a
/// non-empty identity.
pub fn resolve(vault: &Vault) -> Result<String, AuthorError> {
    if let Some(actor) = env_non_empty("NASK_ACTOR") {
        return Ok(actor);
    }
    if let Some(author) = vault.author_config() {
        return Ok(author);
    }
    git_identity(&vault.root).ok_or(AuthorError::Unresolved)
}

/// The first non-empty value of an environment variable, or `None` when
/// it is unset or whitespace-only (the CI unset idiom).
fn env_non_empty(key: &str) -> Option<String> {
    let value = std::env::var_os(key)?;
    let trimmed = value.to_string_lossy().trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// `git config user.name`, with `user.email` appended as `<email>` when
/// configured. `None` when git is unavailable, the command fails, or the
/// value is empty — the next chain stage (or the loud error) decides.
fn git_identity(root: &Path) -> Option<String> {
    let name = git_config(root, "user.name")?;
    let mut identity = name;
    if let Some(email) = git_config(root, "user.email") {
        let _ = write!(identity, " <{email}>");
    }
    Some(identity)
}

/// One `git config <key>` read in `root` (the effective config: local,
/// then global, then system). `None` on any failure or empty value.
fn git_config(root: &Path, key: &str) -> Option<String> {
    let output = Command::new("git")
        .arg("config")
        .arg(key)
        .current_dir(root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}
