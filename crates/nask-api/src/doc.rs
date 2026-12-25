// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Doc-domain result DTOs (`doc_*` tools / `nask doc *` commands).
//!
//! The `doc_read` family's per-view payload types live in
//! `nask_core::unified`. The CLI-shared TOC/links shapes are re-exported
//! here; the CLI `--json` output is byte-stable.
//!
//! The unified `list` tool's [`crate::list::ListResult`] envelope carries
//! the kind-tagged [`crate::list::ListBody`] body, whose doc arm holds
//! the doc listing; the per-row shapes ([`DocSummary`],
//! [`UnimportedDocSummary`], [`DocListError`]) are the shared row types.

pub use nask_core::unified::{DocLinksResult, DocTocEntry, DocTocResult, MetaSource};

use serde::Serialize;

pub use nask_core::graph::RenameReport;

/// A doc's frontmatter summary.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DocSummary {
    /// The doc's id: frontmatter `id`, empty for a register entry, whose
    /// identity is its register key.
    pub id: String,
    /// Vault-relative `/`-separated file path.
    pub path: String,
    /// The reported doc type: the register entry's declared type for a
    /// registered file, else the frontmatter `type` (falling back to
    /// `doc`).
    pub doc_type: String,
    /// The display title: frontmatter `title`, falling
    /// back to the first body H1, then the file stem.
    pub title: String,
    /// The doc's status: frontmatter `status`, absent for a register
    /// entry, whose entry carries none; omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// The artifact findings of the created doc, as bounded structured
    /// warnings (the cheap set: schema, conformance, and markdown
    /// rules). Omitted when empty so list payloads stay byte-stable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<nask_core::warning::Warning>,
    /// Total warnings before truncation; omitted when there are none.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_zero")]
    pub warnings_count: usize,
    /// Whether [`Self::warnings`] was truncated to the cap; omitted when
    /// false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub warnings_truncated: bool,
}

impl DocSummary {
    /// Assign a bounded warning set onto the payload companions.
    pub fn set_warnings(&mut self, bounded: nask_core::warning::BoundedWarnings) {
        self.warnings = bounded.warnings;
        self.warnings_count = bounded.count;
        self.warnings_truncated = bounded.truncated;
    }
}

/// The full detail of one doc: frontmatter fields plus the body. The
/// CLI-shared face of a full-doc read (the MCP face is the unified
/// `read` tool's `full`/`meta` views). The threaded `## Comments`
/// entries ride the same `DocComment` shape `issue show --json` serves,
/// so scripts read doc comments the same way on both entities.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DocDetail {
    /// Frontmatter `id`; absent for a register entry, whose identity is
    /// its register key rather than an id in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Vault-relative `/`-separated file path.
    pub path: String,
    /// Frontmatter `type`; the register entry's declared type for a
    /// registered file.
    pub doc_type: String,
    /// The display title: frontmatter `title`, falling
    /// back to the first body H1, then the file stem.
    pub title: String,
    /// The doc's status: frontmatter `status`, absent for a register
    /// entry, whose entry carries none; omitted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// The markdown body (everything after the frontmatter block).
    pub body: String,
    /// The threaded `## Comments` entries.
    pub comments: Vec<nask_core::comment::DocComment>,
    /// Where the metadata lives: `frontmatter` or `register` — the same
    /// report the unified `read` tool's `meta` view serves.
    pub source: MetaSource,
    /// SHA-256 version token of the doc's current bytes
    /// (`edit_batch::version_for(to_markdown())`); the read side of
    /// the versioned edit loop — agents thread this
    /// token into a subsequent mutating call.
    pub version: String,
}

/// One unimported doc entry: parsed but not a nask doc, listed with an
/// ephemeral index-only id.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct UnimportedDocSummary {
    /// Ephemeral index-only id (derived from the path; never written
    /// into the file).
    pub id: String,
    /// Vault-relative `/`-separated file path.
    pub path: String,
    /// Title from the first heading, falling back to the file stem.
    pub title: String,
    /// Why the file is not a nask doc (missing frontmatter, missing
    /// mandatory or auto fields, or failing schema validation).
    pub reason: String,
}

