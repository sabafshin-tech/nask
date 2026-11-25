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

use std::path::Path;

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

impl StorageTree {
    /// The storage tree a path lies inside, if any.
    ///
    /// Both sides of every comparison go through
    /// [`crate::vault::comparison_form`], the form the resolver's
    /// containment check uses, so a symlinked or relative spelling resolves
    /// to the same answer the caller's own checks did.
    pub(crate) fn containing(vault: &Vault, path: &Path) -> Option<Self> {
        let path = crate::vault::comparison_form(path);
        let starts_with = |root: &Path| path.starts_with(crate::vault::comparison_form(root));
        if starts_with(&vault.root.join(".nask")) || starts_with(&vault.root.join(".git")) {
            return Some(Self::VaultInternals);
        }
        if starts_with(&vault.docs_dir().join(".trash")) {
            return Some(Self::DocsTrash);
        }
        if Self::has_component_below(&path, &vault.issues_dir(), ".archive") {
            return Some(Self::IssuesArchive);
        }
        if Self::has_component_below(&path, &vault.docs_dir(), "templates") {
            return Some(Self::DocsTemplates);
        }
        None
    }

    /// Whether the directory `name` is a component of `path` below `root`.
    fn has_component_below(path: &Path, root: &Path, name: &str) -> bool {
        path.strip_prefix(crate::vault::comparison_form(root))
            .is_ok_and(|relative| {
                relative
                    .components()
                    .any(|component| component.as_os_str() == name)
            })
    }

    /// The directory name the tree is spelled with, for a refusal message:
    /// the component a reader can act on.
    pub(crate) fn component(self, vault: &Vault, path: &Path) -> &'static str {
        match self {
            Self::DocsTrash => ".trash",
            Self::IssuesArchive => ".archive",
            Self::DocsTemplates => "templates",
            Self::VaultInternals => {
                let path = crate::vault::comparison_form(path);
                if path.starts_with(crate::vault::comparison_form(&vault.root.join(".git"))) {
                    ".git"
                } else {
                    ".nask"
                }
            }
        }
    }
}

/// Whether `path` lies inside one of nask's storage trees.
#[must_use]
pub(crate) fn is_storage_path(vault: &Vault, path: &Path) -> bool {
    StorageTree::containing(vault, path).is_some()
}
