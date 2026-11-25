// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Nask's storage trees: the one root-qualified set the resolver, the
//! register's membership rule and the content walks share.
//!
//! Contract: the storage set is stated ONCE, and it is root-qualified —
//!
//! - `.nask/` and `.git/` at the vault root;
//! - `.trash/` under the configured docs root;
//! - an `.archive/` directory at any depth below the configured issues
//!   root (archives are written per issue project);
//! - a `templates` directory at any depth below the configured docs root.
//!
//! Every other `templates` component is ordinary path text: an
//! `issues/templates/` directory is content like any other issues
//! directory, and a repository-root `templates/x.md` may be a managed
//! document. The roots are the vault's configured ones
//! ([`Vault::docs_dir`] / [`Vault::issues_dir`]), so a custom `paths:`
//! layout narrows the same rule to its own trees.
//!
//! One predicate serves the path-taking seams — the resolver's storage
//! guard, the register's membership rule, the import boundary, the
//! read/edit snapshot guard and the content walks — so a file can never be
//! refused by one surface and served by another.
//!
//! Two spellings of the same question: [`StorageRoots`] is built once and
//! then compared lexically, for callers that ask it per entry of a tree
//! (the walks, the stat fingerprint); [`is_storage_path`] resolves the one
//! candidate it is given, for callers that ask it once per reference. The
//! difference is the filesystem cost, not the rule.

use std::path::{Path, PathBuf};

use crate::vault::Vault;

/// The storage tree a path lies inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StorageTree {
    /// `.nask/` or `.git/` at the vault root.
    VaultInternals,
    /// `.trash/` under the configured docs root.
    DocsTrash,
    /// `.archive/` under the configured issues root.
    IssuesArchive,
    /// A `templates` directory at any depth below the configured docs root.
    DocsTemplates,
}

/// The storage roots in one comparison form, so a tree walk compares each
/// entry lexically instead of canonicalising it.
#[derive(Debug)]
pub(crate) struct StorageRoots {
    /// `.nask/` at the vault root.
    nask: PathBuf,
    /// `.git/` at the vault root.
    git: PathBuf,
    /// `.trash/` under the configured docs root.
    docs_trash: PathBuf,
    /// The configured docs root.
    docs: PathBuf,
    /// The configured issues root.
    issues: PathBuf,
}

impl StorageRoots {
    /// The roots for a filesystem walk: every root resolved to its
    /// comparison form once, so the per-entry question is lexical.
    pub(crate) fn for_vault(vault: &Vault) -> Self {
        let docs = vault.docs_dir();
        let issues = vault.issues_dir();
        Self {
            nask: crate::vault::comparison_form(&vault.root.join(".nask")),
            git: crate::vault::comparison_form(&vault.root.join(".git")),
            docs_trash: crate::vault::comparison_form(&docs.join(".trash")),
            docs: crate::vault::comparison_form(&docs),
            issues: crate::vault::comparison_form(&issues),
        }
    }

    /// The roots in the graph's scan-key form: the content roots as the
    /// scan spells them (vault-relative, or absolute for a root configured
    /// outside the vault) with `.nask/` and `.git/` at the key root. Keys
    /// are already `/`-separated and free of `.`/`..`, so no filesystem
    /// resolution applies — the question is purely lexical.
    pub(crate) fn for_scan_keys(docs_root: &str, issue_root: &str) -> Self {
        Self {
            nask: PathBuf::from(".nask"),
            git: PathBuf::from(".git"),
            docs_trash: Path::new(docs_root).join(".trash"),
            docs: PathBuf::from(docs_root),
            issues: PathBuf::from(issue_root),
        }
    }

    /// The storage tree `path` lies inside, if any. Lexical: the caller
    /// passes a path in the comparison form the roots were built in.
    pub(crate) fn containing(&self, path: &Path) -> Option<StorageTree> {
        if path.starts_with(&self.nask) || path.starts_with(&self.git) {
            return Some(StorageTree::VaultInternals);
        }
        if path.starts_with(&self.docs_trash) {
            return Some(StorageTree::DocsTrash);
        }
        if Self::has_component_below(path, &self.issues, ".archive") {
            return Some(StorageTree::IssuesArchive);
        }
        if Self::has_component_below(path, &self.docs, "templates") {
            return Some(StorageTree::DocsTemplates);
        }
        None
    }

    /// Whether `path` lies inside one of nask's storage trees.
    #[must_use]
    pub(crate) fn is_storage(&self, path: &Path) -> bool {
        self.containing(path).is_some()
    }

    /// Whether `name` is a component of `path` below `root`.
    fn has_component_below(path: &Path, root: &Path, name: &str) -> bool {
        path.strip_prefix(root).is_ok_and(|relative| {
            relative
                .components()
                .any(|component| component.as_os_str() == name)
        })
    }
}

impl StorageTree {
    /// The storage tree a filesystem path lies inside, if any — the
    /// per-reference form: the candidate is resolved once and compared
    /// with the roots, both in the comparison form the resolver's
    /// containment check uses, so a symlinked or relative spelling gets the
    /// same answer.
    pub(crate) fn containing(vault: &Vault, path: &Path) -> Option<Self> {
        StorageRoots::for_vault(vault).containing(&crate::vault::comparison_form(path))
    }

    /// The directory name the tree is spelled with, for a refusal message:
    /// the component a reader can act on.
    pub(crate) fn component(self, vault: &Vault, path: &Path) -> &'static str {
        match self {
            Self::DocsTrash => ".trash",
            Self::IssuesArchive => ".archive",
            Self::DocsTemplates => "templates",
            Self::VaultInternals => {
                let roots = StorageRoots::for_vault(vault);
                if crate::vault::comparison_form(path).starts_with(&roots.git) {
                    ".git"
                } else {
                    ".nask"
                }
            }
        }
    }
}

/// Whether `path` lies inside one of nask's storage trees — the
/// per-reference form of [`StorageRoots::is_storage`].
#[must_use]
pub(crate) fn is_storage_path(vault: &Vault, path: &Path) -> bool {
    StorageTree::containing(vault, path).is_some()
}