/// One per-file listing error: a doc that did not parse (or could not
/// be read). The listing continues past it.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DocListError {
    /// Vault-relative `/`-separated file path.
    pub path: String,
    /// The parse/read error.
    pub message: String,
}

/// The CLI `--json` face of the doc listing (the MCP face is the
/// unified `list` tool's doc arm; this envelope stays so the
/// `doc list --json` porcelain is byte-stable). Carries the same
/// `limit`, `offset`, and `total` page fields as the MCP result: the
/// CLI listing is unbounded with no offset, so `limit` is the effective
/// window size and `offset` is 0.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DocListResult {
    /// Nask docs sorted by path.
    pub docs: Vec<DocSummary>,
    /// Parsed docs that are not nask docs (ephemeral index-only ids);
    /// empty when a `doc_type` filter was requested; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unimported: Vec<UnimportedDocSummary>,
    /// Files that did not parse (or could not be read), with the error —
    /// one bad file never fails the listing; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<DocListError>,
    /// The applied window and the pre-window total.
    #[serde(flatten)]
    pub page: crate::list::PageInfo,
}

/// Result of `doc_create`.
///
/// The summary is flattened, so the payload stays a superset of the
/// listing row: the create result is the doc summary plus the route its
/// destination selected and the ambiguity a created entry reports.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DocCreateResult {
    /// The created doc's summary (id, path, type, title, warnings).
    #[serde(flatten)]
    pub doc: DocSummary,
    /// How the document is stored: `frontmatter` inside the docs tree,
    /// `register` outside the content roots.
    pub route: String,
    /// The vault-root-relative key of the created file, on both routes: a
    /// register key outside the content roots, a docs-tree path inside
    /// them. The create always writes a file, so the key is always present.
    pub key: String,
    /// The ambiguity the created stem took on: every candidate the bare
    /// spelling now reaches, the consequence, the class each candidate
    /// belongs to, and the spelling that names each one. Reported on both
    /// routes; omitted when the stem is unique.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collision: Option<DocStemCollision>,
    /// Why the collision report could not be computed, when it could not.
    /// The create is complete either way; the report is an adjunct to a
    /// write that has already happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collision_error: Option<String>,
}

/// One per-file result of `doc_import`. Paths are independent: a
/// failing file carries `outcome: "error"` and the other paths still
/// convert.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DocImportFileResult {
    /// The vault-relative path the file lives at after the import: the
    /// final path once a placement relocation has run, the unchanged path
    /// when none ran, and the input as given when resolution failed.
    pub path: String,
    /// The vault-relative path the file was at before the import relocated
    /// it under its type's base; omitted when the import did not move it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relocated_from: Option<String>,
    /// The vault-relative type placement base, reported on an `already_doc`
    /// result: the directory a document of the type belongs under, stated
    /// even when the import moved nothing. A `converted` result states the
    /// same directory as its `path` once the placement relocation has run,
    /// so the field is omitted there; omitted for a type without a
    /// placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_base: Option<String>,
    /// `converted`, `already_doc` (a conformant no-op), `registered` (an
    /// in-place register entry was written), `updated` (an existing
    /// register entry's declared type was changed), `already_managed` (the
    /// register already declares the path with that type), or `error`.
    pub outcome: String,
    /// How the document is stored: `frontmatter` inside the docs tree,
    /// `register` outside the content roots.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub route: String,
    /// The doc type the file was imported as (declared, or the schema
    /// fallback; on an `updated` register result, the new declared type);
    /// empty for `already_doc`/`already_managed`/`error`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doc_type: String,
    /// Frontmatter keys added or recomputed by the import; omitted when
    /// empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    /// Required section headings backfilled by the skeleton-only
    /// backfill (`skeleton_only`); omitted when none were added.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections_added: Vec<String>,
    /// The per-file error when `outcome` is `error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The ambiguity a `registered` entry's stem created: every candidate
    /// the bare spelling now reaches, the consequence, and the spelling
    /// that names each one. Omitted when the stem is unique.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collision: Option<DocStemCollision>,
    /// Why the collision report could not be computed, when it could not.
    /// The entry is complete either way; the report is an adjunct to a
    /// write that has already happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collision_error: Option<String>,
    /// The per-file artifact findings, as bounded structured warnings
    /// (the cheap set: schema, conformance, and markdown rules).
    /// Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<nask_core::warning::Warning>,
    /// Total warnings before truncation; omitted when there are none.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_zero")]
    pub warnings_count: usize,
    /// Whether [`Self::warnings`] was truncated to the cap; omitted when
    /// false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub warnings_truncated: bool,
}

