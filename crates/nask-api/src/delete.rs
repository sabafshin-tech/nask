// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Delete/restore result DTO: the shared wire shape of
//! the `delete`/`restore` tools and the `nask delete`/`nask restore`
//! commands.

use serde::Serialize;

/// The result of a delete/restore mutation: which entity moved and where
/// it landed. `kind` uses the stable wire vocabulary (`doc | issue`),
/// and `action` is `delete` (moved to trash) or `restore` (moved back).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DeleteRestoreResult {
    /// The id of the deleted/restored entity (frontmatter or archive id).
    pub id: String,
    /// The wire target kind: `doc` or `issue`.
    pub kind: String,
    /// The action applied: `delete` or `restore`.
    pub action: String,
    /// The vault-relative trash path the entity moved to (delete) or the
    /// path it moved back to (restore).
    pub location: String,
}