impl DocImportFileResult {
    /// An empty per-file row: the caller fills the fields its outcome
    /// populates (`path`, `outcome`, `route`, and any of `doc_type`,
    /// `added`, `sections_added`, `error`, `collision`).
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            path: String::new(),
            relocated_from: None,
            expected_base: None,
            outcome: String::new(),
            route: String::new(),
            doc_type: String::new(),
            added: Vec::new(),
            sections_added: Vec::new(),
            error: None,
            collision: None,
            collision_error: None,
            warnings: Vec::new(),
            warnings_count: 0,
            warnings_truncated: false,
        }
    }

    /// Assign a bounded warning set onto the payload companions.
    pub fn set_warnings(&mut self, bounded: nask_core::warning::BoundedWarnings) {
        self.warnings = bounded.warnings;
        self.warnings_count = bounded.count;
        self.warnings_truncated = bounded.truncated;
    }
}

/// One document a bare spelling can reach.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DocStemCandidate {
    /// The candidate class: `docs_tree`, `register_key`, `live_issue`,
    /// `archived_issue`, or `doc_frontmatter_id`.
    pub class: String,
    /// The candidate as the vault addresses it: its path for a document,
    /// its id for an issue.
    pub reference: String,
    /// The spelling that names this candidate and no other.
    pub escape: String,
}

/// The candidates an imported entry's stem shares, with the consequence
/// for the bare spelling.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DocStemCollision {
    /// The shared file stem.
    pub stem: String,
    /// Every candidate, in class order: docs-tree documents, register
    /// entries, the live issue id, the archived issue id.
    pub candidates: Vec<DocStemCandidate>,
    /// The issue id the bare spelling resolves, when one does; absent when
    /// the bare spelling is ambiguous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolves_citation: Option<String>,
}

/// Result of `doc_import`: one entry per input path.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DocImportResult {
    /// Per-file results.
    pub files: Vec<DocImportFileResult>,
}

/// Result of `doc_rename`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct DocRenameResult {
    /// The renamed doc's id (frontmatter `id`); empty for a registered
    /// file, whose identity is its register key and which carries no
    /// frontmatter id.
    pub id: String,
    /// The doc's vault-relative path before the rename.
    pub from: String,
    /// The doc's vault-relative path after the rename (`from == to` for a
    /// no-op).
    pub to: String,
    /// `false` when the rename is a no-op: the destination equals the
    /// document's current path, so the file stays where it is.
    pub changed: bool,
    /// Version token of the renamed doc at the new path (the version
    /// of the renamed file's current bytes; a rename that does not
    /// touch the body keeps the version unchanged).
    pub version: String,
    /// The post-rename verification report: every touched
    /// file plus the parse, lint, and link-integrity verification of
    /// the rename, so the agent always sees that the bookkeeping edit
    /// "compiled".
    pub verification: RenameReport,
    /// Non-blocking warnings about the landed document, as bounded
    /// structured warnings (the same shape the create/import results
    /// carry). Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<nask_core::warning::Warning>,
    /// Total warnings before truncation; omitted when there are none.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_zero")]
    pub warnings_count: usize,
    /// Whether [`Self::warnings`] was truncated to the cap; omitted when
    /// false.
    #[serde(default, skip_serializing_if = "nask_core::warning::is_false")]
    pub warnings_truncated: bool,
}
