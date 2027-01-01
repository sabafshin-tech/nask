// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Typed doc CRUD: create from template, read, list, soft delete.
//!
//! Contract: docs are Markdown files with YAML frontmatter under
//! `<root>/docs/`. `create_doc` renders a template (or a body override),
//! fills the auto fields (`id`, `type`, `title`, `created`, `updated`),
//! validates against the vault schema, and writes to a slugged path;
//! `read_doc` / `list_docs` resolve and read existing docs;
//! `delete_doc` soft-deletes into `<docs>/.trash/`.
//!
//! Listing is per-file resilient: [`list_docs`] returns every nask doc
//! plus unimported docs (parsed but not nask docs, with an ephemeral
//! index-only id) and per-file errors for docs that do not parse — one
//! malformed file never aborts the listing.
//!
//! Integrity is git-native: docs carry
//! no per-file content hash — git content addressing, history, and diff
//! cover modification detection, and external formatters never get
//! flagged. The JSONL archive keeps its own write-side canonical-line
//! hash (see [`crate::archive`]).

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_yaml::{Mapping, Value};
use thiserror::Error;

use crate::conformance;
use crate::issue;
use crate::parse::{self, Document, ParseError};
use crate::schema::{self, AUTO_FIELDS, DocSchema, FieldKind, SchemaError};
use crate::storage::StorageTree;
use crate::target::Target;
use crate::template::{self, TemplateError};
use crate::vault::Vault;

/// A doc: its file path and parsed document.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::module_name_repetitions)]
pub struct Doc {
    /// Absolute path of the doc file under the vault's `docs/` tree.
    pub path: PathBuf,
    /// The parsed markdown document (frontmatter mapping + body).
    pub doc: Document,
}

impl Doc {
    /// The string value of a frontmatter field, if present.
    #[must_use]
    pub fn field_str(&self, name: &str) -> Option<String> {
        self.doc
            .frontmatter
            .as_ref()
            .and_then(|fm| fm.get(Value::String(name.to_string())))
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    /// Return the SHA-256 version token for the document's current bytes.
    #[must_use]
    pub fn version(&self) -> String {
        crate::edit_batch::version_for(&self.doc.to_markdown())
    }
}

/// Errors from doc operations.
#[derive(Debug, Error)]
#[allow(clippy::module_name_repetitions)]
pub enum DocError {
    /// An I/O error occurred.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// The doc text failed to parse.
    #[error("parse error: {0}")]
    Parse(#[from] ParseError),
    /// The doc violates the vault schema.
    #[error("schema error: {0}")]
    Schema(#[from] SchemaError),
    /// Template resolution or rendering failed.
    #[error("template error: {0}")]
    Template(#[from] TemplateError),
    /// A doc already exists at the target path (vault-root-relative).
    #[error("doc already exists: {0}")]
    Exists(String),
    /// An archive file could not be read while minting an id. The archive
    /// is the id ledger, so the file is named: the mint refuses rather
    /// than running without the closed ids it holds.
    #[error("cannot read archive file {path}: {source}")]
    ArchiveRead {
        /// The unreadable archive file, vault-root-relative.
        path: PathBuf,
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },
    /// No collision-free id could be generated for a new doc
    /// (the vault was scanned and every candidate id was
    /// already in use).
    #[error("could not generate a collision-free id after {0} attempts")]
    IdGeneration(usize),
    /// No doc matches the id or path.
    #[error("doc not found: {0}")]
    NotFound(String),
    /// The operation addresses a path the vault's `managed_paths:`
    /// register declares. The register entry owns the repository-authored
    /// file: trash destroys that identity and nothing inside nask can
    /// bring it back, so the operation is refused by name.
    #[error(
        "{operation} does not apply to a registered file: {path} is declared in \
         managed_paths in nask.yaml"
    )]
    Registered {
        /// The refused operation (`delete` / `restore`).
        operation: &'static str,
        /// The caller's path as supplied.
        path: String,
    },
    /// A write to a registered file would give it a frontmatter block at
    /// byte 0. The register entry owns the file's identity, so nask
    /// never writes managed metadata into a repository-authored file.
    #[error("{0}")]
    RegisteredWrite(String),
    /// An operation that would relocate a registered file is refused:
    /// the register entry is the file's identity, so an operation that
    /// computes a destination has no meaning on it.
    #[error("{0}")]
    RegisteredRelocation(String),
    /// A rename destination value failed the shared destination grammar or
    /// named no file.
    #[error("{0}")]
    RenameDestination(String),
    /// A rename would convert one storage route into the other, which a
    /// rename never does; the message names both routes and the explicit
    /// operations.
    #[error("{0}")]
    RenameBoundary(String),
    /// A `doc repair-links` input or precondition failed.
    #[error("{0}")]
    RepairLinks(String),
    /// A `doc repair-links` write batch failed after rewriting at least one
    /// inbound source: the notice names the moved-to path, its version, the
    /// file progress and the cause.
    #[error("{}", .0.notice())]
    RepairLinksPartial(Box<RepairLinksPartial>),
    /// An entry-creation path failed one of the boundary clauses. The
    /// `path` field carries it for structured consumers; the message states
    /// the clause, because every surface that shows the error already names
    /// the input it was called with.
    #[error("{reason}")]
    EntryPath {
        /// The path, vault-root-relative where it lies inside the vault.
        path: String,
        /// The clause the path broke, in user terms.
        reason: String,
    },
    /// A created file is on disk, but the register entry that would manage
    /// it was not written. The file is an unmanaged plain-Markdown file —
    /// the harmless state — and the recovery is the idempotent import,
    /// which adopts it without touching a byte and records the type the
    /// create asked for.
    #[error(
        "could not record {key} in the managed_paths register ({reason}); the file was written \
         and is unmanaged — doc import {key} --type {declared_type} manages it"
    )]
    RegisterIncomplete {
        /// The register key the entry would have declared.
        key: String,
        /// The declared type the create asked for.
        declared_type: String,
        /// Why the register patch failed.
        reason: String,
    },
    /// A declared type was supplied for a file the docs-tree route imports.
    /// That route takes the type from the file's own frontmatter (or the
    /// `raw` caliber), so the argument would be accepted and ignored. The
    /// `path` field carries it for structured consumers; the message keeps
    /// to the route rule and the choices a caller has, because every
    /// surface already names the input.
    #[error(
        "is in the docs tree, so its type comes from the file's own frontmatter — drop --type \
         and let the file's own frontmatter declare the type, or pass --raw for the shape-free \
         caliber; a declared type applies to a registered file, so register the file in place to \
         declare one"
    )]
    ImportTypeRoute {
        /// The path, vault-root-relative.
        path: String,
    },
    /// The shared resolver could not name one document: the reference is
    /// ambiguous (two documents share a stem or an id) or it resolves to
    /// a target that is not a doc. The wrapped error carries every
    /// candidate.
    #[error(transparent)]
    Resolve(crate::target::TargetError),
    /// A mutation precondition failed (the ONE policy seam,
    /// [`crate::mutation`]): the caller's version token was required and
    /// absent (`precondition_required`) or supplied and stale
    /// (`precondition_failed`). Carries the current token and the named
    /// recovery call; the message wording ("you sent" names the
    /// CALLER's token first, never the inverted `expected` phrasing)
    /// lives in the seam.
    #[error(transparent)]
    Precondition(#[from] crate::mutation::PreconditionError),
    /// The caller supplied a new doc stem that is not a safe slug
    /// (lowercase ASCII alnum + hyphens, no leading dot, no path
    /// separators, non-empty). `Precondition` is reserved for the
    /// caller-token vs current-doc mismatch; unsafe stems are a
    /// caller-input error so the agent corrects the input rather than
    /// re-reading the doc.
    #[error("invalid new stem {stem:?}: {reason}")]
    InvalidStem {
        /// The offending stem supplied by the caller.
        stem: String,
        /// Human-readable reason the stem was rejected.
        reason: String,
    },
    /// Category operations are only supported on research-note docs
    /// (the only type with a `category` field in the default schema;
    /// the category convention is research-note's).
    #[error("category is only supported for research-note docs (this doc's type is {0})")]
    CategoryType(String),
    /// The category is not a safe `docs/research/<category>/` subdir
    /// name: empty, whitespace, path separators, `..`, or a leading
    /// dot are rejected.
    #[error("invalid category: {0}")]
    InvalidCategory(String),
    /// The requested doc type is not declared by the vault's effective
    /// doc-type manifest. The message lists the valid types (the loud
    /// `list(kind: doc)` gate — the retired `doc_list --type`
    /// silent-empty behavior now resolves loudly, never an empty result).
    #[error("unknown doc type {0:?} (valid types: {1})")]
    UnknownType(String, String),
    /// The vault config (`nask.yaml`) `doc_sections:` block is
    /// malformed (unknown section key, non-boolean toggle, or a
    /// non-mapping value).
    #[error("config error: {0}")]
    Config(String),
    /// A built-in section is disabled for this doc type in the
    /// `doc_sections:` config — the operation would manage a section
    /// the vault disabled.
    #[error("the {1} section is disabled for doc type {0} (nask.yaml doc_sections:)")]
    SectionDisabled(String, String),
    /// The move's inbound set cannot be completed: a path the graph
    /// reported is not a live file, or it no longer carries the reference
    /// the graph saw. The move aborts before it writes anything, naming the
    /// file so the caller can resolve the state and run it again.
    #[error("cannot move {moved}: the inbound file {path} {problem}; nothing was written")]
    InboundIncomplete {
        /// The graph-reported inbound path.
        path: String,
        /// The document the move relocates.
        moved: String,
        /// The class the terminating path fell into
        /// ([`InboundClass::Vanished`] or [`InboundClass::Unmatched`]):
        /// the abort's structured half, for callers that branch on it.
        class: InboundClass,
        /// What is wrong with the inbound path, in user terms.
        problem: &'static str,
    },
    /// A planned inbound rewrite's source is no longer where the plan read
    /// it: the destinations the rewrite emitted are relative to the file's
    /// plan-time directory, and the live source now sits elsewhere. A
    /// live issue is read by id, so a relocation between the graph scan and
    /// the lock-held write keeps the version token intact; only the
    /// emission base can see it. The move writes nothing and names the file
    /// and both locations.
    #[error(
        "cannot move: the inbound file {file} moved during the operation — its rewritten \
         links were computed from {planned}, but the file now sits at {current}; nothing \
         was written — run the move again to plan against the current tree"
    )]
    InboundSourceMoved {
        /// The inbound source's identity: the issue id (the one address
        /// class read by id rather than by path).
        file: String,
        /// The vault-relative path the plan read the source at and
        /// computed its destinations against.
        planned: String,
        /// The vault-relative path the file currently occupies, read under
        /// the holds.
        current: String,
    },
    /// A planned inbound rewrite's source never moved: the file sits at
    /// the path the plan read it from, but its own writer derives a
    /// different canonical location from the issue's status and project,
    /// so the batch's write would relocate it and leave destinations
    /// computed for the file's current directory. A hand edit or an
    /// interrupted write leaves this state; nothing moved during the
    /// operation. The move writes nothing, names the file and both paths,
    /// and names the two ways to settle the location: a write of the
    /// issue itself, which always lands it at its canonical path, or the
    /// `layout` repair, which settles a directory that disagrees with the
    /// frontmatter status.
    #[error(
        "cannot move: the inbound file {file} sits at {current} but its canonical location is \
         {canonical}; nothing was written — settle the issue's location first: write the issue \
         once, or, when its directory disagrees with its status, run nask vault doctor fix \
         --only layout; then run the move again"
    )]
    InboundSourceNotCanonical {
        /// The inbound source's identity: the issue id.
        file: String,
        /// The vault-relative path the file currently occupies — the
        /// plan's emission base.
        current: String,
        /// The vault-relative path the issue writer derives from the
        /// frontmatter status and project.
        canonical: String,
    },
    /// A move's source address names no document the vault lists: the
    /// content walk does not report the file (a hidden or storage-root
    /// component, for instance), so the graph holds no node at that address
    /// and the search for the files that link it finds nothing. The move
    /// would succeed and leave every linker pointing at the old path, so it
    /// refuses before anything is written, naming the address.
    #[error(
        "{path} is not one of the documents the vault lists, so the links pointing at it \
         cannot be found; move it under a directory the vault lists and rename it there"
    )]
    MoveSourceNotIndexed {
        /// The graph address the move derived for its source.
        path: String,
    },
    /// A move that changes the document's directory would silently
    /// retarget a reference the author wrote: a markdown destination that
    /// resolved to nothing before the move resolves to a file after it.
    /// The move writes nothing and names the destination, because the
    /// alternative is a reference whose meaning changed without the author
    /// touching it.
    #[error(
        "cannot move {path}: the destination {uri} does not resolve before the move but would \
         resolve to {resolves_to} after it; nothing was written"
    )]
    ReanchorRetargets {
        /// The document the move relocates.
        path: String,
        /// The markdown destination, as the author wrote it.
        uri: String,
        /// The vault-relative path the destination would name after the
        /// move.
        resolves_to: String,
    },
    /// A move's re-anchored forward destination would name a file that is
    /// no longer the node it named at plan time: the target moved, was
    /// deleted, or is no longer the issue it was. The move writes nothing
    /// and names the destination and the target, because the alternative
    /// is a destination pointing at a path the target has left.
    #[error(
        "cannot move {path}: the destination {uri} would name {target}, which is no longer the \
         file it named when the move was planned ({reason}); nothing was written — run the move \
         again to plan against the current tree"
    )]
    ReanchorTargetChanged {
        /// The document the move relocates.
        path: String,
        /// The markdown destination the move would emit.
        uri: String,
        /// The vault-relative path the destination was planned to name.
        target: String,
        /// Why the target no longer qualifies, in user terms.
        reason: &'static str,
    },
    /// A comment element (`### comment-<id>` / `#### comment-<id>`) sits
    /// outside the `## Comments` section, after the section has ended.
    /// The section splice replaces only its span and the read surface
    /// never sees the element again, so a write would orphan it (and its
    /// id would silently duplicate on the next read). The write is
    /// refused with zero bytes.
    #[error(
        "comment element {element} sits outside the '## Comments' section; the next write \
         would orphan it — move it into the section (or remove it)"
    )]
    OrphanedCommentElement {
        /// The offending element heading line (trimmed).
        element: String,
    },
    /// The `## Comments` section does not reach the end of the document:
    /// a managed-titled level-2 heading (`History` / `Comments` /
    /// `Related` / `Subtasks`) ends the span there — a line no comment
    /// body may carry. The write is refused with zero bytes: without the
    /// refusal the fold would cut the thread at that boundary and leave
    /// the heading line and everything behind it as a bare duplicate
    /// managed section at the tail.
    #[error(
        "## {title} at line {line} ends the '## Comments' section — a managed-section \
         heading cannot sit inside a comment body; writing it back would leave a bare \
         duplicate ## {title} at the tail — rename the heading or move the content out \
         of the comments section"
    )]
    ManagedHeadingEndsComments {
        /// The managed-titled heading that terminates the span.
        title: String,
        /// 1-based line number of the heading in the body.
        line: usize,
    },
    /// A move failed after its first write: the inbound-link batch (or a
    /// later phase) committed, so the vault is no longer in its pre-move
    /// state. The payload states where the document is, which phases
    /// completed, and the token a retry needs — it never claims that
    /// nothing was written.
    #[error("{}", .0.notice())]
    PartialMove(Box<PartialMove>),
}

/// How far a move got before it failed. Values are ordered by the
/// transaction's own order: the inbound-link batch first, then the file
/// move, then the destination's own text write (the category arm's
/// frontmatter refresh), then the register rewrite's set and remove patches.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MovePhase {
    /// The inbound-link batch committed: every planned inbound file now
    /// names the destination.
    InboundRewrites,
    /// The document landed at its destination path.
    Moved,
    /// The destination's own text was written (the category arm's
    /// frontmatter refresh).
    DestinationWritten,
    /// The register's new key was declared for a registered move.
    RegisterSet,
    /// The register's old key was removed after the new key was declared.
    RegisterRemoved,
}

impl MovePhase {
    /// The stable token this phase carries on the wire and in messages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InboundRewrites => "inbound_rewrites",
            Self::Moved => "moved",
            Self::DestinationWritten => "destination_written",
            Self::RegisterSet => "register_set",
            Self::RegisterRemoved => "register_removed",
        }
    }
}

impl std::fmt::Display for MovePhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The inbound batch's observed progress: how many planned files the
/// write phase committed before the move stopped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub struct InboundProgress {
    /// Files the batch's write phase committed successfully.
    pub written: usize,
    /// Files the batch planned to write.
    pub planned: usize,
}

/// The machine-readable half of a move that failed after its first write:
/// committed but incomplete. Plain data, so both transports can carry it
/// without a second envelope.
///
/// `committed` is derived from observed effects, never assumed: it is true
/// only when a phase completed or the inbound batch committed at least one
/// file. A move that failed before either is an ordinary error, not a
/// partial.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct PartialMoveReport {
    /// Whether any write committed: `!completed.is_empty() ||
    /// inbound.written > 0`.
    pub committed: bool,
    /// Always `false`: the move did not finish.
    pub complete: bool,
    /// The document's path before the move, vault-root-relative.
    pub from: String,
    /// The destination the move was landing at, vault-root-relative.
    pub to: String,
    /// The inbound batch's observed progress.
    pub inbound: InboundProgress,
    /// The phases that completed, in transaction order.
    pub completed: Vec<MovePhase>,
    /// The retry token: the write's carried token when the final write
    /// committed, otherwise the token read at the document's current
    /// location when that read succeeded. Omitted when neither is
    /// available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The failure that stopped the move.
    pub error: String,
}

/// A move that failed after its first write. The vault is no longer in its
/// pre-move state, so the failure is reported as the partial effect it is:
/// where the document is, which phases completed, the retry token, and the
/// underlying cause.
///
/// Every field is an observed fact. `completed` records only steps whose
/// own commit point reported success; a read is never a phase.
#[derive(Debug)]
pub struct PartialMove {
    /// The document's absolute storage path before the move.
    pub from: PathBuf,
    /// The destination's absolute storage path the move was landing at.
    pub to: PathBuf,
    /// The vault root used to render both paths vault-relative.
    vault_root: PathBuf,
    /// The inbound batch's observed progress.
    pub inbound: InboundProgress,
    /// The phases that completed, in transaction order.
    pub completed: Vec<MovePhase>,
    /// The retry token, when one is known.
    pub version: Option<String>,
    /// Whether the failing move was a registered move whose register
    /// rewrite runs after the file move.
    pub register_move: bool,
    /// The failure that stopped the move.
    pub cause: Box<DocError>,
}

impl PartialMove {
    /// Build the outcome for a move that failed at `cause`, reading the
    /// retry token, best effort, from the document's current location: the
    /// destination once it landed, otherwise the source.
    #[must_use]
    pub fn new(
        vault: &Vault,
        from: PathBuf,
        to: PathBuf,
        inbound: InboundProgress,
        completed: Vec<MovePhase>,
        cause: DocError,
    ) -> Self {
        let current = if completed.contains(&MovePhase::Moved) {
            &to
        } else {
            &from
        };
        let version = read_doc(vault, &current.display().to_string())
            .ok()
            .map(|doc| doc.version());
        Self {
            from,
            to,
            vault_root: vault.root.clone(),
            inbound,
            completed,
            version,
            register_move: false,
            cause: Box::new(cause),
        }
    }

    /// Whether any write committed: a completed phase or an observed
    /// inbound write. Derived, never stored.
    #[must_use]
    pub const fn committed(&self) -> bool {
        !self.completed.is_empty() || self.inbound.written > 0
    }

    /// The failure cause rendered exactly once, for a surface that prints
    /// it on its own line: a wrapped I/O failure never repeats its
    /// `io error:` prefix (`io error: io error:` is the defect this
    /// avoids).
    #[must_use]
    pub fn cause_text(&self) -> String {
        cause_text(&self.cause)
    }

    /// One self-contained statement of the partial effect, naming both
    /// paths, the inbound progress, every completed phase, the retry token,
    /// and the cause. The cause is rendered once (a wrapped I/O error never
    /// repeats its `io error:` prefix).
    #[must_use]
    pub fn notice(&self) -> String {
        let committed = "the move did not complete";
        let completed = if self.completed.is_empty() {
            "none".to_string()
        } else {
            self.completed
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let retry = match &self.version {
            Some(version) => format!("retry version: {version}"),
            None => "the document's current version could not be read".to_string(),
        };
        let register = if self.register_move {
            let state = if self.completed.contains(&MovePhase::RegisterRemoved) {
                "the register entry was rewritten to the new path"
            } else if self.completed.contains(&MovePhase::RegisterSet) {
                "the managed_paths register holds both entries: the new key is declared and \
                 the old key is stale — run nask vault doctor to report the stale entry"
            } else {
                "the managed_paths register was not updated: the old key is stale with the \
                 file at the new path — run nask vault doctor to report the stale entry"
            };
            format!("; register: {state}")
        } else {
            String::new()
        };
        format!(
            "{committed}: {} -> {}; completed: {completed}; inbound rewrites: {} of {}; \
             {retry}{register}; the operation failed with: {}",
            crate::graph::vault_relative_from_root(&self.vault_root, &self.from),
            crate::graph::vault_relative_from_root(&self.vault_root, &self.to),
            self.inbound.written,
            self.inbound.planned,
            self.cause_text(),
        )
    }

    /// The typed, serializable half of [`Self::notice`].
    #[must_use]
    pub fn report(&self) -> PartialMoveReport {
        PartialMoveReport {
            committed: self.committed(),
            complete: false,
            from: crate::graph::vault_relative_from_root(&self.vault_root, &self.from),
            to: crate::graph::vault_relative_from_root(&self.vault_root, &self.to),
            inbound: self.inbound,
            completed: self.completed.clone(),
            version: self.version.clone(),
            error: self.cause_text(),
        }
    }
}

/// Render a doc error's cause once: an I/O cause drops the enum's own
/// `io error:` prefix, so a cause that already reads like an I/O failure is
/// never double-prefixed.
fn cause_text(error: &DocError) -> String {
    match error {
        DocError::Io(source) => source.to_string(),
        other => other.to_string(),
    }
}

/// The error for a move that failed after its first write, shaped from the
/// document's current location and the phases that completed.
///
/// A failure with no observed effect is not a partial move: the typed
/// partial channel states an effect that happened, so when nothing
/// committed the cause is returned unchanged as the ordinary rejection it
/// is. Every arm funnels through here, so the rule cannot drift between
/// them.
fn partial_move_error(
    vault: &Vault,
    from: &Path,
    to: &Path,
    inbound: InboundProgress,
    completed: Vec<MovePhase>,
    cause: DocError,
) -> DocError {
    partial_move_error_with_register(vault, from, to, inbound, completed, cause, false)
}

/// [`partial_move_error`] for a registered move: the notice states the
/// register condition derived from the completed register phases.
fn partial_register_move_error(
    vault: &Vault,
    from: &Path,
    to: &Path,
    inbound: InboundProgress,
    completed: Vec<MovePhase>,
    cause: DocError,
) -> DocError {
    partial_move_error_with_register(vault, from, to, inbound, completed, cause, true)
}

/// Choose the registered or docs-tree partial-move shape for a rename that
/// failed after its move committed.
fn partial_rename_error(
    is_registered: bool,
    vault: &Vault,
    from: &Path,
    to: &Path,
    inbound: InboundProgress,
    completed: Vec<MovePhase>,
    cause: DocError,
) -> DocError {
    if is_registered {
        partial_register_move_error(vault, from, to, inbound, completed, cause)
    } else {
        partial_move_error(vault, from, to, inbound, completed, cause)
    }
}

fn partial_move_error_with_register(
    vault: &Vault,
    from: &Path,
    to: &Path,
    inbound: InboundProgress,
    completed: Vec<MovePhase>,
    cause: DocError,
    register_move: bool,
) -> DocError {
    if completed.is_empty() && inbound.written == 0 {
        return cause;
    }
    let mut partial = PartialMove::new(
        vault,
        from.to_path_buf(),
        to.to_path_buf(),
        inbound,
        completed,
        cause,
    );
    partial.register_move = register_move;
    DocError::PartialMove(Box::new(partial))
}

/// Fold an inbound-batch failure into the move's error: a preflight
/// refusal wrote nothing and stays an ordinary rejection; a write-phase
/// failure is a partial effect.
fn inbound_batch_error(
    vault: &Vault,
    from: &Path,
    to: &Path,
    planned: usize,
    error: InboundBatchError,
) -> DocError {
    match error {
        // A write-phase failure that committed nothing is an ordinary
        // error: no observed write, no partial marker.
        InboundBatchError::Preflight(cause) | InboundBatchError::Partial { written: 0, cause } => {
            cause
        }
        InboundBatchError::Partial { written, cause } => partial_move_error(
            vault,
            from,
            to,
            InboundProgress { written, planned },
            Vec::new(),
            cause,
        ),
    }
}

/// The destination a create was given, after the grammar.
///
/// The value is one path and the spelling decides its meaning: a `.md`
/// value names the file, a `/` value names the directory. Nothing probes
/// the filesystem to guess which the caller meant, and the value is read
/// literally: it is never trimmed, and only `.` components are dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CreateDestination {
    /// A `.md` value: the file is named, vault-root-relative.
    File(PathBuf),
    /// A `/` value: the directory is named and the file name derives from
    /// the title, vault-root-relative. The empty path is the vault root.
    Directory(PathBuf),
}

impl CreateDestination {
    /// The named path: the file, or the directory.
    fn relative(&self) -> &Path {
        match self {
            Self::File(path) | Self::Directory(path) => path,
        }
    }

    /// The file name the caller fixed, when the value named the file.
    fn fixed_file_name(&self) -> Option<&str> {
        match self {
            Self::File(path) => path.file_name().and_then(OsStr::to_str),
            Self::Directory(_) => None,
        }
    }

    /// The absolute path the value names, before resolution.
    fn absolute(&self, vault: &Vault) -> PathBuf {
        vault.root.join(self.relative())
    }
}

/// One created document, with the storage route its destination selected.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::module_name_repetitions)]
pub struct CreatedDoc {
    /// The created document as the file on disk reads.
    pub doc: Doc,
    /// The storage route the destination selected.
    pub route: ImportRoute,
    /// The vault-root-relative spelling the create named: the register key
    /// on the register route, the file's vault-relative path on the
    /// frontmatter route.
    pub key: String,
    /// The declared type of a register entry, on the register route only;
    /// a frontmatter-route file carries its own `type`.
    pub declared_type: Option<String>,
    /// The candidates the created document's stem shares, when it has any.
    /// Computed after the write, so the created file is in its own
    /// candidate set, and reported identically on both routes.
    pub collision: Option<StemCollision>,
    /// Why the collision report could not be computed, when it could not.
    /// The create is complete either way: the report is an adjunct to a
    /// write that has already happened, so its failure is stated rather
    /// than rendered as a failed create.
    pub collision_error: Option<String>,
}

/// Parse a create destination value: a `.md` value names the file, a `/`
/// value names the directory, and anything else is a loud error — no
/// filesystem probing decides what the caller meant.
///
/// The value is read literally: it is never trimmed, so a leading or
/// trailing space is part of the name (and a component ending in a space
/// or dot is refused, because some filesystems strip it). The value is one
/// vault-root-relative path; a leading `./` is the explicit-path qualifier
/// and is dropped, and `./` alone names the vault root directory. An
/// absolute value, a drive prefix, a backslash, a control character and a
/// `..` component are refused.
///
/// # Errors
///
/// [`DocError::EntryPath`] for a value the grammar refuses.
fn parse_create_destination(input: &str) -> Result<CreateDestination, DocError> {
    // A create's error is printed without an input wrapper, so the reason
    // names the destination itself.
    let refusal = |reason: &str| DocError::EntryPath {
        path: input.to_string(),
        reason: if input.is_empty() {
            format!("destination {reason}")
        } else {
            format!("destination {input} {reason}")
        },
    };
    if input.is_empty() {
        return Err(refusal(
            "names nothing: a destination is one vault-root-relative path",
        ));
    }
    if has_drive_prefix(input) {
        return Err(refusal(
            "starts with a drive prefix: a destination is one vault-root-relative path, never a \
             C: form",
        ));
    }
    if input.contains('\\') {
        return Err(refusal(
            "carries a backslash: a destination is one /-separated vault-root-relative path",
        ));
    }
    if input.chars().any(char::is_control) {
        return Err(refusal(
            "carries a control character: a destination is one vault-root-relative path",
        ));
    }
    if Path::new(input).is_absolute() {
        return Err(refusal(
            "is absolute: a destination is one vault-root-relative path",
        ));
    }
    let relative = input.strip_prefix("./").unwrap_or(input);
    if relative.is_empty() {
        return Ok(CreateDestination::Directory(PathBuf::new()));
    }
    let (file_leg, body) = if let Some(file) = relative.strip_suffix(".md") {
        if file.is_empty() {
            return Err(refusal(
                "names no file: a .md destination names the file, not the suffix",
            ));
        }
        (true, relative)
    } else if let Some(directory) = relative.strip_suffix('/') {
        (false, directory.trim_end_matches('/'))
    } else {
        return Err(refusal(
            "names neither a file nor a directory: a destination ends in .md (a file) or / (a \
             directory)",
        ));
    };
    let normalised = normalise_destination_components(body).map_err(|reason| refusal(&reason))?;
    if file_leg {
        Ok(CreateDestination::File(normalised))
    } else {
        Ok(CreateDestination::Directory(normalised))
    }
}

/// One destination path with its `.` components dropped and every
/// unacceptable component refused. Empty components (a doubled separator)
/// are dropped as `.` is: they name no path segment.
fn normalise_destination_components(relative: &str) -> Result<PathBuf, String> {
    let mut normalised = PathBuf::new();
    for component in relative.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                return Err(
                    "names a .. component: a destination is one vault-root-relative path"
                        .to_string(),
                );
            }
            name if name.ends_with('.') => {
                return Err(format!(
                    "has a component ending in . ({name}): some filesystems strip a trailing \
                     dot, so it names no stable path"
                ));
            }
            name if name.ends_with(' ') => {
                return Err(format!(
                    "has a component ending in a space ({name}): some filesystems strip a \
                     trailing space, so it names no stable path"
                ));
            }
            name => normalised.push(name),
        }
    }
    Ok(normalised)
}

/// Whether a destination starts with a Windows drive prefix (`C:`), which
/// names no vault-root-relative path on any platform.
const fn has_drive_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Create a typed doc from a template (or `body_override`) and write it.
///
/// See [`create_doc_with`] for the full contract; this is the no-category
/// wrapper.
///
/// # Errors
///
/// Same as [`create_doc_with`].
pub fn create_doc(
    vault: &Vault,
    doc_type: &str,
    title: &str,
    body_override: Option<&str>,
) -> Result<Doc, DocError> {
    create_doc_with(vault, doc_type, title, body_override, None)
}

/// Create a typed doc from a template (or `body_override`) and write it.
///
/// See [`create_doc_with_fields`] for the full contract; this is the
/// no-fields wrapper.
///
/// # Errors
///
/// Same as [`create_doc_with_fields`].
pub fn create_doc_with(
    vault: &Vault,
    doc_type: &str,
    title: &str,
    body_override: Option<&str>,
    category: Option<&str>,
) -> Result<Doc, DocError> {
    create_doc_with_fields(vault, doc_type, title, body_override, category, &[])
}

/// Create a typed doc from a template (or `body_override`) with `--field`
/// values and write it.
///
/// See [`create_doc_with_destination`] for the full contract; this is the
/// no-destination wrapper.
///
/// # Errors
///
/// Same as [`create_doc_with_destination`].
pub fn create_doc_with_fields(
    vault: &Vault,
    doc_type: &str,
    title: &str,
    body_override: Option<&str>,
    category: Option<&str>,
    fields: &[(String, serde_yaml::Value)],
) -> Result<Doc, DocError> {
    create_doc_with_destination(
        vault,
        doc_type,
        title,
        body_override,
        category,
        fields,
        None,
        &[],
    )
    .map(|created| created.doc)
}

/// Create a typed doc from a template (or `body_override`) with `--field`
/// values, optionally at a named destination, and write it.
///
/// The doc type must be declared in the effective schema (a built-in
/// type, or a NEW type registered via `doc_types:` in nask.yaml);
/// `title` is mandatory. Mandatory fields the user did
/// not provide are filled from the `--field` values, then from the
/// template's frontmatter block
/// (rendered with the base context and parsed as YAML — never leaked
/// into the body), then from built-in defaults (`status` starts at
/// `draft`), then, when no value exists anywhere, produce an error
/// listing every missing field. `--field` values WIN over template
/// frontmatter defaults (user intent beats the template), and the merged
/// context feeds the template body render (`{{ }}` sees the fields).
///
/// Template policy: a custom-registered type's template at
/// `.nask/templates/docs/<type>/<type>.md` is MANDATORY for
/// template-driven create — a missing template is a loud,
/// actionable error (the `--body-file` escape hatch creates without a
/// template, but mandatory fields still must be satisfied via
/// `--field`).
///
/// `--field` semantics (house style, Heroku RFC 000282 — repeatable
/// `key=value`):
///
/// - A reserved key (`AUTO_FIELDS` + `type` + `title`) is rejected
///   loudly — the tool-managed names are never settable via `--field`.
/// - A declared `field_type` is enforced on the value at write time
///   (the same check as the FRONTMATTER lint rule), and so is a
///   declared closed value set (`enum_values`): a value outside the set
///   is rejected — a non-string value included, since only a member
///   string satisfies the set.
/// - Undeclared keys pass through unconstrained (the manifest model says
///   undeclared = custom, matching `doc frontmatter set`).
///
/// ADR docs follow the `docs/adr/ADR-NNNN-<slug>.md` convention: the
/// number is the max existing ADR number + 1 (first is 0001), the slug
/// derives from the title, and the doc frontmatter carries
/// `adr: "ADR-NNNN"`. A second ADR with the same title errors with
/// [`DocError::Exists`]. A destination that names the file keeps the
/// caller's spelling; the number comes from the file name when it
/// carries one, else from the sequence.
///
/// Research-note docs follow the category convention: they land at
/// `<type dir>/<category>/<slug>.md` (`docs/research/<category>/` under
/// the built-in placement) with the frontmatter `category:` set to the
/// subdir. `category` (the explicit value, or the destination subdir
/// under `docs/research/`, or `projects` when neither exists) is the
/// `--category` flag's fallback. Other doc types ignore `category` and
/// land under their type's placement directory, or at the docs root when
/// the type carries none.
///
/// **The destination decides the storage route.** A `.md` destination
/// names the file and a `/` destination names the directory (the file
/// name derives from the title); anything else is a loud error. Inside
/// the docs tree the create is the frontmatter route: a nask-authored
/// file with frontmatter and no register entry. Outside both content
/// roots it is the register route: the file is written with no
/// frontmatter, the body rendered from the type's template, and then the
/// `managed_paths:` entry is added — file first, entry second, so a
/// failure between them leaves an unmanaged file (the harmless state,
/// recoverable with the idempotent import) and never a stale entry. A
/// destination inside the issues tree or nask's storage set is refused.
/// A created entry that shares its stem with another document reports
/// the candidates and the spellings that name each one; the create
/// succeeds.
///
/// # Errors
///
/// - [`DocError::Schema`] when the type is unknown, `title` is empty, a
///   `--field` key is reserved or its value mismatches a declared
///   `field_type` or closed value set, or mandatory fields are missing
///   with no field value, no template frontmatter value, and no default.
/// - [`DocError::Template`] when no template exists for the type (for a
///   custom-registered type the error names the template to create and
///   the `--body-file` escape hatch), the render fails, or the template
///   frontmatter is malformed.
/// - [`DocError::Exists`] when the named destination, or the slugged
///   target path, already exists.
/// - [`DocError::EntryPath`] for a destination the grammar refuses and
///   for one that fails the entry boundary (a symlink, a directory, a
///   `..`, the issues tree, nask's storage, a gitignored path, or a key
///   differing only by ASCII case from a registered one).
/// - [`DocError::RegisterIncomplete`] when the file was written and the
///   register patch failed.
/// - [`DocError::IdGeneration`] when no collision-free id could be
///   derived.
/// - [`DocError::Io`] / [`DocError::Parse`] on filesystem or parse
///   failures — [`DocError::Parse`] also carries the pre-write refusal
///   of a canonical render the parser refuses: a refused create writes
///   nothing.
#[expect(
    clippy::too_many_arguments,
    reason = "the create request's fields are the arguments; bundling them in a struct would churn every call site for no invariant gain"
)]
#[expect(
    clippy::too_many_lines,
    reason = "create pipeline (template render, field merge, id derivation, write) reads as one narrative; splitting would scatter the invariants"
)]
pub fn create_doc_with_destination(
    vault: &Vault,
    doc_type: &str,
    title: &str,
    body_override: Option<&str>,
    category: Option<&str>,
    fields: &[(String, serde_yaml::Value)],
    destination: Option<&str>,
    annotations: &[crate::tool_filter::ToolAnnotation],
) -> Result<CreatedDoc, DocError> {
    if title.is_empty() {
        return Err(DocError::Schema(SchemaError::MissingMandatory(
            "title".to_string(),
        )));
    }
    let schema = load_schema(vault)?;
    let schema_type = schema.doc_types.get(doc_type).ok_or_else(|| {
        let mut valid: Vec<String> = schema.doc_types.keys().cloned().collect();
        valid.sort();
        SchemaError::UnknownDocType {
            requested: doc_type.to_string(),
            valid,
        }
    })?;

    // `--field` validation (D): reserved keys rejected loudly, declared
    // field_types and closed value sets enforced at write time,
    // undeclared keys pass through. The values are already-parsed YAML
    // scalars; the CLI/MCP layer owns the `key=value` → `Value` parsing.
    let mut user_fields: Mapping = Mapping::new();
    for (name, value) in fields {
        if is_reserved_key(&Value::String(name.clone())) {
            return Err(DocError::Schema(SchemaError::Config(format!(
                "field {name:?} is reserved (tool-managed) — cannot be set via --field"
            ))));
        }
        if let Some(expected) = schema_type
            .fields
            .get(name)
            .and_then(|spec| spec.field_type)
            && !crate::conformance::value_matches_type(value, expected)
        {
            return Err(DocError::Schema(SchemaError::Config(format!(
                "field {name:?} must be a {expected}, got {}",
                crate::conformance::scalar_kind(value)
            ))));
        }
        if let Some(allowed) = schema_type
            .fields
            .get(name)
            .and_then(|spec| spec.enum_values.as_deref())
            && !crate::conformance::value_matches_enum(value, allowed)
        {
            let found = match value.as_str() {
                Some(text) => text.to_string(),
                None => crate::conformance::scalar_kind(value).to_string(),
            };
            return Err(DocError::Schema(SchemaError::Config(format!(
                "field {name:?} must be one of: {} (found {found})",
                allowed.join(", ")
            ))));
        }
        user_fields.insert(Value::String(name.clone()), value.clone());
    }

    // The destination grammar and resolution run before any id is minted:
    // a register entry has no id at all, and the route its resolved
    // location selects decides which pipeline runs.
    let destination = destination.map(parse_create_destination).transpose()?;
    let resolved = destination
        .as_ref()
        .map(|destination| resolve_create_destination(vault, destination))
        .transpose()?;
    if let Some(resolved) = &resolved
        && resolved.route == ImportRoute::Register
    {
        return create_register_entry(
            vault,
            &RegisterCreate {
                doc_type,
                title,
                body_override,
                category,
                fields,
                schema_type,
                annotations,
            },
            resolved,
        );
    }

    let now = issue::now_rfc3339();
    let id = crate::ids::generate_unique_id(
        vault,
        &format!("{doc_type}:{title}:{now}:{}", crate::ids::fresh_salt()),
    )?;
    let mut base_ctx = template::ctx_for(title, &id, &now);
    // Research-note docs follow the category convention: the category names
    // the `docs/research/<category>/` subdirectory. A destination must
    // therefore sit under one, and an explicit category must agree with it —
    // the field never names a directory the file is not in. With no
    // destination, the explicit value (or `projects`) picks the directory.
    // The category runs the same loud validation as `doc category set` — an
    // unsafe name never reaches the filesystem.
    let research_category = if doc_type == "research-note" {
        let explicit_field = user_fields
            .get(string("category"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let explicit = category.map(str::to_string).or(explicit_field);
        let from_destination = resolved
            .as_ref()
            .and_then(|resolved| research_category_segment(vault, &resolved.directory));
        let refusal_path = resolved
            .as_ref()
            .map_or_else(|| vault.root.clone(), |resolved| resolved.absolute.clone());
        let category = match (explicit.as_deref(), from_destination.as_deref()) {
            (Some(explicit), Some(segment)) if explicit != segment => {
                return Err(create_refusal(
                    vault,
                    &refusal_path,
                    format!(
                        "names the category {segment} but the category argument names \
                         {explicit}: a research-note's category is its docs/research/ \
                         subdirectory"
                    ),
                ));
            }
            (Some(explicit), _) => explicit.to_string(),
            (None, Some(segment)) => segment.to_string(),
            (None, None) if resolved.is_some() => {
                return Err(create_refusal(
                    vault,
                    &refusal_path,
                    "is not under a category directory: a research-note lives under \
                     docs/research/<category>/ — name a destination there, or omit the \
                     destination to use the category's directory",
                ));
            }
            (None, None) => "projects".to_string(),
        };
        validate_category(&category)?;
        Some(category)
    } else {
        None
    };
    if let Some(category) = &research_category {
        base_ctx.insert(string("category"), string(category));
    }
    // The whole allocation below is a scan-then-write (the optional ADR
    // number scan, the target-path checks, the id fallback), and the two
    // steps must be ONE critical section: the path-keyed `.nask/locks/`
    // flock on the directory the doc lands in is held for the rest of the
    // create, so a second create into that directory — another thread,
    // another one-operation CLI process, the MCP server — either observes
    // this file or waits for it. A same-title loser still fails loudly
    // with `Exists`, and its read-back can no longer describe the
    // survivor. The ADR number allocation is the exception to the lock's
    // scope: it scans the whole docs tree while this key covers only the
    // destination directory, so a concurrent writer landing in another
    // directory can allocate the same number.
    let target_dir = if let Some(resolved) = &resolved {
        resolved.directory.clone()
    } else {
        // A declared placement directory (or the built-in family) is the
        // base; a research-note's category still names its create subpath
        // until the field is retired, and a type with no base keeps the
        // docs root. A declaration the config cannot honour refuses the
        // create before anything is written.
        let placement = crate::config::PlacementTable::load(vault);
        if let Some(reason) = placement.refusal(doc_type) {
            return Err(DocError::Config(reason));
        }
        let base = placement.dir(doc_type).unwrap_or_else(|| vault.docs_dir());
        let base = match &research_category {
            Some(category) => base.join(category),
            None => base,
        };
        let relative = base.strip_prefix(vault.docs_dir()).map_err(|_| {
            DocError::Config(format!(
                "the declared placement {} does not resolve under the docs root {}",
                crate::graph::vault_relative_path(vault, &base),
                crate::graph::vault_relative_path(vault, &vault.docs_dir())
            ))
        })?;
        // The derived base runs the same containment guard as an explicit
        // destination, with the resolved docs root as its containment
        // root: a placement directory must be reached without a redirect,
        // and the resolved form is what the lock, the write and the key
        // use.
        let docs_root = docs_route_root(vault)?;
        guard_contained_directory(vault, &docs_root, relative, &base, "docs root")?
    };
    let _dir_lock = crate::edit_batch::lock_target_path(vault, &target_dir)?;
    // ADRs are documents with a sequential number: derive the next
    // number from the existing `docs/adr/ADR-NNNN-*` files and reject
    // duplicate titles. The number is exposed to the template as `adr` so
    // the bundled template's `adr: "{{ adr }}"` frontmatter renders the
    // real value. A destination that names the file keeps the caller's
    // spelling: the number comes from the file name when it carries one,
    // else from the sequence.
    let adr_number = if doc_type == "adr" {
        // One number space, wherever the file lands: the ledger covers the
        // whole docs tree, so a named destination outside the ADR directory
        // still advances the sequence the next derived create reads. The
        // held directory key covers the destination directory only, so a
        // concurrent writer landing in another directory can allocate the
        // same number. The placement itself is a conformance question,
        // never a create gate.
        let (next, collision) = adr_sequence(vault, title)?;
        if let Some(existing) = collision {
            return Err(DocError::Exists(crate::graph::vault_relative_path(
                vault, &existing,
            )));
        }
        // A named file fixes the number: the one it spells, or the create
        // refuses rather than recording a number the name does not carry.
        // A named directory keeps the derived name and number.
        let number = match destination
            .as_ref()
            .and_then(CreateDestination::fixed_file_name)
        {
            Some(name) => {
                let number = adr_number_from_file_name(name).ok_or_else(|| {
                    create_refusal(
                        vault,
                        &resolved.as_ref().map_or_else(
                            || vault.root.clone(),
                            |resolved| resolved.absolute.clone(),
                        ),
                        "carries no ADR number in its file name: name it \
                         ADR-NNNN-<slug>.md, or name a directory destination and the number is \
                         derived",
                    )
                })?;
                if let Some(existing) = adr_number_collision(vault, &number)? {
                    return Err(DocError::Exists(crate::graph::vault_relative_path(
                        vault, &existing,
                    )));
                }
                number
            }
            None => format!("ADR-{next:04}"),
        };
        base_ctx.insert(string("adr"), string(&number));
        Some(number)
    } else {
        None
    };

    // One render seam for both storage routes: the template's rendered
    // frontmatter, the mandatory-field values it and `--field` left to the
    // defaults, and the body rendered with the same context. The register
    // route persists only the body; this route persists all three.
    let RenderedCreate {
        template_frontmatter: template_fm,
        defaults,
        mut body,
    } = render_create_content(
        vault,
        doc_type,
        body_override,
        &base_ctx,
        schema_type,
        &user_fields,
        research_category.as_deref(),
    )?;

    // Auto-managed `## History` (fixed at END, mirroring the issue
    // History convention `- <ts> <description>`): appended when the
    // doc type's `doc_sections:` config enables it (the doc_sections
    // config — the template-detection skip heuristic is gone; a type
    // with its own revision history declares `history: false` in
    // nask.yaml).
    let doc_sections = vault
        .doc_sections_config()
        .map_err(|error| DocError::Config(error.to_string()))?;
    if doc_sections.enabled(doc_type, crate::doc_sections::Section::History) {
        body = append_history_entry(&body, &format!("{now} created"));
    }
    // Doc-format toggles (opt-in): renumber headings, then insert the
    // auto TOC — same order and semantics as the write path.
    if doc_sections.numbering_enabled(doc_type) {
        body = crate::heading::renumber_headings(&body);
    }
    if doc_sections.enabled(doc_type, crate::doc_sections::Section::Toc)
        && let Some(with_toc) = crate::heading::insert_toc(&body)
    {
        body = with_toc;
    }
    body = crate::fold::fold_managed_tail(&body);

    let mut frontmatter = Mapping::new();
    frontmatter.insert(string("id"), string(&id));
    frontmatter.insert(string("type"), string(doc_type));
    frontmatter.insert(string("title"), string(title));
    frontmatter.insert(string("created"), string(&now));
    frontmatter.insert(string("updated"), string(&now));
    for (key, value) in template_fm
        .iter()
        .chain(defaults.iter())
        .chain(user_fields.iter())
    {
        if is_reserved_key(key) {
            continue;
        }
        frontmatter.insert(key.clone(), value.clone());
    }
    if let Some(number) = &adr_number {
        // The derived ADR number wins over any template placeholder, and
        // is present even with a body override or a user template.
        frontmatter.insert(string("adr"), string(number));
    }
    if let Some(category) = &research_category {
        // The derived category wins over the template placeholder.
        frontmatter.insert(string("category"), string(category));
    }
    let text = render_doc_text(&frontmatter, &body);

    let slug = slugify(title);
    let file_stem = if slug.is_empty() {
        id.as_str()
    } else {
        slug.as_str()
    };
    let fixed_name = destination
        .as_ref()
        .and_then(CreateDestination::fixed_file_name);
    let mut path = match fixed_name {
        // A `.md` destination names the file: the caller's spelling is
        // kept, with no number prefix and no id fallback.
        Some(name) => target_dir.join(name),
        None => match &adr_number {
            Some(number) => target_dir.join(format!("{number}-{file_stem}.md")),
            None => target_dir.join(format!("{file_stem}.md")),
        },
    };
    // A named destination's file key is held from its first check to the
    // write, on the resolved path, so two spellings of one destination
    // serialise on one key. A derived name's key is taken once its name
    // is final.
    let _destination_lock = match (&resolved, fixed_name) {
        (Some(_), Some(_)) => Some(crate::edit_batch::lock_target_path(vault, &path)?),
        _ => None,
    };
    // A named file's existing leaf is the destination's state, never a
    // reason to pick another name; a derived name refuses a symlink at
    // the same place (the write would replace the link) and keeps the
    // slug-collision fallback below.
    match fs::symlink_metadata(&path) {
        Ok(metadata) if fixed_name.is_some() || metadata.file_type().is_symlink() => {
            refuse_occupied_create_path(vault, &path, &metadata)?;
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(create_path_context(vault, &path, doc_type, &error));
        }
        _ => {}
    }
    if path.exists() {
        // A slug collision with a DIFFERENT title must not be reported as a
        // duplicate (e.g. "hello world" vs "hello 中文 world"): fall back to
        // the id-based name, which is unique per title + timestamp.
        let same_title = match fs::read_to_string(&path)
            .ok()
            .and_then(|text| Document::parse(&text).ok())
        {
            Some(doc) => doc
                .frontmatter
                .as_ref()
                .and_then(|fm| fm.get(Value::String("title".to_string())))
                .and_then(Value::as_str)
                .is_some_and(|existing| existing == title),
            None => false,
        };
        if same_title {
            return Err(DocError::Exists(crate::graph::vault_relative_path(
                vault, &path,
            )));
        }
        path = match &adr_number {
            Some(number) => target_dir.join(format!("{number}-{id}.md")),
            None => target_dir.join(format!("{id}.md")),
        };
        if path.exists() {
            return Err(DocError::Exists(crate::graph::vault_relative_path(
                vault, &path,
            )));
        }
    }
    let _derived_destination_lock = match (&resolved, fixed_name) {
        (Some(_), None) => Some(crate::edit_batch::lock_target_path(vault, &path)?),
        _ => None,
    };
    // The render gate runs before the layout is scaffolded and before any
    // byte lands: a refused create leaves the vault untouched. The gate
    // is parseability PLUS the equality contract — on the create path the
    // constructed mapping is the source, so the render must re-parse to
    // it exactly; a parseable-but-lossy render (a nested non-scalar key)
    // is refused instead of stored restructured.
    parse::refuse_lossy_render(
        &crate::graph::vault_relative_path(vault, &path),
        &frontmatter,
        Document::parse(&text).map(|parsed| parsed.frontmatter.unwrap_or_default()),
    )?;
    // The key is derived from the guard-resolved path BEFORE the write:
    // a path the vault cannot name as a key refuses while the vault is
    // still untouched, never leaving a created file behind.
    let key = vault_key_from_absolute(vault, &path).ok_or_else(|| {
        create_refusal(
            vault,
            &path,
            format!(
                "does not resolve inside the vault root {}",
                vault.root.display()
            ),
        )
    })?;
    fs::create_dir_all(&target_dir)
        .map_err(|cause| create_path_context(vault, &path, doc_type, &cause))?;
    // The create path writes through the shared atomic writer, so a
    // crash mid-write cannot truncate the new doc.
    crate::edit_batch::write_atomic(&path, &text)?;

    // The post-write read-back is the round-trip assertion: the bytes on
    // disk parse back to the doc just rendered.
    let doc = Document::parse(&fs::read_to_string(&path)?)?;
    // The ambiguity report belongs to the candidate set, not to one route:
    // a docs-tree create can share a stem exactly as a register entry can.
    let (collision, collision_error) = create_collision_report(vault, &key);
    Ok(CreatedDoc {
        doc: Doc { path, doc },
        route: ImportRoute::Frontmatter,
        key,
        declared_type: None,
        collision,
        collision_error,
    })
}

/// A create-destination refusal: the message names the destination and the
/// clause, because a create's error is printed without an input wrapper.
fn create_refusal(vault: &Vault, path: &Path, reason: impl Into<String>) -> DocError {
    let display = crate::graph::vault_relative_path(vault, path);
    DocError::EntryPath {
        path: display.clone(),
        reason: format!("destination {display} {}", reason.into()),
    }
}

/// A create path the filesystem refused to inspect or create: the refusal
/// names the document type and the path, never a bare I/O error.
fn create_path_context(
    vault: &Vault,
    path: &Path,
    doc_type: &str,
    cause: &std::io::Error,
) -> DocError {
    let display = crate::graph::vault_relative_path(vault, path);
    DocError::EntryPath {
        path: display.clone(),
        reason: format!(
            "could not create the {doc_type} document at {display}: {cause} — a \
             component of the path is not a directory or is not writable"
        ),
    }
}

/// The comparison form of a path that need not exist: the deepest
/// existing ancestor canonicalised, the remaining components appended
/// literally.
fn resolved_form(path: &Path) -> PathBuf {
    resolve_existing_prefix(path).unwrap_or_else(|| crate::vault::comparison_form(path))
}

/// The one destination form route selection, the checks, the locks and the
/// write share: the caller's path with `.` components dropped, every
/// existing ancestor canonicalised, and the route the resolved location
/// selects.
///
/// Nothing downstream re-derives a spelling: a case-normalised, aliased or
/// symlinked spelling that resolves elsewhere is refused at resolution, so
/// the route, the key, the lock keys and the written path are one value.
struct ResolvedDestination {
    /// The absolute path the value names: the file, or the directory.
    absolute: PathBuf,
    /// The absolute directory the created file lands in.
    directory: PathBuf,
    /// The route the resolved location selects.
    route: ImportRoute,
    /// Whether the value named the file (false for a directory value).
    named_file: bool,
}

impl ResolvedDestination {
    /// Whether the caller named the file rather than the directory.
    const fn named_file(&self) -> bool {
        self.named_file
    }

    /// The file a directory destination would create under `name`.
    fn file_path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }
}

/// Resolve one destination: walk its existing directory components, then
/// take the canonical form that route selection, the locks and the write
/// all use.
///
/// Every existing component must be a real directory — never a symlink —
/// and a component that does not exist must not be an ASCII-case variant of
/// an existing entry, because a case-insensitive filesystem would resolve
/// it there. The vault root is the canonical root; the leaf is literal.
fn resolve_create_destination(
    vault: &Vault,
    destination: &CreateDestination,
) -> Result<ResolvedDestination, DocError> {
    let relative_dir = match destination {
        CreateDestination::File(path) => path.parent().map_or_else(PathBuf::new, Path::to_path_buf),
        CreateDestination::Directory(path) => path.clone(),
    };
    let label = destination.absolute(vault);
    let resolved_dir =
        guard_contained_directory(vault, &vault.root, &relative_dir, &label, "vault root")?;
    let absolute = match destination {
        CreateDestination::File(path) => {
            let name = path.file_name().and_then(OsStr::to_str).ok_or_else(|| {
                create_refusal(
                    vault,
                    &label,
                    "names no file: a destination is one vault-root-relative path",
                )
            })?;
            // The leaf is held to the same rule as a directory component: a
            // name that differs only by ASCII case from an entry already in
            // its directory names no new path, because a case-insensitive
            // filesystem would resolve it there.
            if fs::symlink_metadata(resolved_dir.join(name)).is_err()
                && let Some(existing) = case_variant_entry(&resolved_dir, name)
            {
                return Err(create_refusal(
                    vault,
                    &label,
                    format!(
                        "differs only by ASCII case from the existing {existing}: a \
                         case-insensitive filesystem would resolve it there, so it names no new \
                         path"
                    ),
                ));
            }
            resolved_dir.join(name)
        }
        CreateDestination::Directory(_) => resolved_dir.clone(),
    };
    let route = create_destination_route(vault, &absolute, destination)?;
    Ok(ResolvedDestination {
        absolute,
        directory: resolved_dir,
        route,
        named_file: destination.fixed_file_name().is_some(),
    })
}

/// Why an existing entry redirects a path: a symbolic link, or on
/// Windows any reparse point (a junction, a mount point) — the walk must
/// see the entry, never its destination.
fn entry_redirect_kind(metadata: &fs::Metadata) -> Option<&'static str> {
    if metadata.file_type().is_symlink() {
        return Some("symlinked");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Some("reparse-point");
        }
    }
    None
}

/// The docs root a docs-route write resolves against: the resolved form of
/// `paths.docs`, refused when it lies outside the canonical vault root.
///
/// An external document store is not supported, so the refusal comes
/// before any write. A docs root that is a symlink *inside* the vault is
/// this route's containment root; the explicit `--path` route refuses the
/// same link, because its own root is the vault.
fn docs_route_root(vault: &Vault) -> Result<PathBuf, DocError> {
    let canonical_vault = fs::canonicalize(&vault.root)?;
    let docs = vault.docs_dir();
    let resolved = resolve_existing_prefix(&docs).ok_or_else(|| {
        DocError::Config(format!(
            "the docs root {} does not resolve under the vault root {}",
            crate::graph::vault_relative_path(vault, &docs),
            vault.root.display()
        ))
    })?;
    if !resolved.starts_with(&canonical_vault) {
        return Err(DocError::Config(format!(
            "the docs root {} resolves outside the vault root ({}): an external document \
             store is not supported",
            crate::graph::vault_relative_path(vault, &docs),
            resolved.display()
        )));
    }
    Ok(resolved)
}

/// The containment guard every route that derives a path below the vault
/// shares: walk the existing directory components of `relative_dir` under
/// `root`, refuse a redirecting entry ([`entry_redirect_kind`]) and a
/// ancestor that is not a directory, then return the resolved directory
/// the caller must write, lock and key with.
///
/// `root_name` names the containment root in the refusal ("vault root",
/// "docs root"); `label` is the path the refusal quotes. The canonical
/// prefix assertion is the backstop: whatever the walk saw, the resolved
/// form must stay under the root's canonical form. A component that does
/// not exist must not be an ASCII-case variant of an existing entry,
/// because a case-insensitive filesystem would resolve it there.
fn guard_contained_directory(
    vault: &Vault,
    root: &Path,
    relative_dir: &Path,
    label: &Path,
    root_name: &str,
) -> Result<PathBuf, DocError> {
    let mut current = root.to_path_buf();
    let mut literal = false;
    for component in relative_dir.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                current.pop();
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(create_refusal(
                    vault,
                    label,
                    format!("is absolute: a destination is relative to the {root_name}"),
                ));
            }
            Component::Normal(name) => {
                if literal {
                    current.push(name);
                    continue;
                }
                let exact = current.join(name);
                let display = name.to_string_lossy();
                match fs::symlink_metadata(&exact) {
                    Ok(metadata) if entry_redirect_kind(&metadata).is_some() => {
                        let kind = entry_redirect_kind(&metadata).unwrap_or("linked");
                        return Err(create_refusal(
                            vault,
                            label,
                            format!(
                                "has a {kind} component below the {root_name} ({display}): every directory between the file and the root must be real",
                            ),
                        ));
                    }
                    Ok(metadata) if !metadata.file_type().is_dir() => {
                        return Err(create_refusal(
                            vault,
                            label,
                            format!("has an ancestor that is not a directory ({display})"),
                        ));
                    }
                    Ok(_) => current = exact,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        if let Some(existing) = case_variant_entry(&current, &display) {
                            return Err(create_refusal(
                                vault,
                                label,
                                format!(
                                    "differs only by ASCII case from the existing {existing}: a case-insensitive filesystem would resolve it there, so it names no new path",
                                ),
                            ));
                        }
                        current = exact;
                        literal = true;
                    }
                    Err(error) => return Err(DocError::Io(error)),
                }
            }
        }
    }
    let canonical_root = resolve_existing_prefix(root).ok_or_else(|| {
        create_refusal(
            vault,
            label,
            format!("has no resolvable {root_name} at {}", root.display()),
        )
    })?;
    let resolved = resolve_existing_prefix(&root.join(relative_dir)).ok_or_else(|| {
        create_refusal(
            vault,
            label,
            format!("does not resolve inside the {root_name} {}", root.display()),
        )
    })?;
    if !resolved.starts_with(&canonical_root) {
        return Err(create_refusal(
            vault,
            label,
            format!(
                "resolves outside the {root_name} {} ({})",
                root.display(),
                resolved.display()
            ),
        ));
    }
    Ok(resolved)
}

/// The entry in `directory` whose name differs from `component` only by
/// ASCII case, when one exists.
fn case_variant_entry(directory: &Path, component: &str) -> Option<String> {
    let entries = fs::read_dir(directory).ok()?;
    entries.flatten().find_map(|entry| {
        let name = entry.file_name();
        let name = name.to_str()?;
        (name != component && name.eq_ignore_ascii_case(component)).then(|| name.to_string())
    })
}

/// Refuse a hidden component inside the docs tree.
///
/// The content walk treats a dot-name as non-content — the one predicate
/// the listing, the index and the graph share — so a document created under
/// one would exist without being content, reachable only by typing its
/// exact path, and an ADR placed there would sit outside the number ledger.
/// The register route keeps its own rule: a hidden path outside the content
/// roots is named explicitly, never walked, and may be registered.
fn refuse_hidden_docs_component(
    vault: &Vault,
    destination: &CreateDestination,
) -> Result<(), DocError> {
    let hidden = destination
        .relative()
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .find(|name| crate::walk::is_hidden_entry(Path::new(name)));
    let Some(component) = hidden else {
        return Ok(());
    };
    Err(create_refusal(
        vault,
        &destination.absolute(vault),
        format!(
            "names a hidden component ({component}) in the docs tree: the docs tree's \
             content walk never lists a dot-name, so the document would be reachable only by \
             its exact path — name a visible path, or create the file outside the docs tree \
             and register it"
        ),
    ))
}

/// The route a resolved destination selects: the frontmatter route inside
/// the docs tree, the register route outside both content roots, and a
/// refusal for the issues tree, nask's storage set, or a path that
/// resolves outside the vault root.
///
/// The same route vocabulary import reports: where the destination sits
/// decides how the document is stored, and the caller never has to know
/// which storage applies before naming the operation. The input is the
/// resolved path, never the caller's spelling.
fn create_destination_route(
    vault: &Vault,
    absolute: &Path,
    destination: &CreateDestination,
) -> Result<ImportRoute, DocError> {
    let label = destination.absolute(vault);
    let canonical_root = fs::canonicalize(&vault.root)?;
    if !absolute.starts_with(&canonical_root) {
        return Err(create_refusal(
            vault,
            &label,
            format!(
                "resolves outside the vault root {} ({})",
                vault.root.display(),
                absolute.display()
            ),
        ));
    }
    if let Some(tree) = StorageTree::containing(vault, absolute) {
        let component = tree.component(vault, absolute);
        return Err(create_refusal(
            vault,
            &label,
            format!(
                "is inside nask's own storage ({component}): a storage path is never a document"
            ),
        ));
    }
    if absolute.starts_with(crate::vault::comparison_form(&vault.docs_dir())) {
        refuse_hidden_docs_component(vault, destination)?;
        return Ok(ImportRoute::Frontmatter);
    }
    if absolute.starts_with(crate::vault::comparison_form(&vault.issues_dir())) {
        return Err(create_refusal(
            vault,
            &label,
            "is inside the issues tree: an issue is an issue record, not a document created here"
                .to_string(),
        ));
    }
    Ok(ImportRoute::Register)
}

/// The vault-root-relative, `/`-separated key of an absolute path under
/// the canonical vault root.
fn vault_key_from_absolute(vault: &Vault, absolute: &Path) -> Option<String> {
    let canonical_root = fs::canonicalize(&vault.root).ok()?;
    let relative = absolute.strip_prefix(&canonical_root).ok()?;
    let components: Vec<&str> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    if components.is_empty() {
        None
    } else {
        Some(components.join("/"))
    }
}

/// The `docs/research/<category>/` segment a destination directory names,
/// when it lies under one — the category a research-note destination
/// fixes.
fn research_category_segment(vault: &Vault, directory: &Path) -> Option<String> {
    let research = resolved_form(&vault.docs_dir().join("research"));
    let directory = resolved_form(directory);
    let relative = directory.strip_prefix(&research).ok()?;
    match relative.components().next()? {
        Component::Normal(name) => name.to_str().map(str::to_string),
        _ => None,
    }
}

/// Refuse a create whose destination's last component already exists: a
/// symlink (a dangling one included — `exists` reports it absent, the link
/// itself does not), a directory, or a file, which is the create path's
/// own [`DocError::Exists`].
fn refuse_occupied_create_path(
    vault: &Vault,
    path: &Path,
    metadata: &fs::Metadata,
) -> Result<(), DocError> {
    if metadata.file_type().is_symlink() {
        return Err(create_refusal(
            vault,
            path,
            "is a symlink: a document is a regular file, never a link".to_string(),
        ));
    }
    if metadata.file_type().is_dir() {
        return Err(create_refusal(
            vault,
            path,
            "names a directory, not a document".to_string(),
        ));
    }
    if metadata.file_type().is_file() {
        return Err(DocError::Exists(crate::graph::vault_relative_path(
            vault, path,
        )));
    }
    Err(create_refusal(
        vault,
        path,
        "is not a regular file".to_string(),
    ))
}

/// One ADR the docs tree already carries: the numbers its file name and
/// its frontmatter claim, and the title it records.
pub(crate) struct AdrClaim {
    /// The file that carries the claim.
    pub(crate) path: PathBuf,
    /// Every number the file claims — the name's and the frontmatter's,
    /// which a hand-written mismatch can split.
    pub(crate) numbers: Vec<u32>,
    /// The number the file name carries, when it carries one.
    pub(crate) name_number: Option<u32>,
    /// The number the frontmatter `adr` field carries, when it carries a
    /// parseable one.
    pub(crate) field_number: Option<u32>,
    /// The title the frontmatter records, when it records one.
    pub(crate) title: Option<String>,
    /// The type the frontmatter declares, when it declares one.
    pub(crate) declared_type: Option<String>,
}

impl AdrClaim {
    /// Build one file's claim from its path and parsed frontmatter (the
    /// file-name marker and the `adr` field both claim; the marker is
    /// case-insensitive).
    pub(crate) fn from_frontmatter(path: PathBuf, frontmatter: Option<&Mapping>) -> Self {
        let name_number = path
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(adr_number_from_file_name)
            .and_then(|number| adr_number_value(&number));
        let field_number = frontmatter
            .and_then(|frontmatter| frontmatter.get(Value::String("adr".to_string())))
            .and_then(Value::as_str)
            .and_then(adr_number_value);
        let mut numbers: Vec<u32> = name_number.into_iter().collect();
        if let Some(number) = field_number
            && !numbers.contains(&number)
        {
            numbers.push(number);
        }
        numbers.sort_unstable();
        let title = frontmatter
            .and_then(|frontmatter| frontmatter.get(Value::String("title".to_string())))
            .and_then(Value::as_str)
            .map(str::to_string);
        let declared_type = frontmatter
            .and_then(|frontmatter| frontmatter.get(Value::String("type".to_string())))
            .and_then(Value::as_str)
            .map(str::to_string);
        Self {
            path,
            numbers,
            name_number,
            field_number,
            title,
            declared_type,
        }
    }

    /// Whether the claim belongs to an ADR rather than to another type's
    /// document.
    ///
    /// The number ledger covers every file that claims a number, but the
    /// duplicate-title rule is the ADR's own: a document of another type
    /// reserves no title, and its title never refuses an ADR. A file with
    /// no declared type that spells an ADR number in its name or
    /// frontmatter still counts, so an untyped legacy ADR keeps the rule.
    fn is_adr(&self) -> bool {
        match self.declared_type.as_deref() {
            Some(declared) => declared == "adr",
            None => !self.numbers.is_empty(),
        }
    }
}

/// Every ADR claim under the docs root, in path order.
///
/// The docs tree is the whole scope, not one directory: a named destination
/// may place an ADR anywhere the docs tree reaches, and a number claimed
/// anywhere must advance the sequence, or the next derived create reuses
/// it.
fn adr_claims(vault: &Vault) -> Result<Vec<AdrClaim>, DocError> {
    let mut claims: Vec<AdrClaim> = crate::walk::collect_markdown(vault, &vault.docs_dir())
        .map_err(|error| DocError::Io(error.into_io()))?
        .into_iter()
        .map(|path| {
            let frontmatter = fs::read_to_string(&path)
                .ok()
                .and_then(|text| Document::parse(&text).ok())
                .and_then(|document| document.frontmatter);
            AdrClaim::from_frontmatter(path, frontmatter.as_ref())
        })
        .collect();
    claims.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(claims)
}

/// The next free ADR number and the ADR that already carries `title`, when
/// one does.
fn adr_sequence(vault: &Vault, title: &str) -> Result<(u32, Option<PathBuf>), DocError> {
    let claims = adr_claims(vault)?;
    let highest = claims
        .iter()
        .flat_map(|claim| claim.numbers.iter().copied())
        .max()
        .unwrap_or(0);
    let collision = claims
        .into_iter()
        .find(|claim| claim.is_adr() && claim.title.as_deref() == Some(title))
        .map(|claim| claim.path);
    Ok((highest.saturating_add(1), collision))
}

/// The ADR that already claims `number`, by file name or frontmatter.
fn adr_number_collision(vault: &Vault, number: &str) -> Result<Option<PathBuf>, DocError> {
    let Some(value) = adr_number_value(number) else {
        return Ok(None);
    };
    Ok(adr_claims(vault)?
        .into_iter()
        .find(|claim| claim.numbers.contains(&value))
        .map(|claim| claim.path))
}

/// The numeric value an `ADR-NNNN` number spells; the marker's case is not
/// semantic, so `adr-0003` and `ADR-0003` are one number.
fn adr_number_value(number: &str) -> Option<u32> {
    let (marker, digits) = number.split_at_checked(4)?;
    if !marker.eq_ignore_ascii_case("adr-") {
        return None;
    }
    digits.parse::<u32>().ok()
}

/// The ADR number a file name spells: `ADR-NNNN` — the marker read
/// case-insensitively — with an optional `-<slug>` suffix and the `.md`
/// extension. A name that spells none is `None`.
fn adr_number_from_file_name(name: &str) -> Option<String> {
    let stem = name.strip_suffix(".md")?;
    let (marker, rest) = stem.split_at_checked(4)?;
    if !marker.eq_ignore_ascii_case("adr-") {
        return None;
    }
    let (digits, tail) = rest.split_at_checked(4)?;
    if digits.bytes().all(|byte| byte.is_ascii_digit())
        && (tail.is_empty() || tail.starts_with('-'))
    {
        Some(format!("ADR-{digits}"))
    } else {
        None
    }
}

/// The template-derived pieces of one create.
struct RenderedCreate {
    /// The template's rendered frontmatter with placeholder values dropped
    /// — what a frontmatter-route create persists when `--field` and the
    /// mandatory chain add nothing.
    template_frontmatter: Mapping,
    /// Values the mandatory-field chain supplied for fields the user and
    /// the template left empty.
    defaults: Mapping,
    /// The rendered body, before the managed tail.
    body: String,
}

/// Render one create's frontmatter defaults and body from the type's
/// template with the create context — the ONE render seam both storage
/// routes use.
///
/// The template's own frontmatter block is rendered with `base_ctx`,
/// parsed as YAML, and its values feed the mandatory-field chain and the
/// body context exactly as an in-tree create renders them; placeholder
/// values are dropped from the persisted set and kept for the body
/// scaffold. A body override replaces the body and skips template
/// resolution. The caller decides what to persist: the frontmatter route
/// persists the frontmatter, the defaults and the body; the register route
/// persists the body alone.
///
/// # Errors
///
/// [`DocError::Schema`] when a mandatory field has no value anywhere,
/// [`DocError::Template`] when the template cannot be resolved, rendered
/// or parsed, and [`DocError::Config`] on a doc-sections read failure.
fn render_create_content(
    vault: &Vault,
    doc_type: &str,
    body_override: Option<&str>,
    base_ctx: &Mapping,
    schema_type: &crate::schema::DocType,
    user_fields: &Mapping,
    research_category: Option<&str>,
) -> Result<RenderedCreate, DocError> {
    // Resolve the template: its frontmatter block (rendered with the base
    // context, then parsed as YAML) supplies default values for mandatory
    // fields. A missing template is deferred so that a missing-mandatory
    // error wins when no template could have supplied values anyway. For a
    // custom-registered doc type the template is MANDATORY: a NotFound
    // becomes a loud, actionable error naming the template to create (or
    // the `--body-file` escape hatch); built-in types keep the plain
    // template-not-found message.
    let mut template_fm: Mapping = Mapping::new();
    let mut template_body = String::new();
    let mut template_error: Option<TemplateError> = None;
    if body_override.is_none() {
        match template::resolve_template(vault, doc_type) {
            Ok(source) => {
                let (fm_source, body_source) = match template::split_frontmatter(&source)? {
                    Some((fm, body)) => (fm.to_string(), body.to_string()),
                    None => (String::new(), source),
                };
                if !fm_source.trim().is_empty() {
                    let rendered = template::render(&fm_source, base_ctx)?;
                    template_fm = if rendered.trim().is_empty() {
                        Mapping::new()
                    } else {
                        serde_yaml::from_str(&rendered)
                            .map_err(TemplateError::InvalidFrontmatter)?
                    };
                }
                template_body = body_source;
            }
            Err(TemplateError::NotFound { name, .. })
                if !crate::schema::builtin_schema()
                    .doc_types
                    .contains_key(doc_type) =>
            {
                template_error = Some(TemplateError::MissingTemplateForCustomType { name });
            }
            Err(error) => template_error = Some(error),
        }
    }
    // Template placeholders are never persisted in the doc's frontmatter. A
    // value the context substituted is real; anything still
    // placeholder-shaped (angle-bracket tokens, pipe-separated choice lists)
    // is dropped here — before the mandatory-field chain, so a mandatory
    // field whose only default is a placeholder errors loudly instead of
    // writing a non-conformant doc. User `--field` values are merged later
    // and always persist (intent-respecting). The PRE-strip values stay in
    // the body context: body placeholders are the user-fillable scaffold.
    let template_fm_for_body = template_fm.clone();
    strip_frontmatter_placeholders(&mut template_fm);

    // Mandatory fields the user did not provide: `--field` values win (user
    // intent beats the template), then template frontmatter, then built-in
    // defaults, then a loud error listing everything that is still missing.
    let mut defaults: Mapping = Mapping::new();
    let mut missing: Vec<String> = Vec::new();
    for (name, spec) in &schema_type.fields {
        if spec.kind != FieldKind::Mandatory
            || AUTO_FIELDS.contains(&name.as_str())
            || name == "title"
        {
            continue;
        }
        let key = Value::String(name.clone());
        if let Some(value) = user_fields.get(&key) {
            defaults.insert(key, value.clone());
        } else if let Some(value) = template_fm.get(&key) {
            defaults.insert(key, value.clone());
        } else if name == "category"
            && let Some(category) = research_category
        {
            // The derived category (param or explicit field, defaulted to
            // `projects`) is a real value — on the body-override route the
            // template cannot supply it.
            defaults.insert(key, string(category));
        } else if let Some(value) = default_field_value(name) {
            defaults.insert(key, Value::String(value.to_string()));
        } else {
            missing.push(name.clone());
        }
    }
    if !missing.is_empty() {
        return Err(DocError::Schema(SchemaError::MissingMandatory(
            missing.join(", "),
        )));
    }
    if let Some(error) = template_error {
        return Err(DocError::Template(error));
    }

    // Render the body with the full context: auto fields plus any template
    // frontmatter values and `--field` values, so bodies can reference them
    // too. The single leading newline the template's fence contributes is
    // the serializer's, never the body's.
    let body = if let Some(text) = body_override {
        normalize_body(text.strip_prefix('\n').unwrap_or(text))
    } else {
        let mut body_ctx = base_ctx.clone();
        for (key, value) in template_fm_for_body
            .iter()
            .chain(defaults.iter())
            .chain(user_fields.iter())
        {
            body_ctx.insert(key.clone(), value.clone());
        }
        let rendered = template::render(&template_body, &body_ctx)?;
        normalize_body(rendered.strip_prefix('\n').unwrap_or(&rendered))
    };
    Ok(RenderedCreate {
        template_frontmatter: template_fm,
        defaults,
        body,
    })
}

/// Refuse a register-route create whose effective manifest declares a
/// mandatory field a frontmatter-free file cannot carry.
///
/// The derived field set a registered file can satisfy is exactly
/// `{type, title}`: the type from the register, the title from the first
/// body heading and then the file stem. Any other mandatory field has no
/// storage in such a file, so the create refuses before any byte lands,
/// naming the field and both remedies.
fn refuse_unrepresentable_fields(
    vault: &Vault,
    path: &Path,
    doc_type: &str,
    schema_type: &crate::schema::DocType,
) -> Result<(), DocError> {
    let mut fields: Vec<String> = schema_type
        .fields
        .iter()
        .filter(|(name, spec)| {
            spec.kind == FieldKind::Mandatory && name.as_str() != "title" && name.as_str() != "type"
        })
        .map(|(name, _)| name.clone())
        .collect();
    fields.sort();
    if fields.is_empty() {
        return Ok(());
    }
    Err(create_refusal(
        vault,
        path,
        format!(
            "cannot carry the effective {doc_type} manifest's mandatory field(s) {}: a \
             registered file carries no frontmatter, so the derived field set is only type and \
             title — create the document in the docs tree, or choose a type without that field",
            fields.join(", ")
        ),
    ))
}

/// The caller's create inputs, as the register route consumes them: the
/// same values the in-tree path reads, gathered so the route signature
/// names what it needs instead of listing nine positional arguments.
struct RegisterCreate<'a> {
    /// The doc type name the caller asked for.
    doc_type: &'a str,
    /// The document title.
    title: &'a str,
    /// A caller-supplied body, rendered instead of the type's template.
    body_override: Option<&'a str>,
    /// A research-note category, refused on this route.
    category: Option<&'a str>,
    /// Caller-supplied frontmatter fields, refused on this route.
    fields: &'a [(String, serde_yaml::Value)],
    /// The effective type manifest.
    schema_type: &'a crate::schema::DocType,
    /// Tool annotations for the section toggles.
    annotations: &'a [crate::tool_filter::ToolAnnotation],
}

/// Create one document on the register route: the file first, the
/// `managed_paths:` entry second.
///
/// The file is nask-authored, so the body is rendered from the type's
/// template with the same context an in-tree create uses — minus the
/// frontmatter block, which a repository front door does not carry. No id
/// is minted: the register key is the document's identity. The order is
/// the failure contract: a crash between the two writes leaves an
/// unmanaged file, the pre-existing state of the world, and never a
/// register entry naming a file that does not exist.
#[expect(
    clippy::too_many_lines,
    reason = "the register-route create reads as one ordered narrative (validate, render, write, register, report); splitting would scatter the ordering invariants"
)]
fn create_register_entry(
    vault: &Vault,
    request: &RegisterCreate<'_>,
    resolved: &ResolvedDestination,
) -> Result<CreatedDoc, DocError> {
    let RegisterCreate {
        doc_type,
        title,
        body_override,
        category,
        fields,
        schema_type,
        annotations,
    } = *request;
    if !fields.is_empty() {
        return Err(create_refusal(
            vault,
            &resolved.absolute,
            "carries no frontmatter, so it has nowhere to store a field — drop the fields, or \
             create the document in the docs tree",
        ));
    }
    if category.is_some() {
        return Err(create_refusal(
            vault,
            &resolved.absolute,
            "carries no frontmatter, so it has nowhere to store a category — drop the category, \
             or create the document in the docs tree",
        ));
    }
    let path = if resolved.named_file() {
        // A named file: the destination is the file the caller named.
        resolved.absolute.clone()
    } else {
        let slug = slugify(title);
        if slug.is_empty() {
            return Err(create_refusal(
                vault,
                &resolved.absolute,
                "derives no file name from the title — name the file with a destination ending \
                 in .md, or choose a title with ASCII letters or digits",
            ));
        }
        resolved.file_path(&format!("{slug}.md"))
    };
    let key = vault_key_from_absolute(vault, &path).ok_or_else(|| {
        create_refusal(
            vault,
            &resolved.absolute,
            format!(
                "does not resolve inside the vault root {}",
                vault.root.display()
            ),
        )
    })?;
    // The destination-directory key first, then the one canonical
    // destination file key, held through the checks, the write and the
    // register patch. Two spellings of one destination share both keys.
    let _dir_lock = crate::edit_batch::lock_target_path(vault, &resolved.directory)?;
    let _file_lock = crate::edit_batch::lock_target_path(vault, &path)?;
    let text =
        crate::config::read_text(vault).map_err(|error| DocError::Config(error.to_string()))?;
    let register = crate::config::managed_paths_register(&text);
    // A registered destination is the more specific state and is reported
    // before the typing boundary: the caller's remedy is to unmanage it or
    // choose another destination, which the boundary's remedies cannot fix.
    if let Some(entry) = register.get(&key) {
        return Err(create_refusal(
            vault,
            &path,
            format!(
                "is already managed: the managed_paths register declares {key} as type {} — \
                 choose another destination, or remove the entry first",
                entry.declared_type
            ),
        ));
    }
    if let Some(existing) = register
        .keys()
        .find(|existing| existing.eq_ignore_ascii_case(&key))
    {
        return Err(create_refusal(
            vault,
            &path,
            format!(
                "differs only by ASCII case from the registered key {existing}: two keys that \
                 differ only by ASCII case cannot both be registered"
            ),
        ));
    }
    // The effective manifest is the next question: only a type whose
    // manifest the derived `{type, title}` field set can satisfy can have
    // a frontmatter-free body written.
    refuse_unrepresentable_fields(vault, &resolved.absolute, doc_type, schema_type)?;
    // The invariant the write surface shares with the read surface: a
    // registered file is a regular file that does not exist yet.
    match fs::symlink_metadata(&path) {
        Ok(metadata) => refuse_occupied_create_path(vault, &path, &metadata)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(DocError::Io(error)),
    }
    if let Some(reason) = entry_gitignored_reason(vault, &key) {
        return Err(create_refusal(
            vault,
            &path,
            format!(
                "is gitignored ({reason}); the register is committed and the file is not — track \
                 the file, or choose another destination"
            ),
        ));
    }
    let now = issue::now_rfc3339();
    // A register entry mints no id, so the template's `{{ id }}` renders
    // empty; the title, the stamp and the template's own frontmatter values
    // are the create context it sees.
    let base_ctx = template::ctx_for(title, "", &now);
    let no_fields = Mapping::new();
    let rendered = render_create_content(
        vault,
        doc_type,
        body_override,
        &base_ctx,
        schema_type,
        &no_fields,
        None,
    )?;
    let mut body = rendered.body;
    // The opt-in doc-format toggles reshape the body as content, exactly as
    // an in-tree create renders them. The managed tail does not apply: a
    // registered file's `## History`, `## Comments` and `## Related`
    // headings are authored prose, so nothing is appended or folded.
    let doc_sections = vault
        .doc_sections_config()
        .map_err(|error| DocError::Config(error.to_string()))?;
    if doc_sections.numbering_enabled(doc_type) {
        body = crate::heading::renumber_headings(&body);
    }
    if doc_sections.enabled(doc_type, crate::doc_sections::Section::Toc)
        && let Some(with_toc) = crate::heading::insert_toc(&body)
    {
        body = with_toc;
    }
    if let Err(error) = Document::parse(&body) {
        return Err(create_refusal(
            vault,
            &path,
            format!("would not read as a document ({error}) — the template's body is not writable"),
        ));
    }
    // A frontmatter-free file is the whole document, so a block at byte 0 is
    // a second identity the read surface reports as a finding: the write
    // refuses what the read would flag. The check is position-aware — a
    // `---` fence later in the body is authored content.
    if let Some(first_key) = frontmatter_block_key_of_text(&body)? {
        return Err(create_refusal(
            vault,
            &path,
            format!(
                "carries a frontmatter block at byte 0 ({first_key}): two identities in one \
                 file — remove the block from the body, or create the document in the docs tree"
            ),
        ));
    }
    // A registered file's sections are authored prose and nask never
    // backfills them, so a required section that the body the create writes
    // does not carry can never be satisfied in place. The diagnosis and the
    // remedy name the source the body came from: the caller's own text when
    // it supplied one, the type's template otherwise. Templated section
    // names resolve against the derived title of the rendered body — its
    // first heading, then the destination stem — the same title validation
    // will derive.
    let derived = registered_doc_view(&path, &body, doc_type);
    let missing = conformance::missing_required_sections_with_title(
        schema_type,
        &body,
        derived.title_context(),
    );
    if !missing.is_empty() {
        let (source, remedy) = if body_override.is_some() {
            (
                "the body does not carry them",
                "add the section(s) to the body, or create the document in the docs tree",
            )
        } else {
            (
                "the rendered template does not carry them",
                "render the section(s) from the type's template, or create the document in the \
                 docs tree",
            )
        };
        return Err(create_refusal(
            vault,
            &path,
            format!(
                "cannot satisfy the effective {doc_type} manifest's required section(s) {}: \
                 {source}, and a registered file's sections are only what the create writes — \
                 {remedy}",
                missing.join(", ")
            ),
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // The file first, the register entry second: a crash between them
    // leaves an unmanaged file, never a stale entry.
    crate::edit_batch::write_atomic(&path, &body)?;
    crate::config_edit::set_managed_path(vault, &key, doc_type, annotations).map_err(|error| {
        DocError::RegisterIncomplete {
            key: key.clone(),
            declared_type: doc_type.to_string(),
            reason: error.to_string(),
        }
    })?;
    let (collision, collision_error) = create_collision_report(vault, &key);
    let doc = Document::parse(&fs::read_to_string(&path)?)?;
    Ok(CreatedDoc {
        doc: Doc { path, doc },
        route: ImportRoute::Register,
        key,
        declared_type: Some(doc_type.to_string()),
        collision,
        collision_error,
    })
}

/// The ambiguity a created document's stem creates, computed after the
/// write so the created file is in its own candidate set. A report failure
/// is stated, never rendered as a failed create.
fn create_collision_report(vault: &Vault, key: &str) -> (Option<StemCollision>, Option<String>) {
    match stem_collision(vault, key, false) {
        Ok(collision) => (collision, None),
        Err(error) => (None, Some(error.to_string())),
    }
}

impl From<crate::target::TargetError> for DocError {
    fn from(error: crate::target::TargetError) -> Self {
        match error {
            crate::target::TargetError::Io(io) => Self::Io(io),
            // The doc surface's contract: a path outside the docs tree, a
            // parent traversal, or an unmatched name is a not-found — it
            // never falls back to a different file.
            crate::target::TargetError::NotFound(input)
            | crate::target::TargetError::InvalidPath(input) => Self::NotFound(input),
            other @ (crate::target::TargetError::Ambiguous { .. }
            | crate::target::TargetError::WrongKind { .. }
            | crate::target::TargetError::Source(_)) => Self::Resolve(other),
        }
    }
}

impl From<crate::ids::IdsError> for DocError {
    fn from(error: crate::ids::IdsError) -> Self {
        match error {
            crate::ids::IdsError::Io(io) => DocError::Io(io),
            crate::ids::IdsError::ArchiveRead { path, source } => {
                DocError::ArchiveRead { path, source }
            }
            crate::ids::IdsError::Exhausted(attempts) => DocError::IdGeneration(attempts),
            // A rejected config key is a configuration failure; the
            // doc write path surfaces it verbatim (loud, no guessing).
            crate::ids::IdsError::Config(message) => DocError::Config(message),
        }
    }
}

/// Read a doc by full path (under `docs_dir`), file stem, or frontmatter
/// id.
///
/// Resolution is the shared precedence ([`crate::target::resolve_doc`]),
/// so every doc surface names the same file `read` names for the same
/// reference, and a duplicate stem or a reference that resolves to an
/// issue is a loud refusal rather than a different document. Paths
/// outside `docs_dir` and parent-traversal paths are rejected.
///
/// # Errors
///
/// [`DocError::NotFound`] when nothing matches; [`DocError::Resolve`]
/// when the reference is ambiguous or resolves to another kind;
/// [`DocError::Parse`] when a matching file does not parse;
/// [`DocError::Io`] on filesystem errors.
pub fn read_doc(vault: &Vault, id_or_path: &str) -> Result<Doc, DocError> {
    let path = resolve_doc_path(vault, id_or_path)?;
    read_doc_file(&path)
}

/// Read a doc from an already-resolved path, without resolving again.
///
/// The read views carry a resolved [`crate::target::Target`]; this is the
/// loader that turns its path into a [`Doc`] without a second trip
/// through the resolver (and therefore without a second chance to name a
/// different file).
///
/// # Errors
///
/// [`DocError::Parse`] when the file is not parseable Markdown;
/// [`DocError::Io`] on filesystem errors.
pub fn read_doc_at(path: &Path) -> Result<Doc, DocError> {
    read_doc_file(path)
}

/// Read a move's source, mapping a vanished file to the doc family's
/// typed not-found.
///
/// The plan reads its sources before the transaction's key pass and the
/// move re-reads under it; both can lose the race to a concurrent move.
/// The plain parse read would report that state as an I/O detail
/// ("parse error: io error: …"); the typed not-found names the document
/// and puts the failure in the class every other missing-doc path uses.
fn read_move_source(vault: &Vault, path: &Path) -> Result<Doc, DocError> {
    match read_doc_at(path) {
        Ok(doc) => Ok(doc),
        Err(DocError::Parse(ParseError::Io(error)))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            Err(DocError::NotFound(crate::graph::vault_relative_path(
                vault, path,
            )))
        }
        Err(error) => Err(error),
    }
}

/// Read a move source's bytes, mapping a vanished file to the doc family's
/// typed not-found: the text twin of [`read_move_source`], so the plan's
/// source reads and the in-place write share one failure class.
fn read_move_source_text(vault: &Vault, path: &Path) -> Result<String, DocError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(DocError::NotFound(
            crate::graph::vault_relative_path(vault, path),
        )),
        Err(error) => Err(DocError::Io(error)),
    }
}

/// [`read_doc`] answered from the command's register snapshot: the same
/// resolution and read, with the register question answered from the
/// snapshot rather than a fresh `nask.yaml` read. A move resolves its
/// subject once through this, so the whole command reads the register once.
///
/// # Errors
///
/// The errors of [`read_doc`].
pub(crate) fn read_doc_with(
    vault: &Vault,
    id_or_path: &str,
    register: &crate::target::RegisterSnapshot,
) -> Result<Doc, DocError> {
    let target = crate::target::resolve_doc_with(vault, id_or_path, register)?;
    read_doc_at(target.path())
}

/// Validate a caller-provided version against a document snapshot.
///
/// The comparison is the ONE policy seam ([`crate::mutation::check`]):
/// absence is the typed `precondition_required` class; a mismatch is
/// `precondition_failed` naming the sent and the current token.
///
/// # Errors
///
/// Returns [`DocError::Precondition`] with the typed class and the named
/// recovery call when the versions do not match.
pub fn validate_version(vault: &Vault, doc: &Doc, expected_version: &str) -> Result<(), DocError> {
    let target = doc_recovery_target(vault, doc);
    crate::mutation::check(&doc.version(), Some(expected_version), &target).map_err(DocError::from)
}

/// The recovery target of a doc: the frontmatter id when present (the
/// canonical address), else the doc's path — what a rejected caller can
/// pass back to `read` (the seam's [`crate::mutation::RecoveryCall`]).
fn doc_recovery_target(vault: &Vault, doc: &Doc) -> String {
    doc.field_str("id")
        .unwrap_or_else(|| crate::graph::vault_relative_path(vault, &doc.path))
}

/// One parsed-but-not-nask doc: listed with an ephemeral index-only id
/// and the reason it is not a nask doc.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct UnimportedDoc {
    /// Absolute path of the file under the vault's `docs/` tree.
    pub path: PathBuf,
    /// Ephemeral id derived from the vault-relative path. It exists only
    /// in listing output — never written into the file — so it cannot
    /// collide with generated ids (distinct `idx-` prefix) and is stable
    /// across runs.
    pub id: String,
    /// Title from the first heading, falling back to the file stem.
    pub title: String,
    /// Why the file is not a nask doc (missing frontmatter, missing
    /// mandatory or auto fields, or failing schema validation).
    pub reason: String,
}

/// The result of a doc listing: every nask doc — a conformant docs-tree
/// document or a registered file — every unimported doc, and per-file
/// errors; one malformed file never aborts the listing.
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(clippy::module_name_repetitions)]
pub struct DocListReport {
    /// Nask docs (parse + conformant, or declared in the `managed_paths:`
    /// register), sorted by path, filtered by the reported type when one
    /// was requested.
    pub docs: Vec<Doc>,
    /// Parsed docs that are not nask docs, with an ephemeral index-only
    /// id and the reason. Listed whenever no `doc_type` filter is active
    /// (they have no valid type to filter on — a typed listing is about
    /// typed docs; unimported docs surface through the unfiltered list,
    /// `nask doctor`, and `nask doc import`).
    pub unimported: Vec<UnimportedDoc>,
    /// Files that did not parse (or could not be read), with the error —
    /// the listing continues past a bad file. The error names the file.
    pub errors: Vec<(PathBuf, String)>,
}

/// Validate a doc-side type filter against the vault's effective
/// doc-type manifest — the loud gate of the unified `list(kind: doc)`
/// tool: an unknown type is a
/// [`DocError::UnknownType`] naming the valid types, never a silent
/// empty result (the retired `doc_list --type`
/// silently matched nothing).
///
/// # Errors
///
/// [`DocError::UnknownType`] when `doc_type` is not declared by the
/// effective manifest; [`DocError::Schema`] when the manifest cannot
/// load.
pub fn validate_doc_type(vault: &Vault, doc_type: &str) -> Result<(), DocError> {
    let schema = load_schema(vault)?;
    if schema.doc_types.contains_key(doc_type) {
        return Ok(());
    }
    let mut valid: Vec<&str> = schema.doc_types.keys().map(String::as_str).collect();
    valid.sort_unstable();
    Err(DocError::UnknownType(
        doc_type.to_string(),
        valid.join(", "),
    ))
}

/// List all docs, optionally filtered by the type a doc reports.
///
/// The enumeration is the docs tree plus every resolvable register
/// entry. Trashed docs (under `docs/.trash/`) are
/// excluded. A registered path is classified by its entry before the
/// frontmatter check, so it is a doc whatever its frontmatter lacks and
/// never reports as unimported; the filter runs after classification and
/// reads [`reported_type`], so a registered file is served by the entry's
/// declared type. Results are sorted by path. Listing is per-file
/// resilient: a doc that does not parse is reported in
/// [`DocListReport::errors`] (path + reason) and the rest of the vault
/// still lists; a parsed docs-tree doc that is not a nask doc (missing
/// frontmatter, mandatory fields, or auto fields) is reported in
/// [`DocListReport::unimported`] with an ephemeral index-only id.
///
/// # Errors
///
/// [`DocError::Io`] when the docs directory walk itself fails; per-file
/// read and parse failures never abort the listing.
pub fn list_docs(vault: &Vault, doc_type: Option<&str>) -> Result<DocListReport, DocError> {
    let register = DocRegister::load(vault);
    list_docs_with_register(vault, &register, doc_type)
}

/// The listing over a register the caller already loaded.
///
/// A caller that builds its own rows from the same documents passes the
/// register here instead of loading a second copy, so one listing surface —
/// enumeration, classification, type filter and rows — reads and parses
/// `nask.yaml` once.
///
/// # Errors
///
/// Same as [`list_docs`].
pub fn list_docs_with_register(
    vault: &Vault,
    register: &DocRegister,
    doc_type: Option<&str>,
) -> Result<DocListReport, DocError> {
    let paths = doc_listing_paths(vault, register)?;
    list_docs_at(vault, &paths, doc_type, register)
}

/// The docs-tree listing: the same classification over the docs-tree id
/// namespace alone.
///
/// The vault overview counts the docs tree, so its totals read this
/// listing; a registered file is served by [`list_docs`] but is not a
/// docs-tree document, and no total moves without its own breakdown. A
/// register key cannot sit under the docs root — the loader refuses the
/// overlap — so this listing consults no register.
pub(crate) fn list_docs_tree(
    vault: &Vault,
    doc_type: Option<&str>,
) -> Result<DocListReport, DocError> {
    let paths = doc_paths(vault)?;
    list_docs_at(vault, &paths, doc_type, &DocRegister::default())
}

/// Classify one enumeration into a [`DocListReport`], answering the
/// register's questions from `register`.
fn list_docs_at(
    vault: &Vault,
    paths: &[PathBuf],
    doc_type: Option<&str>,
    register: &DocRegister,
) -> Result<DocListReport, DocError> {
    let schema = load_schema(vault)?;
    let mut report = DocListReport::default();
    for path in paths {
        let doc = match read_doc_file(path) {
            Ok(doc) => doc,
            // Parse AND read failures are per-file: the listing continues
            // past a bad file and reports it by path.
            Err(error) => {
                report.errors.push((path.clone(), error.to_string()));
                continue;
            }
        };
        // Classification is filter-independent: a docs-tree doc with a
        // MATCHING declared type but missing auto fields is still not a
        // nask doc and must never surface as a typed doc with a blank id.
        // Only the rendering hides unimported entries when a type filter
        // is active.
        let declared = register.declared_type(path);
        if declared.is_none()
            && let Ok(Some(reason)) = nask_doc_problem(&schema, path)
        {
            if doc_type.is_none() {
                report.unimported.push(UnimportedDoc {
                    title: first_heading(&doc.doc.body).unwrap_or_else(|| {
                        path.file_stem()
                            .and_then(OsStr::to_str)
                            .unwrap_or("doc")
                            .to_string()
                    }),
                    id: ephemeral_id(vault, path),
                    path: path.clone(),
                    reason,
                });
            }
            continue;
        }
        if doc_type.is_some_and(|wanted| {
            reported_type_from(declared, doc.field_str("type").as_deref()) != wanted
        }) {
            continue;
        }
        report.docs.push(doc);
    }
    report.docs.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(report)
}

/// The ephemeral index-only id of an unimported doc: `idx-` plus the
/// first 8 hex chars of the sha256 of the vault-relative path. Stable
/// across runs, path-unique, and never colliding with generated ids
/// (different prefix).
#[must_use]
fn ephemeral_id(vault: &Vault, path: &Path) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let relative = path.strip_prefix(&vault.root).unwrap_or(path);
    let digest = Sha256::digest(relative.to_string_lossy().as_bytes());
    let mut hex = String::with_capacity(8);
    for byte in digest.iter().take(4) {
        let _ = write!(hex, "{byte:02x}");
    }
    format!("idx-{hex}")
}

/// The register belt the delete surfaces share: refuse a reference that
/// names a register entry, because the entry owns the file's identity and
/// the trash cannot carry it.
///
/// Membership is decided on the family the delete acts on: the delete
/// moves the target [`crate::target::resolve_doc`] names, so the belt asks
/// the same resolver. The kind-agnostic resolution would answer an issue
/// for a bare `<id>.md` spelling (the issue ranks run first there) and let
/// the delete through to a register file the doc family would have
/// refused. A reference the doc family cannot place still falls back to
/// the raw key spelling — a bare name can address a docs-tree document, so
/// the register must not shadow a file the resolver serves.
/// An ambiguous reference is not a register refusal: the resolver names
/// every candidate and the paths that address each, and that answer is the
/// caller's escape. The raw-key fallback answers a miss, never a loud
/// error.
fn refuse_registered(vault: &Vault, operation: &'static str, input: &str) -> Result<(), DocError> {
    let names_register = match crate::target::resolve_doc(vault, input) {
        Ok(target) => target.protection_context(vault).is_registered(),
        Err(error @ crate::target::TargetError::Ambiguous { .. }) => {
            return Err(error.into());
        }
        Err(_) => crate::target::registered_reference(vault, input),
    };
    if names_register {
        return Err(DocError::Registered {
            operation,
            path: input.to_string(),
        });
    }
    Ok(())
}

/// The relocation operations a registered file is refused for. Each names
/// the user-facing verb its refusal carries; the identity clause states why
/// a group or category the file does not have cannot be computed for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegisteredRelocation {
    /// `doc group set`: a register entry's directory is its location.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the group operation has no dispatch site; the shared predicate is its single gate, so the arm is carried here"
        )
    )]
    Group,
    /// `doc category set`: a register entry has no category.
    Category,
}

impl RegisteredRelocation {
    const fn verb(self) -> &'static str {
        match self {
            Self::Group => "doc group set",
            Self::Category => "doc category set",
        }
    }

    const fn identity(self) -> &'static str {
        match self {
            Self::Group | Self::Category => {
                "A registered file has no category or group: its path is its identity, and its \
                 directory is its location."
            }
        }
    }
}

/// The membership-keyed refusal shared by every operation that would
/// relocate a resolved doc by group or category: a register entry's path is
/// its identity, so an operation that computes a destination is inadmissible
/// on it, and the answer is the same before and after any version check.
/// The caller resolves first, so an ambiguous reference surfaces as
/// [`crate::target::TargetError::Ambiguous`] rather than being reported as
/// registered.
#[cfg(test)]
pub(crate) fn refuse_registered_relocation(
    vault: &Vault,
    operation: RegisteredRelocation,
    target: &Target,
) -> Result<(), DocError> {
    refuse_registered_relocation_with(
        vault,
        &crate::target::RegisterSnapshot::load(vault),
        operation,
        target,
    )
}

/// [`refuse_registered_relocation`] answered from the command's register
/// snapshot.
pub(crate) fn refuse_registered_relocation_with(
    vault: &Vault,
    register: &crate::target::RegisterSnapshot,
    operation: RegisteredRelocation,
    target: &Target,
) -> Result<(), DocError> {
    if !register
        .context(vault, target.kind(), target.path())
        .is_registered()
    {
        return Ok(());
    }
    Err(DocError::RegisteredRelocation(format!(
        "{} does not apply to a registered file: {} is declared in managed_paths in nask.yaml. \
         {} Move it with git, update its managed_paths key, and repair the links that named it.",
        operation.verb(),
        crate::graph::vault_relative_path(vault, target.path()),
        operation.identity(),
    )))
}

/// The resolved target a doc-side operation acts on, so the shared
/// register predicate can answer from the resolved document rather than a
/// second resolution.
fn doc_target(doc: &Doc) -> Target {
    Target::ImportedDoc {
        path: doc.path.clone(),
        id: doc.field_str("id"),
    }
}

/// Soft-delete a doc: move it to `<docs_dir>/.trash/`.
///
/// Returns the destination path. The move holds the trash directory's
/// flock (the destination name namespace) and then the source file's
/// flock, and allocates a free destination name under both holds:
/// the file's own name when free, otherwise a stamped fallback extended
/// with a counter suffix — a collision is never a silent overwrite.
///
/// The tokenless building block: the CLI surface requires the
/// version-checked [`delete_doc_checked`].
///
/// # Errors
///
/// [`DocError::NotFound`] when nothing matches; [`DocError::Io`] on
/// filesystem errors; [`DocError::Exists`] when every trash name
/// candidate is taken (the last candidate is named) — never an
/// overwrite.
pub fn delete_doc(vault: &Vault, id_or_path: &str) -> Result<PathBuf, DocError> {
    refuse_registered(vault, "delete", id_or_path)?;
    let path = resolve_doc_path(vault, id_or_path)?;
    trash_move(vault, &path, None)
}

/// Version-checked soft-delete: the caller MUST
/// supply the target's current version token. The token is validated
/// before and re-validated under the trash-directory and source-file
/// flocks (the same bind-under-lock shape as [`doc_rename_checked`]), so
/// a concurrent write between the token being served and this delete
/// lands as a loud [`DocError::Precondition`] instead of a
/// silently-trashed newer state.
///
/// # Errors
///
/// [`DocError::Precondition`] on an absent token (the typed
/// `precondition_required` class) or when the token does not match the
/// current doc; [`DocError::NotFound`] when nothing matches;
/// [`DocError::Io`] on filesystem errors; [`DocError::Exists`] when every
/// trash name candidate is taken — never an overwrite.
pub fn delete_doc_checked(
    vault: &Vault,
    id_or_path: &str,
    expected_version: &str,
) -> Result<PathBuf, DocError> {
    refuse_registered(vault, "delete", id_or_path)?;
    if expected_version.is_empty() {
        return Err(DocError::Precondition(
            crate::mutation::PreconditionError::required(id_or_path),
        ));
    }
    let current = read_doc(vault, id_or_path)?;
    validate_version(vault, &current, expected_version)?;
    trash_move(vault, &current.path, Some(expected_version))
}

/// The shared trash move behind both delete variants: acquire the trash
/// directory's flock (the destination name namespace — the directory
/// class) and then the source file's flock, re-validate
/// `expected_version` against the file's bytes under both holds when
/// supplied, allocate a free destination name and rename onto it before
/// releasing either hold. One site owns the trash keys and the naming, so
/// every delete path shares the discipline.
fn trash_move(
    vault: &Vault,
    path: &Path,
    expected_version: Option<&str>,
) -> Result<PathBuf, DocError> {
    let trash = vault.docs_dir().join(".trash");
    let _trash_lock = crate::edit_batch::lock_target_path(vault, &trash)?;
    let _file_lock = crate::edit_batch::lock_target_path(vault, path)?;
    if let Some(expected) = expected_version {
        let current = read_doc_file(path)?;
        validate_version(vault, &current, expected)?;
    }
    fs::create_dir_all(&trash)?;
    let file_name = path.file_name().and_then(OsStr::to_str).unwrap_or("doc.md");
    let stem = path.file_stem().and_then(OsStr::to_str).unwrap_or("doc");
    let target = free_collision_target(vault, &trash, file_name, stem)?;
    fs::rename(path, &target)?;
    Ok(target)
}

/// The counter bound of the [`free_collision_target`] ladder: the
/// stamped name, then `-2` through `-100`.
const MAX_NAME_EXTENSIONS: usize = 100;

/// The first free destination name for a file moving into `dir`:
/// `preferred` when free; otherwise `<fallback_base>-<stamp>.<ext>`; then
/// `<fallback_base>-<stamp>-<N>.<ext>` for N = `2..=MAX_NAME_EXTENSIONS`.
/// The caller holds `dir`'s flock and renames onto the returned path
/// before releasing it; exhaustion is loud — [`DocError::Exists`] with
/// the last candidate — and is never converted into an overwrite.
/// `<stamp>` is the [`issue::now_rfc3339`] `:`-to-`-` form.
fn free_collision_target(
    vault: &Vault,
    dir: &Path,
    preferred: &str,
    fallback_base: &str,
) -> Result<PathBuf, DocError> {
    let preferred_path = dir.join(preferred);
    if !preferred_path.exists() {
        return Ok(preferred_path);
    }
    let extension = Path::new(preferred)
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or("md");
    let stamp = issue::now_rfc3339().replace(':', "-");
    let base = format!("{fallback_base}-{stamp}");
    let mut target = dir.join(format!("{base}.{extension}"));
    if !target.exists() {
        return Ok(target);
    }
    for counter in 2..=MAX_NAME_EXTENSIONS {
        target = dir.join(format!("{base}-{counter}.{extension}"));
        if !target.exists() {
            return Ok(target);
        }
    }
    Err(DocError::Exists(crate::graph::vault_relative_path(
        vault, &target,
    )))
}

/// The original stem of a trashed doc file: a stem ending in the exact
/// `-YYYY-MM-DDTHH-MM-SSZ` stamp shape ([`free_collision_target`]'s `:`
/// to `-` form of [`issue::now_rfc3339`]) loses that suffix, and when the
/// stamp strip misses, a trailing `-<digits>` counter is stripped before
/// the stamp strip is retried on the remainder — so
/// `collision-2026-09-08T00-12-34Z`, `collision-2026-09-08T00-12-34Z-2`
/// and `collision-2026-09-08T00-12-34Z-17` all match the caller's
/// `collision`.
///
/// The strip keys on the stamp SHAPE, never on provenance, so the caught
/// set is exactly: the exact stamp suffix, and the exact stamp suffix
/// plus a trailing digit counter. Stems outside it are untouched — a
/// `-20xx` yearish token (`changelog-2023-notes`) or a bare trailing
/// digit group (`report-2023`) never strips. Inside it, two stems are
/// genuine names rather than collision namings
/// (`report-2026-01-02T03-04-05Z` reads as `report`;
/// `notes-2026-01-02T03-04-05Z-1` reads as `notes`): the shape cannot
/// arrive through `create`'s slug derivation (the stamp carries uppercase
/// `T`/`Z`), and one that arrives through an externally named file stays
/// addressable by id.
fn trashed_base_stem(stem: &str) -> &str {
    if let Some(base) = strip_trash_stamp(stem) {
        return base;
    }
    let Some((prefix, counter)) = stem.rsplit_once('-') else {
        return stem;
    };
    if counter.is_empty() || !counter.bytes().all(|byte| byte.is_ascii_digit()) {
        return stem;
    }
    strip_trash_stamp(prefix).unwrap_or(stem)
}

/// The exact-shape stamp strip behind [`trashed_base_stem`]:
/// `Some(base)` when `stem` ends in `-YYYY-MM-DDTHH-MM-SSZ`.
fn strip_trash_stamp(stem: &str) -> Option<&str> {
    // The stamp suffix appended by the trash fallback:
    // `-` + `YYYY-MM-DDTHH-MM-SS` + `Z` (21 chars).
    const STAMP_LEN: usize = 21;
    let cut = stem.len().checked_sub(STAMP_LEN)?;
    let suffix = &stem[cut..];
    let bytes = suffix.as_bytes();
    let digits = |from: usize, to: usize| (from..to).all(|i| bytes[i].is_ascii_digit());
    let is_stamp = bytes[0] == b'-'
        && digits(1, 5)
        && bytes[5] == b'-'
        && digits(6, 8)
        && bytes[8] == b'-'
        && digits(9, 11)
        && bytes[11] == b'T'
        && digits(12, 14)
        && bytes[14] == b'-'
        && digits(15, 17)
        && bytes[17] == b'-'
        && digits(18, 20)
        && bytes[20] == b'Z';
    is_stamp.then(|| &stem[..cut])
}

/// Restore a trashed doc: find the matching file under
/// `<docs_dir>/.trash/` and move it back to `docs/`. The primary address
/// is the frontmatter `id` (unique, stable across timestamp suffixes);
/// the fallback is the original stem (a collision suffix — the stamp and
/// its `-<N>` counter — is stripped from the trashed file name).
/// Ambiguity and no-match are loud errors that list the trashed
/// candidates (with their ids) so the caller can re-address by id.
///
/// The scan is the check half of a check-and-move: it runs under the
/// `docs/` and `docs/.trash` flocks (in that order — ascending lock-key
/// strings), and the restored file lands on a verified-and-extended free
/// name — the trashed name when free, otherwise the stamped fallback and
/// its counter extensions — never a silent overwrite of a live file.
///
/// # Errors
///
/// [`DocError::Registered`] when the reference names a register entry and
/// the trash holds no matching document; [`DocError::NotFound`] when
/// nothing matches (the message lists the mismatching trashed candidates,
/// or the candidates an ambiguous reference matched); [`DocError::Io`] on
/// filesystem errors; [`DocError::Exists`] when every live name candidate
/// is taken — never an overwrite.
pub fn restore_doc(vault: &Vault, id_or_stem: &str) -> Result<PathBuf, DocError> {
    match restore_doc_inner(vault, id_or_stem) {
        // A register key has no trash record by construction (the entry
        // cannot be trashed), so a genuine miss on one names the register
        // rather than the empty trash. The delete belt decides — the same
        // family resolution, the same raw-key fallback, and the same
        // answer for an ambiguous reference: its candidate list, never the
        // register clause. A trashed docs-tree file with the same stem
        // still restores: the scan's success wins over the register. An
        // ambiguous scan keeps its candidate list — the register clause
        // answers a reference the scan placed nowhere, not one it placed
        // twice.
        Err(RestoreMiss::NoMatch(message)) => {
            match refuse_registered(vault, "restore", id_or_stem) {
                Ok(()) => Err(DocError::NotFound(message)),
                Err(error) => Err(error),
            }
        }
        Err(RestoreMiss::Ambiguous(message)) => Err(DocError::NotFound(message)),
        Err(RestoreMiss::Failed(error)) => Err(error),
        Ok(path) => Ok(path),
    }
}

/// The outcome of a failed restore scan: why nothing could be moved back.
enum RestoreMiss {
    /// No trashed document matched the reference. The message names the
    /// trashed candidates the scan saw.
    NoMatch(String),
    /// More than one trashed document matched. The message names every
    /// candidate; the caller re-addresses the restore by id.
    Ambiguous(String),
    /// The scan could not complete: a read, lock or move failure.
    Failed(DocError),
}

impl From<DocError> for RestoreMiss {
    fn from(error: DocError) -> Self {
        Self::Failed(error)
    }
}

impl From<std::io::Error> for RestoreMiss {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(DocError::Io(error))
    }
}

fn restore_doc_inner(vault: &Vault, id_or_stem: &str) -> Result<PathBuf, RestoreMiss> {
    let docs = vault.docs_dir();
    let trash = docs.join(".trash");
    let _docs_lock = crate::edit_batch::lock_target_path(vault, &docs)?;
    let _trash_lock = crate::edit_batch::lock_target_path(vault, &trash)?;
    if !trash.is_dir() {
        return Err(RestoreMiss::NoMatch(id_or_stem.to_string()));
    }
    let wanted = id_or_stem.trim().trim_end_matches(".md");
    let mut id_matches: Vec<PathBuf> = Vec::new();
    let mut stem_matches: Vec<PathBuf> = Vec::new();
    let mut candidates: Vec<String> = Vec::new();
    for entry in fs::read_dir(&trash)? {
        let path = entry?.path();
        if path.extension().and_then(OsStr::to_str) != Some("md") {
            continue;
        }
        let stem = path.file_stem().and_then(OsStr::to_str).unwrap_or_default();
        let text = fs::read_to_string(&path)?;
        let id = Document::parse(&text)
            .ok()
            .and_then(|doc| doc.frontmatter)
            .and_then(|fm| fm.get(Value::String("id".to_string())).cloned())
            .and_then(|v| v.as_str().map(str::to_string));
        let label = format!("{stem} (id: {})", id.as_deref().unwrap_or("<none>"));
        candidates.push(label);
        if id.as_deref() == Some(wanted) {
            id_matches.push(path.clone());
        } else if trashed_base_stem(stem) == wanted {
            stem_matches.push(path.clone());
        }
    }
    let path = if id_matches.len() == 1 {
        id_matches.remove(0)
    } else if id_matches.len() > 1 {
        return Err(RestoreMiss::Ambiguous(format!(
            "restore {wanted:?}: {} trashed docs share the id ({})",
            id_matches.len(),
            id_matches
                .iter()
                .map(|p| crate::graph::vault_relative_path(vault, p))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    } else if stem_matches.len() == 1 {
        stem_matches.remove(0)
    } else if !stem_matches.is_empty() {
        return Err(RestoreMiss::Ambiguous(format!(
            "restore {wanted:?} is ambiguous: {}",
            stem_matches
                .iter()
                .map(|p| crate::graph::vault_relative_path(vault, p))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    } else {
        return Err(RestoreMiss::NoMatch(format!(
            "no trashed doc matches {wanted:?} (trashed: {})",
            if candidates.is_empty() {
                "none".to_string()
            } else {
                candidates.join(", ")
            }
        )));
    };
    let file_name = path.file_name().and_then(OsStr::to_str).unwrap_or("doc.md");
    let stem = path.file_stem().and_then(OsStr::to_str).unwrap_or("doc");
    let target = free_collision_target(vault, &docs, file_name, trashed_base_stem(stem))?;
    fs::rename(&path, &target)?;
    Ok(target)
}

/// Recompute the auto fields after body edits: bump `updated` and strip
/// the obsolete derived keys (`content_hash`, `word_count`). Keys
/// written by earlier versions are cleaned on the next write. Pure —
/// does not write the file.
///
/// A field rewrite the canonical re-render cannot perform faithfully (a
/// frontmatter entry with a non-scalar key) steps aside: the input
/// frontmatter text is kept verbatim and only that field update is
/// skipped, so the enclosing write still lands without restructuring the
/// entry.
#[must_use]
pub fn update_doc_auto_fields(doc: &Doc) -> Doc {
    update_doc_auto_fields_at(doc, &issue::now_rfc3339())
}

/// The [`update_doc_auto_fields`] rewrite with a caller-supplied `updated`
/// stamp — the shared stamp of a paired write: the auto History entry and
/// the `updated` field carry the same timestamp, so the managed pair is
/// exact by construction.
#[must_use]
fn update_doc_auto_fields_at(doc: &Doc, updated: &str) -> Doc {
    let text = doc.doc.to_markdown();

    let with_updated = set_key(&text, "updated", string(updated), &text);
    let without_hash = remove_key(&with_updated, "content_hash", &with_updated);
    let final_text = remove_key(&without_hash, "word_count", &without_hash);

    // A refused rewrite steps aside: `set_key`/`remove_key` keep their
    // input text when the canonical re-render is lossy (a non-scalar
    // frontmatter key the mapping renderer cannot carry faithfully), so
    // the entry survives byte-identically and only that field update is
    // skipped. The final parse guard keeps the input doc when the text
    // still fails to parse — a broken doc is never persisted silently.
    match Document::parse(&final_text) {
        Ok(parsed) => Doc {
            path: doc.path.clone(),
            doc: parsed,
        },
        Err(_) => doc.clone(),
    }
}

/// Replace a doc's full text and persist it, recomputing the auto fields
/// (`updated`; `content_hash`/`word_count` are dropped) exactly like
/// `doc edit`.
///
/// The new text must parse as markdown + frontmatter — the write path
/// never persists an unparseable document. The auto-field recomputation
/// steps aside for a frontmatter the canonical re-render cannot represent
/// faithfully (an entry with a non-scalar key): the supplied frontmatter
/// block is written byte-identically and only the auto-field bump is
/// skipped. Returns the persisted doc.
///
/// `id_or_path` resolves like [`read_doc`]: step 1 matches an exact path
/// (deterministic when absolute and under `docs/`), step 2 the file
/// stem, step 3 the frontmatter id. Callers that already hold the exact
/// target path MUST pass it (step 1) instead of a stem: a stem is
/// ambiguous when another doc shares the filename, and a stem
/// re-resolution after a move writes through the arbitrary first match
/// in readdir order (the duplicate-stem data-loss bug).
///
/// # Errors
///
/// - [`DocError::NotFound`] when nothing matches `id_or_path`.
/// - [`DocError::Parse`] when the new text does not parse.
/// - [`DocError::Io`] on filesystem errors.
pub fn write_doc_text(vault: &Vault, id_or_path: &str, text: &str) -> Result<Doc, DocError> {
    write_doc_text_with_version(vault, id_or_path, None, text)
}

/// Replace a doc's full text only when its current bytes match a caller
/// version token.
///
/// The version is checked after acquiring the target lock and immediately
/// before preparation and atomic replacement, so a concurrent writer cannot
/// turn a validated read-modify-write into a lost update.
///
/// # Errors
///
/// Same as [`write_doc_text`], plus [`DocError::Precondition`] when the
/// caller's token is absent or not current.
pub fn write_doc_text_checked(
    vault: &Vault,
    id_or_path: &str,
    expected_version: &str,
    text: &str,
) -> Result<Doc, DocError> {
    write_doc_text_with_version(vault, id_or_path, Some(expected_version), text)
}

fn write_doc_text_with_version(
    vault: &Vault,
    id_or_path: &str,
    expected_version: Option<&str>,
    text: &str,
) -> Result<Doc, DocError> {
    let current = read_doc(vault, id_or_path)?;
    let _lock = crate::edit_batch::lock_target_path(vault, &current.path)?;
    write_doc_text_with_version_lockheld(vault, &current.path, expected_version, text)
}

/// The lock-held body of [`write_doc_text_with_version`]: re-reads `path`,
/// validates the caller's token against the bytes now on disk, and
/// replaces them atomically.
///
/// The caller already holds `path`'s file key and this writer must not
/// re-acquire it: a second `flock` on the same key from this process
/// blocks forever.
fn write_doc_text_with_version_lockheld(
    vault: &Vault,
    path: &Path,
    expected_version: Option<&str>,
    text: &str,
) -> Result<Doc, DocError> {
    write_doc_text_with_version_lockheld_with(vault, path, expected_version, text, None)
}

/// [`write_doc_text_with_version_lockheld`] answered from the command's
/// register snapshot — the move's landing write takes this form, so the
/// command's register view is the snapshot it loaded at entry.
fn write_doc_text_with_version_lockheld_with(
    vault: &Vault,
    path: &Path,
    expected_version: Option<&str>,
    text: &str,
    register: Option<&crate::target::RegisterSnapshot>,
) -> Result<Doc, DocError> {
    let current = read_doc_at(path)?;
    if let Some(expected_version) = expected_version {
        validate_version(vault, &current, expected_version)?;
    }
    let current_text = current.doc.to_markdown();
    let updated = prepare_doc_text_with(vault, &current.path, &current_text, text, register)?;
    match crate::edit_batch::write_atomic_checked(
        &updated.path,
        &current_text,
        &updated.doc.to_markdown(),
    ) {
        Ok(()) => Ok(updated),
        Err(crate::edit_batch::AtomicWriteError::Io(error)) => Err(DocError::Io(error)),
        Err(crate::edit_batch::AtomicWriteError::Stale { actual }) => {
            if let Some(expected) = expected_version {
                // The lock-held re-check is the guard form of the one
                // check: the caller's token against the bytes
                // that won the race.
                if let Err(precondition) = crate::mutation::check(
                    &actual,
                    Some(expected),
                    &crate::graph::vault_relative_path(vault, path),
                ) {
                    return Err(DocError::Precondition(precondition));
                }
            }
            Err(DocError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("doc changed before atomic write; current version is {actual}"),
            )))
        }
    }
}

/// Refuse a prospective doc body carrying comment-element headings
/// (`### comment-<id>` / `#### comment-<id>`) outside the `## Comments`
/// section — the section ended before them (a managed-titled heading line
/// inside a comment body ends it there) and the read surface never sees
/// them again, so a write would orphan them and their ids would silently
/// duplicate on the next read.
///
/// The scan is fence-aware ([`crate::parse::flat_headings`]): an element
/// heading quoted in a fenced block is inert content, never structure.
fn check_comment_elements_in_section(body: &str) -> Result<(), DocError> {
    let headings = crate::parse::flat_headings(body);
    let Some(comments) = headings.iter().find(|heading| {
        heading.level == 2 && heading.title.trim().eq_ignore_ascii_case("Comments")
    }) else {
        return Ok(());
    };
    let span_end = crate::comment::comments_span(body)
        .filter(|(start, _)| *start == comments.start)
        .map_or(comments.end, |(_, end)| end);
    let Some(element) = headings.iter().find(|heading| {
        matches!(heading.level, 3 | 4)
            && heading.start >= span_end
            && heading
                .title
                .trim()
                .strip_prefix("comment-")
                .is_some_and(|id| !id.is_empty())
    }) else {
        return Ok(());
    };
    Err(DocError::OrphanedCommentElement {
        element: format!(
            "{} {}",
            "#".repeat(element.level.into()),
            element.title.trim()
        ),
    })
}

/// Refuse a prospective doc body whose `## Comments` span does not reach
/// the end of the document. The span's terminator is a managed-titled
/// level-2 heading (`History` / `Comments` / `Related` / `Subtasks`) — a
/// line no comment body may carry: bodies are never heading-scanned, so
/// the line ends the section, and the write would fold the thread to that
/// boundary, leaving the line and everything behind it as a bare
/// duplicate managed section at the tail. Refused with zero bytes; a
/// hand-written file keeps its shape until it is fixed.
fn check_comments_span_reaches_eof(body: &str) -> Result<(), DocError> {
    let Some((_, span_end)) = crate::comment::comments_span(body) else {
        return Ok(());
    };
    if span_end >= body.len() {
        return Ok(());
    }
    // The span end is the terminator heading's line start by
    // construction; the heading scan names its title for the refusal.
    let Some(heading) = crate::parse::flat_headings(body)
        .into_iter()
        .find(|heading| heading.start == span_end)
    else {
        return Ok(());
    };
    let line = body[..heading.start]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1;
    Err(DocError::ManagedHeadingEndsComments {
        title: heading.title.trim().to_string(),
        line,
    })
}

/// Prepare a full doc replacement without writing it.
///
/// This is the canonical doc transformation used by both ordinary writes and
/// the batch editor. It recomputes configured auto sections and fields in
/// memory so callers can validate the complete result before replacement.
///
/// Pairing contract: the auto History entry and the `updated` field move
/// together — from ONE shared stamp — and only when the write changes the
/// body (a frontmatter-only write moves neither), so `updated` equals the
/// last History entry on any history-enabled doc the tool has written.
/// That equality is the invariant the doctor pairing check asserts. A
/// write that changes nothing returns the current document untouched: no
/// entry and no re-stamp.
///
/// # Errors
///
/// Returns the same parse and configuration errors as [`write_doc_text`].
pub(crate) fn prepare_doc_text(
    vault: &Vault,
    path: &Path,
    current_text: &str,
    text: &str,
) -> Result<Doc, DocError> {
    prepare_doc_text_with(vault, path, current_text, text, None)
}

/// [`prepare_doc_text`] answered from the command's register snapshot: the
/// same transformation, without a `nask.yaml` read for the register gate.
fn prepare_doc_text_with(
    vault: &Vault,
    path: &Path,
    current_text: &str,
    text: &str,
    register: Option<&crate::target::RegisterSnapshot>,
) -> Result<Doc, DocError> {
    let current = Document::parse(current_text)?;
    let current_doc = Doc {
        path: path.to_path_buf(),
        doc: current,
    };
    let mut parsed = Document::parse(text)?;
    // A registered file is repository-authored: it owns no managed tail
    // and no frontmatter, so the canonical doc preparation (unfold and
    // refold, heading renumbering, the auto TOC, the auto History entry
    // and the auto fields) must not run. The write is the caller's bytes,
    // and the frontmatter invariant is checked on them.
    let context = match register {
        Some(register) => register.context(vault, crate::target::TargetKind::ImportedDoc, path),
        None => {
            crate::target::context_for_path(vault, crate::target::TargetKind::ImportedDoc, path)
        }
    };
    if context.is_registered() {
        crate::edit_batch::refuse_register_frontmatter(context, text)
            .map_err(DocError::RegisteredWrite)?;
        return Ok(Doc {
            path: path.to_path_buf(),
            doc: parsed,
        });
    }
    let current_logical_body = crate::fold::unfold_managed_tail(&current_doc.doc.body);
    // Managed tails are a render concern. Work on the logical body while
    // appending history or applying formatting, then fold them again at the
    // canonical write boundary below.
    parsed.body = crate::fold::unfold_managed_tail(&parsed.body);
    // A prospective body whose comment elements sit outside the `## Comments`
    // section has no safe write: the section splice replaces only the span,
    // so the write would orphan them. Refuse with zero bytes before any
    // transformation.
    check_comment_elements_in_section(&parsed.body)?;
    // The span must reach the end of the document: a managed-titled
    // heading line ends it, and the next write would leave a bare
    // duplicate managed section at the tail. Refuse with zero bytes.
    check_comments_span_reaches_eof(&parsed.body)?;
    // Normalize over-long GFM table delimiter cells (more
    // than three hyphens, e.g. `|-----|`) to exactly `---` (alignment
    // colons preserved) on every doc write — rumdl's compact formatter
    // preserves over-long separators verbatim, so nask fixes them
    // itself. Byte-identical when nothing is over-long.
    parsed.body = crate::edit_ops::normalize_table_delimiters(&parsed.body);
    // The canonical body tail is exactly one trailing newline —
    // trailing whitespace and blank lines never survive a write, so a
    // hand-edited dirty tail is normalized on the next write and the
    // managed-tail fold never wraps garbage.
    parsed.body = ensure_single_trailing_newline(&parsed.body);
    // The auto History list serializes tight — legacy loose
    // lists normalize on the next changed write.
    parsed.body = normalize_history_list(&parsed.body);
    let doc_sections = vault
        .doc_sections_config()
        .map_err(|error| DocError::Config(error.to_string()))?;
    let doc_type = current_doc
        .field_str("type")
        .unwrap_or_else(|| "doc".to_string());
    // Doc-format toggles (opt-in, `doc_sections:` config), in the same
    // order as create: heading renumbering first (the TOC reflects the
    // numbered titles), then the auto `## History` append, then the auto
    // `## Table of Contents` refresh — a section first created by this
    // write (the auto History on a doc that had none) is already indexed
    // by the TOC it regenerates, so consecutive writes cannot churn the
    // TOC. All three are no-op when the body is already in
    // the canonical shape (renumber is byte-stable, the TOC is replaced
    // in place), so a no-op write adds no history entry.
    if doc_sections.numbering_enabled(&doc_type) {
        parsed.body = crate::heading::renumber_headings(&parsed.body);
    }
    // A changed write appends an auto `## History` `- <ts> updated` entry
    // when the doc type's `doc_sections:` config enables it and the BODY
    // changed (same config-driven rule as create; a body-identical write
    // touches only the frontmatter block it was given). A
    // delimiter-normalization change counts as a body change.
    //
    // The entry's stamp and the `updated` field are the SAME stamp (the
    // managed pair is exact by construction; `nask vault doctor` asserts
    // it), so the two `now()` reads the earlier two-call pairing had are
    // gone. A frontmatter-only write moves NEITHER: `updated` is the stamp
    // of the last content revision, so the pair cannot drift on any
    // tool-written doc.
    //
    // The appended timestamp is monotonic against the
    // PRE-write body's own last History entry — never equal to it. The
    // canonical write path runs under the per-target flock with the
    // re-read current body (the seam's own guarantee), so serialized
    // same-doc writes that land in the same second still produce
    // distinct History timestamps; a duplicated same-second entry is
    // the stale-reappend signature the server must never emit.
    let body_changed = current_logical_body != parsed.body;
    let changed = body_changed || current_doc.doc.frontmatter != parsed.frontmatter;
    if !changed {
        // A byte-level no-op: the caller's document and the current one
        // agree, so the write path emits nothing — no re-stamp, no entry,
        // no normalization rewrite.
        return Ok(current_doc);
    }
    let mut stamp: Option<String> = None;
    if body_changed && doc_sections.enabled(&doc_type, crate::doc_sections::Section::History) {
        let at = next_history_timestamp(&current_logical_body);
        parsed.body = append_history_entry(&parsed.body, &format!("{at} updated"));
        stamp = Some(at);
    }
    if doc_sections.enabled(&doc_type, crate::doc_sections::Section::Toc)
        && let Some(with_toc) = crate::heading::insert_toc(&parsed.body)
    {
        parsed.body = with_toc;
    }
    parsed.body = crate::fold::fold_managed_tail(&parsed.body);
    let updated = match (body_changed, stamp) {
        // The auto History entry and the `updated` field ride one stamp.
        (true, Some(stamp)) => update_doc_auto_fields_at(
            &Doc {
                path: current_doc.path,
                doc: parsed,
            },
            &stamp,
        ),
        // A body change with history disabled still moves `updated` (the
        // field tracks content revisions), but there is no entry to pair.
        (true, None) => update_doc_auto_fields(&Doc {
            path: current_doc.path,
            doc: parsed,
        }),
        // A frontmatter-only write keeps `updated` where it was — equal to
        // the last History entry — so the pair stays exact.
        (false, _) => match current_doc.field_str("updated") {
            Some(updated) => update_doc_auto_fields_at(
                &Doc {
                    path: current_doc.path,
                    doc: parsed,
                },
                &updated,
            ),
            None => Doc {
                path: current_doc.path,
                doc: parsed,
            },
        },
    };
    Ok(updated)
}

/// Canonicalize an edited doc candidate in memory, without writing it.
///
/// The element-op gate uses this before persistence because some typed
/// transforms deliberately produce a temporary managed-tail intermediate:
/// replacing the inner `## Comments` section leaves the old enclosing
/// `</details>` outside that section range. [`prepare_doc_text`] unfolds and
/// refolds the complete tail, so validation must inspect this canonical
/// candidate rather than reject the transient unclosed wrapper.
///
/// The returned text is exactly the candidate [`write_doc_text_checked`]
/// prepares under its lock from the same current bytes. This helper performs
/// no I/O and exists only to make the validation frame explicit.
///
/// # Errors
///
/// Returns the same parse and configuration errors as [`prepare_doc_text`].
pub(crate) fn canonicalize_doc_text(
    vault: &Vault,
    path: &Path,
    current_text: &str,
    text: &str,
) -> Result<String, DocError> {
    prepare_doc_text(vault, path, current_text, text).map(|doc| doc.doc.to_markdown())
}

/// Replace a doc's body (everything after the frontmatter block) and
/// persist it, recomputing the auto fields exactly like
/// [`write_doc_text`]. The frontmatter block is preserved byte-for-byte;
/// the new body must parse as markdown.
///
/// # Errors
///
/// Same as [`write_doc_text`].
pub fn write_doc_body(vault: &Vault, id_or_path: &str, body: &str) -> Result<Doc, DocError> {
    let mut parsed = read_doc(vault, id_or_path)?.doc;
    parsed.body = body.to_string();
    write_doc_text(vault, id_or_path, &parsed.to_markdown())
}

/// Replace a doc body only when its current bytes match a caller version
/// token.
///
/// The outer read validates the caller's token, then the resolved
/// `current.path` is threaded into the inner writer so the lock and the
/// final version check bind to the same file the outer read inspected:
/// re-resolving the alias inside the inner writer would let a duplicate
/// stem or a concurrent rename bind the write to a different file (or
/// surface a false stale error against the wrong sibling).
///
/// # Errors
///
/// Same as [`write_doc_body`], plus [`DocError::Precondition`] when the
/// caller's token is absent or not current.
pub fn write_doc_body_checked(
    vault: &Vault,
    id_or_path: &str,
    expected_version: &str,
    body: &str,
) -> Result<Doc, DocError> {
    let current = read_doc(vault, id_or_path)?;
    validate_version(vault, &current, expected_version)?;
    let _lock = crate::edit_batch::lock_target_path(vault, &current.path)?;
    write_doc_body_checked_lockheld(vault, &current.path, expected_version, body)
}

/// The lock-held body of [`write_doc_body_checked`]: re-reads `path`,
/// validates the token, replaces the body, and writes the re-rendered
/// document through [`write_doc_text_with_version_lockheld`].
///
/// The caller already holds `path`'s file key and this writer must not
/// re-acquire it.
fn write_doc_body_checked_lockheld(
    vault: &Vault,
    path: &Path,
    expected_version: &str,
    body: &str,
) -> Result<Doc, DocError> {
    write_doc_body_checked_lockheld_with(vault, path, expected_version, body, None)
}

/// [`write_doc_body_checked_lockheld`] answered from the command's
/// register snapshot — the move's inbound batch takes this form.
fn write_doc_body_checked_lockheld_with(
    vault: &Vault,
    path: &Path,
    expected_version: &str,
    body: &str,
    register: Option<&crate::target::RegisterSnapshot>,
) -> Result<Doc, DocError> {
    let current = read_doc_at(path)?;
    validate_version(vault, &current, expected_version)?;
    let mut parsed = current.doc;
    parsed.body = body.to_string();
    write_doc_text_with_version_lockheld_with(
        vault,
        path,
        Some(expected_version),
        &parsed.to_markdown(),
        register,
    )
}

/// The result of converting one foreign doc into a nask doc.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub enum ImportOutcome {
    /// The file was converted (or would be, under dry-run).
    Converted {
        /// Frontmatter keys added or recomputed by the import.
        added: Vec<String>,
        /// Required body section headings inserted by the skeleton-only
        /// backfill (`--skeleton-only`) — never template prose; empty
        /// when none were added.
        sections_added: Vec<String>,
        /// The doc type the file was imported as: the declared type when
        /// it is known, else the schema default.
        doc_type: String,
        /// The path the document lives at after the import — the
        /// conversion path, unless the type's placement base relocated
        /// it. Under dry-run, the path it would live at.
        path: PathBuf,
        /// Where the document was before the relocation; `None` when the
        /// import did not move it.
        relocated_from: Option<PathBuf>,
    },
    /// The file was already a conformant nask doc: no conversion, but the
    /// import still places it under its type's base when it sits outside,
    /// and writes the `adr` field an ADR's number requires.
    AlreadyNote {
        /// The type's placement base, when the type has one — where a doc
        /// of the type belongs even when this import moved nothing.
        expected_base: Option<PathBuf>,
        /// The path the document lives at after the import.
        path: PathBuf,
        /// Where the document was before the relocation; `None` when the
        /// import did not move it.
        relocated_from: Option<PathBuf>,
        /// Frontmatter keys the import added or rewrote (`adr`).
        added: Vec<String>,
    },
    /// The path is already managed by a `managed_paths:` register entry, so
    /// the import has nothing to create and reports the management it
    /// found. The file is left byte-identical.
    AlreadyManaged,
}

/// Options of a doc import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::module_name_repetitions)]
pub struct ImportOptions {
    /// Print what would change without writing (nothing is written).
    pub dry_run: bool,
    /// Backfill the missing required sections of the doc type as bare
    /// HEADINGS — skeleton-only, never the template's placeholder prose
    /// (opt-in; the default preserves the body byte-for-byte). Only
    /// fires when the doc type is declared in the schema and its
    /// template resolves; required sections the template lacks stay
    /// missing (reported by lint/doctor).
    pub skeleton_only: bool,
    /// Import as the shape-free `raw` caliber: the file is managed
    /// without template conformance (no required sections, title
    /// optional). A different declared type is preserved verbatim as
    /// `original_type`; sections are never backfilled.
    pub raw: bool,
}

/// Why `path` (a markdown file under `docs/`) is not a nask doc, or
/// `None` when it is one. A nask doc parses, carries the required fields
/// and every auto field, and validates against the schema. Shared by
/// `nask doctor` (report-only finding) and `nask doc import` (no-op
/// detection).
///
/// # Errors
///
/// [`DocError::Io`] when the file cannot be read. Parse failures are
/// returned as a problem description so doctor can report them without
/// rewriting the foreign file.
/// The cheap field-presence checks of [`nask_doc_problem`] run on an
/// already-parsed document: why the frontmatter is not nask-shaped
/// (no frontmatter, missing mandatory `type`/`title`, missing auto
/// fields), or `None` when the checks pass. The schema validation
/// (declared type known, mandatory custom fields, issue value
/// constraints) is deliberately NOT part of this check — it stays in
/// [`nask_doc_problem`] for doctor/list and gates the convert path of
/// [`import_doc_opts`] (validate-on-convert). Pure in-memory: no disk
/// read, no re-parse.
///
/// `title` is required for classification iff the effective manifest of
/// the declared type requires it: an override declaring
/// `title: {kind: optional}` — or omitting `title` entirely
/// (shallow-replace) — classifies a title-less doc, consistent with
/// `validate_doc`. An unknown declared type stays title-required (it
/// fails schema validation anyway). `type` and the auto fields are hard
/// requirements (the invariant layer).
fn frontmatter_field_problem(doc: &Document, schema: &DocSchema) -> Option<String> {
    let Some(frontmatter) = doc.frontmatter.as_ref() else {
        return Some("no frontmatter".to_string());
    };

    if !non_empty_str(frontmatter, "type") {
        return Some("missing mandatory field: type".to_string());
    }
    let declared = frontmatter
        .get(Value::String("type".to_string()))
        .and_then(Value::as_str)
        .unwrap_or("");
    let title_required = schema.doc_types.get(declared).is_none_or(|doc_type| {
        doc_type
            .fields
            .get("title")
            .is_none_or(|spec| spec.kind == FieldKind::Mandatory)
    });
    if title_required && !non_empty_str(frontmatter, "title") {
        return Some("missing mandatory field: title".to_string());
    }
    let missing: Vec<&str> = AUTO_FIELDS
        .iter()
        .filter(|name| !auto_field_present(frontmatter, name))
        .copied()
        .collect();
    if !missing.is_empty() {
        return Some(format!("missing auto field(s): {}", missing.join(", ")));
    }
    None
}

/// Whether a frontmatter string field is present and non-empty.
fn non_empty_str(frontmatter: &Mapping, key: &str) -> bool {
    frontmatter
        .get(Value::String(key.to_string()))
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
}

/// The first conformance problem of the markdown file at `path`
/// (parse, frontmatter-field, or schema validation), as a human-readable
/// reason — [`None`] when the doc conforms. Used by `nask validate` and
/// import screening.
///
/// # Errors
///
/// [`DocError`] when the file cannot be read or a schema lookup fails.
pub fn nask_doc_problem(schema: &DocSchema, path: &Path) -> Result<Option<String>, DocError> {
    let text = fs::read_to_string(path)?;
    let doc = match Document::parse(&text) {
        Ok(doc) => doc,
        Err(error) => return Ok(Some(format!("parse error: {error}"))),
    };
    if let Some(problem) = frontmatter_field_problem(&doc, schema) {
        return Ok(Some(problem));
    }
    // The field checks above passed, so frontmatter is present and
    // `type` is a non-empty string — the lookups below cannot fail. The
    // re-check mirrors the helper's contract without panicking.
    let Some(frontmatter) = doc.frontmatter.as_ref() else {
        return Ok(Some("no frontmatter".to_string()));
    };
    let declared = frontmatter
        .get(Value::String("type".to_string()))
        .and_then(Value::as_str)
        .ok_or_else(|| SchemaError::InvalidValue {
            field: "type".to_string(),
            value: "not a string".to_string(),
        })?;
    if let Err(error) = schema::validate_doc(schema, declared, frontmatter) {
        return Ok(Some(format!("schema error: {error}")));
    }
    Ok(None)
}

/// Whether a [`nask_doc_problem`] reason describes a genuinely foreign
/// doc that `nask doc import` can convert. `false` for a nask-shaped
/// doc that only fails schema validation (e.g. a mandatory custom field
/// added to the schema after the doc was written): import no-ops on it
/// ([`ImportOutcome::AlreadyNote`] when the doc is hash-consistent) —
/// the fix is a frontmatter edit, which doctor surfaces.
#[must_use]
pub fn import_can_convert(reason: &str) -> bool {
    !reason.starts_with("schema error:")
}

/// Convert a foreign markdown file under `docs/` into a nask doc: add
/// the missing auto fields (`id` via the ids generator, `type`
/// from the schema default, `title` from the first heading or file name,
/// `created`/`updated`; a filled `updated` takes the body's last auto
/// `## History` entry stamp when the type enables History, so the managed
/// pair stays exact), preserve every existing frontmatter key and
/// value (round-trip), and keep the body byte-identical. Only
/// frontmatter changes — the body is never rewritten unless
/// `--skeleton-only` opts into the skeleton-only section backfill (or
/// `--raw` switches the doc to the shape-free caliber). The
/// obsolete derived keys (`content_hash`, `word_count`) written by
/// earlier nask versions are stripped; any other unknown key is
/// preserved. A converted doc whose type carries a placement base is
/// then relocated under that base (the move rewrites its inbound links);
/// a doc already beneath its base stays where it is.
///
/// Conversion is an explicit opt-in — `doctor --fix` never auto-converts.
/// With `dry_run`, nothing is written. Re-importing a conformant doc is a
/// no-op ([`ImportOutcome::AlreadyNote`]). See [`import_doc_opts`] for
/// the full option set.
///
/// # Errors
///
/// Same as [`import_doc_opts`].
pub fn import_doc(vault: &Vault, path: &Path, dry_run: bool) -> Result<ImportOutcome, DocError> {
    import_doc_opts(
        vault,
        path,
        ImportOptions {
            dry_run,
            skeleton_only: false,
            raw: false,
        },
    )
}

/// [`import_doc`] with a landing probe, for tests that observe the lock
/// lifetime across the relocation.
#[doc(hidden)]
pub fn import_doc_with_apply_hook_for_test(
    vault: &Vault,
    path: &Path,
    probe: &dyn Fn(&Path),
) -> Result<ImportOutcome, DocError> {
    let schema = load_schema(vault)?;
    import_doc_with_probe(
        vault,
        path,
        ImportOptions {
            dry_run: false,
            skeleton_only: false,
            raw: false,
        },
        &schema,
        Some(probe),
    )
}

/// Convert a foreign markdown file under `docs/` into a nask doc,
/// honoring [`ImportOptions`].
///
/// The default never touches the body (byte-for-byte preservation); with
/// `skeleton_only`, the missing required sections of the resolved doc
/// type are backfilled as bare headings (no template placeholder prose)
/// before the remaining auto fields are set and reported in
/// [`ImportOutcome::Converted::sections_added`]. With `raw`, the doc is
/// converted to the shape-free `raw` caliber instead (no sections).
///
/// A converted doc of a type with a placement base
/// ([`crate::config::doc_type_dir`]) is then relocated under that base;
/// the move rewrites inbound links through the same plan/apply cycle
/// `doc rename` uses. A doc already beneath its base — and an
/// already-conformant doc, which returns [`ImportOutcome::AlreadyNote`] —
/// stays where it is.
///
/// # Errors
///
/// - [`DocError::NotFound`] when `path` is outside `docs/` or not a
///   `*.md` file.
/// - [`DocError::Io`] when the file cannot be read or written.
/// - [`DocError::Parse`] when the document does not parse (malformed
///   frontmatter cannot be safely merged).
/// - [`DocError::Schema`] when the document declares an unknown doc
///   type, no default type exists, or the converted document still fails
///   validation.
pub fn import_doc_opts(
    vault: &Vault,
    path: &Path,
    opts: ImportOptions,
) -> Result<ImportOutcome, DocError> {
    let schema = load_schema(vault)?;
    import_doc_opts_with_schema(vault, path, opts, &schema)
}

/// Convert one foreign markdown file under `docs/` into a nask doc with
/// an already-loaded schema. The per-run schema cache: a batch loop
/// (CLI `doc import`, MCP `doc_import`) parses `.nask/schema.yaml` once
/// and reuses it for every file instead of re-reading/re-parsing it per
/// file. Semantics identical to [`import_doc_opts`]; see there for the
/// option and error contract.
///
/// # Errors
///
/// Same as [`import_doc_opts`], minus the schema-load failure (the
/// caller owns it).
pub fn import_doc_opts_with_schema(
    vault: &Vault,
    path: &Path,
    opts: ImportOptions,
    schema: &DocSchema,
) -> Result<ImportOutcome, DocError> {
    import_doc_with_probe(vault, path, opts, schema, None)
}

/// [`import_doc_opts_with_schema`] with an observation hook: `probe` runs
/// at the entry of the relocation's landing and again after the rename, so
/// a test can prove the transaction's keys are still held at both points.
#[expect(
    clippy::too_many_lines,
    reason = "one import narrative; the probe is a parameter, not a second path"
)]
fn import_doc_with_probe(
    vault: &Vault,
    path: &Path,
    opts: ImportOptions,
    schema: &DocSchema,
    probe: Option<&dyn Fn(&Path)>,
) -> Result<ImportOutcome, DocError> {
    // A register entry already manages the file in place: the report is
    // `already managed`, not the docs-tree miss an out-of-root path would
    // otherwise produce.
    if crate::target::register_membership(vault, path)
        == crate::target::RegisterMembership::Registered
    {
        return Ok(ImportOutcome::AlreadyManaged);
    }
    if !is_importable_path(vault, path) {
        return Err(DocError::NotFound(format!(
            "path is not an importable markdown file under docs/: {}",
            crate::graph::vault_relative_path(vault, path)
        )));
    }
    // A missing file is NotFound, named — not a bare I/O error (the
    // per-file import report and the MCP tool both surface the error
    // without the CLI's path wrapper).
    if !path.is_file() {
        return Err(DocError::NotFound(crate::graph::vault_relative_path(
            vault, path,
        )));
    }
    let text = fs::read_to_string(path)?;
    let doc = Document::parse(&text)?;

    // The frontmatter of the original file: foreign keys are preserved
    // verbatim; only missing/recomputed keys are written.
    let frontmatter = doc.frontmatter.as_ref();
    let existing_string = |fm: Option<&Mapping>, key: &str| {
        fm.and_then(|fm| fm.get(Value::String(key.to_string())))
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
    };

    // The doc type: `raw` (the explicit shape-free caliber) wins when
    // requested; otherwise a declared type wins when it is in the
    // schema, and a missing or UNKNOWN declared type falls back to the
    // schema default (`doc` in the default schema) so foreign docs with
    // partial frontmatter always import. A declared type that differs
    // from the target is preserved verbatim under `original_type` (see
    // below) instead of being discarded.
    let declared_type = existing_string(frontmatter, "type");
    let doc_type = if opts.raw {
        "raw".to_string()
    } else {
        match declared_type.as_deref() {
            Some(declared) if schema.doc_types.contains_key(declared) => declared.to_string(),
            _ => default_doc_type(schema)?,
        }
    };

    let mut current = text;
    let mut added: Vec<String> = Vec::new();
    let mut sections_added: Vec<String> = Vec::new();

    // Optional section backfill: the default preserves the body
    // byte-for-byte; `--skeleton-only` inserts the missing required
    // sections as bare headings — never the template's placeholder prose.
    // Runs before the auto-field pass. Sections the template lacks are
    // not fabricated.
    if opts.skeleton_only && schema.doc_types.contains_key(&doc_type) {
        let old_headings: Vec<String> = parse::flat_headings(&doc.body)
            .iter()
            .map(|heading| heading.title.clone())
            .collect();
        if let Ok(source) = template::resolve_template(vault, &doc_type)
            && let Some(backfilled) =
                conformance::backfill_missing_sections(schema, &doc_type, &current, &source)
        {
            current = backfilled;
            let parsed = Document::parse(&current)?;
            sections_added = parse::flat_headings(&parsed.body)
                .iter()
                .map(|heading| heading.title.clone())
                .filter(|title| {
                    !old_headings
                        .iter()
                        .any(|old| old.eq_ignore_ascii_case(title))
                })
                .collect();
        }
    }

    // No-op detection on the *original* state, cheap-first: the
    // field-presence checks run on the in-hand document — no second
    // disk read, no re-parse (the old path re-read the file inside
    // `nask_doc_problem`). Full schema validation is deferred to the
    // convert path below (validate-on-convert): a doc whose cheap checks
    // pass is AlreadyNote even when a mandatory custom field is missing
    // (schema drift after the doc was written) — `nask lint`/`nask
    // doctor` surface that. (A conformant doc whose required sections
    // were missing — e.g. created with a body override — proceeds when
    // the backfill actually added them.)
    // A pending `--raw` caliber switch also forces the convert path: an
    // otherwise-conformant doc of another type is not a no-op when the
    // caller explicitly asked for shape-free management.
    let raw_type_change = opts.raw && declared_type.as_deref() != Some("raw");
    if sections_added.is_empty()
        && !raw_type_change
        && frontmatter_field_problem(&doc, schema).is_none()
    {
        return already_note_outcome(vault, path, &doc_type, opts.dry_run, probe);
    }

    // Re-parse the working text (the backfill may have extended it) and
    // fill the missing frontmatter keys.
    let working = Document::parse(&current)?;
    let working_fm = working.frontmatter.as_ref();
    let now = issue::now_rfc3339();

    let title = existing_string(working_fm, "title").unwrap_or_else(|| {
        first_heading(&working.body).unwrap_or_else(|| {
            path.file_stem()
                .and_then(OsStr::to_str)
                .unwrap_or("doc")
                .to_string()
        })
    });
    if existing_string(working_fm, "title").is_none() {
        set_import_key(&mut current, "title", string(&title), &mut added)?;
    }
    if existing_string(working_fm, "type").is_none() {
        set_import_key(&mut current, "type", string(&doc_type), &mut added)?;
    } else if declared_type.as_deref() != Some(doc_type.as_str()) {
        // The declared type differs from the target (an unknown type's
        // fallback, or a `--raw` caliber switch): the target type is
        // written in place and the original value survives verbatim as
        // `original_type` (a custom key — schema validation ignores
        // unknown keys), so no information is lost. The rewrite is
        // reported in `added`.
        if existing_string(working_fm, "original_type").is_none()
            && let Some(original) = declared_type.as_deref()
        {
            set_import_key(&mut current, "original_type", string(original), &mut added)?;
        }
        current = parse::set_frontmatter_key(&current, "type", string(&doc_type))?;
        if !added.iter().any(|key| key == "type") {
            added.push("type".to_string());
        }
    }
    // research-note category fallback: a research note with
    // a type but no category lands in the default category
    // (`projects`, the create convention). The file itself does NOT
    // move — `doc category set` is the tool that relocates docs.
    if doc_type == "research-note" && existing_string(working_fm, "category").is_none() {
        set_import_key(&mut current, "category", string("projects"), &mut added)?;
    }
    // An id must be the one canonical vault id, and it must not already
    // name another document: a foreign file's `id:` survives only when it
    // is both shape-valid and unclaimed. Anything else is re-minted, so
    // `doc import` never creates a duplicate id or a borrowed address.
    let existing_id = existing_string(working_fm, "id");
    let mut id_is_usable = existing_id
        .as_deref()
        .is_some_and(|id| is_valid_id(vault, id));
    if id_is_usable && let Some(id) = existing_id.as_deref() {
        id_is_usable = !id_claimed_by_another(vault, id, path)?;
    }
    if !id_is_usable {
        let id = crate::ids::generate_unique_id(
            vault,
            &format!("{doc_type}:{title}:{now}:{}", crate::ids::fresh_salt()),
        )?;
        if existing_id.is_some() {
            current = parse::set_frontmatter_key(&current, "id", string(&id))?;
            if !added.iter().any(|key| key == "id") {
                added.push("id".to_string());
            }
        } else {
            set_import_key(&mut current, "id", string(&id), &mut added)?;
        }
    }
    if existing_string(working_fm, "created").is_none() {
        set_import_key(&mut current, "created", string(&now), &mut added)?;
    }
    if existing_string(working_fm, "updated").is_none() {
        // A filled `updated` pairs with the doc's own last auto History
        // entry when the type manages one: the import keeps the body
        // byte-for-byte, so the last entry's stamp IS the last content
        // revision's — and `nask vault doctor` asserts that equality. A
        // type without the History toggle, or a body with no parseable
        // entry, keeps the `now` fallback (outside the check's scope).
        let history_enabled = vault
            .doc_sections_config()
            .map_err(|error| DocError::Config(error.to_string()))?
            .enabled(&doc_type, crate::doc_sections::Section::History);
        let filled = if history_enabled {
            let logical_body = crate::fold::unfold_managed_tail(&working.body);
            last_history_timestamp(&logical_body).unwrap_or(now)
        } else {
            now
        };
        set_import_key(&mut current, "updated", string(&filled), &mut added)?;
    }

    // Strip the obsolete derived keys (content_hash, word_count) that
    // earlier nask versions wrote. Any other unknown key survives
    // untouched.
    let mut final_text = current;
    final_text = parse::remove_frontmatter_key(&final_text, "content_hash")?;
    final_text = parse::remove_frontmatter_key(&final_text, "word_count")?;
    // The body is preserved byte-for-byte EXCEPT the tail —
    // the serializer owns it, so a foreign file ending with blank lines
    // or whitespace is normalized on import.
    final_text = ensure_single_trailing_newline(&final_text);

    // The converted document must be a valid nask doc.
    let final_doc = Document::parse(&final_text)?;
    let final_fm = final_doc
        .frontmatter
        .as_ref()
        .ok_or_else(|| SchemaError::MissingMandatory("frontmatter".to_string()))?;
    schema::validate_doc(schema, &doc_type, final_fm).map_err(DocError::Schema)?;

    // The relocation is planned and LOCKED before the conversion write:
    // a collision refuses with the source untouched, and the transaction
    // holds its whole key set across the write, the inbound batch and the
    // move. An ADR's number is resolved inside that same lock, so the
    // field the write carries is the number the name will carry. A dry run
    // plans the destination without locking or writing.
    let (path, relocated_from) = if opts.dry_run {
        let (planned, relocated_from, adr) = planned_import_location(vault, path, &doc_type)?;
        note_adr_field(
            adr.as_ref().is_some_and(|identity| identity.writes_field),
            &mut added,
        );
        (planned, relocated_from)
    } else {
        let relocation = PreparedRelocation::prepare(vault, path, &doc_type)?;
        let mut text = final_text;
        if let Some(identity) = relocation.as_ref().and_then(PreparedRelocation::adr)
            && identity.writes_field
        {
            text = parse::set_frontmatter_key(&text, "adr", string(&identity.number))?;
            note_adr_field(identity.writes_field, &mut added);
            // The key the lock resolved changes the document the schema
            // sees, so the converted text is validated again before it is
            // written.
            let with_adr = Document::parse(&text)?;
            let frontmatter = with_adr
                .frontmatter
                .as_ref()
                .ok_or_else(|| SchemaError::MissingMandatory("frontmatter".to_string()))?;
            schema::validate_doc(schema, &doc_type, frontmatter).map_err(DocError::Schema)?;
        }
        // The converted document is written through the shared
        // atomic writer (same-dir temp → sync_all → rename) — a direct
        // `fs::write` would bypass the write_atomic class — with the
        // relocation's keys held.
        crate::edit_batch::write_atomic(path, &text)?;
        match relocation {
            Some(relocation) => {
                let target = relocation.target().to_path_buf();
                relocation.apply(vault, probe)?;
                (target, Some(path.to_path_buf()))
            }
            None => (path.to_path_buf(), None),
        }
    };
    Ok(ImportOutcome::Converted {
        added,
        sections_added,
        doc_type,
        path,
        relocated_from,
    })
}

/// The reported location of a dry-run import: the relocation target when a
/// move is planned, else the current path, plus the ADR identity the move
/// would weld on.
fn planned_import_location(
    vault: &Vault,
    path: &Path,
    doc_type: &str,
) -> Result<(PathBuf, Option<PathBuf>, Option<AdrImportIdentity>), DocError> {
    let Some(planned) = import_relocation_target(vault, path, doc_type)? else {
        return Ok((path.to_path_buf(), None, None));
    };
    let adr = adr_import_identity(vault, path, doc_type, AdrMovement::Import)?;
    let target = match &adr {
        Some(identity) => planned
            .parent()
            .map(|base| base.join(&identity.file_name))
            .unwrap_or(planned),
        None => planned,
    };
    Ok((target, Some(path.to_path_buf()), adr))
}

/// Record the `adr` field the import writes, once.
fn note_adr_field(writes_field: bool, added: &mut Vec<String>) {
    if writes_field && !added.iter().any(|key| key == "adr") {
        added.push("adr".to_string());
    }
}

/// The `AlreadyNote` outcome: the doc is already conformant, so no
/// conversion runs — but a doc sitting outside its type's base is still
/// placed under it through the same locked move a converting import uses,
/// so a re-run can never strand it.
fn already_note_outcome(
    vault: &Vault,
    path: &Path,
    doc_type: &str,
    dry_run: bool,
    probe: Option<&dyn Fn(&Path)>,
) -> Result<ImportOutcome, DocError> {
    let expected_base = crate::config::PlacementTable::load(vault).dir(doc_type);
    let mut added: Vec<String> = Vec::new();
    let (path, relocated_from) = if dry_run {
        let (planned, relocated_from, adr) = planned_import_location(vault, path, doc_type)?;
        note_adr_field(
            adr.as_ref().is_some_and(|identity| identity.writes_field),
            &mut added,
        );
        (planned, relocated_from)
    } else {
        match PreparedRelocation::prepare(vault, path, doc_type)? {
            Some(relocation) => {
                let target = relocation.target().to_path_buf();
                // A conformant ADR that names its number keeps the field;
                // one that carries none gains it, and the write lands under
                // the transaction's source key.
                if relocation
                    .adr()
                    .is_some_and(|identity| identity.writes_field)
                    && let Some(number) = relocation.adr_number()
                {
                    let text = fs::read_to_string(path)?;
                    let with_adr = parse::set_frontmatter_key(&text, "adr", string(number))?;
                    crate::edit_batch::write_atomic(path, &with_adr)?;
                    note_adr_field(true, &mut added);
                }
                relocation.apply(vault, probe)?;
                (target, Some(path.to_path_buf()))
            }
            None => (path.to_path_buf(), None),
        }
    };
    Ok(ImportOutcome::AlreadyNote {
        expected_base,
        path,
        relocated_from,
        added,
    })
}

/// The destination an import relocates to: the document's type has a
/// placement base and the file sits outside it. `None` keeps the file where
/// it is. A declaration the config cannot honour refuses the import before
/// any write.
fn import_relocation_target(
    vault: &Vault,
    path: &Path,
    doc_type: &str,
) -> Result<Option<PathBuf>, DocError> {
    let placement = crate::config::PlacementTable::load(vault);
    // A declaration the config cannot honour refuses the write before the
    // built-in base is considered: reads may fall back, a relocation may
    // not.
    if let Some(reason) = placement.refusal(doc_type) {
        return Err(DocError::Config(reason));
    }
    let Some(base) = placement.dir(doc_type) else {
        return Ok(None);
    };
    if path.starts_with(&base) {
        return Ok(None);
    }
    let Some(name) = path.file_name() else {
        return Ok(None);
    };
    // The relocation target runs the same containment guard as an explicit
    // destination, with the docs root as its containment root; the guarded
    // form is the path the move, its locks and its key use.
    let relative = base.strip_prefix(vault.docs_dir()).map_err(|_| {
        DocError::Config(format!(
            "the declared placement {} does not resolve under the docs root {}",
            crate::graph::vault_relative_path(vault, &base),
            crate::graph::vault_relative_path(vault, &vault.docs_dir())
        ))
    })?;
    let docs_root = docs_route_root(vault)?;
    let resolved = guard_contained_directory(vault, &docs_root, relative, &base, "docs root")?;
    Ok(Some(resolved.join(name)))
}

/// The identity one ADR import writes: the number the document keeps (or
/// gains) and the file name the marker is welded into.
pub(crate) struct AdrImportIdentity {
    /// The canonical number, `ADR-NNNN`.
    number: String,
    /// The destination file name: the source's own stem, with the canonical
    /// marker welded on.
    file_name: String,
    /// Whether the frontmatter must gain or replace the `adr` key.
    writes_field: bool,
}

/// Which move reads an ADR identity: the refusal's recovery sentence names
/// the operation the caller can retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdrMovement {
    /// An import converting a document into the vault.
    Import,
    /// A rename relocating a document that is already a node.
    Rename,
}

impl AdrMovement {
    /// The recovery clause a refusal appends: the command the caller re-runs.
    const fn retry(self) -> &'static str {
        match self {
            Self::Import => "then import it again",
            Self::Rename => "then rename it again",
        }
    }
}

/// The ADR identity one import writes, or `None` when the document is not
/// an ADR. `doc_type` decides: the number space belongs to the `adr` type,
/// so a knowledge-base document that happens to be called `ADR-0003-x.md`
/// is not enrolled in it.
///
/// The claim, in order: the file name's marker, then the `adr` field; two
/// claims that disagree refuse, and a source that claims none takes the
/// next free number. A claim another document already holds refuses —
/// numbers are identity, never renumbered. `max + 1` over the whole docs
/// tree is the allocator the create uses; the caller holds the destination
/// directory's lock across this call and the write, so a concurrent writer
/// landing in that directory waits, but allocation scans the docs tree
/// while the held key is the destination directory — a concurrent writer
/// landing in another directory can therefore allocate the same number.
fn adr_import_identity(
    vault: &Vault,
    source: &Path,
    doc_type: &str,
    movement: AdrMovement,
) -> Result<Option<AdrImportIdentity>, DocError> {
    if doc_type != "adr" {
        return Ok(None);
    }
    let name = source
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| DocError::NotFound(crate::graph::vault_relative_path(vault, source)))?;
    let text = fs::read_to_string(source)?;
    let document = Document::parse(&text)?;
    let field_raw = document
        .frontmatter
        .as_ref()
        .and_then(|frontmatter| frontmatter.get(Value::String("adr".to_string())))
        .and_then(Value::as_str)
        .map(str::to_string);
    let name_claim = adr_number_from_file_name(name).and_then(|number| adr_number_value(&number));
    let field_claim = field_raw.as_deref().and_then(adr_number_value);
    let claim = match (name_claim, field_claim) {
        (Some(from_name), Some(from_field)) if from_name != from_field => {
            return Err(create_refusal(
                vault,
                source,
                format!(
                    "names ADR number {} in its file name and ADR number {} in its adr \
                     field: one document carries one number — make the two agree, or remove \
                     the adr field",
                    adr_number_label(from_name),
                    adr_number_label(from_field)
                ),
            ));
        }
        (Some(number), _) | (None, Some(number)) => Some(number),
        (None, None) => None,
    };
    // The ledger is every OTHER document's claims: the source's own claim
    // must not refuse it. The comparison is canonical because the ledger
    // walks the docs root while the source carries its resolved write path,
    // so a string equality would treat the document as its own holder.
    let claims: Vec<AdrClaim> = adr_claims(vault)?
        .into_iter()
        .filter(|claim| !same_destination(&claim.path, source))
        .collect();
    let number = if let Some(number) = claim {
        if let Some(holder) = claims.iter().find(|claim| claim.numbers.contains(&number)) {
            return Err(create_refusal(
                vault,
                source,
                format!(
                    "claims ADR number {}, which {} already holds: give this document a \
                     number no other document claims, {}",
                    adr_number_label(number),
                    crate::graph::vault_relative_path(vault, &holder.path),
                    movement.retry()
                ),
            ));
        }
        number
    } else {
        let highest = claims
            .iter()
            .flat_map(|claim| claim.numbers.iter().copied())
            .max()
            .unwrap_or(0);
        highest.saturating_add(1)
    };
    let canonical = adr_number_label(number);
    let file_name = if name_claim.is_some() {
        // The name already wears a marker: canonicalise its case and keep
        // the rest of the caller's stem verbatim.
        format!("ADR-{}", &name[4..])
    } else {
        let stem = source
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| DocError::NotFound(crate::graph::vault_relative_path(vault, source)))?;
        format!("{canonical}-{stem}.md")
    };
    let writes_field = field_raw.as_deref() != Some(canonical.as_str());
    Ok(Some(AdrImportIdentity {
        number: canonical,
        file_name,
        writes_field,
    }))
}

/// The canonical label one number is written and named with.
pub(crate) fn adr_number_label(number: u32) -> String {
    format!("ADR-{number:04}")
}

/// The sentence stating a file-name / `adr`-field number disagreement and
/// its repair; the rename refusal and the lint finding share it.
pub(crate) fn adr_disagreement_message(from_name: u32, from_field: u32) -> String {
    format!(
        "names ADR number {} in its file name and ADR number {} in its adr field: \
         one document carries one number — make the two agree, or remove the adr field",
        adr_number_label(from_name),
        adr_number_label(from_field)
    )
}

/// A relocation planned and locked, held across the caller's conversion
/// write: the destination check, the inbound plan and the transaction's
/// whole key set are settled before any byte is written, so a collision
/// refuses with the source untouched and a re-run can never strand a
/// converted doc outside its base.
struct PreparedRelocation {
    source: PathBuf,
    target: PathBuf,
    old_rel: String,
    plan: MovePlan,
    register: crate::target::RegisterSnapshot,
    /// The ADR identity the move welds into the destination name, when the
    /// document is an ADR; resolved under the destination directory's lock.
    adr: Option<AdrImportIdentity>,
    /// The destination directory's key, held before every file key.
    _directory_lock: fs::File,
    /// The transaction's whole ordered key set, held to the end.
    _locks: Vec<fs::File>,
}

impl PreparedRelocation {
    /// Plan and lock the move of `source` under its type's base; `None`
    /// when the file already sits there. A declaration the config cannot
    /// honour refuses here, before any write.
    fn prepare(vault: &Vault, source: &Path, doc_type: &str) -> Result<Option<Self>, DocError> {
        let Some(planned) = import_relocation_target(vault, source, doc_type)? else {
            return Ok(None);
        };
        let target_parent = planned
            .parent()
            .ok_or_else(|| DocError::NotFound(crate::graph::vault_relative_path(vault, &planned)))?
            .to_path_buf();
        // The destination directory's lock comes FIRST. An ADR number is
        // allocated by a scan-then-write over the whole docs tree while
        // this key covers the destination directory only, so a concurrent
        // import or create landing in another directory can allocate the
        // same number.
        let directory_lock = crate::edit_batch::lock_target_path(vault, &target_parent)?;
        let adr = adr_import_identity(vault, source, doc_type, AdrMovement::Import)?;
        let target = match &adr {
            Some(identity) => target_parent.join(&identity.file_name),
            None => planned,
        };
        // An occupied destination refuses before the plan; the authoritative
        // check runs again under the transaction's locks.
        if target.exists() {
            return Err(DocError::Exists(crate::graph::vault_relative_path(
                vault, &target,
            )));
        }
        let register = crate::target::RegisterSnapshot::load(vault);
        let old_rel = graph_normalize_path(vault, source);
        let new_rel = graph_normalize_path(vault, &target);
        let plan = plan_inbound_rewrites(vault, &register, &old_rel, &new_rel)?;
        let locks = lock_move_transaction(vault, source, &target, &plan)?;
        if target.exists() {
            return Err(DocError::Exists(crate::graph::vault_relative_path(
                vault, &target,
            )));
        }
        let _ = new_rel;
        Ok(Some(Self {
            source: source.to_path_buf(),
            target,
            old_rel,
            plan,
            register,
            adr,
            _directory_lock: directory_lock,
            _locks: locks,
        }))
    }

    /// The path the move lands at.
    fn target(&self) -> &Path {
        &self.target
    }

    /// The ADR identity the move welds on, when the document is an ADR.
    const fn adr(&self) -> Option<&AdrImportIdentity> {
        self.adr.as_ref()
    }

    /// The number the document keeps or gains, when it is an ADR.
    fn adr_number(&self) -> Option<&str> {
        self.adr.as_ref().map(|identity| identity.number.as_str())
    }

    /// Apply the prepared move: the inbound batch, then the move itself.
    /// Every failure after the batch is reported as the partial move it
    /// leaves.
    fn apply(self, vault: &Vault, probe: Option<&dyn Fn(&Path)>) -> Result<(), DocError> {
        let Self {
            source,
            target,
            old_rel,
            plan,
            register,
            adr: _,
            // The guards are bound to this scope, so they live until the
            // function returns: the inbound batch, the destination check,
            // `create_dir_all` and the rename all run under the key set
            // `prepare` acquired.
            _directory_lock,
            _locks,
        } = self;
        if let Some(probe) = probe {
            probe(&target);
        }
        let planned = plan.rewrites.len();
        apply_inbound_rewrites_locked(
            vault,
            &plan.rewrites,
            Some(&register),
            &old_rel,
            &plan.forward_targets,
        )
        .map_err(|error| inbound_batch_error(vault, &source, &target, planned, error))?;
        let target_parent = target
            .parent()
            .ok_or_else(|| DocError::NotFound(crate::graph::vault_relative_path(vault, &target)))?;
        let inbound = InboundProgress {
            written: planned,
            planned,
        };
        let completed = if planned > 0 {
            vec![MovePhase::InboundRewrites]
        } else {
            Vec::new()
        };
        fs::create_dir_all(target_parent).map_err(|cause| {
            partial_move_error(
                vault,
                &source,
                &target,
                inbound,
                completed.clone(),
                DocError::Io(cause),
            )
        })?;
        if target.exists() {
            return Err(partial_move_error(
                vault,
                &source,
                &target,
                inbound,
                completed,
                DocError::Exists(crate::graph::vault_relative_path(vault, &target)),
            ));
        }
        fs::rename(&source, &target).map_err(|cause| {
            partial_move_error(
                vault,
                &source,
                &target,
                inbound,
                completed,
                DocError::Io(cause),
            )
        })?;
        if let Some(probe) = probe {
            probe(&target);
        }
        Ok(())
    }
}

/// Convert one foreign markdown file under `docs/` into a nask doc,
/// enforcing the caller-supplied `expected_version` ONLY when the
/// conversion rewrites an existing nask doc (frontmatter drift detected
/// or required-section backfill triggered). The fresh-conversion path —
/// a foreign file with no frontmatter / not a nask doc — needs no caller
/// version because the freshly generated artifact IS the version; an
/// empty token is allowed there (an explicit force-style bypass is
/// forbidden for new creation).
///
/// The version preflight reads the file in its current state and
/// validates the caller token against [`Doc::version`]; the inner
/// [`import_doc_opts_with_schema`] runs unchanged. The preflight is
/// redundant on the `dry_run` path (no byte on disk is touched) but
/// still applied so the CLI/MCP error model is uniform — a stale caller
/// fails the same way whether or not it would have written.
///
/// An empty `expected_version` on the overwrite path is rejected as
/// the typed `precondition_required` class ([`DocError::Precondition`])
/// — the same loud shape as [`crate::issue::IssueError::Precondition`].
///
/// # Errors
///
/// Same as [`import_doc_opts_with_schema`], plus
/// [`DocError::Precondition`] with the typed `precondition_required`
/// class when `expected_version` is empty on the overwrite path, or the
/// `precondition_failed` class when the caller's token does not match
/// the current on-disk doc.
pub fn import_doc_opts_with_schema_checked(
    vault: &Vault,
    path: &Path,
    opts: ImportOptions,
    expected_version: &str,
) -> Result<ImportOutcome, DocError> {
    // Foreign-file fresh conversion: the artifact IS the version, so an
    // empty caller token is allowed. A truly foreign file (no frontmatter
    // or no `type`) needs no caller version because the freshly
    // generated artifact IS the version.
    //
    // The version is required ONLY on the overwrite path — a file that
    // already parses as a conformant nask doc AND has detected drift
    // (cheap frontmatter field problem). A conformant re-import is a
    // no-op (`AlreadyNote`) and needs no caller version (no write
    // happens); a force-style bypass is forbidden for new creation,
    // and an `AlreadyNote` is the no-creation case.
    if path.is_file() {
        let on_disk = fs::read_to_string(path)?;
        let schema = load_schema(vault)?;
        // Detect the convert path: a file with frontmatter whose
        // `type` is set AND that has a cheap frontmatter field
        // problem is the existing-nask-doc-with-drift overwrite path.
        // A truly foreign file (no `type` field, parse failure) goes
        // through fresh conversion and needs no version. A
        // conformant doc (no cheap problem) is `AlreadyNote` and needs
        // no version.
        let needs_caller_version = match Document::parse(&on_disk) {
            Ok(parsed) => {
                let has_type = parsed.frontmatter.as_ref().is_some_and(|fm| {
                    fm.get(Value::String("type".to_string()))
                        .and_then(Value::as_str)
                        .is_some_and(|value| !value.trim().is_empty())
                });
                // The convert path needs caller version only when the
                // doc is an existing nask doc AND has detected drift.
                has_type && frontmatter_field_problem(&parsed, &schema).is_some()
            }
            // A parse failure is foreign; the convert path will
            // surface the parse error with the usual loud message.
            Err(_) => false,
        };
        if needs_caller_version {
            let current = read_doc(vault, &path.display().to_string())?;
            if expected_version.is_empty() {
                return Err(DocError::Precondition(
                    crate::mutation::PreconditionError::required(
                        &crate::graph::vault_relative_path(vault, path),
                    ),
                ));
            }
            validate_version(vault, &current, expected_version)?;
        }
    }
    // Delegate to the canonical writer.
    let schema = load_schema(vault)?;
    import_doc_opts_with_schema(vault, path, opts, &schema)
}

/// Import one docs-tree file, refusing a declared type the route cannot
/// honour.
///
/// A docs-tree document's type lives in the file's own frontmatter — the
/// route adds it when it is missing — and `raw` selects the shape-free
/// caliber. A declared type therefore has no meaning here, and accepting it
/// would report a type the file does not carry.
///
/// # Errors
///
/// [`DocError::ImportTypeRoute`] when `requested_type` is present, plus every
/// error of [`import_doc_opts_with_schema_checked`].
pub fn import_frontmatter_entry(
    vault: &Vault,
    path: &Path,
    opts: ImportOptions,
    requested_type: Option<&str>,
    expected_version: &str,
) -> Result<ImportOutcome, DocError> {
    if requested_type.is_some() {
        return Err(DocError::ImportTypeRoute {
            path: crate::graph::vault_relative_path(vault, path),
        });
    }
    import_doc_opts_with_schema_checked(vault, path, opts, expected_version)
}

// ── Entry creation: the register route ──────────────────────────────────
//
// Import means "make this file a nask doc"; where the file sits decides how
// that is stored. A file inside the docs tree takes the frontmatter route
// above. A file outside both content roots takes the register route: one
// literal key in `managed_paths:`, written through the config patch class,
// with the file left byte-identical. The route is a property of the path,
// and every result reports it, so a caller never has to know which storage
// applies before naming the operation.

/// Which storage route one import takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportRoute {
    /// A docs-tree file: the frontmatter import.
    Frontmatter,
    /// A file outside the content roots: a `managed_paths:` register entry.
    Register,
}

impl ImportRoute {
    /// The stable wire label (`frontmatter` or `register`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Frontmatter => "frontmatter",
            Self::Register => "register",
        }
    }
}

/// The resolved target of one import input: the file and the route its
/// location selects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportTarget {
    /// The file the input names.
    pub path: PathBuf,
    /// The storage route the file's location selects.
    pub route: ImportRoute,
}

/// The vault-relative paths one import can land: every unimported Markdown
/// file under the docs tree that an import can convert, plus every
/// register-route Markdown file under the vault root that passes the
/// register entry boundary and is not already registered.
///
/// The register-route walk visits real directories only (a symlinked
/// component is never followed), skips the configured content roots and
/// nask's storage trees, and keeps hidden user directories such as
/// `.github/`. Each candidate is re-checked through the register entry
/// boundary, so this enumeration and [`import_register_entry`] agree on
/// what counts as an entry. Paths are vault-relative, sorted, and
/// deduplicated.
///
/// # Errors
///
/// [`DocError::Io`] when a directory walk or the docs listing fails to read
/// the filesystem, and the schema/config errors of [`list_docs`].
pub fn import_candidates(vault: &Vault) -> Result<Vec<String>, DocError> {
    let register = DocRegister::load(vault);
    let report = list_docs_with_register(vault, &register, None)?;
    let mut paths: Vec<String> = report
        .unimported
        .iter()
        .filter(|doc| import_can_convert(&doc.reason))
        .map(|doc| crate::graph::vault_relative_path(vault, &doc.path))
        .collect();
    let roots = crate::storage::StorageRoots::for_vault(vault);
    let root = crate::vault::comparison_form(&vault.root);
    let docs = crate::vault::comparison_form(&vault.docs_dir());
    let issues = crate::vault::comparison_form(&vault.issues_dir());
    let mut found = Vec::new();
    collect_register_markdown(&roots, &root, &docs, &issues, &mut found)?;
    for path in found {
        let spelled = in_vault_spelling(vault, &path);
        if register.is_registered(&spelled) {
            continue;
        }
        if validate_entry_path(vault, &spelled).is_ok() {
            paths.push(crate::graph::vault_relative_path(vault, &spelled));
        }
    }
    paths.sort_unstable();
    paths.dedup();
    Ok(paths)
}

/// Recursively collect `.md` regular files under `dir` for the register
/// route, skipping symlinked components, the configured content roots, and
/// nask's storage trees. Hidden user directories stay eligible: a register
/// entry may name `.github/CONTRIBUTING.md`.
fn collect_register_markdown(
    roots: &crate::storage::StorageRoots,
    dir: &Path,
    docs: &Path,
    issues: &Path,
    out: &mut Vec<PathBuf>,
) -> Result<(), DocError> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.starts_with(docs) || path.starts_with(issues) || roots.is_storage(&path) {
            continue;
        }
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_register_markdown(roots, &path, docs, issues, out)?;
        } else if file_type.is_file() && path.extension().is_some_and(|extension| extension == "md")
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Resolve one import input to the file it names and the route that file
/// takes.
///
/// The input is one path — no globs, no directories, no recursion — and it
/// may be spelled vault-root-relative (`README.md`,
/// `.github/CONTRIBUTING.md`), `./`-qualified (the explicit path leg) or
/// absolutely. A bare docs-relative spelling keeps its historic meaning:
/// when the vault-root-relative file does not exist, the input is completed
/// against the docs tree. When both spellings name a file and they are two
/// different files, the input is refused rather than silently picking one.
///
/// The route follows the file's location: inside the docs tree it is the
/// frontmatter import; outside both content roots it is a register entry;
/// inside the issues tree, nask's own storage or the documents' derived
/// trees it is refused, because none of those is an importable document.
///
/// # Errors
///
/// [`DocError::EntryPath`] for a glob, an empty input, a `..` component, a
/// storage path, an issue, or a path outside the vault root;
/// [`DocError::NotFound`] when the input names no file.
pub fn resolve_import(vault: &Vault, input: &str) -> Result<ImportTarget, DocError> {
    let trimmed = input.trim();
    let refuse = |reason: String| DocError::EntryPath {
        path: trimmed.to_string(),
        reason,
    };
    if trimmed.is_empty() {
        return Err(refuse("an empty input names no file".to_string()));
    }
    // A pattern is not a path. The test is grounded in the tree rather than
    // in the characters: a file whose own name carries a bracket is a file,
    // and only an input that names no file can be the pattern form.
    if trimmed
        .chars()
        .any(|character| matches!(character, '*' | '?' | '[' | ']' | '{' | '}'))
        && !names_a_file(vault, trimmed)
    {
        return Err(refuse(
            "is a glob: one import names one path, never a pattern".to_string(),
        ));
    }
    if has_parent_component(Path::new(trimmed)) {
        return Err(refuse(
            "names a .. component: an import path is one vault-root-relative path".to_string(),
        ));
    }
    let path = resolve_import_file(vault, trimmed)?;
    let route = import_route_for(vault, &path, trimmed)?;
    Ok(ImportTarget { path, route })
}

/// Resolve the file one import input names, refusing a two-file spelling
/// rather than picking one.
fn resolve_import_file(vault: &Vault, input: &str) -> Result<PathBuf, DocError> {
    let refuse = |reason: String| DocError::EntryPath {
        path: input.to_string(),
        reason,
    };
    let candidate = Path::new(input);
    if candidate.is_absolute() {
        let root = fs::canonicalize(&vault.root)?;
        if !candidate.exists() {
            // One spelling was tried and the surface already names it, so
            // the miss states what was checked rather than repeating the
            // input.
            return Err(DocError::NotFound(
                "no file at the absolute path".to_string(),
            ));
        }
        let canonical = fs::canonicalize(candidate)?;
        if !canonical.starts_with(&root) {
            return Err(refuse(format!(
                "is outside the vault root {}",
                vault.root.display()
            )));
        }
        return Ok(in_vault_spelling(vault, &canonical));
    }
    // A `./`-qualified input is the explicit path leg: it is the
    // vault-root-relative path and never also a docs-relative name. It
    // answers a missing file the same way the bare spelling does.
    if let Some(relative) = input.strip_prefix("./") {
        let path = vault.root.join(relative);
        if fs::symlink_metadata(&path).is_err() && !ancestor_is_not_directory(&vault.root, relative)
        {
            return Err(DocError::NotFound(format!("no file at {relative}")));
        }
        return Ok(path);
    }
    let relative = input;
    let root_candidate = vault.root.join(relative);
    let docs_candidate = vault.docs_dir().join(strip_docs_prefix(vault, relative));
    let root_exists = fs::symlink_metadata(&root_candidate).is_ok();
    let docs_exists = fs::symlink_metadata(&docs_candidate).is_ok();
    match (root_exists, docs_exists) {
        (true, true) if !same_entry(&root_candidate, &docs_candidate) => Err(refuse(format!(
            "names two files: {relative} and {} — name one by its path",
            crate::graph::vault_relative_path(vault, &docs_candidate)
        ))),
        (true, _) => Ok(root_candidate),
        (false, true) => Ok(docs_candidate),
        // No file at either spelling. When a component on the way to the
        // root candidate exists and is not a directory, the entry walk is
        // the surface that can name it, so the candidate is returned and
        // the entry validation refuses it.
        (false, false) if ancestor_is_not_directory(&vault.root, relative) => Ok(root_candidate),
        // The surface already names the input it was called with, so the
        // miss names the spellings that were tried and nothing else.
        (false, false) => Err(DocError::NotFound(format!(
            "no file at {relative} or {}",
            crate::graph::vault_relative_path(vault, &docs_candidate)
        ))),
    }
}

/// Whether a non-final component of `relative` exists under `root` and is
/// not a directory — the `ENOTDIR` shape an entry walk reports by name.
fn ancestor_is_not_directory(root: &Path, relative: &str) -> bool {
    let components: Vec<&str> = relative.split('/').collect();
    let mut current = root.to_path_buf();
    for component in components.iter().take(components.len().saturating_sub(1)) {
        current = current.join(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if !metadata.file_type().is_dir() => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

/// Whether the input names a file at either spelling it can take, with the
/// literal characters read as a name rather than as a pattern.
fn names_a_file(vault: &Vault, input: &str) -> bool {
    let candidate = Path::new(input);
    if candidate.is_absolute() {
        return candidate.exists();
    }
    let relative = input.strip_prefix("./").unwrap_or(input);
    fs::symlink_metadata(vault.root.join(relative)).is_ok()
        || fs::symlink_metadata(vault.docs_dir().join(strip_docs_prefix(vault, relative))).is_ok()
}

/// Whether two existing entries are one file — the same path spelled
/// twice, or a hard link.
fn same_entry(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (fs::canonicalize(left), fs::canonicalize(right)),
            (Ok(left), Ok(right)) if left == right
        )
}

/// The register key a path inside the vault derives: the canonical,
/// vault-relative spelling with redundant components dropped.
///
/// The key is the name the file really has on disk, never the caller's
/// spelling of it. A file that exists canonicalises to its on-disk name; a
/// path whose file is gone — a stale entry — is derived from the deepest
/// existing ancestor's canonical form joined with the remaining literal
/// components, so the removal side can name it in either spelling. `None`
/// when the path is not inside the vault root.
fn entry_key_from_path(vault: &Vault, path: &Path) -> Option<String> {
    let resolved = resolve_existing_prefix(path)?;
    let canonical_root = fs::canonicalize(&vault.root).ok()?;
    let relative = resolved.strip_prefix(&canonical_root).ok()?;
    let components: Vec<&str> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    if components.is_empty() {
        return None;
    }
    Some(components.join("/"))
}

/// `path` with every directory that exists canonicalised and the components
/// that do not exist appended literally. The one spelling rule both key
/// derivation and containment read, and the rule every path-keyed lock
/// renders through ([`crate::edit_batch`]), so one file has one lock file
/// whatever spelling a caller used.
pub(crate) fn resolve_existing_prefix(path: &Path) -> Option<PathBuf> {
    if let Ok(canonical) = fs::canonicalize(path) {
        return Some(canonical);
    }
    let mut ancestor = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !ancestor.exists() {
        tail.push(ancestor.file_name()?.to_os_string());
        ancestor = ancestor.parent()?.to_path_buf();
    }
    let mut rebuilt = fs::canonicalize(&ancestor).ok()?;
    for name in tail.iter().rev() {
        rebuilt.push(name);
    }
    Some(rebuilt)
}

/// The lexical key of a path below the vault root, with `.` and empty
/// components dropped. Used for the entry walk, which must see the caller's
/// path before anything is canonicalised — that is how a symlinked component
/// is caught rather than resolved away.
fn lexical_entry_key(vault: &Vault, path: &Path) -> Result<String, DocError> {
    let relative = path.strip_prefix(&vault.root).map_err(|_| {
        entry_refusal(
            vault,
            path,
            format!("is outside the vault root {}", vault.root.display()),
        )
    })?;
    let components: Vec<&str> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    if components.is_empty() {
        return Err(entry_refusal(
            vault,
            path,
            "names the vault root, not a file".to_string(),
        ));
    }
    Ok(components.join("/"))
}

/// A route refusal: why a path is none of the import's business.
enum ImportRouteRefusal {
    Storage(&'static str),
    Issue,
}

impl ImportRouteRefusal {
    fn into_error(self, input: &str) -> DocError {
        let reason = match self {
            Self::Storage(component) => format!(
                "is inside nask's own storage ({component}): a storage path is never a document"
            ),
            Self::Issue => {
                "is inside the issues tree: an issue is an issue record, not an imported document"
                    .to_string()
            }
        };
        DocError::EntryPath {
            path: input.to_string(),
            reason,
        }
    }
}

/// The route `path` takes, or the refusal that says why it takes none.
fn import_route_for(vault: &Vault, path: &Path, input: &str) -> Result<ImportRoute, DocError> {
    let relative = crate::graph::vault_relative_path(vault, path);
    if let Some(component) = rejected_entry_component(vault, &relative) {
        return Err(ImportRouteRefusal::Storage(component).into_error(input));
    }
    if under_canonical(path, &vault.docs_dir()) {
        return Ok(ImportRoute::Frontmatter);
    }
    if under_canonical(path, &vault.issues_dir()) {
        return Err(ImportRouteRefusal::Issue.into_error(input));
    }
    Ok(ImportRoute::Register)
}

/// Whether `path` lies under `root`, compared through canonical forms so a
/// symlinked vault root cannot make a content-root path look external.
fn under_canonical(path: &Path, root: &Path) -> bool {
    let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let canonical_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canonical_path.starts_with(crate::target::normalize_verbatim(&canonical_root))
}

/// The rejected storage component of a vault-relative path, when it has
/// one — the shared root-qualified set, never a second copy of it.
fn rejected_entry_component(vault: &Vault, relative: &str) -> Option<&'static str> {
    let path = vault.root.join(relative);
    let tree = StorageTree::containing(vault, &path)?;
    Some(tree.component(vault, &path))
}

/// Why an entry-creation path failed one of the boundary clauses.
fn entry_refusal(vault: &Vault, path: &Path, reason: String) -> DocError {
    DocError::EntryPath {
        path: crate::graph::vault_relative_path(vault, path),
        reason,
    }
}

/// The register key of a path inside the vault, after the clauses that
/// need no register context: `.md`, a regular file by `symlink_metadata`,
/// every component below the root real and a directory, no `..`, canonical
/// containment, outside both content roots, and outside the storage set.
fn validate_entry_path(vault: &Vault, path: &Path) -> Result<String, DocError> {
    if has_parent_component(path) {
        return Err(entry_refusal(
            vault,
            path,
            "names a .. component: an entry path is one vault-root-relative path".to_string(),
        ));
    }
    let lexical = lexical_entry_key(vault, path)?;
    if path.extension().is_none_or(|extension| extension != "md") {
        return Err(entry_refusal(
            vault,
            path,
            "is not a Markdown file: an entry names one .md file".to_string(),
        ));
    }
    walk_entry_path(vault, path, &lexical)?;
    if under_canonical(path, &vault.docs_dir()) {
        return Err(entry_refusal(
            vault,
            path,
            "is inside the docs tree, which takes the frontmatter import".to_string(),
        ));
    }
    if under_canonical(path, &vault.issues_dir()) {
        return Err(entry_refusal(
            vault,
            path,
            "is inside the issues tree: an issue is an issue record, not an imported document"
                .to_string(),
        ));
    }
    if let Some(component) = rejected_entry_component(vault, &lexical) {
        return Err(entry_refusal(
            vault,
            path,
            format!(
                "is inside nask's own storage ({component}): a storage path is never a document"
            ),
        ));
    }
    let canonical_root = fs::canonicalize(&vault.root)?;
    let canonical = fs::canonicalize(path)?;
    if !canonical.starts_with(&canonical_root) {
        return Err(entry_refusal(
            vault,
            path,
            format!(
                "does not resolve inside the vault root {}",
                vault.root.display()
            ),
        ));
    }
    // The key is what the filesystem reports, not what the caller typed: a
    // redundant component or a case variant never reaches the register.
    entry_key_from_path(vault, path).ok_or_else(|| {
        entry_refusal(
            vault,
            path,
            format!(
                "does not resolve inside the vault root {}",
                vault.root.display()
            ),
        )
    })
}

/// Walk every component of an entry path below the vault root: each one
/// must exist, be real (`symlink_metadata`), and be a directory except the
/// last, which must be a regular file.
fn walk_entry_path(vault: &Vault, path: &Path, key: &str) -> Result<(), DocError> {
    let components: Vec<&str> = key.split('/').collect();
    let mut current = vault.root.clone();
    for (index, component) in components.iter().enumerate() {
        let last = index + 1 == components.len();
        let exact = current.join(component);
        let metadata = fs::symlink_metadata(&exact)
            .map_err(|_| entry_refusal(vault, path, format!("does not exist: {component}")))?;
        if metadata.file_type().is_symlink() {
            let reason = if last {
                format!("is a symlink: an entry is a regular file, never a link ({component})")
            } else {
                format!(
                    "has a symlinked component below the vault root ({component}): every \
                     directory between the file and the root must be real"
                )
            };
            return Err(entry_refusal(vault, path, reason));
        }
        if last {
            if metadata.file_type().is_dir() {
                return Err(entry_refusal(
                    vault,
                    path,
                    format!("names a directory ({component}), not a document"),
                ));
            }
            if !metadata.file_type().is_file() {
                return Err(entry_refusal(
                    vault,
                    path,
                    format!("is not a regular file ({component})"),
                ));
            }
            return Ok(());
        }
        if !metadata.file_type().is_dir() {
            return Err(entry_refusal(
                vault,
                path,
                format!("has an ancestor that is not a directory ({component})"),
            ));
        }
        current = exact;
    }
    Ok(())
}

/// One document a bare spelling can reach, with the spelling that names it
/// unambiguously.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StemCandidate {
    /// The candidate class.
    pub class: StemCandidateClass,
    /// The candidate as the vault addresses it: its path for a document,
    /// its id for an issue.
    pub reference: String,
    /// The spelling that names this candidate and no other.
    pub escape: String,
}

/// The classes a bare spelling can reach.
///
/// The first two are the document classes a stem collision is usually about;
/// the last three are the id legs a name lookup consults, in its own order.
/// The id legs answer the same question the resolver asks, so the report
/// names every document the bare spelling now cites, not only the files that
/// share the stem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StemCandidateClass {
    /// A docs-tree document at any depth.
    DocsTreeDoc,
    /// A resolvable register key at any depth.
    RegisterKey,
    /// A live issue id.
    LiveIssue,
    /// An archived issue id.
    ArchivedIssue,
    /// A docs-tree document whose frontmatter id equals the stem.
    DocFrontmatterId,
}

impl StemCandidateClass {
    /// The stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DocsTreeDoc => "docs_tree",
            Self::RegisterKey => "register_key",
            Self::LiveIssue => "live_issue",
            Self::ArchivedIssue => "archived_issue",
            Self::DocFrontmatterId => "doc_frontmatter_id",
        }
    }
}

/// What the bare spelling of a collided stem resolves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BareSpelling {
    /// Two or more documents, no id among them: the bare spelling is a
    /// loud ambiguity and a path names one document.
    Ambiguous,
    /// An issue id owns the bare spelling: the citation resolves, and the
    /// document is named by its path.
    ResolvesCitation(String),
}

/// The candidates an entry's stem collides with: everything the bare
/// spelling of that stem can reach, in the classes a name lookup consults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StemCollision {
    /// The shared file stem.
    pub stem: String,
    /// Every candidate, in the order the report emits the classes:
    /// docs-tree documents, register keys, the live issue id, the archived
    /// issue id, then docs-tree documents whose frontmatter id is the stem.
    /// An archived issue is reported only when no live issue carries that
    /// id — the live record shadows it.
    pub candidates: Vec<StemCandidate>,
    /// What the bare spelling resolves now that the entry exists.
    pub bare_spelling: BareSpelling,
}

/// The outcome of one register-route import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterImportOutcome {
    /// The entry was written (or, under a dry run, would be written).
    Registered {
        /// The register key the entry declares.
        key: String,
        /// The declared type.
        declared_type: String,
        /// The candidates the new entry's stem collides with, when it has
        /// any. Computed after the entry was written, so the importing file
        /// is in its own candidate set.
        collision: Option<StemCollision>,
        /// Why the collision report could not be computed, when it could
        /// not. The entry is complete either way: the report is an adjunct
        /// to a write that has already happened, so its failure is stated
        /// rather than rendered as a failed import.
        collision_error: Option<String>,
    },
    /// The register already declares the path with the same declared type;
    /// nothing was written.
    AlreadyManaged,
    /// The register already declared the path under another type; the
    /// entry's value was updated to the requested type (or, under a dry
    /// run, would be). The file is untouched.
    Updated {
        /// The register key the entry declares.
        key: String,
        /// The new declared type.
        declared_type: String,
        /// The type the entry declared before the update.
        previous_type: String,
    },
}

/// Make one out-of-root file a managed document: validate the entry path,
/// write the register record, and report the ambiguity the entry creates.
///
/// The file is never opened for writing: its bytes, its frontmatter and its
/// mode are untouched. The register record is the document's identity, and
/// the config patch that writes it takes the config file's lock, re-reads
/// under it and replaces one literal key, so a concurrent writer serialises
/// rather than being overwritten.
///
/// # Errors
///
/// [`DocError::EntryPath`] for a path that fails a boundary clause,
/// [`DocError::Schema`] with [`SchemaError::UnknownDocType`] when the
/// requested type is not declared, [`DocError::Config`] when the register
/// patch is rejected, and [`DocError::Io`] when the file or the config
/// cannot be read.
pub fn import_register_entry(
    vault: &Vault,
    path: &Path,
    opts: ImportOptions,
    requested_type: Option<&str>,
    annotations: &[crate::tool_filter::ToolAnnotation],
) -> Result<RegisterImportOutcome, DocError> {
    let key = validate_entry_path(vault, path)?;
    if opts.skeleton_only {
        return Err(entry_refusal(
            vault,
            path,
            "the body of an in-place file is never written, so section backfill does not apply"
                .to_string(),
        ));
    }
    let requested = requested_type.unwrap_or(crate::config::REGISTER_DEFAULT_TYPE);
    // The schema is the authority on declared types: a name it does not
    // declare is refused with the valid set before anything is written.
    let schema = load_schema(vault)?;
    if !schema.doc_types.contains_key(requested) {
        let mut valid: Vec<String> = schema.doc_types.keys().cloned().collect();
        valid.sort();
        return Err(DocError::Schema(SchemaError::UnknownDocType {
            requested: requested.to_string(),
            valid,
        }));
    }
    let text =
        crate::config::read_text(vault).map_err(|error| DocError::Config(error.to_string()))?;
    let register = crate::config::managed_paths_register(&text);
    if let Some(entry) = register.get(&key) {
        if entry.declared_type == requested {
            return Ok(RegisterImportOutcome::AlreadyManaged);
        }
        let previous_type = entry.declared_type.clone();
        if !opts.dry_run {
            crate::config_edit::set_managed_path(vault, &key, requested, annotations)
                .map_err(|error| DocError::Config(error.to_string()))?;
        }
        return Ok(RegisterImportOutcome::Updated {
            key,
            declared_type: requested.to_string(),
            previous_type,
        });
    }
    // The registered file must read as a document on every surface, so the
    // candidate is parsed before the entry exists — the same precondition
    // the docs-tree route applies.
    let text = fs::read_to_string(path)?;
    if let Err(error) = crate::parse::Document::parse(&text) {
        return Err(entry_refusal(
            vault,
            path,
            format!("would not read as a document ({error})"),
        ));
    }
    // A file that already carries its own frontmatter block at byte 0 has
    // a second identity: nask would own a metadata block it did not write.
    // The check is position-aware — a `---` block anywhere else (a fenced
    // example) is body content.
    if let Some(first_key) = frontmatter_block_key(path)? {
        return Err(entry_refusal(
            vault,
            path,
            format!(
                "carries a frontmatter block at byte 0 ({first_key}): two identities in one \
                 file — remove the block and import in place, or keep the document in the docs \
                 tree"
            ),
        ));
    }
    if let Some(existing) = register
        .keys()
        .find(|existing| existing.eq_ignore_ascii_case(&key))
    {
        return Err(entry_refusal(
            vault,
            path,
            format!(
                "differs only by ASCII case from the registered key {existing}: two keys that \
                 differ only by ASCII case cannot both be registered"
            ),
        ));
    }
    if let Some(reason) = entry_gitignored_reason(vault, &key) {
        return Err(entry_refusal(
            vault,
            path,
            format!(
                "is gitignored ({reason}); the register is committed and the file is not — track \
                 the file, or leave it unmanaged"
            ),
        ));
    }
    if !opts.dry_run {
        crate::config_edit::set_managed_path(vault, &key, requested, annotations)
            .map_err(|error| DocError::Config(error.to_string()))?;
    }
    // Computed after the entry exists, so the importing file is in its own
    // candidate set and the report describes the state the user now has.
    // The write has happened by this point, so a report failure is stated
    // as a degraded report, never as a failed import.
    let (collision, collision_error) = match stem_collision(vault, &key, opts.dry_run) {
        Ok(collision) => (collision, None),
        Err(error) => (None, Some(error.to_string())),
    };
    Ok(RegisterImportOutcome::Registered {
        key,
        declared_type: requested.to_string(),
        collision,
        collision_error,
    })
}

/// The first key of the file's own frontmatter block, when it has one at
/// byte 0. An opener that never closes is the unterminated class: the file
/// would not read as a document anywhere, and the caller refuses it.
fn frontmatter_block_key(path: &Path) -> Result<Option<String>, DocError> {
    Ok(frontmatter_block_key_of_text(&fs::read_to_string(path)?)?)
}

/// The first key of the frontmatter block at byte 0 of `text`, when it has
/// one. The check is position-aware — a `---` block anywhere else is body
/// content.
fn frontmatter_block_key_of_text(text: &str) -> Result<Option<String>, ParseError> {
    let (raw, _) = crate::parse::split_frontmatter_raw(text)?;
    Ok(raw.map(|block| {
        block
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .and_then(|line| line.split(':').next())
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .unwrap_or("frontmatter")
            .to_string()
    }))
}

/// The ignore rule that hides `key`, when git reports one.
fn entry_gitignored_reason(vault: &Vault, key: &str) -> Option<String> {
    crate::hygiene::git_ignore_source(&vault.root, key).or_else(|| {
        (crate::hygiene::git_ignored(&vault.root, key) == Some(true))
            .then(|| "an ignore rule".to_string())
    })
}

/// Everything the bare spelling of `key`'s stem reaches once `key` is
/// registered. `None` when nothing else shares the stem.
///
/// Under a dry run the entry is not yet on disk, so the importing file is
/// added to the register class by hand: the report then describes the state
/// the write would create.
fn stem_collision(
    vault: &Vault,
    key: &str,
    prospective: bool,
) -> Result<Option<StemCollision>, DocError> {
    let Some(stem) = Path::new(key).file_stem().and_then(OsStr::to_str) else {
        return Ok(None);
    };
    let tier = crate::target::stem_tier(vault, stem).map_err(DocError::Resolve)?;
    // One spelling for every path the report names: the register key the
    // path derives, which is what a reader can type on any platform.
    let spelling = |path: &Path| {
        entry_key_from_path(vault, path)
            .unwrap_or_else(|| crate::graph::vault_relative_path(vault, path))
    };
    let mut register: Vec<String> = tier.register.iter().map(|path| spelling(path)).collect();
    if prospective && !register.iter().any(|existing| existing == key) {
        register.push(key.to_string());
        register.sort();
    }
    let mut candidates = Vec::new();
    for path in &tier.docs_tree {
        let reference = spelling(path);
        candidates.push(StemCandidate {
            class: StemCandidateClass::DocsTreeDoc,
            reference: reference.clone(),
            escape: reference,
        });
    }
    for reference in &register {
        candidates.push(StemCandidate {
            class: StemCandidateClass::RegisterKey,
            reference: reference.clone(),
            escape: format!("./{reference}"),
        });
    }
    // The id legs, each carrying the source it was read from. The tier
    // ranks live before archived and has already dropped an archived record
    // a live one shadows, so this loop never infers a class from the id
    // value.
    for (class, id) in [
        (StemCandidateClass::LiveIssue, tier.live_issue.as_deref()),
        (
            StemCandidateClass::ArchivedIssue,
            tier.archived_issue.as_deref(),
        ),
    ]
    .into_iter()
    .filter_map(|(class, id)| id.map(|id| (class, id)))
    {
        candidates.push(StemCandidate {
            class,
            reference: id.to_string(),
            escape: id.to_string(),
        });
    }
    // The third id leg: a docs-tree document whose frontmatter id is this
    // name. The document is named by its path — the id is the ambiguous
    // spelling — so the escape is the path.
    for path in &tier.doc_id {
        let reference = spelling(path);
        candidates.push(StemCandidate {
            class: StemCandidateClass::DocFrontmatterId,
            reference: reference.clone(),
            escape: reference,
        });
    }
    if candidates.len() < 2 {
        return Ok(None);
    }
    // The consequence follows the ranked leg that owns the bare spelling —
    // live issue, then archived issue, then the documents carrying the id —
    // and the doc-id leg resolves only when exactly one document carries
    // it.
    let bare_spelling = match tier.live_issue.or(tier.archived_issue) {
        Some(id) => BareSpelling::ResolvesCitation(id),
        None if tier.doc_id.len() == 1 => BareSpelling::ResolvesCitation(stem.to_string()),
        None => BareSpelling::Ambiguous,
    };
    Ok(Some(StemCollision {
        stem: stem.to_string(),
        candidates,
        bare_spelling,
    }))
}

/// The entry `doc unmanage` removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmanageReport {
    /// The register key that was removed.
    pub key: String,
    /// The declared type the entry carried.
    pub declared_type: String,
    /// The file the entry named; it is left byte-identical.
    pub path: PathBuf,
}

/// Remove one path from the register, leaving the file byte-identical.
///
/// This is the inverse of the register-route import. The input is the same
/// path grammar the import takes, plus the explicit `./` form; a stale entry
/// — one whose file is gone — is removable too, because removing it is the
/// whole remedy. The register is the only thing written.
///
/// # Errors
///
/// [`DocError::EntryPath`] for an input that names no register key,
/// [`DocError::NotFound`] when the register declares no entry for it,
/// [`DocError::Config`] when the patch is rejected, and [`DocError::Io`]
/// when the config cannot be read.
pub fn unmanage_doc(
    vault: &Vault,
    input: &str,
    annotations: &[crate::tool_filter::ToolAnnotation],
) -> Result<UnmanageReport, DocError> {
    let key = unmanage_key(vault, input)?;
    let text =
        crate::config::read_text(vault).map_err(|error| DocError::Config(error.to_string()))?;
    let register = crate::config::managed_paths_register(&text);
    let Some(entry) = register.get(&key) else {
        return Err(DocError::NotFound(format!(
            "the managed_paths register in nask.yaml declares no entry for {key}"
        )));
    };
    let declared_type = entry.declared_type.clone();
    crate::config_edit::remove_managed_path(vault, &key, annotations)
        .map_err(|error| DocError::Config(error.to_string()))?;
    Ok(UnmanageReport {
        path: vault.root.join(&key),
        key,
        declared_type,
    })
}

/// The register key one unmanage input names: the same path grammar the
/// import takes, without requiring the file to exist.
fn unmanage_key(vault: &Vault, input: &str) -> Result<String, DocError> {
    let refuse = |reason: String| DocError::EntryPath {
        path: input.to_string(),
        reason,
    };
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(refuse("an empty input names no entry".to_string()));
    }
    if has_parent_component(Path::new(trimmed)) {
        return Err(refuse(
            "names a .. component: an entry path is one vault-root-relative path".to_string(),
        ));
    }
    let relative = trimmed.strip_prefix("./").unwrap_or(trimmed);
    let candidate = Path::new(relative);
    // An absolute input is decided on the path the filesystem reports, and a
    // file that is gone is resolved under its deepest existing ancestor — a
    // stale entry is exactly the case this op exists for, so a missing file
    // must not be mistaken for an outside path.
    let absolute = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        vault.root.join(candidate)
    };
    let canonical_root = fs::canonicalize(&vault.root)?;
    let inside = resolve_existing_prefix(&absolute)
        .is_some_and(|resolved| resolved.starts_with(&canonical_root));
    if !inside {
        return Err(refuse(format!(
            "is outside the vault root {}",
            vault.root.display()
        )));
    }
    entry_key_from_path(vault, &absolute)
        .ok_or_else(|| refuse("names the vault root, not a file".to_string()))
}

/// The result of a category change: the file's path before and after the
/// move. `from == to` when the doc already lived in the requested
/// category (a no-op).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct CategoryChange {
    /// The file's path before the move.
    pub from: PathBuf,
    /// The file's path after the move.
    pub to: PathBuf,
    /// The landed document's rendered markdown, as the final writer
    /// produced it: a caller never re-reads after the commit.
    pub text: String,
    /// The landed document's version token — the retry token.
    pub version: String,
    /// The vault-relative, `/`-separated paths the inbound plan rewrote.
    /// The verification report is built from this set — the transaction's
    /// own coverage, not a second graph snapshot. Empty on the in-place
    /// arms, which repoint nothing.
    pub rewritten: Vec<String>,
    /// The plan's protected account: the vault-relative paths that carry
    /// at least one reference the move may not rewrite inside a managed
    /// History or Comments span — including the moved document itself, at
    /// its old path, when a forward destination in its body is protected.
    /// Such a reference is never rewritten, so the report counts the file
    /// among the unresolved ones — alongside any rewritten reference the
    /// same file may also carry (the account is per file, not exclusive).
    pub skipped: Vec<String>,
    /// Whether any rewrite ran through the managed writer — a nask doc or
    /// a live issue, whose auto-managed frontmatter fields and History the
    /// writer owns. A plan that touches plain Markdown only reports
    /// `false`: those rewrites change link bytes alone.
    pub managed_write: bool,
    /// The register view this command answered from. The report's
    /// protected account confirms its candidates against this snapshot, so
    /// one command reads `nask.yaml` exactly once — never once per node,
    /// and never a second time at report assembly.
    pub register: crate::target::RegisterSnapshot,
    /// The forward destinations the move wrote whose targets could not be
    /// re-confirmed after the commit: `<vault-relative target>: <reason>`
    /// entries. The pre-commit revalidation runs under the holds; this is
    /// its post-commit twin, so a relocation by an unkeyed writer in the
    /// window is reported rather than claimed clean. Empty when every
    /// target held or the plan carried none.
    pub stale_forward_targets: Vec<String>,
}

/// Read the frontmatter `category` of a research-note doc.
///
/// # Errors
///
/// - [`DocError::NotFound`] when nothing matches `id_or_path`.
/// - [`DocError::CategoryType`] when the doc is not a research-note.
/// - [`DocError::Schema`] when the doc has no `category` value (the
///   field is mandatory for research-note docs).
pub fn doc_category(vault: &Vault, id_or_path: &str) -> Result<String, DocError> {
    let doc = read_doc(vault, id_or_path)?;
    let doc_type = doc.field_str("type").unwrap_or_default();
    if doc_type != "research-note" {
        return Err(DocError::CategoryType(doc_type));
    }
    doc.field_str("category")
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| DocError::Schema(SchemaError::MissingMandatory("category".to_string())))
}

/// The one owner of a move transaction's key sequence for every landing
/// arm: one ordered list — the ascending path block (source, destination,
/// planned inbound paths, forward path targets) then the ascending issue
/// block (planned inbound issues, forward issue targets) — acquired once
/// and held to the end of the caller's scope.
///
/// The single owner exists so the three arms cannot order the passes
/// differently; the single list makes the class precedence an artifact a
/// unit test pins, never a convention. A path key is never acquired after
/// an issue key: a forward member joins the pass its class already owns.
fn lock_move_transaction(
    vault: &Vault,
    source: &Path,
    destination: &Path,
    plan: &MovePlan,
) -> std::io::Result<Vec<fs::File>> {
    let keys = crate::edit_batch::move_transaction_keys(
        source,
        destination,
        &plan.rewrites,
        &plan.forward_targets,
    );
    crate::edit_batch::lock_keys_sorted(vault, &keys)
}

/// Set the frontmatter `category` of a research-note doc and move the
/// file into `docs/research/<category>/` (keeping the filename).
///
/// The move is the point of the operation: the category subdir IS the
/// category, so a category change relocates the doc. The frontmatter is
/// updated through the canonical write path (auto fields refreshed,
/// auto History entry per the type rule). Every inbound reference the move
/// can relocate is rewritten, and the moved body's own source-relative
/// markdown destinations are re-anchored against its destination — a body
/// that travels must not keep destinations that read from its old
/// directory.
///
/// Category names must be a single safe path segment: non-empty, no
/// whitespace, no `/` or `\`, no `..`, no leading dot. Any safe name is
/// allowed (parity with `doc create --category`, which accepts new
/// categories freely; `projects` is the default when unset).
///
/// A refusal leaves zero side effects: the category-updated bytes are
/// computed before the inbound-link rewrites and the move, so a
/// frontmatter the canonical re-render cannot represent faithfully is
/// refused with the file untouched. A doc already at the target path is
/// completed (the frontmatter category written) — only a doc whose path
/// AND frontmatter already agree is a no-op.
///
/// The destination directory's flock (`research/<category>` — the name
/// namespace the move lands in) is held from before the destination
/// check. After the plan, the transaction acquires its whole key set as
/// ONE ordered list — one ascending path pass (the source file, the
/// destination file, every planned inbound path, and the moved body's
/// forward path targets) then one ascending issue pass (the planned
/// inbound issues and the moved body's forward issue targets) — and holds
/// it to the end; the source is re-read under it, the batch revalidates
/// the forward targets before its first write, and the writers inside the
/// transaction never re-acquire a held key.
///
/// # Errors
///
/// - [`DocError::NotFound`] when nothing matches `id_or_path`.
/// - [`DocError::CategoryType`] when the doc is not a research-note.
/// - [`DocError::InvalidCategory`] when `category` is not a safe subdir
///   name.
/// - [`DocError::Exists`] when the target path already holds a file.
/// - [`DocError::ReanchorTargetChanged`] when a forward destination's
///   target is no longer the node it named when the move was planned.
/// - [`DocError::InboundSourceMoved`] when a planned inbound issue source
///   has left the path the plan read it from — the move writes nothing and
///   names the file and both locations.
/// - [`DocError::InboundSourceNotCanonical`] when a planned inbound issue
///   source sits where the plan read it but its own writer derives a
///   different canonical location — the move writes nothing; settle the
///   issue's location and run the move again.
/// - [`DocError::Io`] / [`DocError::Parse`] on filesystem or parse
///   failures.
pub fn set_doc_category(
    vault: &Vault,
    id_or_path: &str,
    category: &str,
) -> Result<CategoryChange, DocError> {
    set_doc_category_with(vault, id_or_path, category, &|| {})
}

/// Test-only seam exposing the unchecked category move with a hook run
/// after the plan's graph scan and before its first file read — the window
/// a concurrent move opens.
#[doc(hidden)]
pub fn set_doc_category_with_hook_for_test(
    vault: &Vault,
    id_or_path: &str,
    category: &str,
    after_scan: &dyn Fn(),
) -> Result<CategoryChange, DocError> {
    set_doc_category_with(vault, id_or_path, category, after_scan)
}

#[expect(
    clippy::too_many_lines,
    reason = "one linear transaction: plan, lock, batch, land, write"
)]
fn set_doc_category_with(
    vault: &Vault,
    id_or_path: &str,
    category: &str,
    after_scan: &dyn Fn(),
) -> Result<CategoryChange, DocError> {
    // One register read for the command: the subject's own resolution and
    // every membership question below — the refusal, the inbound-span
    // decision, the plan's candidates — are answered from this snapshot.
    let register = crate::target::RegisterSnapshot::load(vault);
    let doc = read_doc_with(vault, id_or_path, &register)?;
    // A registered file has no category: its path is its identity, and a
    // category move would relocate it on the strength of a field it does
    // not carry. Refused before the type check and before any write.
    refuse_registered_relocation_with(
        vault,
        &register,
        RegisteredRelocation::Category,
        &doc_target(&doc),
    )?;
    let doc_type = doc.field_str("type").unwrap_or_default();
    if doc_type != "research-note" {
        return Err(DocError::CategoryType(doc_type));
    }
    validate_category(category)?;
    // The move lands in `research/<category>`: acquire the destination
    // directory's flock first (the name namespace the file lands in —
    // directory keys precede file keys), and hold it across the
    // destination check and the move.
    let target_dir = vault.docs_dir().join("research").join(category);
    let dir_lock = crate::edit_batch::lock_target_path(vault, &target_dir)?;
    let file_name = doc
        .path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| DocError::NotFound(crate::graph::vault_relative_path(vault, &doc.path)))?;
    let target = target_dir.join(file_name);
    // Compute the category-updated candidate BEFORE any side effect: the
    // frontmatter rewrite can be refused (a lossy render), and a refusal
    // must leave the vault untouched — no inbound rewrite, no move. This
    // candidate serves the in-place arm; the move path recomputes it from
    // the re-read under the file-key pass.
    if target == doc.path {
        let text = read_move_source_text(vault, &doc.path)?;
        let with_category = parse::set_frontmatter_key(&text, "category", string(category))?;
        // The file already sits at the category's home: the op is
        // complete only when the frontmatter agrees. A stale or absent
        // category must still be written (the retry completes the
        // operation) — the path alone must never short-circuit to Ok.
        // The in-place write takes no directory key and acquires this
        // path's file key; the transaction's file pass runs after this
        // arm, so only the directory guard must be released — the file
        // key is not held yet.
        if doc.field_str("category").as_deref() == Some(category) {
            let text = doc.doc.to_markdown();
            let version = doc.version();
            return Ok(CategoryChange {
                from: doc.path.clone(),
                to: doc.path,
                text,
                version,
                rewritten: Vec::new(),
                skipped: Vec::new(),
                managed_write: false,
                register,
                stale_forward_targets: Vec::new(),
            });
        }
        drop(dir_lock);
        let landed = write_doc_text(vault, &target.display().to_string(), &with_category)?;
        return Ok(CategoryChange {
            from: doc.path.clone(),
            to: doc.path,
            text: landed.doc.to_markdown(),
            version: landed.version(),
            rewritten: Vec::new(),
            skipped: Vec::new(),
            managed_write: false,
            register,
            stale_forward_targets: Vec::new(),
        });
    }
    if target.exists() {
        return Err(DocError::Exists(crate::graph::vault_relative_path(
            vault, &target,
        )));
    }
    let target_parent = target
        .parent()
        .ok_or_else(|| DocError::NotFound(crate::graph::vault_relative_path(vault, &target)))?;
    // Rewrite the inbound links BEFORE the move, through the same
    // all-or-nothing cycle the rename uses: every file that names the
    // old path (in any accepted form) is repointed at the moved file's
    // own relative destination. A stale inbound token blocks the move
    // with nothing written, so the doc never relocates with a stale
    // inbound link behind it.
    let old_rel = graph_normalize_path(vault, &doc.path);
    let new_rel = graph_normalize_path(vault, &target);
    let plan = plan_inbound_rewrites_with(
        vault,
        &register,
        &old_rel,
        &new_rel,
        after_scan,
        SourceNode::Optional,
    )?;
    let rewritten = plan.planned();
    let skipped = plan.skipped();
    let managed_write = plan.managed_write();
    // Acquire the transaction's whole key set as ONE ordered list — the
    // ascending path pass over the source, the destination and every
    // planned inbound path, then the ascending issue pass — and hold it to
    // the end. Plan order after the source key would let two concurrent
    // moves take the same two keys in opposite orders and block forever; a
    // whole-struct borrow must precede the partial move of `plan.rewrites`.
    let _locks = lock_move_transaction(vault, &doc.path, &target, &plan)?;
    let rewrites = plan.rewrites;
    // Re-read the source under its held key so the move binds to the
    // file the pass guards; a concurrent move of the source surfaces as a
    // loud miss before any rewrite commits.
    let doc = read_move_source(vault, &doc.path)?;
    // Pre-flight against the re-read: the frontmatter render can be
    // refused (a lossy frontmatter), and a refusal must leave the vault
    // untouched — no inbound rewrite, no move. The text this arm writes is
    // derived again from the bytes the batch wrote, below.
    category_updated_text(&doc.path, category)?;
    // The destination checks bind under the destination directory's key
    // and the destination file's key. Re-checking before the batch keeps
    // an occupied destination from committing rewrites first. The
    // destination file key also holds the path through the category write:
    // a concurrent rename can move the just-moved file between
    // `fs::rename` and that write, which then refuses a removed target —
    // the move has landed and the inbound rewrites have committed, so the
    // failure is a half-applied move. The destination directory key alone
    // does not exclude that, because a move of the landed file holds the
    // directory key of its own destination.
    if target.exists() {
        return Err(DocError::Exists(crate::graph::vault_relative_path(
            vault, &target,
        )));
    }
    let planned = rewrites.len();
    apply_inbound_rewrites_locked(
        vault,
        &rewrites,
        Some(&register),
        &old_rel,
        &plan.forward_targets,
    )
    .map_err(|error| inbound_batch_error(vault, &doc.path, &target, planned, error))?;
    // The batch committed: from here on every failure is a partial effect,
    // reported with the phases that completed.
    let inbound = InboundProgress {
        written: planned,
        planned,
    };
    // A phase records an observed commit point: a batch with no files
    // committed nothing, so it contributes no phase.
    let completed = if planned > 0 {
        vec![MovePhase::InboundRewrites]
    } else {
        Vec::new()
    };
    // The plan may have rewritten the source itself: a document that names
    // itself is in its own inbound set. The category-updated text is
    // therefore derived from the bytes the batch just wrote, never from
    // the pre-batch candidate — that one carries the pre-rewrite body and
    // would write it back over the rewrite.
    let with_category = category_updated_text(&doc.path, category).map_err(|cause| {
        partial_move_error(vault, &doc.path, &target, inbound, completed.clone(), cause)
    })?;
    // Move next, then write the category-updated text through the
    // lock-held tokenless writer. The exists re-check immediately before
    // the move is the last-moment guard: `fs::rename` replaces an
    // existing destination, and only a writer that bypasses the vault's
    // locks can create the destination after the pass above. A failure
    // here is reported as the partial move it leaves: the inbound files
    // are rewritten, the document has not moved.
    fs::create_dir_all(target_parent).map_err(|cause| {
        partial_move_error(
            vault,
            &doc.path,
            &target,
            inbound,
            completed.clone(),
            DocError::Io(cause),
        )
    })?;
    if target.exists() {
        let cause = DocError::Exists(crate::graph::vault_relative_path(vault, &target));
        return Err(partial_move_error(
            vault, &doc.path, &target, inbound, completed, cause,
        ));
    }
    if let Err(cause) = fs::rename(&doc.path, &target) {
        return Err(partial_move_error(
            vault,
            &doc.path,
            &target,
            inbound,
            completed,
            DocError::Io(cause),
        ));
    }
    let mut completed = completed;
    completed.push(MovePhase::Moved);
    let landed = write_doc_text_with_version_lockheld(vault, &target, None, &with_category)
        .map_err(|cause| {
            partial_move_error(vault, &doc.path, &target, inbound, completed.clone(), cause)
        })?;
    // The move committed: repeat the forward-target reconciliation so an
    // unkeyed writer's relocation in the window is reported, never claimed
    // clean.
    let stale_forward_targets = stale_forward_targets_after_commit(&new_rel, &plan.forward_targets);
    Ok(CategoryChange {
        from: doc.path,
        to: target,
        text: landed.doc.to_markdown(),
        version: landed.version(),
        rewritten,
        skipped,
        managed_write,
        register,
        stale_forward_targets,
    })
}

/// Same as [`set_doc_category`], plus [`DocError::Precondition`] when
/// the caller's `expected_version` is absent or not current. The version
/// is checked against the doc the function resolves, before any move
/// or write — a stale token never relocates the file. The final
/// frontmatter write goes through the lock-held checked writer so a
/// concurrent mutation that lands between the outer validation and the
/// inner write cannot produce a lost update (the writer re-checks the
/// token against the bytes on disk).
///
/// The inbound-link rewrite cycle runs under the transaction's key
/// passes — the source, the destination, and every planned inbound
/// doc/plain-Markdown target, acquired ascending, then the plan's issue
/// keys, ascending — with the same all-or-nothing semantics as the
/// rename: a stale inbound token blocks the move with no inbound file
/// written, and a concurrent issue mutation that requests the issue key
/// either lands before the held revalidation (which aborts the batch
/// before any write) or is blocked until the transaction completes.
///
/// # Errors
///
/// Same as [`set_doc_category`], plus [`DocError::Precondition`] when
/// the caller's token is absent or not current, or when an inbound
/// file's captured token is stale (the move is aborted and the file is
/// left at its original path).
pub fn set_doc_category_checked(
    vault: &Vault,
    id_or_path: &str,
    expected_version: &str,
    category: &str,
) -> Result<CategoryChange, DocError> {
    set_doc_category_checked_inner(
        vault,
        id_or_path,
        expected_version,
        category,
        None,
        &|_, _| {},
    )
}

/// [`set_doc_category_checked`] with the move hook the element pipeline
/// passes through, so the pipeline's own tests can fault each commit point
/// of the move.
pub(crate) fn set_doc_category_checked_with_move_hook(
    vault: &Vault,
    id_or_path: &str,
    expected_version: &str,
    category: &str,
    after_move: &dyn Fn(MovePhase, &Path),
) -> Result<CategoryChange, DocError> {
    set_doc_category_checked_inner(
        vault,
        id_or_path,
        expected_version,
        category,
        None,
        after_move,
    )
}

/// Test-only seam for the category move's abort contract: runs the real
/// move with a caller-supplied inbound plan, so a stale inbound token can
/// be injected against the seam's own ordering (the plan is otherwise
/// built internally from a fresh graph). The plan is the classified form
/// because the change carries the plan's own coverage out.
#[doc(hidden)]
pub fn set_doc_category_checked_with_plan_for_test(
    vault: &Vault,
    id_or_path: &str,
    expected_version: &str,
    category: &str,
    plan: MovePlan,
) -> Result<CategoryChange, DocError> {
    set_doc_category_checked_inner(
        vault,
        id_or_path,
        expected_version,
        category,
        Some(plan),
        &|_, _| {},
    )
}

/// Test-only seam exposing the category move with a hook run after each
/// commit point: `MovePhase::Moved` after the file lands (before its own
/// text write), `MovePhase::DestinationWritten` after that write.
#[doc(hidden)]
pub fn set_doc_category_checked_with_move_hook_for_test(
    vault: &Vault,
    id_or_path: &str,
    expected_version: &str,
    category: &str,
    after_move: &dyn Fn(MovePhase, &Path),
) -> Result<CategoryChange, DocError> {
    set_doc_category_checked_inner(
        vault,
        id_or_path,
        expected_version,
        category,
        None,
        after_move,
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "one linear transaction: validate, plan, lock, batch, land, write"
)]
fn set_doc_category_checked_inner(
    vault: &Vault,
    id_or_path: &str,
    expected_version: &str,
    category: &str,
    plan: Option<MovePlan>,
    after_move: &dyn Fn(MovePhase, &Path),
) -> Result<CategoryChange, DocError> {
    // One register read for the command: the subject's own resolution and
    // every membership question below — the refusal, the inbound-span
    // decision, the plan's candidates — are answered from this snapshot.
    let register = crate::target::RegisterSnapshot::load(vault);
    let doc = read_doc_with(vault, id_or_path, &register)?;
    // The register refusal is inadmissibility, not staleness: it answers
    // before the caller's token is even looked at, and before the
    // research-note check the type gate performs.
    refuse_registered_relocation_with(
        vault,
        &register,
        RegisteredRelocation::Category,
        &doc_target(&doc),
    )?;
    validate_version(vault, &doc, expected_version)?;
    // The move lands in `research/<category>`: acquire the destination
    // directory's flock first (the name namespace the file lands in —
    // directory keys precede file keys). The category is validated first
    // so the key is only derived from a safe single path segment.
    validate_category(category)?;
    let target_dir = vault.docs_dir().join("research").join(category);
    let dir_lock = crate::edit_batch::lock_target_path(vault, &target_dir)?;
    let doc_type = doc.field_str("type").unwrap_or_default();
    if doc_type != "research-note" {
        return Err(DocError::CategoryType(doc_type));
    }
    let file_name = doc
        .path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| DocError::NotFound(crate::graph::vault_relative_path(vault, &doc.path)))?;
    let target = target_dir.join(file_name);
    // Compute the category-updated candidate BEFORE any side effect: the
    // frontmatter rewrite can be refused (a lossy render), and a refusal
    // must leave the vault untouched — no inbound rewrite, no move, no
    // write. The read is the move seam's typed one, and the check runs on
    // the move path too: it is this arm's only pre-batch lossy gate, so a
    // post-batch refusal can never leave rewritten inbound links behind.
    // The landed text is still derived from the bytes the inbound batch
    // wrote.
    let text = read_move_source_text(vault, &doc.path)?;
    let with_category = parse::set_frontmatter_key(&text, "category", string(category))?;
    if target == doc.path {
        // The file already sits at the category's home: the op is
        // complete only when the frontmatter agrees. A stale or absent
        // category must still be written under the caller's token (the
        // retry completes the operation) — the path alone must never
        // short-circuit to Ok. The in-place write takes no directory key
        // and the checked writer acquires this path's file key; the
        // transaction's file pass runs after this arm, so only the
        // directory guard must be released — the file key is not held
        // yet.
        if doc.field_str("category").as_deref() == Some(category) {
            let text = doc.doc.to_markdown();
            let version = doc.version();
            return Ok(CategoryChange {
                from: doc.path.clone(),
                to: doc.path,
                text,
                version,
                rewritten: Vec::new(),
                skipped: Vec::new(),
                managed_write: false,
                register,
                stale_forward_targets: Vec::new(),
            });
        }
        drop(dir_lock);
        let landed = write_doc_text_checked(
            vault,
            &doc.path.display().to_string(),
            expected_version,
            &with_category,
        )?;
        return Ok(CategoryChange {
            from: doc.path.clone(),
            to: doc.path,
            text: landed.doc.to_markdown(),
            version: landed.version(),
            rewritten: Vec::new(),
            skipped: Vec::new(),
            managed_write: false,
            register,
            stale_forward_targets: Vec::new(),
        });
    }
    if target.exists() {
        return Err(DocError::Exists(crate::graph::vault_relative_path(
            vault, &target,
        )));
    }
    let target_parent = target
        .parent()
        .ok_or_else(|| DocError::NotFound(crate::graph::vault_relative_path(vault, &target)))?;
    // Rewrite the inbound links first, through the same all-or-nothing
    // cycle the rename uses: every file that names the old path (in any
    // accepted form) is repointed at the moved file's own relative
    // destination, so the move never leaves a stale inbound link behind.
    let old_rel = graph_normalize_path(vault, &doc.path);
    let new_rel = graph_normalize_path(vault, &target);
    let plan = match plan {
        Some(plan) => plan,
        None => plan_inbound_rewrites(vault, &register, &old_rel, &new_rel)?,
    };
    let rewritten = plan.planned();
    let skipped = plan.skipped();
    let managed_write = plan.managed_write();
    // Acquire the transaction's whole key set as ONE ordered list — the
    // ascending path pass over the source, the destination and every
    // planned inbound path, then the ascending issue pass — and hold it to
    // the end. Plan order after the source key would let two concurrent
    // moves take the same two keys in opposite orders and block forever; a
    // whole-struct borrow must precede the partial move of `plan.rewrites`.
    let _locks = lock_move_transaction(vault, &doc.path, &target, &plan)?;
    let rewrites = plan.rewrites;
    // Re-read and revalidate the source under its held key: the plan was
    // built without the file keys, so the version check and the move bind
    // to the same file the pass guards.
    let doc = read_move_source(vault, &doc.path)?;
    validate_version(vault, &doc, expected_version)?;
    // The destination checks bind under the destination directory's key
    // and the destination file's key. Re-checking before the batch keeps
    // an occupied destination from committing rewrites first. The
    // destination file key also holds the path through the checked category
    // write: a concurrent rename can move the just-moved file between
    // `fs::rename` and that write, which then refuses a removed target —
    // the move has landed and the inbound rewrites have committed, so the
    // failure is a half-applied move. The destination directory key alone
    // does not exclude that, because a move of the landed file holds the
    // directory key of its own destination.
    if target.exists() {
        return Err(DocError::Exists(crate::graph::vault_relative_path(
            vault, &target,
        )));
    }
    let planned = rewrites.len();
    apply_inbound_rewrites_locked(
        vault,
        &rewrites,
        Some(&register),
        &old_rel,
        &plan.forward_targets,
    )
    .map_err(|error| inbound_batch_error(vault, &doc.path, &target, planned, error))?;
    let landed = land_category_checked(
        vault,
        &register,
        &doc.path,
        &target,
        target_parent,
        category,
        planned,
        after_move,
    )?;
    // The move committed: repeat the forward-target reconciliation so an
    // unkeyed writer's relocation in the window is reported, never claimed
    // clean.
    let stale_forward_targets = stale_forward_targets_after_commit(&new_rel, &plan.forward_targets);
    Ok(CategoryChange {
        from: doc.path,
        to: target,
        text: landed.doc.to_markdown(),
        version: landed.version(),
        rewritten,
        skipped,
        managed_write,
        register,
        stale_forward_targets,
    })
}

/// The checked category move's landing half, run after the inbound batch
/// committed: derive the category-updated text from the post-batch source,
/// create the destination directory, land the file, and write its text.
///
/// Every failure here is a partial effect and is reported as one. The plan
/// may have rewritten the source itself (a document that names itself is in
/// its own inbound set), so the text and the token are derived from the
/// bytes the batch wrote — the caller's token authorised the move, and the
/// batch's own bytes are what the final write revises.
///
/// The completed phase list records commit points only: the final write's
/// own success is the `DestinationWritten` phase, so a failed write reports
/// the phases before it. The landed document is returned rather than
/// re-read, so a destination that becomes unreadable after the commit does
/// not turn a finished move into a failure.
#[expect(
    clippy::too_many_arguments,
    reason = "one landing transaction: source, destination, category, progress, hook"
)]
fn land_category_checked(
    vault: &Vault,
    register: &crate::target::RegisterSnapshot,
    source: &Path,
    target: &Path,
    target_parent: &Path,
    category: &str,
    planned: usize,
    after_move: &dyn Fn(MovePhase, &Path),
) -> Result<Doc, DocError> {
    let inbound = InboundProgress {
        written: planned,
        planned,
    };
    // A phase records an observed commit point: a batch with no files
    // committed nothing, so it contributes no phase.
    let completed = if planned > 0 {
        vec![MovePhase::InboundRewrites]
    } else {
        Vec::new()
    };
    let rewritten_source = read_doc_at(source).map_err(|cause| {
        partial_move_error(vault, source, target, inbound, completed.clone(), cause)
    })?;
    let with_category = parse::set_frontmatter_key(
        &rewritten_source.doc.to_markdown(),
        "category",
        string(category),
    )
    .map_err(|cause| {
        partial_move_error(
            vault,
            source,
            target,
            inbound,
            completed.clone(),
            DocError::Parse(cause),
        )
    })?;
    let source_version = rewritten_source.version();
    // The exists re-check immediately before the move is the last-moment
    // guard: `fs::rename` replaces an existing destination, and only a
    // writer that bypasses the vault's locks can create the destination
    // after the pass above.
    fs::create_dir_all(target_parent).map_err(|cause| {
        partial_move_error(
            vault,
            source,
            target,
            inbound,
            completed.clone(),
            DocError::Io(cause),
        )
    })?;
    if target.exists() {
        let cause = DocError::Exists(crate::graph::vault_relative_path(vault, target));
        return Err(partial_move_error(
            vault, source, target, inbound, completed, cause,
        ));
    }
    if let Err(cause) = fs::rename(source, target) {
        return Err(partial_move_error(
            vault,
            source,
            target,
            inbound,
            completed,
            DocError::Io(cause),
        ));
    }
    after_move(MovePhase::Moved, target);
    let mut completed = completed;
    completed.push(MovePhase::Moved);
    let landed = write_doc_text_with_version_lockheld_with(
        vault,
        target,
        Some(&source_version),
        &with_category,
        Some(register),
    )
    .map_err(|cause| {
        partial_move_error(vault, source, target, inbound, completed.clone(), cause)
    })?;
    after_move(MovePhase::DestinationWritten, target);
    Ok(landed)
}

/// Rename a doc to `new_stem` (the file stem, sans `.md`), updating the
/// inbound `wikilink/markdown_link` references the move can relocate.
///
/// The destination is the document's type's declared base with the
/// sub-path it occupies beneath that base preserved; a document outside
/// its base re-homes under it. A research-note that re-homes takes its
/// own `category` field as the directory beneath the research base and
/// refuses an unsafe category; with no category it lands at the base and
/// returns a warning suggesting the field.
///
/// Every inbound reference is classified by what the move does to it: a
/// reference the move would change is rewritten to the document's new
/// address; a reference the move leaves valid — an id-spelled one, or one
/// whose post-move written form is byte-identical — is preserved
/// untouched; a reference the move would change that sits inside a
/// managed History or Comments span is *protected*: it is never rewritten
/// (those sections are verbatim tool-owned content), and the verification
/// report names the file. The three outcomes are per file, not exclusive:
/// a file may carry a rewritten reference and a protected one, and then
/// appears both in `rewritten` and in `skipped`.
///
/// A body that travels — the moved document itself — is also re-anchored:
/// every markdown destination it resolves today is re-emitted from the
/// destination directory in the same body, captured version and write as
/// its self references, and a destination the move would silently
/// retarget aborts the move ([`DocError::ReanchorRetargets`]).
///
/// This is the canonical "graph-aware rename" seam: the caller's
/// `expected_version` is validated against the
/// resolved current doc before any rename or rewrite happens. Every
/// inbound-link file is rewritten through the doc-body writer so each
/// rewrite carries its own caller-version check (the inbound-link
/// rewrites are computed from a single snapshot, so the versions
/// captured in that snapshot still match when the per-file writes
/// happen — a stale token surfaces loudly and the rename does not
/// happen). The rename itself is a filesystem-level atomic move; the
/// inbound-link rewrites are committed BEFORE the move so a failure
/// leaves the doc at its original path with the inbound links unchanged
/// (the rewrite batch is all-or-nothing; one stale inbound file blocks
/// the move).
///
/// Every rewrite keeps the address the reference already uses: an
/// id-spelled target is left byte-identical, a path-spelled one is
/// re-qualified to the new path, and a stem-spelled one takes the new
/// stem. The moved document is in its own inbound set, so a reference it
/// makes to itself is rewritten with it, and its relative destinations are
/// emitted against where the body will live.
///
/// The plan is complete and precise before the first write: every path the
/// graph reports is classified, and a path that is neither rewriteable nor
/// a named exception aborts the move naming the file. The post-move check
/// therefore only detects a contract violation; it never compensates for
/// one.
///
/// When the move changes the document's directory, the plan also re-anchors
/// the moved body's own source-relative markdown destinations, appending
/// the moved document as a synthetic entry after the coverage check when the
/// graph does not already report it. The body is written zero times when it
/// owns no destination the move changes.
///
/// Duplicate-stem aliasing (the exact-path contract): the
/// rename binds to the resolved `current.path` (exact path under
/// `docs/`), not the caller's `id_or_path`. Two docs with the same
/// stem resolve by the path the caller named; the unrelated sibling
/// is untouched.
///
/// The destination directory's flock — the resolved directory the new
/// stem lands in — is held from before the destination check. An ADR
/// number is allocated from a scan of the whole docs tree while that key
/// covers the destination directory only, so a concurrent writer in
/// another directory can allocate the same number. After the plan, the
/// transaction acquires its
/// whole key set as ONE ordered list — one ascending path pass (the
/// source file, the destination file, every planned inbound path, and the
/// moved body's forward path targets) then one ascending issue pass (the
/// planned inbound issues and the moved body's forward issue targets) —
/// and holds it to the end; the source is re-read and revalidated under
/// it, the batch revalidates the forward targets before its first write,
/// and the writers inside the transaction never re-acquire a held key.
///
/// # Errors
///
/// - [`DocError::NotFound`] when `id_or_path` resolves to no doc.
/// - [`DocError::Exists`] when the new path is already occupied.
/// - [`DocError::InvalidCategory`] when a research-note's `category` is
///   not a safe directory name.
/// - [`DocError::Precondition`] with the `precondition_failed` class
///   when `expected_version` does not match the current on-disk doc, OR
///   when an inbound-link rewrite's captured version is stale (the rename
///   is aborted and the file is left at its original path); with the
///   `precondition_required` class when `expected_version` is empty.
/// - [`DocError::InboundIncomplete`] when a reported inbound path is not a
///   live file, carries no reference the rewrite could locate, or fails
///   the plan's completeness or destination check — the move writes
///   nothing and names the file.
/// - [`DocError::ReanchorTargetChanged`] when a forward destination's
///   target is no longer the node it named when the move was planned — the
///   move writes nothing and names the destination and the target.
/// - [`DocError::InboundSourceMoved`] when a planned inbound issue source
///   has left the path the plan read it from — the move writes nothing and
///   names the file and both locations.
/// - [`DocError::InboundSourceNotCanonical`] when a planned inbound issue
///   source sits where the plan read it but its own writer derives a
///   different canonical location — the move writes nothing; settle the
///   issue's location and run the move again.
/// - [`DocError::Io`] / [`DocError::Parse`] on filesystem or parse
///   failures.
/// - [`DocError::PartialMove`] when the move observed a commit (an inbound
///   rewrite, the filesystem move, or the category arm's final write) and a
///   later step failed. A failure with no observed effect is the ordinary
///   error, never a partial move.
pub fn doc_rename_checked(
    vault: &Vault,
    id_or_path: &str,
    new_stem: &str,
    expected_version: &str,
) -> Result<PathBuf, DocError> {
    doc_rename_checked_with_destination(vault, id_or_path, Some(new_stem), None, expected_version)
}

/// [`doc_rename_checked`] with the full destination pair: exactly one of
/// `new_stem` / `path` is required.
///
/// # Errors
///
/// The errors of [`doc_rename_checked`], plus
/// [`DocError::RenameDestination`] when neither or both destination
/// arguments are supplied or the path grammar refuses the value, and
/// [`DocError::RenameBoundary`] when the rename would cross the
/// content-root boundary.
pub fn doc_rename_checked_with_destination(
    vault: &Vault,
    id_or_path: &str,
    new_stem: Option<&str>,
    path: Option<&str>,
    expected_version: &str,
) -> Result<PathBuf, DocError> {
    doc_rename_checked_with_destination_annotated(
        vault,
        id_or_path,
        new_stem,
        path,
        expected_version,
        &[],
    )
}

/// [`doc_rename_checked_with_destination`] with the surface's tool
/// annotations, so a register rewrite validates the edited config against
/// the known tool set.
///
/// # Errors
///
/// The errors of [`doc_rename_checked_with_destination`].
pub fn doc_rename_checked_with_destination_annotated(
    vault: &Vault,
    id_or_path: &str,
    new_stem: Option<&str>,
    path: Option<&str>,
    expected_version: &str,
    annotations: &[crate::tool_filter::ToolAnnotation],
) -> Result<PathBuf, DocError> {
    doc_rename_checked_inner_full(
        vault,
        id_or_path,
        rename_target(new_stem, path)?,
        expected_version,
        RenameHooks::default(),
        annotations,
    )
    .map(|outcome| outcome.path)
}

/// A completed rename: the document's new path and the files the move's
/// plan rewrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocRenameOutcome {
    /// The document's path after the move (`from` for a no-op).
    pub path: PathBuf,
    /// The document's version after the move: the token the caller uses
    /// next. Read from the landed file by the transaction's confirmation
    /// read, so no caller re-reads after the commit.
    pub version: String,
    /// The vault-relative, `/`-separated paths the plan rewrote. The
    /// verification report is built from this set — the transaction's own
    /// coverage, not a second graph snapshot.
    pub rewritten: Vec<String>,
    /// The plan's protected account: the vault-relative paths that carry
    /// at least one reference the move may not rewrite inside a managed
    /// History or Comments span — including the moved document itself, at
    /// its old path, when a forward destination in its body is protected.
    /// Such a reference is never rewritten, so the report counts the file
    /// among the unresolved ones — alongside any rewritten reference the
    /// same file may also carry (the account is per file, not exclusive).
    pub skipped: Vec<String>,
    /// Whether any rewrite ran through the managed writer — a nask doc or
    /// a live issue, whose auto-managed frontmatter fields and History the
    /// writer owns. A plan that touches plain Markdown only reports
    /// `false`: those rewrites change link bytes alone.
    pub managed_write: bool,
    /// The register view this command answered from. A registered move's
    /// register rewrite is followed by a refresh, so the returned snapshot
    /// names the new key and the report's protected account confirms its
    /// candidates against the post-rewrite view.
    pub register: crate::target::RegisterSnapshot,
    /// The forward destinations the move wrote whose targets could not be
    /// re-confirmed after the commit: `<vault-relative target>: <reason>`
    /// entries. The pre-commit revalidation runs under the holds; this is
    /// its post-commit twin, so a relocation by an unkeyed writer in the
    /// window is reported rather than claimed clean. Empty when every
    /// target held or the plan carried none.
    pub stale_forward_targets: Vec<String>,
    /// Non-blocking warnings about the landed document: the rename
    /// completed, and a warning names a placement or artifact condition
    /// the caller can repair afterwards. Empty when the move needs no
    /// advisory.
    pub warnings: Vec<crate::warning::Warning>,
}

/// [`doc_rename_checked`] plus the plan's covered set, for a caller that
/// reports on what the rename rewrote.
///
/// # Errors
///
/// The errors of [`doc_rename_checked`].
pub fn doc_rename_checked_reporting(
    vault: &Vault,
    id_or_path: &str,
    new_stem: &str,
    expected_version: &str,
) -> Result<DocRenameOutcome, DocError> {
    doc_rename_checked_reporting_with_destination(
        vault,
        id_or_path,
        Some(new_stem),
        None,
        expected_version,
    )
}

/// [`doc_rename_checked_reporting`] with the full destination pair:
/// exactly one of `new_stem` / `path` is required.
///
/// # Errors
///
/// The errors of [`doc_rename_checked_with_destination`].
pub fn doc_rename_checked_reporting_with_destination(
    vault: &Vault,
    id_or_path: &str,
    new_stem: Option<&str>,
    path: Option<&str>,
    expected_version: &str,
) -> Result<DocRenameOutcome, DocError> {
    doc_rename_checked_reporting_with_destination_annotated(
        vault,
        id_or_path,
        new_stem,
        path,
        expected_version,
        &[],
    )
}

/// [`doc_rename_checked_reporting_with_destination`] with the surface's
/// tool annotations, so a register rewrite validates the edited config
/// against the known tool set.
///
/// # Errors
///
/// The errors of [`doc_rename_checked_with_destination`].
pub fn doc_rename_checked_reporting_with_destination_annotated(
    vault: &Vault,
    id_or_path: &str,
    new_stem: Option<&str>,
    path: Option<&str>,
    expected_version: &str,
    annotations: &[crate::tool_filter::ToolAnnotation],
) -> Result<DocRenameOutcome, DocError> {
    doc_rename_checked_inner_full(
        vault,
        id_or_path,
        rename_target(new_stem, path)?,
        expected_version,
        RenameHooks::default(),
        annotations,
    )
}

/// [`doc_rename_checked`] to a docs-route destination the placement
/// resolver already guarded and resolved: the same rename transaction —
/// version check, directory lock, identity check, inbound-link plan, move
/// and confirmation read — without the explicit `--path` route's vault-root
/// symlink refusal, because the walked docs root may itself be a symlink
/// inside the vault.
///
/// # Errors
///
/// The errors of [`doc_rename_checked_with_destination`].
pub(crate) fn doc_rename_checked_to_resolved_docs_destination(
    vault: &Vault,
    id_or_path: &str,
    destination: &Path,
    expected_version: &str,
) -> Result<DocRenameOutcome, DocError> {
    doc_rename_checked_inner_full(
        vault,
        id_or_path,
        RenameTarget::ResolvedDocs(destination),
        expected_version,
        RenameHooks::default(),
        &[],
    )
}

/// The post-scan hook shape for [`RenameHooks`].
#[doc(hidden)]
pub type RenameScanHook<'a> = &'a dyn Fn();

/// The fallible post-move hook shape for [`RenameHooks`].
#[doc(hidden)]
pub type RenameMoveHook<'a> = &'a dyn Fn(&Path) -> Result<(), DocError>;

/// Test-only hook set for the rename transaction: a hook after the plan's
/// graph scan, fallible seams after the move and after the register set,
/// and a switch for the strip-control ordering proof.
#[doc(hidden)]
#[derive(Default, Clone, Copy)]
pub struct RenameHooks<'a> {
    /// Runs after the graph scan and before the first file read.
    pub after_scan: Option<RenameScanHook<'a>>,
    /// Runs after the file move and its completed-phase push; an error
    /// aborts the transaction with the completed phases reported.
    pub after_move: Option<RenameMoveHook<'a>>,
    /// Runs after the register's new key committed and before the old key
    /// is removed; an error aborts with both entries present.
    pub after_register_set: Option<RenameMoveHook<'a>>,
    /// The strip control: perform remove-then-set so the proof shows the
    /// inadmissible order fails the crash-point (b) assertion.
    pub reverse_register_order: bool,
}

/// Test-only seam exposing the rename transaction with a hook run between
/// the plan's graph scan and its first file read — the window a concurrent
/// move opens, and the state the completeness abort exists for.
#[doc(hidden)]
pub fn doc_rename_checked_with_hook_for_test(
    vault: &Vault,
    id_or_path: &str,
    new_stem: &str,
    expected_version: &str,
    after_scan: &dyn Fn(),
) -> Result<PathBuf, DocError> {
    doc_rename_checked_inner(
        vault,
        id_or_path,
        new_stem,
        expected_version,
        after_scan,
        &|_| {},
    )
    .map(|outcome| outcome.path)
}

/// Test-only seam exposing the rename transaction with a hook run after the
/// file move lands and before the confirmation read — the window a
/// post-commit I/O failure produces, which must report as a partial move.
#[doc(hidden)]
pub fn doc_rename_checked_with_move_hook_for_test(
    vault: &Vault,
    id_or_path: &str,
    new_stem: &str,
    expected_version: &str,
    after_move: &dyn Fn(&Path),
) -> Result<PathBuf, DocError> {
    doc_rename_checked_inner(
        vault,
        id_or_path,
        new_stem,
        expected_version,
        &|| {},
        after_move,
    )
    .map(|outcome| outcome.path)
}

/// Test-only seam exposing the full rename transaction with the hook set —
/// destination pair, fallible crash seams, and the strip-control ordering
/// switch.
#[doc(hidden)]
pub fn doc_rename_checked_with_hooks_for_test(
    vault: &Vault,
    id_or_path: &str,
    new_stem: Option<&str>,
    path: Option<&str>,
    expected_version: &str,
    hooks: RenameHooks<'_>,
) -> Result<DocRenameOutcome, DocError> {
    doc_rename_checked_inner_full(
        vault,
        id_or_path,
        rename_target(new_stem, path)?,
        expected_version,
        hooks,
        &[],
    )
}

/// Record an allocated ADR number in the moved document's frontmatter and
/// write it back through the shared atomic writer.
///
/// The rendered text is re-parsed and re-validated before the write: the key
/// changes what the schema sees, so a number the manifest cannot represent
/// refuses instead of storing a document the next command rejects.
fn write_adr_field(
    vault: &Vault,
    path: &Path,
    doc_type: &str,
    number: &str,
) -> Result<(), DocError> {
    let text = fs::read_to_string(path)?;
    let labeled = parse::set_frontmatter_key(&text, "adr", string(number))?;
    let schema = load_schema(vault)?;
    let document = Document::parse(&labeled)?;
    let frontmatter = document
        .frontmatter
        .as_ref()
        .ok_or_else(|| SchemaError::MissingMandatory("frontmatter".to_string()))?;
    crate::schema::validate_doc(&schema, doc_type, frontmatter).map_err(DocError::Schema)?;
    crate::edit_batch::write_atomic(path, &labeled)?;
    Ok(())
}

/// The sub-path a document occupies beneath its type's base, both as graph
/// addresses; empty when the document is not beneath its base — the
/// misplacement case, where the base wins and the finding clears.
fn placement_sub_path(vault: &Vault, address: &str, base: &Path) -> PathBuf {
    let base_address = graph_address(vault, base);
    Path::new(address)
        .strip_prefix(Path::new(&base_address))
        .ok()
        .and_then(|rest| rest.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

/// The guarded destination directory a document lands in: the type's base
/// (the docs root when none is given), the document's current sub-path
/// beneath that base preserved, a misplaced research-note's `category`
/// field supplying the sub-path, and the containment walk under the docs
/// root. Returns the directory and whether a research-note had no `category`
/// to place it by.
///
/// One resolver for rename and the doctor placement repair, so the two
/// cannot disagree about a document's destination.
///
/// # Errors
///
/// The errors of [`docs_route_root`], [`validate_category`] and the
/// containment walk ([`guard_contained_directory`]).
pub(crate) fn placement_directory(
    vault: &Vault,
    address: &str,
    doc_type: &str,
    base: Option<&Path>,
    category: Option<&str>,
) -> Result<(PathBuf, bool), DocError> {
    let base = base.map_or_else(|| vault.docs_dir(), Path::to_path_buf);
    let relative = base.strip_prefix(vault.docs_dir()).map_err(|_| {
        DocError::Config(format!(
            "the declared placement {} does not resolve under the docs root {}",
            crate::graph::vault_relative_path(vault, &base),
            crate::graph::vault_relative_path(vault, &vault.docs_dir())
        ))
    })?;
    let docs_root = docs_route_root(vault)?;
    let mut sub_path = placement_sub_path(vault, address, &base);
    let mut category_missing = false;
    if doc_type == "research-note" && sub_path.as_os_str().is_empty() {
        match category {
            Some(category) => {
                validate_category(category)?;
                sub_path = PathBuf::from(category);
            }
            None => category_missing = true,
        }
    }
    let directory = guard_contained_directory(
        vault,
        &docs_root,
        &relative.join(&sub_path),
        &base,
        "docs root",
    )?;
    Ok((directory, category_missing))
}

/// The ADR identity a rename welds into its destination name, resolved under
/// the destination directory's lock, or `None` for any other type.
///
/// The caller supplies the slug alone: the name is `ADR-<NNNN>-<slug>`, and
/// the number is the document's own claim — the `adr` field, else the
/// file-name marker. Two claims that disagree refuse, naming both; a number
/// another document holds refuses before any write; a document that claims
/// none takes the next free number over the docs tree and gains the field.
/// A rename can therefore never produce a name without its marker. The stem
/// a caller supplies is already proven free of a marker, for every type, by
/// the caller's own check.
fn adr_rename_identity(
    vault: &Vault,
    source: &Path,
    doc_type: &str,
) -> Result<Option<AdrImportIdentity>, DocError> {
    if doc_type != "adr" {
        return Ok(None);
    }
    adr_import_identity(vault, source, doc_type, AdrMovement::Rename)?.map_or_else(
        || {
            Err(DocError::Config(
                "an adr document carries no identity to weld into its name".to_string(),
            ))
        },
        |identity| Ok(Some(identity)),
    )
}

/// Whether a computed destination names the document's own path: the two
/// sides compared in their canonical form, so a destination derived from
/// the walked docs root and a document carrying the resolved write path
/// still compare equal. A side that does not resolve at all leaves the
/// raw comparison as the answer — a destination is not required to exist.
pub(crate) fn same_destination(destination: &Path, current: &Path) -> bool {
    match (
        resolve_existing_prefix(destination),
        resolve_existing_prefix(current),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => destination == current,
    }
}

/// Parse a rename destination with the shared create-destination grammar
/// and require the file form: a rename names the destination file, and it
/// has no title from which to derive a file name.
fn parse_rename_path(input: &str) -> Result<PathBuf, DocError> {
    match parse_create_destination(input)? {
        CreateDestination::File(path) => Ok(path),
        CreateDestination::Directory(_) => Err(DocError::RenameDestination(format!(
            "rename destination {input} names a directory: a rename names the destination \
             file ending in .md — it has no title to derive a file name from"
        ))),
    }
}

/// A route's user-facing name for a boundary refusal.
const fn rename_route_label(route: ImportRoute) -> &'static str {
    match route {
        ImportRoute::Frontmatter => "frontmatter route (docs tree)",
        ImportRoute::Register => "register route (managed_paths)",
    }
}

/// The boundary refusal: a rename may not convert one storage route into
/// the other. The message names both routes and the three explicit
/// operations that already exist, with no band or tracker vocabulary.
fn rename_boundary_refusal(
    old_rel: &str,
    new_rel: &str,
    source_route: ImportRoute,
    destination_route: ImportRoute,
) -> DocError {
    DocError::RenameBoundary(format!(
        "cannot rename {old_rel} to {new_rel}: the source takes the {}, the destination \
         takes the {} — a rename may not cross the content-root boundary. Use the explicit \
         operations instead: doc unmanage {old_rel}, git mv {old_rel} {new_rel}, \
         doc import {new_rel}",
        rename_route_label(source_route),
        rename_route_label(destination_route)
    ))
}

/// Validate a caller-supplied new stem through the shared slug rules and
/// refuse an ADR marker: the stem names the slug alone for every type.
fn validate_rename_stem(new_stem: &str) -> Result<String, DocError> {
    if let Some(number) = adr_number_from_file_name(&format!("{new_stem}.md")) {
        return Err(DocError::InvalidStem {
            stem: new_stem.to_string(),
            reason: format!(
                "carries the ADR number marker {number}: a rename supplies the slug alone, \
                 and a number comes from the document's own claim"
            ),
        });
    }
    let clean = crate::ids::slugify(new_stem);
    if clean.is_empty() {
        return Err(DocError::InvalidStem {
            stem: new_stem.to_string(),
            reason: "empty after slugify (must contain lowercase alnum or hyphens)".to_string(),
        });
    }
    if clean != new_stem {
        return Err(DocError::InvalidStem {
            stem: new_stem.to_string(),
            reason: "must be lowercase ASCII alnum + hyphens (no whitespace, no uppercase)"
                .to_string(),
        });
    }
    if clean.starts_with('.') {
        return Err(DocError::InvalidStem {
            stem: new_stem.to_string(),
            reason: "must not start with a dot (hidden file)".to_string(),
        });
    }
    if clean.contains('/') || clean.contains('\\') || clean.contains("..") {
        return Err(DocError::InvalidStem {
            stem: new_stem.to_string(),
            reason: "must not contain path separators or ..".to_string(),
        });
    }
    Ok(clean)
}

/// The ADR identity an explicit `--path` rename carries: the destination
/// file name must already wear the document's own `ADR-NNNN-` marker under
/// the existing claim rules, and the path is never silently re-prefixed.
///
/// A document with a claim from its `adr` field or its file-name marker
/// requires that number in the destination name; an unclaimed document
/// adopts the destination name's marker as its claim and gains the `adr`
/// field. A number another document holds refuses naming the holder.
#[expect(
    clippy::too_many_lines,
    reason = "one linear identity check: source claims, holder collisions, destination marker"
)]
pub(crate) fn adr_explicit_path_identity(
    vault: &Vault,
    source: &Path,
    destination: &Path,
    doc_type: &str,
) -> Result<Option<AdrImportIdentity>, DocError> {
    if doc_type != "adr" {
        return Ok(None);
    }
    let dest_name = destination
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| DocError::NotFound(crate::graph::vault_relative_path(vault, destination)))?;
    let dest_marker = adr_number_from_file_name(dest_name);
    let source_name = source
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| DocError::NotFound(crate::graph::vault_relative_path(vault, source)))?;
    let text = fs::read_to_string(source)?;
    let document = Document::parse(&text)?;
    let field_raw = document
        .frontmatter
        .as_ref()
        .and_then(|frontmatter| frontmatter.get(Value::String("adr".to_string())))
        .and_then(Value::as_str)
        .map(str::to_string);
    let name_claim =
        adr_number_from_file_name(source_name).and_then(|number| adr_number_value(&number));
    let field_claim = field_raw.as_deref().and_then(adr_number_value);
    if let (Some(from_name), Some(from_field)) = (name_claim, field_claim)
        && from_name != from_field
    {
        return Err(create_refusal(
            vault,
            source,
            adr_disagreement_message(from_name, from_field),
        ));
    }
    let claims: Vec<AdrClaim> = adr_claims(vault)?
        .into_iter()
        .filter(|claim| !same_destination(&claim.path, source))
        .collect();
    let writes_field_for = |label: &str| field_raw.as_deref() != Some(label);
    if let Some(number) = name_claim.or(field_claim) {
        let expected = adr_number_label(number);
        if let Some(holder) = claims.iter().find(|claim| claim.numbers.contains(&number)) {
            return Err(create_refusal(
                vault,
                destination,
                format!(
                    "claims ADR number {expected}, which {} already holds: give this \
                         document a number no other document claims, then rename it again",
                    crate::graph::vault_relative_path(vault, &holder.path)
                ),
            ));
        }
        let dest_value = dest_marker.as_deref().and_then(adr_number_value);
        if dest_value != Some(number) {
            return Err(create_refusal(
                vault,
                destination,
                format!(
                    "{}: an adr destination must carry the document's own \
                         {expected}-<slug>.md marker",
                    dest_marker.map_or_else(
                        || "carries no ADR number in its file name".to_string(),
                        |label| format!(
                            "carries ADR number {label}, but the document's own ADR \
                                 number is {expected}"
                        )
                    )
                ),
            ));
        }
        Ok(Some(AdrImportIdentity {
            number: expected.clone(),
            file_name: dest_name.to_string(),
            writes_field: writes_field_for(&expected),
        }))
    } else {
        let Some(label) = dest_marker else {
            return Err(create_refusal(
                vault,
                destination,
                "carries no ADR number in its file name: name it ADR-NNNN-<slug>.md so \
                     the explicit destination carries a number",
            ));
        };
        let Some(value) = adr_number_value(&label) else {
            return Err(create_refusal(
                vault,
                destination,
                "carries no ADR number in its file name: name it ADR-NNNN-<slug>.md",
            ));
        };
        if let Some(holder) = claims.iter().find(|claim| claim.numbers.contains(&value)) {
            return Err(create_refusal(
                vault,
                destination,
                format!(
                    "claims ADR number {label}, which {} already holds: give this \
                         document a number no other document claims, then rename it again",
                    crate::graph::vault_relative_path(vault, &holder.path)
                ),
            ));
        }
        Ok(Some(AdrImportIdentity {
            number: label.clone(),
            file_name: dest_name.to_string(),
            writes_field: writes_field_for(&label),
        }))
    }
}

/// Validate a register-route rename's destination under the register
/// entry rules and return its new register key.
fn validate_register_rename_destination(
    vault: &Vault,
    register: &crate::target::RegisterSnapshot,
    old_key: &str,
    new_path: &Path,
    new_key_expected: Option<&str>,
) -> Result<String, DocError> {
    let new_key = match new_key_expected {
        Some(key) => key.to_string(),
        None => entry_key_from_path(vault, new_path).ok_or_else(|| {
            create_refusal(
                vault,
                new_path,
                format!(
                    "does not resolve inside the vault root {}",
                    vault.root.display()
                ),
            )
        })?,
    };
    if new_key != old_key && new_key.eq_ignore_ascii_case(old_key) {
        return Err(DocError::EntryPath {
            path: new_key.clone(),
            reason: format!(
                "destination {new_key} differs only by ASCII case from the current register \
                 key {old_key}: a case-only register move is refused because two keys that \
                 differ only by ASCII case cannot both be registered"
            ),
        });
    }
    if let Some(existing) = register
        .entries()
        .iter()
        .find(|entry| entry.key != new_key && entry.key.eq_ignore_ascii_case(&new_key))
    {
        return Err(DocError::EntryPath {
            path: new_key.clone(),
            reason: format!(
                "destination {new_key} differs only by ASCII case from the registered key \
                 {}: two keys that differ only by ASCII case cannot both be registered",
                existing.key
            ),
        });
    }
    if let Some(entry) = register.entries().iter().find(|entry| entry.key == new_key)
        && entry.key != old_key
    {
        return Err(DocError::EntryPath {
            path: new_key.clone(),
            reason: format!(
                "destination {new_key} is already managed: the managed_paths register \
                 declares {new_key} as type {} — choose another destination, or remove \
                 the entry first with doc unmanage {new_key}",
                entry.declared_type
            ),
        });
    }
    match fs::symlink_metadata(new_path) {
        Ok(metadata) => refuse_occupied_create_path(vault, new_path, &metadata)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(DocError::Io(error)),
    }
    if let Some(name) = new_path.file_name().and_then(OsStr::to_str)
        && let Some(parent) = new_path.parent()
        && fs::symlink_metadata(new_path).is_err()
        && let Some(existing) = case_variant_entry(parent, name)
    {
        return Err(create_refusal(
            vault,
            new_path,
            format!(
                "differs only by ASCII case from the existing {existing}: a case-insensitive \
                 filesystem would resolve it there, so it names no new path"
            ),
        ));
    }
    if let Some(reason) = entry_gitignored_reason(vault, &new_key) {
        return Err(DocError::EntryPath {
            path: new_key.clone(),
            reason: format!(
                "destination {new_key} is gitignored ({reason}); the register is committed \
                 and the file is not — track the file, or choose another destination"
            ),
        });
    }
    if let Some(component) = rejected_entry_component(vault, &new_key) {
        return Err(DocError::EntryPath {
            path: new_key.clone(),
            reason: format!(
                "destination {new_key} is inside nask's own storage ({component}): a \
                 storage path is never a document"
            ),
        });
    }
    Ok(new_key)
}

fn doc_rename_checked_inner(
    vault: &Vault,
    id_or_path: &str,
    new_stem: &str,
    expected_version: &str,
    after_scan: &dyn Fn(),
    after_move: &dyn Fn(&Path),
) -> Result<DocRenameOutcome, DocError> {
    doc_rename_checked_inner_full(
        vault,
        id_or_path,
        RenameTarget::Stem(new_stem),
        expected_version,
        RenameHooks {
            after_scan: Some(after_scan),
            after_move: Some(&|path| {
                after_move(path);
                Ok(())
            }),
            after_register_set: None,
            reverse_register_order: false,
        },
        &[],
    )
}

/// The destination a rename transaction resolves the document's new path
/// from.
#[derive(Clone, Copy)]
enum RenameTarget<'a> {
    /// A caller-supplied stem: the placement rules derive directory and
    /// file name.
    Stem(&'a str),
    /// A caller-supplied vault-relative path through the explicit route.
    Path(&'a str),
    /// A docs-route destination the placement resolver already guarded and
    /// resolved: the transaction locks, plans, moves and confirms it
    /// without re-walking the walked docs-root alias through the
    /// vault-root guard.
    ResolvedDocs(&'a Path),
}

/// One destination argument pair from the rename surfaces: exactly one of
/// stem or path is set.
fn rename_target<'a>(
    new_stem: Option<&'a str>,
    path: Option<&'a str>,
) -> Result<RenameTarget<'a>, DocError> {
    match (new_stem, path) {
        (Some(stem), None) => Ok(RenameTarget::Stem(stem)),
        (None, Some(input)) => Ok(RenameTarget::Path(input)),
        (Some(_), Some(_)) => Err(DocError::RenameDestination(
            "a rename takes exactly one destination: pass --new-stem or --path, not both"
                .to_string(),
        )),
        (None, None) => Err(DocError::RenameDestination(
            "a rename needs a destination: pass --new-stem or --path".to_string(),
        )),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one linear transaction: validate, plan, lock, batch, move, confirm"
)]
fn doc_rename_checked_inner_full(
    vault: &Vault,
    id_or_path: &str,
    target: RenameTarget<'_>,
    expected_version: &str,
    hooks: RenameHooks<'_>,
    annotations: &[crate::tool_filter::ToolAnnotation],
) -> Result<DocRenameOutcome, DocError> {
    let after_scan: &dyn Fn() = hooks.after_scan.unwrap_or(&|| {});
    // One register read at the start of the command: the subject's own
    // resolution, the inbound-span decisions and the plan's candidates all
    // answer from this snapshot. A registered move refreshes it after the
    // register rewrite and returns the refreshed view.
    let mut register = crate::target::RegisterSnapshot::load(vault);
    // Step 1: validate the caller's version against the resolved doc.
    // Resolution is the shared precedence, so a duplicate stem is a loud
    // ambiguity here rather than a rename of whichever file sorted first.
    let current = read_doc_with(vault, id_or_path, &register)?;
    if expected_version.is_empty() {
        return Err(DocError::Precondition(
            crate::mutation::PreconditionError::required(id_or_path),
        ));
    }
    validate_version(vault, &current, expected_version)?;
    // The move's source address is the graph's, computed once and used by
    // the plan and by the depth this destination preserves.
    let old_rel = graph_address(vault, &current.path);
    let old_key = crate::target::register_key(vault, &current.path);
    let registered_entry = old_key.as_ref().and_then(|key| {
        register
            .entries()
            .iter()
            .find(|entry| entry.key == *key)
            .cloned()
    });
    let is_registered = registered_entry.is_some();
    let doc_type = registered_entry.as_ref().map_or_else(
        || current.field_str("type").unwrap_or_default(),
        |entry| entry.declared_type.clone(),
    );
    let source_route = if is_registered {
        ImportRoute::Register
    } else {
        ImportRoute::Frontmatter
    };
    let mut warnings: Vec<crate::warning::Warning> = Vec::new();
    let mut adr: Option<AdrImportIdentity> = None;
    let mut category_missing = false;
    let stem_target = matches!(target, RenameTarget::Stem(_));
    let mut stem_clean: Option<String> = None;

    let (mut new_path, directory) = match target {
        RenameTarget::Stem(stem) => {
            let clean = validate_rename_stem(stem)?;
            stem_clean = Some(clean.clone());
            if is_registered {
                // The default for a registered file preserves the current
                // parent directory; the `dir` key and placement rules never
                // apply to it.
                let parent = current
                    .path
                    .parent()
                    .map_or_else(|| vault.root.clone(), Path::to_path_buf);
                (parent.join(format!("{clean}.md")), parent)
            } else {
                let placement = register.placement();
                if let Some(reason) = placement.refusal(&doc_type) {
                    return Err(DocError::Config(reason));
                }
                let base = placement.dir(&doc_type);
                let category = current.field_str("category");
                let (directory, missing) = placement_directory(
                    vault,
                    &old_rel,
                    &doc_type,
                    base.as_deref(),
                    category.as_deref(),
                )?;
                category_missing = missing;
                (directory.join(format!("{clean}.md")), directory)
            }
        }
        RenameTarget::Path(input) => {
            let parsed = parse_rename_path(input)?;
            let destination = CreateDestination::File(parsed);
            let resolved = resolve_create_destination(vault, &destination)?;
            if resolved.route != source_route {
                let new_rel = graph_address(vault, &resolved.absolute);
                return Err(rename_boundary_refusal(
                    &old_rel,
                    &new_rel,
                    source_route,
                    resolved.route,
                ));
            }
            (resolved.absolute, resolved.directory)
        }
        RenameTarget::ResolvedDocs(destination) => {
            // The placement resolver has already walked the destination
            // below the resolved docs root; this assertion is the
            // transaction's own backstop that the resolved path lies under
            // the docs route's containment root and stays on the docs side
            // of the register boundary.
            let docs_root = docs_route_root(vault)?;
            if !destination.starts_with(&docs_root) {
                let display = crate::graph::vault_relative_path(vault, destination);
                return Err(DocError::EntryPath {
                    path: display.clone(),
                    reason: format!("{display} does not resolve under the docs root"),
                });
            }
            if source_route != ImportRoute::Frontmatter {
                let new_rel = graph_address(vault, destination);
                return Err(rename_boundary_refusal(
                    &old_rel,
                    &new_rel,
                    source_route,
                    ImportRoute::Frontmatter,
                ));
            }
            let directory = destination.parent().map(Path::to_path_buf).ok_or_else(|| {
                DocError::NotFound(crate::graph::vault_relative_path(vault, destination))
            })?;
            (destination.to_path_buf(), directory)
        }
    };
    // The destination directory's flock comes first: it is the name
    // namespace the file lands in. An ADR name is allocated from a scan of
    // the whole docs tree under this destination-directory key, so a
    // concurrent writer in another directory can allocate the same number.
    // No source-directory and no docs-root key is taken.
    let _dir_lock = crate::edit_batch::lock_target_path(vault, &directory)?;
    if !is_registered && stem_target {
        // The identity is resolved under that lock and before the plan: an
        // allocated ADR name is an input to the destination address.
        adr = adr_rename_identity(vault, &current.path, &doc_type)?;
        if let Some(identity) = &adr {
            let clean = stem_clean.as_deref().unwrap_or_default();
            new_path = directory.join(format!("{}-{clean}.md", identity.number));
        }
    } else if !is_registered && !stem_target && doc_type == "adr" {
        adr = adr_explicit_path_identity(vault, &current.path, &new_path, &doc_type)?;
    }
    if category_missing {
        let landed = graph_address(vault, &new_path);
        warnings.push(crate::warning::Warning::new(
            "SCHEMA",
            crate::warning::WarningSeverity::Warning,
            landed.as_str(),
            0,
            0,
            format!(
                "research-note has no category field, so it landed at {landed}; set \
                 category in its frontmatter (for example, category: projects) to place \
                 it under docs/research/<category>/"
            ),
        ));
    }

    // No-op: the same destination, compared canonically. The destination is
    // derived from the walked docs root while the document carries the
    // resolved write path, so a string equality is false for a document
    // nobody moved and the existence check below then refuses the
    // document's own path. Report the document's own address and the
    // unchanged version (no-op mutators return the unchanged current
    // version).
    if same_destination(&new_path, &current.path) {
        let version = current.version();
        return Ok(DocRenameOutcome {
            path: walked_spelling(vault, &current.path),
            version,
            rewritten: Vec::new(),
            skipped: Vec::new(),
            managed_write: false,
            register,
            stale_forward_targets: Vec::new(),
            warnings,
        });
    }
    // Destination checks. A registered destination obeys the register
    // entry rules and its key must be admissible; a docs-tree destination
    // refuses an occupied leaf — a file, a directory, or a symlink
    // (dangling included) — before any write.
    let mut new_key: Option<String> = None;
    if is_registered {
        let old_key = old_key.as_deref().ok_or_else(|| {
            DocError::Config("a registered file resolved without a register key".to_string())
        })?;
        new_key = Some(validate_register_rename_destination(
            vault, &register, old_key, &new_path, None,
        )?);
    } else {
        match fs::symlink_metadata(&new_path) {
            Ok(metadata) => refuse_occupied_create_path(vault, &new_path, &metadata)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(DocError::Io(error)),
        }
    }

    // Step 3: plan the inbound-link rewrites from a FRESH graph. The
    // inbound set spans the canonical relative form, the vault-root form,
    // and the unambiguous stem form; each file's rewritten body carries
    // the destination computed from that file's OWN directory through the
    // one writer formatter, with its fragment and label preserved.
    // The move's two addresses are the graph's, not the write path's: a
    // resolved path is not a node, so an address derived from it finds no
    // linker and the plan comes back empty for a document that has them.
    let new_rel = graph_address(vault, &new_path);
    let plan = plan_move_rewrites_with(vault, &register, &old_rel, &new_rel, after_scan)?;
    let rewritten = plan.planned();
    let skipped = plan.skipped();
    let managed_write = plan.managed_write();
    // The destination directory is created under the held directory key,
    // after the plan's completeness gate and before the first content write:
    // a plan that aborts leaves the tree untouched, and a creation failure is
    // an ordinary IO error because nothing has committed yet.
    fs::create_dir_all(&directory)?;

    // Step 4: acquire the transaction's whole key set as ONE ordered list —
    // the ascending path pass over the source, the destination and every
    // planned inbound path, then the ascending issue pass — and hold it to
    // the end of the transaction. Plan order after the source key would let
    // two concurrent moves take the same two keys in opposite orders and
    // block forever; a whole-struct borrow must precede the partial move of
    // `plan.rewrites`.
    let _locks = lock_move_transaction(vault, &current.path, &new_path, &plan)?;
    let rewrites = plan.rewrites;
    // Re-read and revalidate the source under its held key: the plan was
    // built without the file keys, so the bytes the caller's token
    // described are re-checked before any rewrite commits.
    let current = read_move_source(vault, &current.path)?;
    validate_version(vault, &current, expected_version)?;
    // The destination checks bind under the destination directory's key
    // and the destination file's key. Re-checking before the batch keeps
    // an occupied destination from committing rewrites first. The
    // destination file key is part of the one landing key set: `docs/` is
    // this arm's own destination directory, so the directory key already
    // excludes another landing here; the file key holds the landed path
    // through the step-7 confirmation read, and it is the member that
    // makes the set correct for the category arms, whose destination
    // directory key does not cover the path they land on.
    if new_path.exists() {
        return Err(DocError::Exists(crate::graph::vault_relative_path(
            vault, &new_path,
        )));
    }

    // Step 5: commit the inbound-link rewrites through the lock-held
    // writers. The batch's preflight is atomic: a stale token on any
    // inbound file blocks the rename with NO inbound file written, so the
    // doc stays at its original path with its inbound files unchanged. A
    // failure in the write phase is a partial effect and is reported as
    // one.
    let planned = rewrites.len();
    apply_inbound_rewrites_locked(
        vault,
        &rewrites,
        Some(&register),
        &old_rel,
        &plan.forward_targets,
    )
    .map_err(|error| inbound_batch_error(vault, &current.path, &new_path, planned, error))?;
    // The batch committed: from here on every failure is a partial effect,
    // reported with the phases that completed.
    let inbound = InboundProgress {
        written: planned,
        planned,
    };
    // A phase records an observed commit point: a batch with no files
    // committed nothing, so it contributes no phase.
    let completed = if planned > 0 {
        vec![MovePhase::InboundRewrites]
    } else {
        Vec::new()
    };

    // Step 6: rename the target doc. This is a single filesystem rename,
    // atomic on the same filesystem. The exists re-check immediately
    // before it is the last-moment guard: `fs::rename` replaces an
    // existing destination, and only a writer that bypasses the vault's
    // locks can create the destination after the pass above.
    if new_path.exists() {
        let cause = DocError::Exists(crate::graph::vault_relative_path(vault, &new_path));
        return Err(partial_move_error(
            vault,
            &current.path,
            &new_path,
            inbound,
            completed,
            cause,
        ));
    }
    if let Err(cause) = fs::rename(&current.path, &new_path) {
        return Err(partial_move_error(
            vault,
            &current.path,
            &new_path,
            inbound,
            completed,
            DocError::Io(cause),
        ));
    }
    // The rename committed: the phase is recorded before every later write,
    // so a failure in one is reported as the partial effect it is rather
    // than as a rejection that claims nothing was written.
    let mut completed = completed;
    completed.push(MovePhase::Moved);
    if let Some(hook) = hooks.after_move
        && let Err(cause) = hook(&new_path)
    {
        return Err(partial_rename_error(
            is_registered,
            vault,
            &current.path,
            &new_path,
            inbound,
            completed,
            cause,
        ));
    }
    // An allocated ADR number is recorded in the document as well as welded
    // into its name: the number ledger reads the field, so a name that claims
    // one without it leaves half the claim. The write lands on the moved file
    // under the held keys, before the confirmation read, so the token the
    // caller receives is the post-write one. A registered file never takes
    // this write: its identity is the register entry.
    if !is_registered && let Some(identity) = adr.as_ref().filter(|identity| identity.writes_field)
    {
        write_adr_field(vault, &new_path, &doc_type, &identity.number).map_err(|cause| {
            partial_rename_error(
                is_registered,
                vault,
                &current.path,
                &new_path,
                inbound,
                completed.clone(),
                cause,
            )
        })?;
    }

    // Register rewrite: the config key is taken last, after the path, file
    // and issue keys; the new key is set first and the old key removed
    // second, so every intermediate state names the file and a crash leaves
    // a stale entry rather than a phantom. Stop at the first failed patch.
    if is_registered {
        let old_key = old_key.as_deref().unwrap_or_default();
        let new_key = new_key.as_deref().unwrap_or_default();
        if hooks.reverse_register_order {
            if let Err(error) = crate::config_edit::remove_managed_path(vault, old_key, annotations)
            {
                return Err(partial_rename_error(
                    true,
                    vault,
                    &current.path,
                    &new_path,
                    inbound,
                    completed,
                    DocError::Config(error.to_string()),
                ));
            }
            if let Some(hook) = hooks.after_register_set
                && let Err(cause) = hook(&new_path)
            {
                return Err(partial_rename_error(
                    true,
                    vault,
                    &current.path,
                    &new_path,
                    inbound,
                    completed,
                    cause,
                ));
            }
            if let Err(error) =
                crate::config_edit::set_managed_path(vault, new_key, &doc_type, annotations)
            {
                return Err(partial_rename_error(
                    true,
                    vault,
                    &current.path,
                    &new_path,
                    inbound,
                    completed,
                    DocError::Config(error.to_string()),
                ));
            }
            completed.push(MovePhase::RegisterRemoved);
            completed.push(MovePhase::RegisterSet);
        } else {
            let after_set = || -> Result<(), crate::config::ConfigError> {
                if let Some(hook) = hooks.after_register_set {
                    hook(&new_path)
                        .map_err(|error| crate::config::ConfigError::Config(error.to_string()))?;
                }
                Ok(())
            };
            match crate::config_edit::rewrite_managed_path_with_hook(
                vault,
                old_key,
                new_key,
                &doc_type,
                annotations,
                &after_set,
            ) {
                Ok(()) => {
                    completed.push(MovePhase::RegisterSet);
                    completed.push(MovePhase::RegisterRemoved);
                }
                Err(stop) => {
                    if stop.set_applied {
                        completed.push(MovePhase::RegisterSet);
                    }
                    let cause = DocError::Config(stop.error.to_string());
                    return Err(partial_rename_error(
                        true,
                        vault,
                        &current.path,
                        &new_path,
                        inbound,
                        completed,
                        cause,
                    ));
                }
            }
        }
        register = crate::target::RegisterSnapshot::load(vault);
    }

    // Step 7: confirm the move landed and read the token the caller uses
    // next. The source may be in its own inbound set, so its bytes can be
    // the batch's rewrite rather than the pre-batch text: the token is
    // read from the landed file, and this read is the transaction's last
    // fallible step. A failure here reports the phases the arm actually
    // reached: the rename committed the move and writes no destination
    // text, so `destination_written` is the category arm's phase and is
    // never claimed here.
    let after = read_doc_at(&new_path).map_err(|cause| {
        partial_rename_error(
            is_registered,
            vault,
            &current.path,
            &new_path,
            inbound,
            completed.clone(),
            cause,
        )
    })?;

    let version = after.version();
    // The move committed: repeat the forward-target reconciliation so an
    // unkeyed writer's relocation in the window is reported, never claimed
    // clean.
    let stale_forward_targets = stale_forward_targets_after_commit(&new_rel, &plan.forward_targets);
    Ok(DocRenameOutcome {
        path: walked_spelling(vault, &new_path),
        version,
        rewritten,
        skipped,
        managed_write,
        register,
        stale_forward_targets,
        warnings,
    })
}

/// One source file in a `doc repair-links` plan and the destinations its
/// links are emitted to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairLinkRewrite {
    /// The vault-relative source file that will be rewritten.
    pub source: String,
    /// The destinations emitted for the links that named the vanished path.
    pub destinations: Vec<String>,
}

/// The plan/report of `doc repair-links`: the rewritten sources and
/// destinations, the protected and archived files skipped, and whether the
/// writes were applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairLinksReport {
    /// The vanished path the user moved from, vault-root-relative.
    pub moved_from: String,
    /// The path the file now sits at, vault-root-relative.
    pub moved_to: String,
    /// Whether this was a dry run (plan only, no writes).
    pub dry_run: bool,
    /// Whether the plan's writes were applied.
    pub applied: bool,
    /// The rewritten sources and the destinations each link is emitted to.
    pub rewritten: Vec<RepairLinkRewrite>,
    /// Protected sources skipped because a managed History or Comments
    /// span carries a reference the repair may not rewrite.
    pub skipped: Vec<String>,
    /// Archived records skipped: history is immutable.
    pub archived: Vec<String>,
    /// Whether any rewrite runs through the managed writer.
    pub managed_write: bool,
}

/// A `doc repair-links` batch that failed after rewriting part of its plan.
#[derive(Debug)]
pub struct RepairLinksPartial {
    /// The path the moved document now occupies.
    pub moved_to: String,
    /// The moved document's version token, when it can be read.
    pub version: Option<String>,
    /// The batch's observed write progress.
    pub inbound: InboundProgress,
    /// The failure that stopped the write phase.
    pub cause: Box<DocError>,
}

impl RepairLinksPartial {
    /// One self-contained statement of the partial repair: the file
    /// progress, the moved-to path and version, and the cause rendered once.
    #[must_use]
    pub fn notice(&self) -> String {
        let retry = match &self.version {
            Some(version) => format!("moved-to version: {version}"),
            None => "the moved document's version could not be read".to_string(),
        };
        format!(
            "the repair did not complete: rewrote {} of {} inbound file(s); moved-to: {}; \
             {retry}; the write failed with: {}",
            self.inbound.written,
            self.inbound.planned,
            self.moved_to,
            cause_text(&self.cause),
        )
    }
}

/// Plan and apply `doc repair-links`: match links naming a vanished old
/// path under the shared grammar and rewrite them to the moved destination
/// through the shared inbound-link plan/apply cycle.
///
/// The vanished source is matched through a synthetic pre-move graph (a
/// ghost node at `moved_from`), so the existing classification and
/// rewriter run unchanged. The moved file itself is read from `moved_to`
/// and handled as an ordinary inbound source against its current location;
/// forward links are not re-anchored.
///
/// # Errors
///
/// [`DocError::EntryPath`] for a malformed destination,
/// [`DocError::RepairLinks`] for a refused input or a plan that cannot
/// prove its emitted destinations resolve to the moved document
/// unambiguously (a colliding destination stem, a destination that does
/// not resolve to the moved file, stale residue; nothing is written), and
/// [`DocError::RepairLinksPartial`] for a write-phase failure that
/// committed at least one rewrite.
pub fn repair_links_checked(
    vault: &Vault,
    moved_from: &str,
    moved_to: &str,
    dry_run: bool,
) -> Result<RepairLinksReport, DocError> {
    repair_links_checked_with_report(vault, moved_from, moved_to, dry_run, &|_| {})
}

/// [`repair_links_checked`] with a callback invoked with the plan before
/// any write (and for a dry run), so the command can print the plan before
/// applying.
///
/// # Errors
///
/// The errors of [`repair_links_checked`].
#[expect(
    clippy::too_many_lines,
    reason = "one linear plan: validate, build the pre-move view, classify and rewrite, then apply"
)]
pub fn repair_links_checked_with_report(
    vault: &Vault,
    moved_from: &str,
    moved_to: &str,
    dry_run: bool,
    on_plan: &dyn Fn(&RepairLinksReport),
) -> Result<RepairLinksReport, DocError> {
    let refuse = |message: String| DocError::RepairLinks(message);
    let parse_one = |input: &str, role: &str| -> Result<PathBuf, DocError> {
        match parse_create_destination(input) {
            Ok(CreateDestination::File(path)) => Ok(path),
            Ok(CreateDestination::Directory(_)) => Err(refuse(format!(
                "repair-links {role} {input} names a directory: name one vault-root-relative \
                 .md file"
            ))),
            Err(error) => Err(error),
        }
    };
    let old_path_rel = parse_one(moved_from, "moved-from")?;
    let new_path_rel = parse_one(moved_to, "moved-to")?;
    let rel_string = |path: &Path| -> String {
        path.components()
            .filter_map(|component| match component {
                Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/")
    };
    let old_rel = rel_string(&old_path_rel);
    let new_rel = rel_string(&new_path_rel);
    if old_rel == new_rel {
        return Err(refuse(format!(
            "moved-from and moved-to name the same path {old_rel}: name the old and new \
             paths of a moved file"
        )));
    }
    let old_os = vault.root.join(&old_rel);
    let new_os = vault.root.join(&new_rel);
    let register = crate::target::RegisterSnapshot::load(vault);
    let graph = crate::graph::build_vault_graph_with_register(vault, Some(&register))
        .map_err(|error| DocError::Io(std::io::Error::other(error.to_string())))?;
    if old_os.exists() || graph.has_node(&old_rel) {
        return Err(refuse(format!(
            "moved-from {old_rel} still resolves to a live file or document: use doc rename \
             or doc category set for a live document"
        )));
    }
    if !new_os.is_file() {
        return Err(refuse(format!(
            "moved-to {new_rel} does not exist on disk: name the file the moved document \
             now occupies"
        )));
    }
    let moved_id = fs::read_to_string(&new_os)
        .ok()
        .and_then(|text| crate::graph::node_id(&text));
    let plan = plan_repair_rewrites_with(
        vault,
        &register,
        &graph,
        &old_rel,
        &new_rel,
        moved_id,
        &|| {},
    )
    .map_err(|error| repair_verification_error(error, &new_rel))?;
    let mut rewritten: Vec<RepairLinkRewrite> = plan
        .destinations
        .iter()
        .map(|(source, destinations)| RepairLinkRewrite {
            source: source.clone(),
            destinations: destinations.clone(),
        })
        .collect();
    rewritten.sort_by(|left, right| left.source.cmp(&right.source));
    let skipped = plan.skipped();
    let mut archived: Vec<String> = plan
        .classification
        .iter()
        .filter(|(_, class)| *class == InboundClass::Archived)
        .map(|(path, _)| path.clone())
        .collect();
    archived.sort();
    archived.dedup();
    let managed_write = plan.managed_write();
    let mut report = RepairLinksReport {
        moved_from: old_rel.clone(),
        moved_to: new_rel.clone(),
        dry_run,
        applied: false,
        rewritten,
        skipped,
        archived,
        managed_write,
    };
    on_plan(&report);
    if dry_run {
        return Ok(report);
    }
    let rewrites = plan.rewrites;
    if !rewrites.is_empty() {
        let planned = rewrites.len();
        let paths = rewrites
            .iter()
            .filter_map(|(address, _, _, _)| address.path_target().map(Path::to_path_buf))
            .collect::<Vec<_>>();
        let _file_keys = crate::edit_batch::lock_path_keys_sorted(vault, &paths)?;
        let _issue_keys = crate::edit_batch::lock_issue_keys_sorted(vault, &rewrites, &[])?;
        match apply_inbound_rewrites_locked(vault, &rewrites, Some(&register), &old_rel, &[]) {
            Ok(()) => {}
            Err(InboundBatchError::Preflight(cause)) => return Err(cause),
            Err(InboundBatchError::Partial { written, cause }) => {
                let version = read_doc(vault, &new_os.display().to_string())
                    .ok()
                    .map(|doc| doc.version());
                return Err(DocError::RepairLinksPartial(Box::new(RepairLinksPartial {
                    moved_to: new_rel,
                    version,
                    inbound: InboundProgress { written, planned },
                    cause: Box::new(cause),
                })));
            }
        }
    }
    report.applied = !rewrites.is_empty();
    Ok(report)
}

/// The report text for one emitted destination.
fn emitted_report_text(emitted: &Emitted) -> String {
    match emitted {
        Emitted::Markdown(uri) | Emitted::Reanchored { uri, .. } => uri.clone(),
        Emitted::WikiPath(target) | Emitted::WikiStem(target) => format!("[[{target}]]"),
    }
}

/// The sorted, deduplicated report strings for one rewrite's emitted
/// destinations.
fn emitted_destinations(emitted: &[Emitted]) -> Vec<String> {
    let mut destinations: Vec<String> = emitted.iter().map(emitted_report_text).collect();
    destinations.sort();
    destinations.dedup();
    destinations
}

/// Translate a pre-write verification refusal into the repair command's
/// error vocabulary: the source is named with the ambiguity that stopped
/// the rewrite, and nothing has been written.
fn repair_verification_error(error: DocError, new_rel: &str) -> DocError {
    match error {
        DocError::InboundIncomplete { path, problem, .. } => {
            let detail = if problem.contains("destination that does not resolve") {
                "the emitted destination does not unambiguously resolve to the moved document \
                 after the move (a colliding destination stem, or a destination outside the \
                 vault's content roots)"
            } else if problem.contains("still references") {
                "the rewritten source still names the vanished path"
            } else {
                "the source could not be classified while planning the repair"
            };
            DocError::RepairLinks(format!(
                "cannot repair links: the inbound source {path} {problem} against \
                 {new_rel}: {detail}; nothing was written"
            ))
        }
        DocError::ReanchorRetargets {
            path,
            uri,
            resolves_to,
        } => DocError::RepairLinks(format!(
            "cannot repair links: the inbound source {path} destination {uri} would resolve \
             to {resolves_to} after the move; nothing was written"
        )),
        other => other,
    }
}

/// Convert an absolute path to the vault-relative, `/`-separated form
/// `build_vault_graph` uses for node paths. Symlinks are not resolved
/// (the rename seam works on the canonical paths already).
fn graph_normalize_path(vault: &Vault, path: &Path) -> String {
    crate::graph::vault_relative_path(vault, path)
}

/// A document's graph address: the spelling the content walk reports,
/// vault-relative and `/`-separated.
///
/// A document has three addresses and they are never the same value: the
/// write path is resolved, the lock key is canonical, and the graph names
/// the document by the walked spelling. This is the third one, and it is
/// the exact inverse of [`docs_route_root`]: a path under the resolved docs
/// root has that prefix restored to the walked docs root first. Pure path
/// arithmetic, so a destination that is not a node yet maps the same way.
pub(crate) fn graph_address(vault: &Vault, path: &Path) -> String {
    graph_normalize_path(vault, &walked_spelling(vault, path))
}

/// A document's address in the spelling the content walk reports: `path`
/// with the resolved docs prefix restored to the walked one. A docs root
/// that needs no resolution — and a path outside it — comes back unchanged.
///
/// This is the file form of a document's graph address (the vault-relative
/// form the link graph names it by), for a caller that reports or compares
/// paths: two spellings of one document compare equal once both are in it,
/// which a resolved write path and a walked destination never do.
#[must_use]
pub fn walked_spelling(vault: &Vault, path: &Path) -> PathBuf {
    let walked_docs = vault.docs_dir();
    let Some(resolved_docs) = resolve_existing_prefix(&walked_docs) else {
        return path.to_path_buf();
    };
    if resolved_docs == walked_docs {
        return path.to_path_buf();
    }
    match path.strip_prefix(&resolved_docs) {
        Ok(rest) => walked_docs.join(rest),
        Err(_) => path.to_path_buf(),
    }
}

/// The kind-aware address of one planned inbound-link rewrite: HOW the
/// rewrite is read and written back depends on the
/// resolved target kind — docs ride the doc reader/writer, live issues
/// ride the issue reader/writer (canonical render, so managed
/// frontmatter/sections come from the issue struct, never a raw
/// re-serialization), and plain-Markdown files ride a byte-preserving
/// raw writer, because a file nask does not manage must not gain managed
/// frontmatter or a managed History block.
#[derive(Debug)]
pub enum InboundRewrite {
    /// A nask doc under `docs/`; write back via
    /// [`write_doc_body_checked`].
    Doc(PathBuf),
    /// A live issue, by id; write back via
    /// [`crate::issue::write_issue_checked`].
    Issue(String),
    /// A repository-authored file that owns no managed tail — plain
    /// Markdown (the vault's unimported state) or a register entry. The
    /// rewrite is applied to its whole text and written back
    /// byte-for-byte, so only the link bytes change: the doc writer
    /// would inject a managed History entry and fold a tail into a file
    /// nask does not own.
    PlainMarkdown(PathBuf),
}

impl InboundRewrite {
    /// The file this target is written under, when the target is a
    /// path-keyed file. Issue targets are keyed by id and acquired in the
    /// transaction's issue-key pass, after its path pass.
    pub(crate) fn path_target(&self) -> Option<&Path> {
        match self {
            Self::Doc(path) | Self::PlainMarkdown(path) => Some(path),
            Self::Issue(_) => None,
        }
    }
}

/// One planned inbound rewrite: the kind-aware address, the version token
/// captured for that file, its rewritten body, and the vault-relative path
/// the body's emitted destinations were computed against.
///
/// The last member is the plan-time emission base. Every inbound file
/// keeps its path, so the base is the file's own path — except the moved
/// document itself, whose body travels to the destination. The preflight
/// compares it with the file's current path and, when the file still sits
/// there, with the path its own writer derives — both under the holds, so
/// a source that relocated between the graph scan and the write, or one
/// whose canonical location differs from where it sits, cannot receive
/// destinations computed for its old directory.
pub type InboundPlan = Vec<(InboundRewrite, String, String, String)>;

/// What one graph-reported inbound path is, before the move writes
/// anything.
///
/// The graph's inbound set is the completeness subject: every path it
/// reports is classified exactly once, and the classes are decided in one
/// fixed order, so they are disjoint by construction — the path-level
/// classes [`Archived`](Self::Archived) and [`Vanished`](Self::Vanished)
/// first, then [`Planned`](Self::Planned), [`Preserved`](Self::Preserved)
/// and [`Protected`](Self::Protected) by what the rewrite did, and
/// [`Unmatched`](Self::Unmatched) when it did nothing at all.
///
/// `Archived`, `Preserved` and `Protected` are the named exceptions: the
/// move completes and the file is left as written. `Planned` is a rewrite.
/// `Vanished` and `Unmatched` abort the move before its first byte,
/// because the alternative — dropping the path — lands a move whose
/// inbound link is stale while every operation reports success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundClass {
    /// The body changes; a rewrite is in the plan.
    Planned,
    /// The path is a closed-archived record, not a file. History is
    /// immutable, so there is nothing to rewrite.
    Archived,
    /// Every reference the move would change sits inside a managed History
    /// or Comments span, which is verbatim content the rewrite never
    /// touches. A repository-authored file owns no managed section, so its
    /// authored `## Comments` links are ordinary content and never land
    /// here for that reason.
    Protected,
    /// Every reference already names the document by an address the move
    /// keeps — its id, or a spelling the move's own emitter leaves
    /// byte-identical (a stem on a category move, say). Decided before
    /// [`Protected`](Self::Protected): a file carrying both a preserved
    /// reference and one inside a managed History or Comments span is
    /// `Preserved`, and the span content is left as written with it.
    Preserved,
    /// A live node the graph named, and the file is not there: a
    /// concurrent move relocated it between the scan and the plan read.
    Vanished,
    /// The file is there and the graph named it, but the rewriter found no
    /// reference to the moved document in it.
    Unmatched,
}

/// A move's inbound plan: the classification of every path the graph
/// reported, and the rewrites among them.
pub struct MovePlan {
    /// One entry per graph-reported inbound path, in the graph's order.
    pub classification: Vec<(String, InboundClass)>,
    /// The rewrites: one entry per [`InboundClass::Planned`] path.
    pub rewrites: InboundPlan,
    /// The protected account's candidates: every file carrying a reference
    /// the move may not rewrite — the reported inbound files classified
    /// protected, the live nodes whose masked `## Comments` span carried a
    /// reference to the moved document when the scan ran, and the moved
    /// body itself when its composed rewrite protected a forward
    /// destination.
    /// They are candidates, not a verdict: the report confirms each once at
    /// emission, so a reference removed before then is not named.
    pub protected_candidates: Vec<String>,
    /// The moved body's re-anchored forward destinations, deduplicated by
    /// target and sorted by it: the lock addresses the transaction holds
    /// and the identities it revalidates under those holds, so an emitted
    /// destination is never written against a target that has moved.
    pub(crate) forward_targets: Vec<ForwardTarget>,
    /// The destinations each planned source is emitted to, keyed by the
    /// vault-relative source path and sorted/deduplicated per source: the
    /// vanished-source repair report's source/destination pairs.
    pub(crate) destinations: Vec<(String, Vec<String>)>,
}

impl MovePlan {
    /// The vault-relative paths the plan rewrites.
    #[must_use]
    pub fn planned(&self) -> Vec<String> {
        self.classification
            .iter()
            .filter(|(_, class)| *class == InboundClass::Planned)
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// The vault-relative paths the plan leaves as written because a
    /// reference the move may not rewrite sits in a managed History or
    /// Comments span — the protected account's candidates, sorted and
    /// deduplicated. The moved document is named here at its old path when
    /// a forward destination in its body is protected; the report emits it
    /// at its destination. The transaction carries them out; the report
    /// confirms each once at emission and names the ones still standing.
    #[must_use]
    pub fn skipped(&self) -> Vec<String> {
        self.protected_candidates.clone()
    }

    /// Whether any rewrite runs through the managed writer (a nask doc or
    /// a live issue), whose auto-managed frontmatter and History the writer
    /// owns. Plain-Markdown rewrites change link bytes alone and do not
    /// count.
    #[must_use]
    pub fn managed_write(&self) -> bool {
        self.rewrites.iter().any(|(address, _, _, _)| {
            matches!(address, InboundRewrite::Doc(_) | InboundRewrite::Issue(_))
        })
    }
}

/// One destination the rewrite emitted, and the shape it was written in.
pub(crate) enum Emitted {
    /// A markdown URI, source-relative to the emitting body's directory.
    Markdown(String),
    /// A wikilink target naming the moved document by its new path.
    WikiPath(String),
    /// A wikilink target naming the moved document by its new stem.
    WikiStem(String),
    /// A forward destination in the moved body, re-anchored against the
    /// directory the body will live in: the emitted URI and the
    /// vault-relative target it must resolve to.
    Reanchored {
        /// The emitted source-relative destination, fragment included.
        uri: String,
        /// The vault-relative path the destination must name.
        target: String,
    },
}

impl Emitted {
    /// The destination bytes this entry wrote, when the entry is a
    /// markdown link.
    #[cfg(test)]
    fn destination(&self) -> Option<&str> {
        match self {
            Self::Markdown(uri) | Self::Reanchored { uri, .. } => Some(uri),
            Self::WikiPath(_) | Self::WikiStem(_) => None,
        }
    }
}

/// One live node a travelling body's markdown destination named at plan
/// time, carried out of the plan as the lock address the move transaction
/// holds and the identity the revalidation checks under the holds.
///
/// The class is the graph's own root rule, decided once at plan time: a
/// node under the issues root whose frontmatter carries an id is keyed and
/// checked by that id; every other node is keyed and checked by its path.
/// The lock key and the identity check therefore cannot disagree about a
/// target's class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ForwardTarget {
    /// A live node outside the issues root, or an issues-root node that
    /// carried no frontmatter id: identity is the path.
    Path {
        /// The emitted source-relative destination, fragment included.
        uri: String,
        /// The vault-relative live node path the destination named.
        target: String,
        /// The absolute path `target` names — the lock key's path and the
        /// existence the revalidation reads.
        abs: PathBuf,
    },
    /// A live node under the issues root that carried a frontmatter id.
    Issue {
        /// The emitted source-relative destination, fragment included.
        uri: String,
        /// The node's frontmatter id at plan time, as the graph read it.
        id: String,
        /// The vault-relative live node path the destination named.
        target: String,
        /// The absolute path `target` names — the file the revalidation
        /// reads to compare the id.
        abs: PathBuf,
    },
}

impl ForwardTarget {
    /// The vault-relative path the target names: the dedupe key and the
    /// path the abort names.
    fn target(&self) -> &str {
        match self {
            Self::Path { target, .. } | Self::Issue { target, .. } => target,
        }
    }
}

/// Classify one emitted forward destination against the plan-time graph:
/// the one point that decides a target's class.
///
/// The absolute path is `root.join(target)`; `Path::join` yields an
/// absolute argument unchanged, which is what the external-root register
/// fallback emits, so one expression covers both spellings.
fn classify_forward_target(
    vault: &Vault,
    graph: &crate::graph::Graph,
    uri: &str,
    target: &str,
) -> ForwardTarget {
    let abs = vault
        .root
        .join(target.replace('/', std::path::MAIN_SEPARATOR_STR));
    if graph.is_issue_path(target)
        && let Some(id) = graph
            .nodes()
            .iter()
            .find(|node| node.path == target)
            .and_then(|node| node.id.clone())
    {
        return ForwardTarget::Issue {
            uri: uri.to_string(),
            id,
            target: target.to_string(),
            abs,
        };
    }
    ForwardTarget::Path {
        uri: uri.to_string(),
        target: target.to_string(),
        abs,
    }
}

/// One planned rewrite as the pre-commit gate reads it: the rewritten
/// body, where that body reads from, its protection context, and every
/// destination the rewrite emitted.
pub(crate) struct PlannedCheck {
    /// The vault-relative path of the planned file.
    pub(crate) path: String,
    /// The path the body's relative destinations resolve against — where
    /// the body was read from.
    pub(crate) resolution_source: String,
    /// The path the body's emitted destinations are written against —
    /// where the body will live. The two differ for the moved document
    /// itself.
    pub(crate) emit_source: String,
    /// The body's protection context: which managed sections it owns, so
    /// the check and the rewrite agree on the ranges a move may not
    /// touch.
    pub(crate) context: crate::target::ProtectionContext,
    /// The rewritten body.
    pub(crate) text: String,
    /// Every destination the rewrite emitted.
    pub(crate) emitted: Vec<Emitted>,
    /// Every markdown URI the rewrite replaced, as byte spans of `text`.
    pub(crate) rewritten_spans: Vec<(usize, usize)>,
}

/// Check a move's plan before it writes a byte: every reference that names
/// the moved document today must name its destination once the move lands,
/// and every destination the rewrite emitted must resolve to it.
///
/// Both sides read through the graph's own predicates, never through a
/// shape guess about the target text: `graph` is the pre-move view (what a
/// reference names today) and `after` is the prospective post-move view
/// ([`crate::graph::Graph::relocated`]). A reference that named the old
/// address and does not name the new one is residue; a destination that
/// resolves to another node — a stem two documents would share, say — is a
/// mis-emitted reference. Either aborts the move before its first write.
///
/// The named exceptions are the ones the classification uses: a reference
/// inside a managed History or Comments span is verbatim content and is
/// never a rewrite target.
///
/// The moved body's entry — the one whose resolution source and emit
/// source differ — is also audited for retargeting: a markdown destination
/// that resolved to nothing before the move and resolves to a file after
/// it would silently change what the author's text names.
///
/// `old_rel` and `new_rel` are vault-relative, `/`-separated paths.
///
/// # Errors
///
/// [`DocError::InboundIncomplete`] naming the planned file, and
/// [`DocError::ReanchorRetargets`] naming the destination a move would
/// silently retarget.
pub(crate) fn verify_planned_rewrites(
    graph: &crate::graph::Graph,
    after: &crate::graph::Graph,
    old_rel: &str,
    new_rel: &str,
    planned: &[PlannedCheck],
) -> Result<(), DocError> {
    for check in planned {
        let spans = protected_link_spans(&check.text, check.context);
        let markdown_residue = parse::extract_markdown_links(&check.text)
            .iter()
            .any(|link| {
                graph.md_link_names_path(&link.uri, &check.resolution_source, old_rel)
                    && !after.md_link_names_path(&link.uri, &check.emit_source, new_rel)
                    && !in_protected_span(&spans, link.start, link.end)
            });
        let wikilink_residue = parse::extract_wikilinks(&check.text).iter().any(|link| {
            graph.resolve_target(&link.target) == Some(old_rel)
                && after.resolve_target(&link.target) != Some(new_rel)
                && !in_protected_span(&spans, link.start, link.end)
        });
        if markdown_residue || wikilink_residue {
            return Err(DocError::InboundIncomplete {
                path: check.path.clone(),
                moved: old_rel.to_string(),
                class: InboundClass::Unmatched,
                problem: "still references the document's previous path",
            });
        }
        let misemitted = check.emitted.iter().any(|emitted| match emitted {
            Emitted::Markdown(uri) => !after.md_link_names_path(uri, &check.emit_source, new_rel),
            Emitted::WikiPath(target) | Emitted::WikiStem(target) => {
                after.resolve_target(target) != Some(new_rel)
            }
            Emitted::Reanchored { uri, target } => {
                !after.md_link_names_path(uri, &check.emit_source, target)
            }
        });
        if misemitted {
            return Err(DocError::InboundIncomplete {
                path: check.path.clone(),
                moved: old_rel.to_string(),
                class: InboundClass::Unmatched,
                problem: "was rewritten to a destination that does not resolve to the document \
                         after the move",
            });
        }
        // The moved body's own entry reads at one path and is written from
        // another; every other entry keeps its path, so nothing can
        // retarget there.
        if check.resolution_source != check.emit_source {
            verify_reanchor_targets(graph, after, check)?;
        }
    }
    Ok(())
}

/// The retarget audit for one body that travels: a markdown destination
/// that resolved to nothing before the move and resolves to a file after
/// it would silently change what the author's text names — the author
/// wrote a dead reference and the tool would hand back a live one to a
/// file the author never named. The move aborts before its first write.
///
/// Destinations the rewrite emitted are excluded by the span the rewrite
/// recorded for each replacement, never by destination text: two links in
/// one body can share text at different positions — the emitted one and
/// the author's dead one — and only the span tells them apart. A
/// destination that is dead on both sides is left alone — the move did
/// not change it.
fn verify_reanchor_targets(
    graph: &crate::graph::Graph,
    after: &crate::graph::Graph,
    check: &PlannedCheck,
) -> Result<(), DocError> {
    for link in parse::extract_markdown_links(&check.text) {
        let emitted = markdown_uri_span(&check.text, link.start, link.end)
            .is_some_and(|span| check.rewritten_spans.contains(&span));
        if emitted {
            continue;
        }
        if graph
            .resolve_md_uri(&check.resolution_source, &link.uri)
            .is_some()
        {
            continue;
        }
        if let Some(target) = after.resolve_md_uri(&check.emit_source, &link.uri) {
            return Err(DocError::ReanchorRetargets {
                path: check.path.clone(),
                uri: link.uri.clone(),
                resolves_to: target.to_string(),
            });
        }
    }
    Ok(())
}

/// Plan the inbound-link rewrites for a move of `old_rel` to `new_rel`
/// (both vault-relative, `/`-separated).
///
/// The inbound set comes from a FRESH graph ([`crate::graph::Graph::inbound_files`])
/// — the canonical source-relative form, the vault-root form, and the
/// unambiguous stem form all count. Each rewritten body carries the
/// destination computed from that file's OWN directory through the one
/// writer formatter ([`crate::link_form::canonical_relative`]), so two
/// inbound files in different directories receive different strings, and
/// the fragment and the label are preserved.
///
/// The read is KIND-AWARE: a live issue backlinker rides the issue reader
/// (its writer re-renders canonically), a nask doc rides the doc reader
/// and writer, and a plain-Markdown file (no nask frontmatter) rides the
/// doc reader for its text but is written back verbatim — only the link
/// bytes change, so a file nask does not manage gains no managed
/// frontmatter and no managed History block.
///
/// Every path the graph reports is classified exactly once
/// ([`InboundClass`]). The plan's rewrites plus the named exceptions
/// account for the whole set; a [`InboundClass::Vanished`] or
/// [`InboundClass::Unmatched`] path aborts the move before any byte is
/// written, naming the file. Dropping such a path instead would land the
/// move with a stale link behind it while every operation reported
/// success.
///
/// The moved document is a second subject. When the graph already reports
/// it (a self reference), its single entry carries both the inbound
/// rewrite and the re-anchoring of its own forward destinations. When it
/// does not, its body is read after the coverage check as a SYNTHETIC
/// entry — never a member of the reported set — and is written only when a
/// forward destination the move changes survives: one whose spelling the
/// move leaves alone adds no write, and one the move may not rewrite (a
/// managed History or Comments span) is named in the protected account.
///
/// # Errors
///
/// [`DocError::Io`] when the graph scan fails, the read errors of the
/// inbound files ([`DocError::NotFound`], [`DocError::Parse`]),
/// [`DocError::InboundIncomplete`] when a reported path cannot be
/// classified as planned or as a named exception, and
/// [`DocError::ReanchorRetargets`] when the move would make an unresolved
/// destination resolve to a file.
fn plan_inbound_rewrites(
    vault: &Vault,
    register: &crate::target::RegisterSnapshot,
    old_rel: &str,
    new_rel: &str,
) -> Result<MovePlan, DocError> {
    plan_inbound_rewrites_with(
        vault,
        register,
        old_rel,
        new_rel,
        &|| {},
        SourceNode::Optional,
    )
}

/// Whether a plan requires its source address to name a graph node. A move
/// of an existing document does: the address is the graph's, so a plan that
/// finds no node is not an empty plan but a vacuous one — the document has
/// linkers the search cannot see. An import plans from a file the graph does
/// not hold yet, so it requires nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceNode {
    /// The source address must be a path the graph holds a node at.
    Required,
    /// The source address may name a file the graph does not hold.
    Optional,
}

/// [`plan_inbound_rewrites_with`] for a move of an existing document: the
/// source address must name a node, or the move refuses before any write.
fn plan_move_rewrites_with(
    vault: &Vault,
    register: &crate::target::RegisterSnapshot,
    old_rel: &str,
    new_rel: &str,
    after_scan: &dyn Fn(),
) -> Result<MovePlan, DocError> {
    plan_inbound_rewrites_with(
        vault,
        register,
        old_rel,
        new_rel,
        after_scan,
        SourceNode::Required,
    )
}

/// [`plan_inbound_rewrites`] with a hook run after the graph scan and
/// before the first file is read — the seam a test uses to relocate a file
/// between the two, which is the state a concurrent move produces.
fn plan_inbound_rewrites_with(
    vault: &Vault,
    register: &crate::target::RegisterSnapshot,
    old_rel: &str,
    new_rel: &str,
    after_scan: &dyn Fn(),
    source_node: SourceNode,
) -> Result<MovePlan, DocError> {
    // The scan answers its register question from the command's snapshot,
    // so the whole move reads `nask.yaml` once.
    let live = crate::graph::build_vault_graph_with_register(vault, Some(register))
        .map_err(|error| DocError::Io(std::io::Error::other(error.to_string())))?;
    // A move of an existing document addresses a node. An address the graph
    // does not hold finds no linker, so the plan would be vacuous rather
    // than empty — the state that lands a rename with every inbound link
    // left stale. Refuse it while nothing has been written.
    if source_node == SourceNode::Required && !live.has_node(old_rel) {
        return Err(DocError::MoveSourceNotIndexed {
            path: old_rel.to_string(),
        });
    }
    let after = live.relocated(old_rel, new_rel);
    plan_with_graphs(
        vault,
        register,
        &live,
        &after,
        old_rel,
        new_rel,
        after_scan,
        PlanBasis::Move,
    )
}

/// Plan the vanished-source rewrites of a user-made move (`doc
/// repair-links`) through the shared planner: the ghost pre-move view is
/// the matching graph, the live post-move graph is the prospective view
/// every emitted destination must resolve against, and the moved body is
/// read at its new path without forward re-anchoring.
///
/// # Errors
///
/// The errors of [`plan_with_graphs`]; a verification refusal is
/// translated into [`DocError::RepairLinks`] naming the source and the
/// ambiguity before any write.
fn plan_repair_rewrites_with(
    vault: &Vault,
    register: &crate::target::RegisterSnapshot,
    live: &crate::graph::Graph,
    old_rel: &str,
    new_rel: &str,
    moved_id: Option<String>,
    after_scan: &dyn Fn(),
) -> Result<MovePlan, DocError> {
    let pre_move = live.pre_move_view(old_rel, new_rel, moved_id);
    plan_with_graphs(
        vault,
        register,
        &pre_move,
        live,
        old_rel,
        new_rel,
        after_scan,
        PlanBasis::Repair,
    )
}

/// Whether a plan describes a move nask performs or a repair of a move the
/// user made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanBasis {
    /// A move nask performs: the pre-move graph is the live graph, the
    /// moved body is read at its old path and re-anchored, and the
    /// post-move view is that graph relocated.
    Move,
    /// A repair after a user-made move: the pre-move view is a ghost at
    /// the old path, and the moved body is read at its new path without
    /// re-anchoring.
    Repair,
}

/// The shared plan body both bases run: classify every reported inbound
/// path, rewrite it through the one link formatter, collect the planned
/// checks, verify them against the prospective post-move graph before any
/// write, and return the plan.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "one linear plan: classify, rewrite, collect the masked-span candidates, verify"
)]
fn plan_with_graphs(
    vault: &Vault,
    register: &crate::target::RegisterSnapshot,
    graph: &crate::graph::Graph,
    after: &crate::graph::Graph,
    old_rel: &str,
    new_rel: &str,
    after_scan: &dyn Fn(),
    basis: PlanBasis,
) -> Result<MovePlan, DocError> {
    let repair = basis == PlanBasis::Repair;
    let reported = graph.inbound_files(old_rel);
    let reported_len = reported.len();
    after_scan();
    let mut classification: Vec<(String, InboundClass)> = Vec::with_capacity(reported.len());
    let mut rewrites: InboundPlan = Vec::new();
    let mut planned: Vec<PlannedCheck> = Vec::new();
    let mut destinations: Vec<(String, Vec<String>)> = Vec::new();
    // Whether the moved document is among the reported paths (it names
    // itself), and whether its composed rewrite left a destination the
    // move may not touch.
    let mut moved_reported = false;
    let mut moved_protected = false;
    // The protected account is keyed on what the rewrite did, not on the
    // file's class: a file carrying a rewritten reference and a managed-span
    // reference classifies by the rewrite (planned or preserved), yet still
    // holds a reference the move may not touch.
    let mut protected_rewrites: Vec<String> = Vec::new();
    for source_rel in reported {
        if graph.is_archived_path(&source_rel) {
            classification.push((source_rel, InboundClass::Archived));
            continue;
        }
        // The graph returns vault-relative paths with `/` separators;
        // convert back to an OS-native path for the kind-aware read.
        let source_os = vault
            .root
            .join(source_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if !source_os.is_file() {
            return Err(DocError::InboundIncomplete {
                path: source_rel,
                moved: old_rel.to_string(),
                class: InboundClass::Vanished,
                problem: "is no longer a live file",
            });
        }
        // The command's register snapshot answers the resolver's path-leg
        // register question, so this per-file resolution costs no config
        // read: one move reads `nask.yaml` once, not once per inbound file.
        let resolved =
            crate::target::resolve_with(vault, &source_os.display().to_string(), register);
        // The rewrite scope is the source target's protection context: a
        // managed body's History and Comments spans are verbatim content
        // and are never rewrite targets; a repository-authored file
        // (plain Markdown, or a register entry) owns no managed section,
        // so its user `## Comments` links are graph edges like any other.
        let context = resolved.as_ref().map_or(
            crate::target::ProtectionContext::new(
                crate::target::TargetKind::ImportedDoc,
                crate::target::RegisterMembership::Unregistered,
            ),
            |target| inbound_rewrite_context_with(vault, register, target),
        );
        // A relative destination is emitted from where the rewritten body
        // will live. Every inbound file keeps its path, so its source is
        // also its emit source — except a moved document whose body
        // travels to the destination: its links are read against the old
        // directory and written against the new one.
        let is_travelling = !repair && source_rel == old_rel;
        let emit_source = if is_travelling {
            new_rel
        } else {
            source_rel.as_str()
        };
        // `verbatim` carries the repository-authored file's parsed document
        // when the rewrite must be written back whole: the doc writer would
        // recompute auto fields, fold the tail and append a managed History
        // entry, injecting managed blocks into a file nask does not own.
        let inbound = match read_inbound_source(vault, &source_os, resolved.as_ref().ok(), context)
        {
            Ok(inbound) => inbound,
            // A planned inbound file that vanished between the planning
            // read and this one is the completeness failure, not a parse
            // error: name it as the vanished file it is.
            Err(_vanished) if !source_os.is_file() => {
                return Err(DocError::InboundIncomplete {
                    path: source_rel,
                    moved: old_rel.to_string(),
                    class: InboundClass::Vanished,
                    problem: "vanished before its rewrite could be planned",
                });
            }
            Err(cause) => return Err(cause),
        };
        let rewritten = rewrite_inbound_links(
            &inbound.body,
            &source_rel,
            emit_source,
            old_rel,
            new_rel,
            graph,
            context,
        );
        let BodyRewrite {
            text,
            relocated,
            preserved,
            protected,
            emitted,
            rewritten_spans,
        } = rewritten;
        let captured_destinations = emitted_destinations(&emitted);
        if protected > 0 {
            protected_rewrites.push(source_rel.clone());
        }
        let class = if relocated > 0 {
            InboundClass::Planned
        } else if preserved > 0 {
            InboundClass::Preserved
        } else if protected > 0 {
            InboundClass::Protected
        } else {
            InboundClass::Unmatched
        };
        if class == InboundClass::Unmatched {
            return Err(DocError::InboundIncomplete {
                path: source_rel,
                moved: old_rel.to_string(),
                class: InboundClass::Unmatched,
                problem: "carries no reference to the moved document",
            });
        }
        if is_travelling {
            // The moved document is in its own inbound set (a self
            // reference): its single entry carries both the inbound
            // rewrite and the forward re-anchor the rewrite already
            // composed, classified once.
            moved_reported = true;
            moved_protected = protected > 0;
        }
        // The check list carries every rewrite, plus the moved body's own
        // entry whether or not it is written: the retarget audit runs over
        // its final bytes either way.
        if class == InboundClass::Planned || is_travelling {
            planned.push(PlannedCheck {
                path: source_rel.clone(),
                resolution_source: source_rel.clone(),
                emit_source: emit_source.to_string(),
                context,
                text: text.clone(),
                emitted,
                rewritten_spans,
            });
        }
        if class == InboundClass::Planned {
            destinations.push((source_rel.clone(), captured_destinations));
            let text = match inbound.verbatim {
                Some(mut parsed) => {
                    parsed.body = text;
                    parsed.to_markdown()
                }
                None => text,
            };
            rewrites.push((
                inbound.address,
                inbound.version,
                text,
                emit_source.to_string(),
            ));
        }
        classification.push((source_rel, class));
    }
    // Coverage: one class per reported path, so the plan's rewrites plus
    // the named exceptions are the graph's inbound set — never a subset.
    // Every branch above either classifies the path or returns an error, so
    // the equality is structural; it is stated because an early exit added
    // later is exactly how a path would leave the set silently.
    debug_assert_eq!(
        classification.len(),
        reported_len,
        "every reported inbound path must be classified exactly once"
    );
    // The moved body's own forward destinations are the move's second
    // subject: a source-relative destination resolves against the
    // directory of the file that carries it, so a body that travels is
    // re-anchored with it. The graph's reported set is the completeness
    // subject and is never widened: when the moved document is not
    // already reported, its body is a SYNTHETIC entry appended here — a
    // body that owns no destination adds no rewrite, and one written zero
    // times still carries its check for the audit below.
    // The moved body's path in the plan's own coordinates: the old path
    // for a move whose body travels, the current path for a repair whose
    // body already moved.
    let moved_check_path = if repair { new_rel } else { old_rel };
    if !moved_reported {
        let moved_body_rel = if repair { new_rel } else { old_rel };
        let moved_os = vault
            .root
            .join(moved_body_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        let resolved =
            crate::target::resolve_with(vault, &moved_os.display().to_string(), register);
        let context = resolved.as_ref().map_or(
            crate::target::ProtectionContext::new(
                crate::target::TargetKind::ImportedDoc,
                crate::target::RegisterMembership::Unregistered,
            ),
            |target| inbound_rewrite_context_with(vault, register, target),
        );
        let inbound = read_inbound_source(vault, &moved_os, resolved.as_ref().ok(), context)?;
        let (resolution_source, emit_source) = if repair {
            (new_rel, new_rel)
        } else {
            (old_rel, new_rel)
        };
        let BodyRewrite {
            text,
            relocated,
            protected,
            emitted,
            rewritten_spans,
            ..
        } = rewrite_inbound_links(
            &inbound.body,
            resolution_source,
            emit_source,
            old_rel,
            new_rel,
            graph,
            context,
        );
        moved_protected = protected > 0;
        let relocated = relocated > 0;
        let captured_destinations = emitted_destinations(&emitted);
        planned.push(PlannedCheck {
            path: moved_check_path.to_string(),
            resolution_source: resolution_source.to_string(),
            emit_source: emit_source.to_string(),
            context,
            text: text.clone(),
            emitted,
            rewritten_spans,
        });
        if relocated {
            if repair {
                destinations.push((moved_check_path.to_string(), captured_destinations));
            }
            let text = match inbound.verbatim {
                Some(mut parsed) => {
                    parsed.body = text;
                    parsed.to_markdown()
                }
                None => text,
            };
            rewrites.push((
                inbound.address,
                inbound.version,
                text,
                emit_source.to_string(),
            ));
        }
    }
    // The prospective view proves every written destination resolves once
    // the move lands, and refuses a destination the move would silently
    // retarget, before anything is written.
    if let Err(error) = verify_planned_rewrites(graph, after, old_rel, new_rel, &planned) {
        return Err(if repair {
            repair_verification_error(error, new_rel)
        } else {
            error
        });
    }
    // The moved body's re-anchored destinations are the transaction's
    // second key subject: carried out of the plan while the plan-time graph
    // is still alive, so no second resolution pass exists. Deduplicated by
    // target — two links to one file (different fragments) are one lock
    // address — and sorted by it, so the set is an artifact a test can pin.
    let mut forward_targets: Vec<ForwardTarget> = planned
        .iter()
        .find(|check| check.resolution_source != check.emit_source)
        .map_or_default(|check| {
            check
                .emitted
                .iter()
                .filter_map(|emitted| match emitted {
                    Emitted::Reanchored { uri, target } => {
                        Some(classify_forward_target(vault, graph, uri, target))
                    }
                    Emitted::Markdown(_) | Emitted::WikiPath(_) | Emitted::WikiStem(_) => None,
                })
                .collect()
        });
    forward_targets.sort_by(|left, right| left.target().cmp(right.target()));
    forward_targets.dedup_by(|left, right| left.target() == right.target());
    // The protected account's candidates come from the scan itself — the
    // nodes whose masked `## Comments` span carried a reference to the
    // moved document — plus every reported inbound file whose composed
    // rewrite protected at least one reference, whatever its class, and
    // the moved body itself when its composed rewrite protected a
    // forward destination. Nothing is read here — the report confirms
    // each candidate once at emission.
    let mut protected_candidates = graph.protected_candidates(old_rel);
    protected_candidates.extend(protected_rewrites);
    if moved_protected
        && !protected_candidates
            .iter()
            .any(|path| path == moved_check_path)
    {
        protected_candidates.push(moved_check_path.to_string());
    }
    protected_candidates.sort();
    protected_candidates.dedup();
    destinations.sort_by(|left, right| left.0.cmp(&right.0));
    destinations.dedup_by(|left, right| left.0 == right.0);
    Ok(MovePlan {
        classification,
        rewrites,
        protected_candidates,
        forward_targets,
        destinations,
    })
}

#[cfg(test)]
thread_local! {
    /// Candidate revalidations observed on this thread, for
    /// [`protected_revalidation_count`].
    static PROTECTED_REVALIDATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn record_protected_revalidation() {
    PROTECTED_REVALIDATIONS.with(|count| count.set(count.get() + 1));
}

#[cfg(not(test))]
const fn record_protected_revalidation() {}

/// The number of protected candidates this thread has revalidated — the
/// counting seam for tests that pin the account's cost to the candidate
/// count and its timing to report emission.
#[cfg(test)]
pub(crate) fn protected_revalidation_count() -> usize {
    PROTECTED_REVALIDATIONS.with(std::cell::Cell::get)
}

/// Revalidate the scan's protected candidates once, at report emission.
///
/// The move's plan never reads a candidate: the account is assembled here,
/// after the transaction has released every key it held. Each candidate is
/// inspected exactly once — the pass is bounded by the candidate count, not
/// by the node count — and a candidate whose reference disappeared (or that
/// no longer owns a managed span) is not named.
///
/// The reference question is the move's own: "would the move change this
/// reference, and does it sit in a managed History or Comments span?" The
/// probe runs the same composed rewrite the plan runs — the inbound pass
/// and the moved body's forward re-anchor — so a protected forward
/// destination in the moved document is confirmed exactly as a protected
/// inbound reference is. The wikilink half resolves against the pre-move
/// view (`graph.relocated(to_rel, from_rel)`): the moved document is back
/// at `from_rel`, so a reference that named it before the move resolves to
/// it again, and the written-form rule decides preservation exactly as the
/// plan did. The markdown half reads the current bytes. A renamed
/// document's stem reference therefore still counts, and a category move's
/// unchanged stem reference is still a no-op.
///
/// The as-of contract, stated in the report doc, is "discovered at scan,
/// confirmed at emission": a reference added after the scan is not
/// discovered, and one removed before emission is not named.
///
/// `from_rel` and `to_rel` are vault-relative, `/`-separated paths. The
/// returned paths are in report coordinates: the moved document is named at
/// its new path.
pub(crate) fn confirm_protected_candidates(
    vault: &Vault,
    graph: &crate::graph::Graph,
    from_rel: &str,
    to_rel: &str,
    candidates: &[String],
    register: Option<&crate::target::RegisterSnapshot>,
) -> Vec<String> {
    if candidates.is_empty() {
        return Vec::new();
    }
    // The move's own register view when the caller carried it out of the
    // transaction, so one command reads `nask.yaml` exactly once; a caller
    // reporting on a move it did not run loads its own, once for the whole
    // pass whatever the candidate count.
    let loaded;
    let register = if let Some(register) = register {
        register
    } else {
        loaded = crate::target::RegisterSnapshot::load(vault);
        &loaded
    };
    // The pre-move view the candidates were discovered against: resolution
    // and the written-form rule need the moved document at its old path.
    let pre_move = graph.relocated(to_rel, from_rel);
    let mut confirmed: Vec<String> = Vec::new();
    for candidate in candidates {
        record_protected_revalidation();
        // The moved document's body travels; every other candidate keeps
        // its own path. Its current location is where the emission read
        // looks, its source path is where the body's relative destinations
        // were written.
        let (current_rel, source_rel, emit_rel) = if candidate == from_rel {
            (to_rel, from_rel, to_rel)
        } else {
            (candidate.as_str(), candidate.as_str(), candidate.as_str())
        };
        let path_os = vault
            .root
            .join(current_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if !path_os.is_file() {
            continue;
        }
        // A register entry and plain Markdown own no managed section:
        // their `## Comments` content is repository-authored, so a
        // reference in it is never protected. The snapshot answers the
        // register half without a second read.
        let kind = if graph.is_issue_path(current_rel) {
            crate::target::TargetKind::LiveIssue
        } else {
            crate::target::TargetKind::ImportedDoc
        };
        let context = register.context(vault, kind, &path_os);
        if !context.owns_managed_sections() {
            continue;
        }
        // A live issue's managed `## Comments` span is masked out of the
        // graph and the issue writer replaces the Description body alone,
        // so the span is what makes a comment reference protected: the
        // whole file is the text the question is asked of.
        let body = if kind == crate::target::TargetKind::LiveIssue {
            match fs::read_to_string(&path_os) {
                Ok(text) => text,
                Err(_) => continue,
            }
        } else {
            match read_doc_at(&path_os) {
                Ok(doc) => doc.doc.body,
                Err(_) => continue,
            }
        };
        let probe = rewrite_inbound_links(
            &body, source_rel, emit_rel, from_rel, to_rel, &pre_move, context,
        );
        if probe.protected > 0 {
            confirmed.push(current_rel.to_string());
        }
    }
    confirmed.sort();
    confirmed.dedup();
    confirmed
}

/// One graph-reported inbound source, read through its own kind: the
/// address the rewrite is written through, the text the rewrite operates
/// on, that text's version token, and — for a repository-authored file —
/// the parsed document the verbatim writer re-renders.
struct InboundRead {
    /// The kind-aware write address.
    address: InboundRewrite,
    /// The text the link rewrite operates on.
    body: String,
    /// The version token of the bytes `body` was read from.
    version: String,
    /// The parsed document for a repository-authored file: its own
    /// frontmatter must travel back with the rewritten body, and the doc
    /// writer would recompute it.
    verbatim: Option<Document>,
}

/// Read one inbound source without touching it: a live issue through the
/// issue reader, a repository-authored file through the doc reader with
/// its document kept for the verbatim writer, and a managed doc's body
/// alone. A doc source that vanished between the graph scan and this read
/// is the doc family's typed not-found, never a raw I/O detail. The body —
/// never the whole document — is what the rewrite operates on: the
/// per-file checked writer replaces the body and re-renders the file, so
/// handing it the whole document would emit a second frontmatter block.
fn read_inbound_source(
    vault: &Vault,
    source_os: &Path,
    resolved: Option<&Target>,
    context: crate::target::ProtectionContext,
) -> Result<InboundRead, DocError> {
    match resolved {
        Some(target) if target.kind() == crate::target::TargetKind::LiveIssue => {
            let id = target.identifier().unwrap_or_default().to_string();
            let issue = crate::issue::read_issue(vault, &id).map_err(map_issue_error)?;
            Ok(InboundRead {
                address: InboundRewrite::Issue(id),
                body: issue.body.clone(),
                version: issue.version(),
                verbatim: None,
            })
        }
        Some(_) if !context.owns_managed_sections() => {
            let source_doc = read_move_source(vault, source_os)?;
            Ok(InboundRead {
                address: InboundRewrite::PlainMarkdown(source_os.to_path_buf()),
                body: source_doc.doc.body.clone(),
                version: source_doc.version(),
                verbatim: Some(source_doc.doc),
            })
        }
        _ => {
            let source_doc = read_move_source(vault, source_os)?;
            Ok(InboundRead {
                address: InboundRewrite::Doc(source_os.to_path_buf()),
                body: source_doc.doc.body.clone(),
                version: source_doc.version(),
                verbatim: None,
            })
        }
    }
}

/// The rewrite scope of one inbound source: the target's protection
/// context, not its kind.
///
/// A managed body's History and Comments spans are verbatim content and
/// are never a rewrite target; a repository-authored file — plain Markdown,
/// or a register entry, which is a doc kind that owns no managed section —
/// keeps its user `## Comments` links as ordinary content. A register entry
/// also takes the verbatim writer: the doc writer would fold a managed
/// tail, append a History entry and rewrite the repository front door.
#[cfg(test)]
fn inbound_rewrite_context(vault: &Vault, target: &Target) -> crate::target::ProtectionContext {
    target.protection_context(vault)
}

/// [`inbound_rewrite_context`] answered from the command's register
/// snapshot: the same question, without a register read per target.
fn inbound_rewrite_context_with(
    vault: &Vault,
    register: &crate::target::RegisterSnapshot,
    target: &Target,
) -> crate::target::ProtectionContext {
    register.context(vault, target.kind(), target.path())
}

/// Commit precomputed inbound-link rewrites through the per-file checked
/// writer, ALL OR NOTHING: every planned file is re-validated against its
/// captured version first, and a single stale token aborts the batch with
/// no inbound file written. Each rewrite carries its own precomputed
/// version token; a stale token surfaces a [`DocError::Precondition`]
/// error naming the offending file, and the move does NOT happen.
///
/// The atomicity covers every target kind. Path-keyed targets are
/// revalidated and written under the file keys the batch's pass holds.
/// Issue-keyed targets are the same transaction's issue keys, acquired
/// ascending after the path pass and held to the batch's end: a
/// concurrent issue mutation that requests the issue key either lands
/// before the pass — the held revalidation aborts before any file is
/// written — or is blocked until the transaction completes. No writer
/// inside the batch acquires a key the batch holds.
///
/// That exclusion covers writers that request the issue key. No archive
/// path evicts a live issue: the archive deletes nothing, so a planned
/// issue's markdown cannot disappear under the batch.
///
/// The preflight pass is what makes the abort atomic. Committing file by
/// file would leave the earlier files rewritten to the new destination
/// while the move itself was blocked — every one of those links would
/// then point at a path that does not exist.
///
/// Use [`plan_inbound_rewrites`] plus the public [`doc_rename_checked`] /
/// [`set_doc_category_checked`] seams for the full cycle; this helper is
/// the per-batch commit step both seams share. It acquires the plan's
/// doc and plain-Markdown file keys in one ascending pass, then its
/// issue keys in one ascending pass; a caller that already holds them
/// uses [`apply_inbound_rewrites_locked`]. The plan-only set is complete
/// only because no production caller uses this batch: a move transaction
/// must include its source and destination, and it goes through the
/// locked body under its own pass.
pub(crate) fn apply_inbound_rewrites(
    vault: &Vault,
    rewrites: &InboundPlan,
) -> Result<(), DocError> {
    let paths = rewrites
        .iter()
        .filter_map(|(address, _, _, _)| address.path_target().map(Path::to_path_buf))
        .collect::<Vec<_>>();
    let _file_keys = crate::edit_batch::lock_path_keys_sorted(vault, &paths)?;
    let _issue_keys = crate::edit_batch::lock_issue_keys_sorted(vault, rewrites, &[])?;
    apply_inbound_rewrites_body(vault, rewrites, None).map_err(InboundBatchError::into_error)
}

/// How the inbound-rewrite batch failed.
///
/// The batch is atomic only in its preflight: every captured token is
/// revalidated before the first write, so a preflight refusal leaves every
/// file byte-identical. A failure in the write phase is a partial effect —
/// earlier files in the batch are already rewritten — and a move must
/// report it as such rather than as a rejection.
#[derive(Debug)]
pub(crate) enum InboundBatchError {
    /// No file was written: the preflight refused.
    Preflight(DocError),
    /// The write phase started and `written` files committed before this
    /// failure.
    Partial {
        /// Files whose checked write reported success.
        written: usize,
        /// The failure that stopped the batch.
        cause: DocError,
    },
}

impl InboundBatchError {
    /// The underlying error, discarding the phase distinction — for
    /// callers with no move transaction to report.
    pub(crate) fn into_error(self) -> DocError {
        match self {
            Self::Preflight(error) | Self::Partial { cause: error, .. } => error,
        }
    }
}

/// The lock-held body of [`apply_inbound_rewrites`]: revalidate the
/// moved body's forward targets, then preflight and commit through the
/// lock-held writers. Every path-keyed target's file key and every
/// issue-keyed target's issue key must already be held by the caller; no
/// writer here re-acquires one.
///
/// The revalidation is the first statement: it sits under the caller's
/// holds and after its destination and source re-checks, so nothing has
/// been written when it refuses. Placing it before the key passes would
/// re-open the window it exists to close; placing it after the batch
/// could not retract a write.
pub(crate) fn apply_inbound_rewrites_locked(
    vault: &Vault,
    rewrites: &InboundPlan,
    register: Option<&crate::target::RegisterSnapshot>,
    moved: &str,
    forward: &[ForwardTarget],
) -> Result<(), InboundBatchError> {
    revalidate_forward_targets(moved, forward).map_err(InboundBatchError::Preflight)?;
    apply_inbound_rewrites_body(vault, rewrites, register)
}

/// Revalidate every forward target under the transaction's holds: the
/// destination the move would emit still names the node it named at plan
/// time.
///
/// A path target is its path: the file is there. An issue target is its
/// frontmatter id, read through [`crate::graph::node_id`] — the same
/// function the graph used to derive the id at plan time, so unchanged
/// bytes cannot fail the comparison and no non-identity field
/// participates. The read is the file at the plan-time path: a slug
/// migration changes the path while keeping the id, an in-place rewrite
/// changes the id while keeping the path, and both fail here.
///
/// # The boundary of the guarantee
///
/// The check holds against cooperating vault writers — those that take the
/// same keys, which keeps every nask process out of the window between the
/// revalidation and the batch's first write. It does not hold against a
/// writer that takes no key at all (a hand-run `mv`, an editor's save): no
/// portable primitive makes check-then-write atomic against one. Register
/// membership is answered from the command's per-command snapshot, so a
/// `nask.yaml` edit during the window is not observable here.
fn revalidate_forward_targets(moved: &str, forward: &[ForwardTarget]) -> Result<(), DocError> {
    for forward_target in forward {
        let (uri, target, reason) = match forward_target {
            ForwardTarget::Path { uri, target, abs } => {
                if abs.is_file() {
                    continue;
                }
                (uri, target, "it was moved or deleted")
            }
            ForwardTarget::Issue {
                uri,
                id,
                target,
                abs,
                ..
            } => {
                let actual = fs::read_to_string(abs)
                    .ok()
                    .and_then(|text| crate::graph::node_id(&text));
                match actual {
                    Some(actual) if actual == *id => continue,
                    Some(_) => (uri, target, "it is now a different issue"),
                    None if abs.is_file() => (uri, target, "it no longer carries its id"),
                    None => (uri, target, "it was moved or deleted"),
                }
            }
        };
        return Err(DocError::ReanchorTargetChanged {
            path: moved.to_string(),
            uri: uri.clone(),
            target: target.clone(),
            reason,
        });
    }
    Ok(())
}

/// Repeat the forward-target revalidation after the move committed: the
/// pre-commit check runs under the holds, and an unkeyed writer can
/// relocate a target in the window between that check and the first write.
/// This twin runs after the landing, so a target that left is reported
/// rather than silently claimed clean.
///
/// It never aborts — the move has committed — and each entry names the
/// target and the reason in the report's own terms. Bounded by the plan's
/// forward-target count: every entry re-reads only a file the plan already
/// names, and the files the plan rewrote are not touched.
fn stale_forward_targets_after_commit(moved: &str, forward: &[ForwardTarget]) -> Vec<String> {
    let mut stale = Vec::new();
    for target in forward {
        if let Err(DocError::ReanchorTargetChanged { target, reason, .. }) =
            revalidate_forward_targets(moved, std::slice::from_ref(target))
        {
            stale.push(format!("{target}: {reason}"));
        }
    }
    stale
}

/// Where the issue writer will land `issue`, in the plan's vault-relative
/// `/`-separated coordinates: the status/project canonical path the writer
/// derives ([`crate::issue::issue_path_for`]) — never a fresh graph scan,
/// so the answer is the path the batch's own write would take.
fn issue_write_location(vault: &Vault, issue: &crate::issue::Issue) -> String {
    graph_normalize_path(
        vault,
        &crate::issue::issue_path_for(
            vault,
            issue.project.as_deref(),
            issue.status,
            &issue.id,
            &issue.slug,
        ),
    )
}

/// Preflight, then commit through the lock-held writers — the body both
/// batch entry points share.
fn apply_inbound_rewrites_body(
    vault: &Vault,
    rewrites: &InboundPlan,
    register: Option<&crate::target::RegisterSnapshot>,
) -> Result<(), InboundBatchError> {
    for (address, version, _body, emit_source) in rewrites {
        match address {
            InboundRewrite::Doc(path) => {
                // Use the exact-path alias so duplicate-stem inbound
                // files bind to the right sibling.
                let current = read_doc_at(path).map_err(InboundBatchError::Preflight)?;
                validate_version(vault, &current, version).map_err(InboundBatchError::Preflight)?;
            }
            InboundRewrite::PlainMarkdown(path) => {
                let current_text = fs::read_to_string(path)
                    .map_err(|error| InboundBatchError::Preflight(DocError::Io(error)))?;
                crate::mutation::check(
                    &crate::edit_batch::version_for(&current_text),
                    Some(version.as_str()),
                    &crate::graph::vault_relative_path(vault, path),
                )
                .map_err(DocError::from)
                .map_err(InboundBatchError::Preflight)?;
            }
            InboundRewrite::Issue(id) => {
                let current = crate::issue::read_issue(vault, id)
                    .map_err(|error| InboundBatchError::Preflight(map_issue_error(error)))?;
                crate::issue::validate_issue_version_on_disk(vault, &current, version)
                    .map_err(|error| InboundBatchError::Preflight(map_issue_error(error)))?;
                // A read by id follows the file, so the token above cannot
                // tell a relocation from an in-place rewrite. Compare the
                // plan's emission base with the file's actual path first: a
                // source that left its planned directory receives
                // destinations computed for the wrong one. A file still at
                // its planned path whose own writer derives a different
                // canonical location never moved — the batch's write would
                // relocate it, so its destinations are equally wrong, but
                // the diagnosis and the recovery differ.
                let actual_rel = match crate::issue::find_issue_path(vault, id) {
                    Ok(path) => graph_normalize_path(vault, &path),
                    // No live file: the plan's path is gone, so the
                    // landing path is the only location left to name.
                    Err(_) => issue_write_location(vault, &current),
                };
                if actual_rel != *emit_source {
                    return Err(InboundBatchError::Preflight(DocError::InboundSourceMoved {
                        file: id.clone(),
                        planned: emit_source.clone(),
                        current: actual_rel,
                    }));
                }
                let canonical_rel = issue_write_location(vault, &current);
                if canonical_rel != *emit_source {
                    return Err(InboundBatchError::Preflight(
                        DocError::InboundSourceNotCanonical {
                            file: id.clone(),
                            current: actual_rel,
                            canonical: canonical_rel,
                        },
                    ));
                }
            }
        }
    }
    // The write phase counts its own commit points: `written` is how many
    // checked writes reported success, never how many were attempted.
    for (written, (address, version, body, _emit_source)) in rewrites.iter().enumerate() {
        let outcome = match address {
            InboundRewrite::Doc(path) => {
                write_doc_body_checked_lockheld_with(vault, path, version, body, register)
                    .map(|_landed| ())
            }
            InboundRewrite::PlainMarkdown(path) => {
                write_plain_markdown_checked_lockheld(vault, path, version, body)
            }
            InboundRewrite::Issue(id) => {
                // Re-read the issue so the write binds to the current
                // bytes (the same preflight the issue writer runs); then
                // rewrite the body in place and persist through the
                // canonical issue writer, which must not re-acquire the
                // issue key this batch holds.
                crate::issue::read_issue(vault, id)
                    .map_err(map_issue_error)
                    .and_then(|mut issue| {
                        issue.body.clone_from(body);
                        crate::issue::write_issue_checked_lockheld(vault, &issue, version)
                            .map(|_| ())
                            .map_err(map_issue_error)
                    })
            }
        };
        if let Err(cause) = outcome {
            return Err(InboundBatchError::Partial { written, cause });
        }
    }
    Ok(())
}

/// Replace a plain-Markdown file's whole text, byte-preserving, only when
/// its current bytes match a caller version token. The caller already
/// holds `path`'s file key and this writer must not re-acquire it.
///
/// A file nask does not manage must not ride the doc writer:
/// [`prepare_doc_text`] recomputes auto fields and appends a managed
/// History entry, so routing a plain file through it would inject managed
/// blocks into a file nask does not own. This writer takes the same
/// version-checked atomic replacement and writes the caller's text
/// verbatim — the planned rewrite changes only the link bytes.
///
/// # Errors
///
/// [`DocError::Io`] on filesystem errors; [`DocError::Precondition`] when
/// the caller's token is absent or not current.
fn write_plain_markdown_checked_lockheld(
    vault: &Vault,
    path: &Path,
    expected_version: &str,
    text: &str,
) -> Result<(), DocError> {
    let current_text = fs::read_to_string(path)?;
    let target = crate::graph::vault_relative_path(vault, path);
    crate::mutation::check(
        &crate::edit_batch::version_for(&current_text),
        Some(expected_version),
        &target,
    )
    .map_err(DocError::from)?;
    match crate::edit_batch::write_atomic_checked(path, &current_text, text) {
        Ok(()) => Ok(()),
        Err(crate::edit_batch::AtomicWriteError::Stale { actual }) => Err(DocError::Precondition(
            crate::mutation::PreconditionError::failed(&target, expected_version, &actual),
        )),
        Err(crate::edit_batch::AtomicWriteError::Io(error)) => Err(DocError::Io(error)),
    }
}

/// Map an issue-reader/writer error onto the doc seam's error surface:
/// a missing issue becomes [`DocError::NotFound`], a stale
/// token becomes [`DocError::Precondition`], and everything else wraps
/// as [`DocError::Io`] with the message preserved.
fn map_issue_error(error: crate::issue::IssueError) -> DocError {
    match error {
        crate::issue::IssueError::NotFound(id) => DocError::NotFound(id),
        crate::issue::IssueError::Precondition(precondition) => {
            DocError::Precondition(precondition)
        }
        other => DocError::Io(std::io::Error::other(other.to_string())),
    }
}

/// Test-only seam mirroring [`apply_inbound_rewrites`]; exposed for
/// the inbound-file abort regression test. It acquires the plan's
/// path-keyed file keys and its issue keys itself, exactly as a move
/// transaction does.
#[doc(hidden)]
pub fn apply_inbound_rewrites_for_test(
    vault: &Vault,
    rewrites: &InboundPlan,
) -> Result<(), DocError> {
    apply_inbound_rewrites(vault, rewrites)
}

/// Test-only seam exposing the move seams' inbound plan
/// ([`plan_inbound_rewrites`]) for the stale-token abort regression: the
/// plan a rename or category move builds is otherwise internal, and the
/// abort must be exercisable against a plan captured before an external
/// mutation.
#[doc(hidden)]
pub fn plan_inbound_rewrites_for_test(
    vault: &Vault,
    old_rel: &str,
    new_rel: &str,
) -> Result<InboundPlan, DocError> {
    Ok(plan_inbound_rewrites(
        vault,
        &crate::target::RegisterSnapshot::load(vault),
        old_rel,
        new_rel,
    )?
    .rewrites)
}

/// Test-only seam exposing the emission-time confirmation of a plan's
/// protected candidates against the vault's current bytes — the account the
/// report assembles, without a move.
///
/// # Errors
///
/// [`DocError::Io`] when the graph scan fails.
#[doc(hidden)]
pub fn protected_candidates_confirmed_for_test(
    vault: &Vault,
    from_rel: &str,
    to_rel: &str,
    candidates: &[String],
) -> Result<Vec<String>, DocError> {
    let graph = crate::graph::build_vault_graph(vault)
        .map_err(|error| DocError::Io(std::io::Error::other(error.to_string())))?;
    Ok(confirm_protected_candidates(
        vault, &graph, from_rel, to_rel, candidates, None,
    ))
}

/// Test-only seam exposing the classified move plan — the form the
/// category arm carries, so a test can inject a plan and read the account
/// it declares.
#[doc(hidden)]
pub fn move_plan_for_test(
    vault: &Vault,
    old_rel: &str,
    new_rel: &str,
) -> Result<MovePlan, DocError> {
    plan_inbound_rewrites(
        vault,
        &crate::target::RegisterSnapshot::load(vault),
        old_rel,
        new_rel,
    )
}

/// Test-only seam exposing the classified inbound plan: every path the
/// graph reports with the class it fell into, so the coverage contract can
/// be asserted without a move.
#[doc(hidden)]
pub fn inbound_classification_for_test(
    vault: &Vault,
    old_rel: &str,
    new_rel: &str,
) -> Result<Vec<(String, InboundClass)>, DocError> {
    Ok(plan_inbound_rewrites(
        vault,
        &crate::target::RegisterSnapshot::load(vault),
        old_rel,
        new_rel,
    )?
    .classification)
}

/// Rewrite every wikilink and markdown link in `body` that names
/// `old_path` so it now points at `new_path`. Returns the rewritten body
/// (byte-for-byte identical when no link matched).
///
/// `source_path` is where the body reads from — the directory its
/// relative destinations resolve against. `emit_source` is where the
/// rewritten body will live: the two are the same path for every inbound
/// file except the moved document itself, whose body travels to
/// `new_path`, so its links are resolved from `source_path` and written
/// from `emit_source`.
///
/// Rewrites:
///
/// - Wikilink `[[target]]` or `[[target|alias]]`: the `target` portion is
///   rewritten to the same identity class the target resolved under. An
///   id-spelled target is left byte-identical — the id survives the move
///   — a path-spelled target is re-qualified to the new vault-relative
///   path, and a stem-spelled target takes the new stem. The alias and
///   any fragment are preserved.
/// - Markdown link `[label](uri)`: the `uri` portion is replaced with the
///   destination [`crate::link_form::canonical_relative`] computes from
///   `emit_source` to `new_path` — the file's OWN relative destination, so
///   two inbound files in different directories receive different strings —
///   when
///   `uri` names `old_path` in one of the three accepted forms (canonical
///   relative, vault-root, unambiguous stem). External URLs are never
///   rewritten, and a fragment carried by the URI is preserved.
///
/// `source_path`, `emit_source` and `old_path`/`new_path` are
/// vault-relative, `/`-separated paths; `graph` supplies the resolution
/// the match uses, so a rewrite and a lint finding cannot disagree about
/// which link names the target.
///
/// A managed History or Comments span is never a rewrite target: those
/// sections hold verbatim tool-owned content, and the rewrite's mandate is
/// the graph's inbound set, which carries no span links. Links overlapping
/// a span — a straddling link included — are skipped, so a span-only-link
/// file and the span portion of an outside-inbound file are treated
/// identically. A context that owns no managed section (plain Markdown, or
/// a register entry) keeps its authored `## Comments` links as ordinary
/// content, and they are rewritten like any other.
///
/// The decision is written-form first, so a span protects only what the
/// move would actually invalidate: an id-spelled target is preserved (the
/// id is the durable address), and every other reference is computed to
/// its post-move spelling with the same formatter the rewrite applies. A
/// spelling the move leaves byte-identical is preserved — inside a
/// managed span or not — while only a reference whose form would change
/// and which lies inside a span is protected. A reference that does not
/// resolve to `old_path` is not counted.
///
/// A body that travels (`source_path != emit_source`) is also re-anchored:
/// every markdown destination that resolves against `source_path` to a
/// target other than `old_path` is re-emitted from `emit_source` through
/// [`crate::link_form::canonical_relative`] with its fragment preserved.
/// The forward pass skips what the inbound pass owns — a destination that
/// names `old_path` in any accepted form, and every destination the
/// inbound pass emitted — so the two effects are disjoint and compose into
/// one body, one captured version, and one write. `link_form::emit` is
/// deliberately not the forward emitter: it returns a bare name unchanged,
/// so a root-level target written as `README.md` would keep a spelling
/// that only resolves from the vault root.
///
/// The replacement preserves byte offsets where possible: the rewrite is
/// applied right-to-left so earlier offsets stay valid. The trimmed field
/// lengths (`link.label.len()`, `link.uri.len()`, `link.target.len()`)
/// are NOT used for offset arithmetic — the parser strips leading and
/// trailing whitespace inside the field text, so trimmed lengths would
/// corrupt the slice when the label, URI, or target contains internal
/// whitespace. The boundary scan in [`markdown_uri_span`] and
/// [`wikilink_target_span`] locates the trimmed URI / target substring
/// inside the original body, preserving leading and trailing whitespace
/// and any post-URI title byte-for-byte. A wikilink whose alias contains
/// the old stem is left untouched (the alias is display text, not a
/// resolution target — rewriting it would corrupt the rendered link).
#[expect(
    clippy::too_many_lines,
    reason = "three sequential passes — inbound markdown, inbound wikilinks, then the travelling \
              body's forward destinations — share one buffer and one emission record"
)]
fn rewrite_inbound_links(
    body: &str,
    source_path: &str,
    emit_source: &str,
    old_path: &str,
    new_path: &str,
    graph: &crate::graph::Graph,
    context: crate::target::ProtectionContext,
) -> BodyRewrite {
    let new_stem = std::path::Path::new(new_path)
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("")
        .to_string();
    let mut out = body.to_string();
    let mut relocated = 0usize;
    let mut preserved = 0usize;
    let mut protected = 0usize;
    let mut emitted: Vec<Emitted> = Vec::new();
    // The identity of the links this rewrite produced: each replacement's
    // URI span in the text as it stands at the end. The retarget audit
    // excludes these by span, never by destination text — two links can
    // share text at different positions.
    let mut rewritten_spans: Vec<(usize, usize)> = Vec::new();
    // The protected ranges are re-derived per pass: a rewrite shifts the
    // offsets to its right, and right-to-left processing within a pass
    // keeps the extracted offsets valid against the ranges the same pass
    // read.
    let protected_spans = |text: &str| protected_link_spans(text, context);
    // Markdown links first (right-to-left to keep earlier offsets valid).
    let md_links = parse::extract_markdown_links(&out);
    let md_spans = protected_spans(&out);
    for link in md_links.iter().rev() {
        if !graph.md_link_names_path(&link.uri, source_path, old_path) {
            continue;
        }
        // Locate the actual byte boundaries in the original body. The
        // parser trims `label` and `uri`, so their `len()` does NOT
        // match the byte span in the body. We must scan for the
        // delimiters (`]`, `(`, `)`) directly — whitespace inside the
        // label or URI must not change the slice position.
        //
        // The written form is decided BEFORE the span: a managed span
        // protects only a reference the move would actually change, so a
        // destination the rewrite would emit byte-identically is
        // preserved. An unlocatable URI cannot be proven a no-op, so a
        // span keeps protecting it.
        let Some((uri_open, uri_close)) = markdown_uri_span(&out, link.start, link.end) else {
            if in_protected_span(&md_spans, link.start, link.end) {
                protected += 1;
            }
            continue;
        };
        // Replace only the URI bytes; the label, the brackets, and any
        // post-URI title (e.g. `[x](uri "title")`) stay byte-stable. The
        // destination comes from the shared writer formatter, with the
        // input's fragment carried through it.
        let written = out[uri_open..uri_close].to_string();
        let new_uri = format!(
            "{}{}",
            crate::link_form::canonical_relative(emit_source, new_path),
            fragment_of(&link.uri)
        );
        if new_uri == written {
            preserved += 1;
            continue;
        }
        if in_protected_span(&md_spans, link.start, link.end) {
            protected += 1;
            continue;
        }
        relocated += 1;
        emitted.push(Emitted::Markdown(new_uri.clone()));
        shift_rewritten_spans(&mut rewritten_spans, uri_open..uri_close, new_uri.len());
        rewritten_spans.push((uri_open, uri_open + new_uri.len()));
        out.replace_range(uri_open..uri_close, &new_uri);
    }
    // Wikilinks (right-to-left).
    let wikilinks = parse::extract_wikilinks(&out);
    let wiki_spans = protected_spans(&out);
    for link in wikilinks.iter().rev() {
        // The class is decided by HOW the target resolves against the
        // pre-move graph, never by the shape of the string: a target that
        // happens to look like a path but binds through the stem tier is
        // re-stemmed, and an id-spelled target is left alone because the
        // id is the document's durable address across the move.
        let Some((resolved, class)) = graph.resolve_target_class(&link.target) else {
            continue;
        };
        if resolved != old_path {
            continue;
        }
        // The address class decides BEFORE the span does: an id-spelled
        // target needs no rewrite at all — its id is the document's durable
        // address across the move — so a managed `## Comments` span cannot
        // make it a stale reference.
        if class == crate::graph::TargetClass::Id {
            preserved += 1;
            continue;
        }
        // Locate the target span inside `[[..]]` by scanning for `|`
        // (alias separator) or `]]` (closer). The parser trims the
        // target and alias, so their `len()` does NOT match the byte
        // span — whitespace inside the target must not change the
        // slice position.
        let (target_open, target_close) = wikilink_target_span(&out, link.start, link.end);
        // Replace only the target bytes; the `[[`, alias, and `]]`
        // stay byte-stable. (If an alias is present, it lives between
        // `target_close` and `]]`, untouched.)
        let written = out[target_open..target_close].to_string();
        let replacement = match class {
            crate::graph::TargetClass::Path => requalified_wikilink_target(&written, new_path),
            crate::graph::TargetClass::Stem | crate::graph::TargetClass::Id => {
                format!("{new_stem}{}", fragment_of(&written))
            }
        };
        // The written form decides BEFORE the span: a reference whose
        // post-move spelling is what it already says is preserved, so only
        // a reference the move would actually change is protected by a
        // managed span.
        if replacement == written {
            preserved += 1;
            continue;
        }
        if in_protected_span(&wiki_spans, link.start, link.end) {
            protected += 1;
            continue;
        }
        relocated += 1;
        emitted.push(match class {
            crate::graph::TargetClass::Path => Emitted::WikiPath(replacement.clone()),
            crate::graph::TargetClass::Stem | crate::graph::TargetClass::Id => {
                Emitted::WikiStem(replacement.clone())
            }
        });
        shift_rewritten_spans(
            &mut rewritten_spans,
            target_open..target_close,
            replacement.len(),
        );
        out.replace_range(target_open..target_close, &replacement);
    }
    // The moved body's own forward destinations, read against where the
    // body was written and emitted from where it will live.
    if source_path != emit_source {
        let forward = reanchor_forward_links(
            &out,
            source_path,
            emit_source,
            old_path,
            graph,
            context,
            &mut rewritten_spans,
        );
        out = forward.text;
        relocated += forward.relocated;
        protected += forward.protected;
        emitted.extend(forward.emitted);
    }
    BodyRewrite {
        text: out,
        relocated,
        preserved,
        protected,
        emitted,
        rewritten_spans,
    }
}

/// What re-anchoring a travelling body's forward destinations changed.
struct ForwardReanchor {
    /// The body with every resolved destination re-emitted.
    text: String,
    /// Destinations rewritten to their destination-relative form.
    relocated: usize,
    /// Destinations the move would change that sit in a managed History or
    /// Comments span.
    protected: usize,
    /// Every destination the pass emitted.
    emitted: Vec<Emitted>,
}

/// Re-anchor the forward destinations of a body that travels: every
/// markdown destination whose meaning the move changes — it resolves
/// against `source_path` where the body was written, but resolves to a
/// different target (or to nothing) from `emit_source` where it will
/// live — is re-emitted as `canonical_relative(emit_source, target)` plus
/// the fragment it already carried.
///
/// A destination whose resolution the move leaves alone keeps the
/// author's spelling: canonical form is a stored-form property, not a
/// resolution key, so a bare same-directory name is not re-spelled when
/// the directory does not change.
///
/// A destination the inbound pass owns is that pass's business: one that
/// names `old_path` (the pass rewrites or protects it), and one the pass
/// itself just wrote — identified by the span it recorded, because an
/// emitted spelling may resolve to nothing when read from the old
/// directory and is not the author's text.
///
/// A destination that resolves to nothing is left alone rather than
/// guessed at; the plan's retarget audit is what refuses a dead
/// destination the move would make live.
fn reanchor_forward_links(
    body: &str,
    source_path: &str,
    emit_source: &str,
    old_path: &str,
    graph: &crate::graph::Graph,
    context: crate::target::ProtectionContext,
    rewritten_spans: &mut Vec<(usize, usize)>,
) -> ForwardReanchor {
    let mut out = body.to_string();
    let mut relocated = 0usize;
    let mut protected = 0usize;
    let mut emitted: Vec<Emitted> = Vec::new();
    let spans = protected_link_spans(&out, context);
    for link in parse::extract_markdown_links(&out).iter().rev() {
        if graph.md_link_names_path(&link.uri, source_path, old_path) {
            continue;
        }
        // An unlocatable URI cannot be proven a no-op; it is left alone.
        let Some((uri_open, uri_close)) = markdown_uri_span(&out, link.start, link.end) else {
            continue;
        };
        if rewritten_spans.contains(&(uri_open, uri_close)) {
            continue;
        }
        let Some(target) = graph.resolve_md_uri(source_path, &link.uri) else {
            continue;
        };
        // The move preserves a destination it does not re-point: when the
        // same URI resolves to the same target from both directories, the
        // author's spelling still means what it meant.
        if graph.resolve_md_uri(emit_source, &link.uri) == Some(target) {
            continue;
        }
        let written = out[uri_open..uri_close].to_string();
        let reanchored = format!(
            "{}{}",
            crate::link_form::canonical_relative(emit_source, target),
            fragment_of(&link.uri)
        );
        if reanchored == written {
            continue;
        }
        if in_protected_span(&spans, link.start, link.end) {
            protected += 1;
            continue;
        }
        relocated += 1;
        emitted.push(Emitted::Reanchored {
            uri: reanchored.clone(),
            target: target.to_string(),
        });
        shift_rewritten_spans(rewritten_spans, uri_open..uri_close, reanchored.len());
        rewritten_spans.push((uri_open, uri_open + reanchored.len()));
        out.replace_range(uri_open..uri_close, &reanchored);
    }
    ForwardReanchor {
        text: out,
        relocated,
        protected,
        emitted,
    }
}

/// Shift the recorded emission spans that sit to the right of a replaced
/// URI, so every span keeps addressing the same bytes in the rewritten
/// text. `replaced` is the absolute byte range the replacement overwrote
/// and `new_len` the length written back. A replacement never overlaps a
/// recorded span: each pass replaces a link's URI once, and a later pass
/// works on other links.
fn shift_rewritten_spans(
    spans: &mut [(usize, usize)],
    replaced: std::ops::Range<usize>,
    new_len: usize,
) {
    let replaced_end = replaced.end;
    let old_len = replaced.len();
    for (start, end) in spans.iter_mut() {
        if *start < replaced_end {
            continue;
        }
        if new_len >= old_len {
            let growth = new_len - old_len;
            *start += growth;
            *end += growth;
        } else {
            let shrink = old_len - new_len;
            *start -= shrink;
            *end -= shrink;
        }
    }
}

/// The outcome of rewriting one body: the text plus how every reference
/// the extractor found fell — relocated, kept as written, or protected by
/// a managed span. The counts are what the move's classification reads;
/// the text is byte-identical to the input when nothing was relocated.
struct BodyRewrite {
    /// The rewritten body.
    text: String,
    /// References rewritten to a new address.
    relocated: usize,
    /// References already naming the document by an address the move
    /// keeps, left byte-identical.
    preserved: usize,
    /// References the move would change that sit inside a managed History
    /// or Comments span, which the rewrite never touches.
    protected: usize,
    /// Every destination the rewrite emitted, for the plan's destination
    /// check.
    emitted: Vec<Emitted>,
    /// Every markdown URI the rewrite replaced, as byte spans of `text`:
    /// the identity of the links the rewrite produced, so the retarget
    /// audit excludes its own emissions without comparing destination
    /// text.
    rewritten_spans: Vec<(usize, usize)>,
}

/// Re-qualify a path-spelled wikilink target to `new_path`, keeping the
/// spelling's own shape: its `.md` suffix when the author wrote one, and
/// its fragment always. A path-qualified target is the disambiguation the
/// ambiguity report recommends, so the rewrite may not narrow it to a
/// bare stem.
#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "the author's own suffix is carried through verbatim, never case-folded"
)]
fn requalified_wikilink_target(written: &str, new_path: &str) -> String {
    let base = new_path.strip_suffix(".md").unwrap_or(new_path);
    let fragment = fragment_of(written);
    let path_text = written.split('#').next().unwrap_or_default();
    if path_text.ends_with(".md") {
        format!("{base}.md{fragment}")
    } else {
        format!("{base}{fragment}")
    }
}

/// The byte ranges a move's rewrite may not touch: a managed body's
/// History and Comments spans, folded or bare. Empty for a context that
/// owns no managed section — plain Markdown and every register entry,
/// whose sections are repository-authored content.
///
/// `Related` is a managed section the tool appends, but its links are
/// authored destinations the move must re-anchor, so it is deliberately
/// not a protected range here.
fn protected_link_spans(
    body: &str,
    context: crate::target::ProtectionContext,
) -> Vec<(usize, usize)> {
    crate::fold::managed_section_spans(body, context)
        .into_iter()
        .filter(|span| {
            matches!(
                span.section,
                crate::target::ManagedSection::History | crate::target::ManagedSection::Comments
            )
        })
        .map(|span| (span.start, span.end))
        .collect()
}

/// Whether a link range overlaps one of the protected ranges — wholly or
/// partly, so a link straddling a range boundary is skipped too (its
/// replacement bytes could land inside the range).
fn in_protected_span(spans: &[(usize, usize)], start: usize, end: usize) -> bool {
    spans
        .iter()
        .any(|(span_start, span_end)| start < *span_end && *span_start < end)
}

/// The fragment of a markdown destination (`#section`, `""` when it
/// carries none) — appended after the shared formatter's destination so a
/// rewrite keeps the fragment.
fn fragment_of(uri: &str) -> &str {
    let trimmed = uri.trim();
    match trimmed.find('#') {
        Some(index) => &trimmed[index..],
        None => "",
    }
}

/// Find the byte span of the *trimmed* URI inside a markdown link —
/// the bytes that the parser stores in `MarkdownLink::uri` (the
/// first whitespace-separated token of the URI destination, with
/// leading and trailing whitespace stripped). Returns
/// `(uri_open, uri_close)` where both endpoints are byte offsets in
/// `body`. Returns `None` when the link is malformed (no `]` /
/// matching `)` found between `start` and `end`).
///
/// The delimiter search runs over the same code-span / HTML-comment
/// mask the extractor used, so a masked `]`, `(`, or `)` inside the
/// label or destination is content, not a delimiter (the mask
/// preserves positions, so the located offsets are valid in the
/// original body). Locating the delimiters by scan (rather than using
/// trimmed `link.label.len()` / `link.uri.len()`) keeps the slice
/// position stable when the label or URI contains internal
/// whitespace. Leading whitespace between `(` and the URI, trailing
/// whitespace before the next URI token, and any post-URI title
/// (e.g. `"a title"`) are preserved byte-for-byte — only the trimmed
/// URI substring is replaced.
fn markdown_uri_span(body: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    let masked = crate::parse::strip_html_comments(&crate::parse::strip_code(body));
    let bytes = masked.as_bytes();
    let close_bracket = bytes[start + 1..end].iter().position(|&b| b == b']')? + start + 1;
    if bytes.get(close_bracket + 1) != Some(&b'(') {
        return None;
    }
    let paren_open = close_bracket + 1; // byte of `(`
    let uri_inner_open = paren_open + 1;
    // Find the matching `)`, tracking balanced parens inside the URI.
    let mut depth = 1usize;
    let mut paren_close = None;
    for (i, byte) in bytes.iter().enumerate().skip(uri_inner_open) {
        if i >= end {
            break;
        }
        match *byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    paren_close = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let paren_close = paren_close?;
    // Skip leading whitespace inside the parens — the parser strips
    // this before extracting the URI.
    let mut uri_open = uri_inner_open;
    while uri_open < paren_close && bytes[uri_open].is_ascii_whitespace() {
        uri_open += 1;
    }
    // Find the first whitespace after `uri_open` (the trimmed URI ends
    // there, since the parser splits on whitespace). Any trailing
    // whitespace, the rest of the URI tokens, and a post-URI title
    // (e.g. `"a title"`) all live past this byte and must be
    // preserved.
    let mut uri_close = uri_open;
    while uri_close < paren_close && !bytes[uri_close].is_ascii_whitespace() {
        uri_close += 1;
    }
    Some((uri_open, uri_close))
}

/// Find the byte span of the *trimmed* target inside a wikilink — the
/// bytes that the parser stores in `Wikilink::target`, accounting
/// for the leading and trailing whitespace the parser strips. Returns
/// `(target_open, target_close)` where both endpoints are byte offsets
/// in `body`.
///
/// Scanning the original body for the delimiters (rather than using
/// trimmed `link.target.len()`) keeps the slice position stable when
/// the target contains internal whitespace. The leading
/// and trailing whitespace inside the original wikilink is preserved
/// byte-for-byte — only the trimmed substring is replaced.
#[must_use]
fn wikilink_target_span(body: &str, start: usize, end: usize) -> (usize, usize) {
    let bytes = body.as_bytes();
    // `start` points at `[[`; the inner span begins at `start + 2`.
    let inner_open = start + 2;
    // Find the first `|` (alias separator) or `]]` (closer) — the
    // inner span is everything up to whichever comes first.
    let inner_end = end.saturating_sub(2); // byte of the first `]` in `]]`
    let mut span_end = inner_end;
    for (i, &byte) in bytes.iter().enumerate().take(inner_end).skip(inner_open) {
        if byte == b'|' {
            span_end = i;
            break;
        }
    }
    // Skip leading whitespace inside `[[..]]`.
    let mut target_open = inner_open;
    while target_open < span_end && bytes[target_open].is_ascii_whitespace() {
        target_open += 1;
    }
    // Skip trailing whitespace before `|` / `]]`.
    let mut target_close = span_end;
    while target_close > target_open && bytes[target_close - 1].is_ascii_whitespace() {
        target_close -= 1;
    }
    (target_open, target_close)
}

/// The category-updated text of one doc file: the candidate the category
/// writers persist. It is derived from the file's CURRENT bytes, so a
/// caller that runs it after the inbound-rewrite batch carries the
/// rewrites the batch wrote — including a rewrite of the source itself.
fn category_updated_text(path: &Path, category: &str) -> Result<String, DocError> {
    Ok(parse::set_frontmatter_key(
        &fs::read_to_string(path)?,
        "category",
        string(category),
    )?)
}

/// Whether a string is a safe single `docs/research/<category>/` subdir
/// name: non-empty, trimmed, no whitespace, no path separators, no `..`,
/// no leading dot (hidden dirs and `.trash`-style names are rejected).
fn validate_category(category: &str) -> Result<(), DocError> {
    let safe = !category.is_empty()
        && category == category.trim()
        && !category.chars().any(char::is_whitespace)
        && !category.contains(['/', '\\', '\0'])
        && !category.contains("..")
        && !category.starts_with('.');
    if safe {
        Ok(())
    } else {
        Err(DocError::InvalidCategory(category.to_string()))
    }
}

/// Whether a path belongs to the importable doc tree. The lexical check
/// protects missing paths; the canonical check also rejects symlinks that
/// resolve outside the vault.
#[must_use]
pub fn is_importable_path(vault: &Vault, path: &Path) -> bool {
    let docs = vault.docs_dir();
    if !path.starts_with(&docs)
        || has_parent_component(path)
        || path.extension().is_none_or(|extension| extension != "md")
    {
        return false;
    }
    let Ok(relative) = path.strip_prefix(&docs) else {
        return false;
    };
    // A file the walk never lists is not importable: a hidden component
    // and a storage tree are both out, through the same predicates the
    // content walk uses.
    if relative
        .components()
        .any(|component| crate::walk::is_hidden_entry(Path::new(component.as_os_str())))
        || crate::storage::is_storage_path(vault, path)
    {
        return false;
    }
    let Ok(canonical_docs) = fs::canonicalize(&docs) else {
        return false;
    };
    let Ok(canonical_path) = fs::canonicalize(path) else {
        return true;
    };
    canonical_path.starts_with(canonical_docs)
}

fn auto_field_present(frontmatter: &Mapping, name: &str) -> bool {
    frontmatter
        .get(Value::String(name.to_string()))
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
}

fn default_doc_type(schema: &DocSchema) -> Result<String, DocError> {
    schema
        .doc_types
        .get("doc")
        .map(|_| "doc".to_string())
        .or_else(|| schema.doc_types.keys().next().cloned())
        .ok_or_else(|| {
            DocError::Schema(SchemaError::UnknownDocType {
                requested: "doc".to_string(),
                valid: Vec::new(),
            })
        })
}

fn set_import_key(
    current: &mut String,
    key: &str,
    value: Value,
    added: &mut Vec<String>,
) -> Result<(), DocError> {
    *current = parse::set_frontmatter_key(current, key, value)?;
    added.push(key.to_string());
    Ok(())
}

/// The first parsed Markdown heading of a body, trimmed.
fn first_heading(body: &str) -> Option<String> {
    parse::headings(body)
        .into_iter()
        .next()
        .map(|heading| heading.title)
}

/// The derived view of a registered document: the field set a
/// frontmatter-free file can satisfy, and the title its section names
/// resolve against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredDocView {
    /// The type the register entry declares.
    pub declared_type: String,
    /// The derived title: the first body heading, trimmed; when there is
    /// none or it is empty, the file stem. Never the file's own
    /// frontmatter `title`.
    pub title: String,
    /// The synthetic frontmatter mapping `{type, title}` — the derived
    /// field set — with `title` omitted when empty.
    pub frontmatter: Mapping,
}

impl RegisteredDocView {
    /// The title context templated section names resolve against.
    #[must_use]
    pub fn title_context(&self) -> crate::schema::TitleContext<'_> {
        crate::schema::TitleContext::from_title(Some(self.title.as_str()))
    }
}

/// Build the derived view of a registered document from its body text,
/// its path (for the stem fallback) and the register entry's declared
/// type.
#[must_use]
pub fn registered_doc_view(path: &Path, body: &str, declared_type: &str) -> RegisteredDocView {
    let heading = parse::headings(body)
        .into_iter()
        .next()
        .map_or_default(|heading| heading.title.trim().to_string());
    let title = if heading.is_empty() {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .map_or_default(|stem| stem.trim().to_string())
    } else {
        heading
    };
    let mut frontmatter = Mapping::new();
    frontmatter.insert(
        Value::String("type".to_string()),
        Value::String(declared_type.to_string()),
    );
    if !title.is_empty() {
        frontmatter.insert(
            Value::String("title".to_string()),
            Value::String(title.clone()),
        );
    }
    RegisteredDocView {
        declared_type: declared_type.to_string(),
        title,
        frontmatter,
    }
}

/// The presentation title of a doc: frontmatter `title`,
/// falling back to the first body H1, then the file stem — the same
/// fallback order the graph nodes, the index, and the unimported
/// listing use, so a manifest-title-optional doc never renders an empty
/// title in `doc list` / `doc show` / `doc links` or the MCP `list`
/// (kind: doc) and `read` results.
#[must_use]
pub fn display_title(doc: &Doc) -> String {
    doc.field_str("title").unwrap_or_else(|| {
        first_heading(&doc.doc.body).unwrap_or_else(|| {
            doc.path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("doc")
                .to_string()
        })
    })
}

/// The doc type a read surface reports for a document it has read: the
/// register entry's declared type for a registered file, the frontmatter
/// `type` otherwise, and `doc` for a frontmatter-less document. A register
/// entry was authored by the repository, so the entry — not the file —
/// carries the type.
#[must_use]
pub fn reported_type(vault: &Vault, doc: &Doc) -> String {
    reported_type_at(vault, &doc.path, doc.field_str("type").as_deref())
}

/// The doc type to attribute to the document at `path`: the register
/// entry's declared type for a registered file, else the frontmatter
/// `type` the caller read, else `doc`. The path-based twin of
/// [`reported_type`] serves the write gates, whose handle on the
/// document is the target path and the text they are about to produce.
#[must_use]
pub fn reported_type_at(vault: &Vault, path: &Path, frontmatter_type: Option<&str>) -> String {
    reported_type_from(
        crate::config::registered_declared_type(vault, path).as_deref(),
        frontmatter_type,
    )
}

/// The type a read surface reports for a document whose register answer the
/// caller already holds: `declared` when the register names a type, else
/// the frontmatter one, falling back to `doc`.
#[must_use]
fn reported_type_from(declared: Option<&str>, frontmatter_type: Option<&str>) -> String {
    named_type_from(declared, frontmatter_type).unwrap_or_else(|| "doc".to_string())
}

/// The declared type when either source names one: the register's for a
/// registered file, else the frontmatter one.
fn named_type_from(declared: Option<&str>, frontmatter_type: Option<&str>) -> Option<String> {
    declared.or(frontmatter_type).map(str::to_string)
}

/// The doc type named for the document at `path`, when the payload
/// distinguishes an absent one: the register entry's declared type for a
/// registered file, else the frontmatter `type` the caller read. `None`
/// when neither names one. The optional twin of [`reported_type_at`], for
/// the surfaces whose type field is absent rather than `doc`.
#[must_use]
pub fn named_type_at(vault: &Vault, path: &Path, frontmatter_type: Option<&str>) -> Option<String> {
    named_type_from(
        crate::config::registered_declared_type(vault, path).as_deref(),
        frontmatter_type,
    )
}

/// The identity a read surface reports for a document it has read: none
/// for a registered file — the register entry is its identity, and the
/// file's own frontmatter is not — and the frontmatter `id` otherwise.
#[must_use]
pub fn reported_id(vault: &Vault, doc: &Doc) -> Option<String> {
    reported_id_from(
        matches!(
            crate::target::register_membership(vault, &doc.path),
            crate::target::RegisterMembership::Registered
        ),
        doc,
    )
}

/// The identity a read surface reports for a document whose register
/// membership the caller already holds: none for a registered file — the
/// register entry is its identity, and the file's own frontmatter is not —
/// and the frontmatter `id` otherwise.
fn reported_id_from(registered: bool, doc: &Doc) -> Option<String> {
    if registered {
        None
    } else {
        doc.field_str("id")
    }
}

/// The status a read surface reports for a document whose register
/// membership the caller already holds: none for a registered file — the
/// register entry carries no status — and the frontmatter `status`
/// otherwise.
#[must_use]
pub fn reported_status(registered: bool, doc: &Doc) -> Option<String> {
    if registered {
        None
    } else {
        doc.field_str("status")
    }
}

fn set_key(text: &str, key: &str, value: Value, fallback: &str) -> String {
    parse::set_frontmatter_key(text, key, value).unwrap_or_else(|_| fallback.to_string())
}

/// Ensure a built-in section is enabled for a doc type per the
/// `doc_sections:` config (nask.yaml). Used by the section-managing
/// operations (comment add, related add) so a disabled section errors
/// loudly instead of being created.
///
/// # Errors
///
/// - [`DocError::Config`] when the `doc_sections:` block is malformed.
/// - [`DocError::SectionDisabled`] when the section is disabled for
///   the doc type.
pub fn ensure_section_enabled(
    vault: &Vault,
    doc_type: &str,
    section: crate::doc_sections::Section,
) -> Result<(), DocError> {
    let config = vault
        .doc_sections_config()
        .map_err(|error| DocError::Config(error.to_string()))?;
    if config.enabled(doc_type, section) {
        Ok(())
    } else {
        Err(DocError::SectionDisabled(
            doc_type.to_string(),
            section.key().to_string(),
        ))
    }
}

/// The next auto-History timestamp for a doc write: `now` at RFC 3339
/// second resolution, bumped strictly past the body's own last History
/// entry timestamp when it would collide (a duplicate
/// same-second entry is the stale-reappend signature). The bump is a
/// plain RFC 3339 second-increment, never a suffix hack, so every
/// emitted stamp parses like any other nask timestamp.
///
/// The anchor (`last_history_timestamp`) is the PRE-write body: the
/// canonical write path re-reads the current doc under the per-target
/// flock, so two serialized same-doc writes in the same second each see
/// the previous write's entry and emit a strictly later stamp.
fn next_history_timestamp(body: &str) -> String {
    let now = issue::now_rfc3339();
    let Some(last) = last_history_timestamp(body) else {
        return now;
    };
    let at = chrono::DateTime::parse_from_rfc3339(&last).ok();
    let now_dt = chrono::DateTime::parse_from_rfc3339(&now).ok();
    match (at, now_dt) {
        (Some(last), Some(now)) if now <= last => {
            (last + chrono::Duration::seconds(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        }
        _ => now,
    }
}

/// The timestamp of the body's last `- <ts> <action>` History entry
/// (the issue History convention), when one parses as RFC 3339. Only
/// bullet lines inside the `## History` section count; a malformed or
/// non-RFC3339 stamp returns `None` so the caller falls back to `now`.
/// The doctor pairing check reads the same extraction, so the write
/// path's pairing anchor and the check's expectation cannot drift.
pub(crate) fn last_history_timestamp(body: &str) -> Option<String> {
    let heading = parse::flat_headings(body)
        .into_iter()
        .find(|heading| heading.level >= 2 && heading.title == "History")?;
    body[heading.start..heading.end]
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .filter_map(|line| line.split_once(' ').map(|(at, _)| at))
        .filter_map(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .next_back()
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// Append an RFC3339 history entry (`- <ts> <description>`, the issue
/// History convention) to a doc body. The entry lands in the existing
/// `## History` section when present; otherwise a new section is created
/// before `## Comments` (when present) or at the very end — History is
/// fixed at the end of the content sections, Comments last of all.
fn append_history_entry(body: &str, entry: &str) -> String {
    let headings = parse::flat_headings(body);
    if let Some(history) = headings
        .iter()
        .find(|heading| heading.level >= 2 && heading.title == "History")
    {
        let content_end = body[history.start..history.end].trim_end().len() + history.start;
        let mut out = String::with_capacity(body.len() + entry.len() + 8);
        out.push_str(&body[..content_end]);
        // The History list stays TIGHT — an entry appended
        // after existing entries sits directly below the last one (no
        // blank line); the blank line below the heading (MD032) is only
        // inserted before the FIRST entry.
        let section = &body[history.start..content_end];
        let ends_with_entry = section
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .is_some_and(|line| line.starts_with("- "));
        if ends_with_entry {
            let _ = write!(out, "\n- {entry}");
        } else {
            // The bullet sits one blank line below the heading (or the
            // section's last content line) — the same shape the issue
            // renderer and the no-section branch emit, so MD032
            // (blank-lines-around-lists) passes on tool-written docs.
            let _ = write!(out, "\n\n- {entry}");
        }
        let rest = &body[history.end..];
        if !rest.is_empty() {
            out.push_str("\n\n");
            out.push_str(rest);
        }
        // The body tail is exactly one trailing LF (`prepare_doc_text`
        // normalises it before this append); re-terminate only when the
        // carried-over rest does not already end the line.
        if !out.ends_with('\n') {
            out.push('\n');
        }
        return out;
    }
    let section = format!("## History\n\n- {entry}\n");
    let mut out = String::with_capacity(body.len() + section.len() + 8);
    if let Some(comments) = headings
        .iter()
        .find(|heading| heading.level >= 2 && heading.title == "Comments")
    {
        out.push_str(body[..comments.start].trim_end());
        out.push_str("\n\n");
        out.push_str(&section);
        out.push('\n');
        out.push_str(&body[comments.start..]);
    } else {
        if !body.trim().is_empty() {
            out.push_str(body.trim_end());
            out.push_str("\n\n");
        }
        out.push_str(&section);
    }
    out
}

/// Tighten the auto `## History` list: blank lines between
/// consecutive `- ` entry lines are collapsed so the list serializes
/// tight. The blank line below the heading is kept (MD032); the section
/// outside the entry block is untouched. Byte-identical when the list is
/// already tight.
#[must_use]
fn normalize_history_list(body: &str) -> String {
    let Some(history) = parse::flat_headings(body)
        .into_iter()
        .find(|heading| heading.level >= 2 && heading.title == "History")
    else {
        return body.to_string();
    };
    let section = &body[history.start..history.end];
    let lines: Vec<&str> = section.lines().collect();
    let mut kept: Vec<&str> = Vec::with_capacity(lines.len());
    let mut changed = false;
    for (index, line) in lines.iter().copied().enumerate() {
        let blank = line.trim().is_empty();
        let previous_entry = kept.last().is_some_and(|last| last.starts_with("- "));
        let next_entry = lines
            .iter()
            .skip(index + 1)
            .find(|next| !next.trim().is_empty())
            .is_some_and(|next| next.starts_with("- "));
        if blank && previous_entry && next_entry {
            changed = true;
            continue;
        }
        kept.push(line);
    }
    if !changed {
        return body.to_string();
    }
    // Rebuild with the original line terminators of the section (all
    // `\n` in the canonical form).
    let mut out = String::with_capacity(body.len());
    out.push_str(&body[..history.start]);
    out.push_str(&kept.join("\n"));
    if section.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&body[history.end..]);
    out
}

fn remove_key(text: &str, key: &str, fallback: &str) -> String {
    parse::remove_frontmatter_key(text, key).unwrap_or_else(|_| fallback.to_string())
}

/// Return the vault's doc schema — the EFFECTIVE schema: the base
/// manifest (built-in `resources/schemas/default.yaml`, or a deprecated
/// `.nask/schema.yaml` for vaults initialized before minimal-init) with
/// the nask.yaml `doc_types:` manifests applied on top (a declared type
/// REPLACES the base manifest for that type — no
/// section-list merge; a name the base does not declare REGISTERS A NEW
/// DOC TYPE — but a malformed manifest still errors
/// loudly).
///
/// # Errors
///
/// [`DocError::Io`] when a legacy schema file exists but cannot be
/// read; [`DocError::Schema`] when a legacy schema YAML does not parse;
/// [`DocError::Config`] when the nask.yaml `doc_types:` block is
/// malformed or names the tracker-owned `issue` type.
pub fn load_schema(vault: &Vault) -> Result<DocSchema, DocError> {
    let path = vault.schema_path();
    let mut schema = if path.exists() {
        let text = fs::read_to_string(&path)?;
        schema::parse_schema(&text)?
    } else {
        schema::builtin_schema()
    };
    // nask.yaml `doc_types:` overrides — shallow-replace-by-name on the
    // base manifest. Config errors are loud and name the problem.
    let nask_yaml = vault.root.join(".nask").join("nask.yaml");
    let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
    // The placement key belongs to vault config, not to the manifest:
    // `DocType` carries `fields` and `sections` only, so `dir` is removed
    // before the manifest parser reads the same `doc_types:` block.
    let manifests = crate::config::without_doc_type_dirs(&text);
    let config = schema::SchemaConfig::load_from_config(&manifests)
        .map_err(|error| DocError::Config(error.to_string()))?;
    schema::apply_doc_type_overrides(&mut schema, &config)
        .map_err(|error| DocError::Config(error.to_string()))?;
    // nask.yaml `issue_fields:` block: declared user
    // issue fields ride the schema so validate/lint enforce them through
    // the synthesized issue spec. `validate_doc` merges them over the
    // fixed core; they never enter `doc_types` (the tracker owns issue
    // shape).
    schema.issue_fields = config.issue_fields.clone();
    Ok(schema)
}

fn read_doc_file(path: &Path) -> Result<Doc, DocError> {
    let doc = Document::parse_file(path)?;
    Ok(Doc {
        path: path.to_path_buf(),
        doc,
    })
}

/// Resolve a doc reference to a path.
///
/// The one shared precedence does the work ([`crate::target::resolve_doc`]):
/// explicit path, live issue id, archived issue id, doc frontmatter id,
/// then unique doc stem — followed by the doc-family filter, so a
/// reference that resolves to an issue is refused by name rather than
/// answered with a different file. Duplicate stems are a loud ambiguity
/// naming both candidates.
///
/// The resolved path is returned in the vault's own spelling, so every
/// caller keeps re-addressing the file exactly as the vault was
/// discovered.
fn resolve_doc_path(vault: &Vault, id_or_path: &str) -> Result<PathBuf, DocError> {
    let target = crate::target::resolve_doc(vault, id_or_path)?;
    Ok(in_vault_spelling(vault, target.path()))
}

/// Re-express a canonical path under the vault root's own spelling.
///
/// [`crate::target::resolve`] canonicalizes every path it returns; the doc
/// surfaces store and re-address the path they were discovered with, so
/// the canonical prefix is mapped back onto `vault.root`.
fn in_vault_spelling(vault: &Vault, path: &Path) -> PathBuf {
    let Ok(canonical_root) = fs::canonicalize(&vault.root) else {
        return path.to_path_buf();
    };
    let canonical_root = crate::target::normalize_verbatim(&canonical_root);
    match path.strip_prefix(&canonical_root) {
        Ok(relative) => vault.root.join(relative),
        Err(_) => path.to_path_buf(),
    }
}

/// Strip a leading `./` and then the configured docs-root component from
/// a doc reference, so the advertised "path under docs/" forms resolve
/// onto the configured docs dir (`docs/` in the default layout, the
/// `paths.docs` value otherwise).
fn strip_docs_prefix<'a>(vault: &Vault, reference: &'a str) -> &'a str {
    let stripped_dot = reference.strip_prefix("./").unwrap_or(reference);
    stripped_dot
        .strip_prefix(docs_root_prefix(vault).as_str())
        .unwrap_or(stripped_dot)
}

/// The vault-relative, `/`-separated prefix of the configured docs tree,
/// trailing `/` included (`docs/` in the default layout).
pub(crate) fn docs_root_prefix(vault: &Vault) -> String {
    let root = vault.docs_dir();
    let relative = root.strip_prefix(&vault.root).unwrap_or(root.as_path());
    let relative = relative
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/");
    let trimmed = relative.trim_matches('/');
    if trimmed.is_empty() {
        // The docs tree IS the vault root: no prefix to strip.
        return String::new();
    }
    format!("{trimmed}/")
}

fn has_parent_component(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

/// The docs-tree id namespace: every Markdown file the docs walk yields.
///
/// This is the corpus the import id check reads — a frontmatter id belongs
/// to a docs-tree document, and a registered file can never claim one — so
/// the listing's wider enumeration never feeds it.
fn doc_paths(vault: &Vault) -> Result<Vec<PathBuf>, DocError> {
    // The ONE shared recursive walk with the canonical exclusion rule:
    // hidden entries (`.trash`, `.archive`, dot-directories and
    // dot-files) and the resolver's storage trees are skipped.
    crate::walk::collect_markdown(vault, &vault.docs_dir())
        .map_err(|error| DocError::Io(error.into_io()))
}

/// The listing enumeration: the docs-tree paths plus the resolvable
/// register entries the snapshot holds.
///
/// The snapshot's paths already carry the vault's own spelling: one
/// listing never carries two spellings of the same vault, and `path`
/// output stays stable under a symlinked vault root. The union is sorted
/// and de-duplicated, so the listing — and an unimported or error entry's
/// position in it — is deterministic and one target never appears twice.
fn doc_listing_paths(vault: &Vault, register: &DocRegister) -> Result<Vec<PathBuf>, DocError> {
    let mut paths = doc_paths(vault)?;
    paths.extend(register.paths().map(Path::to_path_buf));
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// The register as one listing reads it: the declared type of every
/// resolvable entry, keyed by the path the vault's listing enumerates.
///
/// A listing loads this once and answers membership, the declared type and
/// the row's id, type and status from it, so `nask.yaml` is read and parsed
/// once per listing rather than once per document. The per-target helpers
/// ([`reported_id`], [`reported_type`], [`reported_status`]) answer the same
/// questions for a caller that holds one target instead of a corpus.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocRegister {
    declared: std::collections::BTreeMap<PathBuf, String>,
}

impl DocRegister {
    /// Read the vault's register once, in the vault's own path spelling.
    #[must_use]
    pub fn load(vault: &Vault) -> Self {
        let declared = crate::target::resolvable_register_entries(vault)
            .into_iter()
            .map(|(path, declared)| (in_vault_spelling(vault, &path), declared))
            .collect();
        Self { declared }
    }

    /// The declared type of the entry that names `path`, when the register
    /// declares the path.
    #[must_use]
    pub fn declared_type(&self, path: &Path) -> Option<&str> {
        self.declared.get(path).map(String::as_str)
    }

    /// Whether the register declares `path`.
    #[must_use]
    pub fn is_registered(&self, path: &Path) -> bool {
        self.declared.contains_key(path)
    }

    /// The register's contribution to a listing: its paths in the vault's
    /// own spelling, ascending.
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.declared.keys().map(PathBuf::as_path)
    }

    /// The identity a listing reports for `doc`.
    #[must_use]
    pub fn reported_id(&self, doc: &Doc) -> Option<String> {
        reported_id_from(self.is_registered(&doc.path), doc)
    }

    /// The type a listing reports for `doc`.
    #[must_use]
    pub fn reported_type(&self, doc: &Doc) -> String {
        reported_type_from(
            self.declared_type(&doc.path),
            doc.field_str("type").as_deref(),
        )
    }

    /// The status a listing reports for `doc`.
    #[must_use]
    pub fn reported_status(&self, doc: &Doc) -> Option<String> {
        reported_status(self.is_registered(&doc.path), doc)
    }
}

/// Whether another document under the docs tree already claims `id`.
/// The file being imported is excluded — its own id is not a collision
/// with itself — and an unreadable sibling is skipped rather than
/// blocking the import.
fn id_claimed_by_another(vault: &Vault, id: &str, own: &Path) -> Result<bool, DocError> {
    let own = fs::canonicalize(own).unwrap_or_else(|_| own.to_path_buf());
    for path in doc_paths(vault)? {
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if canonical == own {
            continue;
        }
        let Ok(document) = Document::parse_file(&path) else {
            continue;
        };
        let claimed = document
            .frontmatter
            .as_ref()
            .and_then(|frontmatter| frontmatter.get(Value::String("id".to_string())))
            .and_then(Value::as_str);
        if claimed == Some(id) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The built-in default for a mandatory field the user did not provide.
/// `status` starts every new doc at `draft` (the built-in issue workflow
/// auto-generates status on create; ADRs begin life as drafts).
#[must_use]
#[allow(clippy::missing_const_for_fn)] // str matching is not const-stable yet
fn default_field_value(field: &str) -> Option<&'static str> {
    match field {
        "status" => Some("draft"),
        _ => None,
    }
}

/// Whether a frontmatter key is tool-managed and must never be supplied by
/// a template: the auto fields plus `type` and `title`.
fn is_reserved_key(key: &Value) -> bool {
    key.as_str()
        .is_some_and(|name| AUTO_FIELDS.contains(&name) || matches!(name, "type" | "title"))
}

/// Validate a `doc frontmatter set` / `set-json` key-value pair before
/// the write: the same tool-managed guard as
/// [`create_doc_with_fields`], also enforced on the frontmatter-set
/// paths — rewriting `id` breaks doc
/// identity (the file is resolved by id, so `doc show` / the MCP `read`
/// tool fails until manual repair) and changing `type` silently alters
/// schema validation.
///
/// An `id` value that is not `PREFIX-xxxxxx` (the vault prefix, a
/// hyphen, and exactly [`crate::ids::DEFAULT_ID_LENGTH`] lowercase
/// base36 chars) is rejected with an id-format error naming the
/// expected shape — ids are tool-generated, so no other format is ever
/// valid. The format check fires before the reserved check, so a
/// malformed id is reported as a format problem, not a reserved-key
/// one.
///
/// # Errors
///
/// [`DocError::Schema`] when the key is reserved or the id value does
/// not match the vault's id shape.
pub fn validate_frontmatter_set_key(
    vault: &Vault,
    key: &str,
    value: &Value,
) -> Result<(), DocError> {
    if key == "id" {
        validate_id_value(vault, value)?;
    }
    if is_reserved_key(&Value::String(key.to_string())) {
        return Err(reserved_key_error(key, "set", "frontmatter set"));
    }
    Ok(())
}

/// The reserved-key refusal phrasing shared by the frontmatter set and
/// remove guards.
fn reserved_key_error(key: &str, action: &str, surface: &str) -> DocError {
    DocError::Schema(SchemaError::Config(format!(
        "field {key:?} is reserved (tool-managed) — cannot be {action} via {surface}"
    )))
}

/// Validate a `doc frontmatter remove` key before the write: the
/// tool-managed guard. The reserved keys (`id`, `type`, `title`,
/// `created`, `updated`) are always refused, and a field the document's
/// effective schema declares (identity, auto, or schema-declared —
/// `status` on a `doc`, for example) is refused so removing it cannot
/// silently drop document identity or downgrade schema state.
///
/// # Errors
///
/// [`DocError::Schema`] when the key is reserved or schema-declared;
/// [`DocError::Resolve`] when the document's frontmatter cannot be
/// parsed or its effective schema cannot be loaded.
pub fn validate_frontmatter_remove_key(
    vault: &Vault,
    text: &str,
    key: &str,
) -> Result<(), DocError> {
    if is_reserved_key(&Value::String(key.to_string())) {
        return Err(reserved_key_error(key, "removed", "frontmatter remove"));
    }
    match crate::target::classify_field_for_doc_text(vault, text, key)? {
        crate::target::FieldClass::Custom => Ok(()),
        crate::target::FieldClass::Identity
        | crate::target::FieldClass::Auto
        | crate::target::FieldClass::IssueWorkflow
        | crate::target::FieldClass::DocSchemaTemplate => {
            Err(DocError::Schema(SchemaError::Config(format!(
                "field {key:?} is schema-declared (tool-managed) — cannot be removed via frontmatter remove"
            ))))
        }
    }
}

/// The id-format half of the frontmatter-set guard: a value for the
/// `id` key must be a string matching `PREFIX-xxxxxx` — the vault
/// prefix, a hyphen, and exactly [`crate::ids::DEFAULT_ID_LENGTH`]
/// lowercase base36 characters.
fn validate_id_value(vault: &Vault, value: &Value) -> Result<(), DocError> {
    if value.as_str().is_some_and(|id| is_valid_id(vault, id)) {
        return Ok(());
    }
    Err(id_format_error(vault, value))
}

/// Whether `id` has the one canonical vault id shape: the vault prefix,
/// a hyphen, and exactly [`crate::ids::DEFAULT_ID_LENGTH`] lowercase
/// base36 characters. The ONE id contract — frontmatter-set validation
/// and the resolver's id-address predicate both call this.
#[must_use]
pub(crate) fn is_valid_id(vault: &Vault, id: &str) -> bool {
    let Some(suffix) = id.strip_prefix(&format!("{}-", vault.prefix)) else {
        return false;
    };
    suffix.len() == crate::ids::DEFAULT_ID_LENGTH
        && suffix
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'z'))
}

/// The textual id contract: the vault prefix, a hyphen, and exactly
/// [`crate::ids::DEFAULT_ID_LENGTH`] lowercase base36 characters. The
/// ONE phrasing for every surface that reports a malformed id, so doctor,
/// validate and the frontmatter-set guard cannot drift.
pub(crate) fn id_shape(vault: &Vault) -> String {
    format!(
        "{}-xxxxxx (the vault prefix, a hyphen, and exactly {} lowercase base36 chars)",
        vault.prefix,
        crate::ids::DEFAULT_ID_LENGTH
    )
}

/// The loud id-format error message: names the value, the expected
/// `PREFIX-xxxxxx` shape, and the reason (ids are tool-generated).
fn id_format_error(vault: &Vault, value: &Value) -> DocError {
    DocError::Schema(SchemaError::Config(format!(
        "invalid id format {:?}: expected {} — ids are tool-generated",
        parse::render_frontmatter_value(value),
        id_shape(vault)
    )))
}

/// Scan `docs/adr/` for the next ADR number and for an existing ADR that
/// already carries `title`.
///
/// Slugify a title: lowercase ASCII alphanumerics, everything else a
/// dash, consecutive dashes collapsed, leading/trailing dashes trimmed,
/// and a stem that folds to a Windows-reserved device name guarded with
/// the shared `-file` suffix (see
/// [`crate::ids::guard_device_name`]).
#[must_use]
fn slugify(title: &str) -> String {
    let mut slug = String::with_capacity(title.len());
    let mut dash_pending = false;
    for ch in title.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            if dash_pending && !slug.is_empty() {
                slug.push('-');
            }
            slug.push(ch);
            dash_pending = false;
        } else {
            dash_pending = true;
        }
    }
    crate::ids::guard_device_name(slug.trim_matches('-').to_string())
}

/// Canonically serialize a frontmatter mapping into a full document,
/// matching parse.rs's canonical block format exactly: the
/// closing fence is followed by exactly one blank line. A single leading
/// newline in the body is stripped (template bodies start with the blank
/// line after the fence, which the serializer now owns) so the blank is
/// never doubled.
#[must_use]
fn render_doc_text(frontmatter: &Mapping, body: &str) -> String {
    let yaml = parse::render_canonical_frontmatter(frontmatter);
    let body = body.strip_prefix('\n').unwrap_or(body);
    format!("---\n{}\n---\n\n{body}", yaml.trim_end())
}

/// Ensure a body ends with exactly one trailing newline.
#[must_use]
fn normalize_body(body: &str) -> String {
    let trimmed = body.trim_end();
    if trimmed.is_empty() {
        "\n".to_string()
    } else {
        format!("{trimmed}\n")
    }
}

/// Ensure a document's text ends with exactly one trailing newline:
/// trailing whitespace and blank lines never survive a
/// write. Byte-identical for text already in the canonical shape; an
/// empty text stays empty.
#[must_use]
pub(crate) fn ensure_single_trailing_newline(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    format!("{}\n", text.trim_end())
}

/// Whether a rendered template value is still placeholder text: a full
/// angle-bracket token (`<agent-handle-or-role>`), a pipe-separated
/// choice list (`HIGH | MEDIUM | LOW`), an instructional-prose
/// scaffold — a cardinal "N sentence(s)" opener
/// (`One sentence: …`, `Two to three sentences summarizing …`) —
/// or a date-scaffold fill-in (the literal `YYYY-MM-DD` shape). A
/// single scalar (`HIGH`) is NOT a placeholder — the choice shape
/// requires the pipe separator. The pipe-choice arm is case-insensitive:
/// the pipe-separated SHAPE is the signature, not the case of the
/// choices, so lowercase (`sev1 | sev2`) and digit-bearing (`P1 | P2`)
/// choice scaffolds strip too. Angle tokens EMBEDDED in longer defaults
/// strip too. Real dates are digit-bearing and never match the date
/// scaffold.
fn is_placeholder_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.starts_with('<') && trimmed.ends_with('>') && trimmed.len() >= 2 {
        return true;
    }
    if contains_embedded_angle_token(trimmed) {
        return true;
    }
    if trimmed.contains('|')
        && trimmed.split('|').all(|choice| {
            let choice = choice.trim();
            !choice.is_empty()
                && choice
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == ' ')
                && choice.chars().any(|c| c.is_ascii_alphanumeric())
        })
    {
        return true;
    }
    is_cardinal_sentence_scaffold(trimmed) || is_date_scaffold(trimmed)
}

/// `true` when the whole value is the literal date-scaffold fill-in
/// `YYYY-MM-DD` (case-insensitive — the shape is the signature, the
/// same rule as the pipe-choice class). Anchored as a whole value: a
/// date pattern mid-prose is content, and a digit-bearing date
/// (`2026-09-03`) never matches.
fn is_date_scaffold(trimmed: &str) -> bool {
    let upper = trimmed.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    bytes.len() == 10
        && bytes[..4].iter().all(|byte| *byte == b'Y')
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(|byte| *byte == b'M')
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(|byte| *byte == b'D')
}

/// `true` when a tight lowercase fill-in token
/// (`<situation>`, `<resource>`, `<hex>`) appears ANYWHERE in the
/// value — not only as the whole value. The token content is ASCII
/// lowercase letters, digits, hyphens, and underscores, so real prose
/// containing `<` survives: comparisons (`a < b`) never close the
/// bracket tightly and URL autolinks (`<https://…>`) break the token
/// shape on the colon.
const fn contains_embedded_angle_token(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'<' {
            index += 1;
            continue;
        }
        let mut end = index + 1;
        while end < bytes.len()
            && (bytes[end].is_ascii_lowercase()
                || bytes[end].is_ascii_digit()
                || bytes[end] == b'-'
                || bytes[end] == b'_')
        {
            end += 1;
        }
        if end > index + 1 && end < bytes.len() && bytes[end] == b'>' {
            return true;
        }
        index += 1;
    }
    false
}

/// `true` when the value opens with an instructional
/// cardinal sentence scaffold — a cardinal word, optionally joined by
/// "or"/"to" to a second cardinal, followed by "sentence"/"sentences"
/// (`One sentence: …`, `One or two sentences: …`, `One to three
/// sentences summarizing …`). Anchored at the value start so real
/// prose defaults (`template_source`, glossary descriptions, any value
/// that merely contains a cardinal mid-prose) survive.
fn is_cardinal_sentence_scaffold(trimmed: &str) -> bool {
    const CARDINALS: [&str; 3] = ["one", "two", "three"];
    const SENTENCE_UNITS: [&str; 2] = ["sentence", "sentences"];
    let lowered = trimmed.to_ascii_lowercase();
    let mut words = lowered.split_whitespace();
    if !words.next().is_some_and(|first| CARDINALS.contains(&first)) {
        return false;
    }
    match words.next() {
        Some("or" | "to") => match words.next() {
            Some(second) if CARDINALS.contains(&second) => words
                .next()
                .is_some_and(|unit| SENTENCE_UNITS.contains(&unit)),
            _ => false,
        },
        Some(unit) => SENTENCE_UNITS.contains(&unit),
        None => false,
    }
}

/// Drop placeholder-shaped values from a rendered template frontmatter
/// mapping: placeholder scalars remove their key; a
/// sequence with placeholder items keeps the real items and drops the
/// key only when nothing real remains. The tool-managed keys are never
/// touched.
fn strip_frontmatter_placeholders(frontmatter: &mut Mapping) {
    const MANAGED: [&str; 5] = ["id", "type", "title", "created", "updated"];
    let keys: Vec<Value> = frontmatter.keys().cloned().collect();
    for key in keys {
        let Some(name) = key.as_str() else { continue };
        if MANAGED.contains(&name) {
            continue;
        }
        let Some(value) = frontmatter.get(&key).cloned() else {
            continue;
        };
        match value {
            Value::String(text) if is_placeholder_text(&text) => {
                frontmatter.remove(&key);
            }
            Value::Sequence(items) => {
                let kept: Vec<Value> = items
                    .iter()
                    .filter(
                        |item| !matches!(item, Value::String(text) if is_placeholder_text(text)),
                    )
                    .cloned()
                    .collect();
                if items.is_empty() {
                    // An empty sequence is a real default (e.g. `consulted:
                    // []`) — never a placeholder.
                } else if kept.is_empty() {
                    frontmatter.remove(&key);
                } else if kept.len() != items.len() {
                    frontmatter.insert(key.clone(), Value::Sequence(kept));
                }
            }
            _ => {}
        }
    }
}

fn string(value: &str) -> Value {
    Value::String(value.to_string())
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]

    use super::{
        DocError, RegisteredRelocation, cause_text, inbound_rewrite_context,
        refuse_registered_relocation, trashed_base_stem,
    };

    /// The partial-move cause is rendered once whatever shape it has: a
    /// bare I/O failure loses the enum's own decoration, and a cause that
    /// already reads as an I/O failure keeps exactly one prefix. The
    /// CLI's `error:` line and the MCP payload both print this text.
    #[test]
    fn a_partial_move_cause_is_rendered_exactly_once() {
        let wrapped = DocError::Io(std::io::Error::other(
            DocError::Io(std::io::Error::from_raw_os_error(13)).to_string(),
        ));
        assert_eq!(
            cause_text(&wrapped).matches("io error:").count(),
            1,
            "a wrapped I/O cause keeps one prefix: {}",
            cause_text(&wrapped)
        );
        let bare = DocError::Io(std::io::Error::from_raw_os_error(13));
        assert_eq!(
            cause_text(&bare).matches("io error:").count(),
            0,
            "a bare I/O cause carries no decoration: {}",
            cause_text(&bare)
        );
        let other = DocError::NotFound("docs/gone.md".to_string());
        assert_eq!(
            cause_text(&other),
            other.to_string(),
            "a non-I/O cause renders as the error's own text"
        );
    }

    /// The shared relocation predicate is membership-keyed, not kind-keyed:
    /// every operation that would compute a destination for a registered
    /// file is refused in user terms, while the same kinds outside the
    /// register pass. The pins are the clauses a caller reads: the verb,
    /// the register, the identity reason and the remedy — and no band
    /// letter or tracker id.
    #[test]
    fn registered_relocation_refusals_are_membership_keyed() {
        use crate::target::Target;

        let dir = crate::test_support::scratch_path(format!(
            "nask-relocation-refusal-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vault = crate::vault::Vault::init(&dir, "TEST").unwrap();
        std::fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
        let config_path = vault.root.join(".nask/nask.yaml");
        let config = std::fs::read_to_string(&config_path).unwrap();
        std::fs::write(
            &config_path,
            format!("{config}managed_paths:\n  README.md: raw\n"),
        )
        .unwrap();

        let registered = Target::ImportedDoc {
            path: vault.root.join("README.md"),
            id: None,
        };
        for operation in [RegisteredRelocation::Group, RegisteredRelocation::Category] {
            let message = refuse_registered_relocation(&vault, operation, &registered)
                .unwrap_err()
                .to_string();
            assert!(message.contains(operation.verb()), "{message}");
            assert!(message.contains("managed_paths"), "{message}");
            assert!(message.contains("README.md"), "{message}");
            assert!(
                message.contains("Move it with git, update its managed_paths key"),
                "{message}"
            );
            assert!(!message.contains("A1b"), "no band letter: {message}");
            assert!(!message.contains("NASK-"), "no tracker id: {message}");
        }

        let docs_doc = Target::ImportedDoc {
            path: vault.docs_dir().join("a.md"),
            id: Some("NASK-aaaaaa".to_string()),
        };
        for operation in [RegisteredRelocation::Group, RegisteredRelocation::Category] {
            assert!(
                refuse_registered_relocation(&vault, operation, &docs_doc).is_ok(),
                "a docs-tree document is not refused"
            );
        }
        std::fs::remove_dir_all(&vault.root).ok();
    }

    /// The inbound-rewrite scope follows the target's protection context:
    /// a register entry is a doc kind that owns no managed span, so a
    /// rewrite of its text is verbatim and its authored `## Comments`
    /// links stay ordinary content. A kind-keyed answer routes the
    /// repository front door through the doc writer.
    #[test]
    fn inbound_rewrite_scope_follows_the_protection_context() {
        use crate::target::Target;

        let dir =
            crate::test_support::scratch_path(format!("nask-inbound-scope-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vault = crate::vault::Vault::init(&dir, "TEST").unwrap();
        std::fs::write(vault.root.join("README.md"), "# Readme\n").unwrap();
        let config_path = vault.root.join(".nask/nask.yaml");
        let config = std::fs::read_to_string(&config_path).unwrap();
        std::fs::write(
            &config_path,
            format!("{config}managed_paths:\n  README.md: raw\n"),
        )
        .unwrap();

        let registered = Target::ImportedDoc {
            path: vault.root.join("README.md"),
            id: None,
        };
        assert!(
            !inbound_rewrite_context(&vault, &registered).owns_managed_sections(),
            "a register entry's text is written back verbatim"
        );
        let docs_doc = Target::ImportedDoc {
            path: vault.docs_dir().join("a.md"),
            id: Some("NASK-aaaaaa".to_string()),
        };
        assert!(
            inbound_rewrite_context(&vault, &docs_doc).owns_managed_sections(),
            "a docs-tree document owns its managed sections"
        );
        let plain = Target::PlainMarkdown {
            path: vault.root.join("NOTES.md"),
        };
        assert!(!inbound_rewrite_context(&vault, &plain).owns_managed_sections());
        std::fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn trashed_base_stem_strips_stamp_and_counter() {
        // The exact trash fallback shape and its counter extensions.
        assert_eq!(
            trashed_base_stem("collision-2026-09-08T00-12-34Z"),
            "collision"
        );
        assert_eq!(
            trashed_base_stem("collision-2026-09-08T00-12-34Z-2"),
            "collision"
        );
        assert_eq!(
            trashed_base_stem("collision-2026-09-08T00-12-34Z-17"),
            "collision"
        );
        // A genuine stem is never mis-stripped: no exact stamp shape, and a
        // trailing digit group alone is not a collision name.
        assert_eq!(
            trashed_base_stem("changelog-2023-notes"),
            "changelog-2023-notes"
        );
        assert_eq!(trashed_base_stem("report-2023"), "report-2023");
        assert_eq!(trashed_base_stem("notes-2"), "notes-2");
        assert_eq!(trashed_base_stem("plain"), "plain");
        // The strip keys on the stamp SHAPE, never on provenance: a genuine
        // stem ending in the exact shape loses that suffix, and a stamp
        // plus a digit counter strips to the base (both stay addressable by
        // id; neither shape can arrive through a slugged create).
        assert_eq!(trashed_base_stem("report-2026-01-02T03-04-05Z"), "report");
        assert_eq!(trashed_base_stem("notes-2026-01-02T03-04-05Z-1"), "notes");
    }
}

#[cfg(test)]
mod plan_gate_tests {
    //! The two text-level checks a move's plan passes before its first
    //! write: every reference that names the old path must name the new one
    //! once the move lands, and every destination the rewrite emitted must
    //! resolve to it.
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]

    use super::{DocError, Emitted, InboundClass, PlannedCheck, verify_planned_rewrites};
    use crate::graph::build_graph;
    use crate::target::ProtectionContext;

    fn graph() -> crate::graph::Graph {
        build_graph(&[
            (
                "docs/old.md".to_string(),
                "---\nid: TEST-old01\ntype: doc\ntitle: Old\n---\n\n# Old\n".to_string(),
            ),
            (
                "docs/linker.md".to_string(),
                "---\nid: TEST-lnk01\ntype: doc\ntitle: Linker\n---\n\n# Linker\n\n- [[old]]\n"
                    .to_string(),
            ),
        ])
    }

    fn after() -> crate::graph::Graph {
        graph().relocated("docs/old.md", "docs/new.md")
    }

    fn check(text: &str, emitted: Vec<Emitted>) -> PlannedCheck {
        PlannedCheck {
            path: "docs/linker.md".to_string(),
            resolution_source: "docs/linker.md".to_string(),
            emit_source: "docs/linker.md".to_string(),
            context: ProtectionContext::new(
                crate::target::TargetKind::ImportedDoc,
                crate::target::RegisterMembership::Unregistered,
            ),
            text: text.to_string(),
            emitted,
            rewritten_spans: Vec::new(),
        }
    }

    fn verify(planned: &[PlannedCheck]) -> Result<(), DocError> {
        verify_planned_rewrites(&graph(), &after(), "docs/old.md", "docs/new.md", planned)
    }

    #[test]
    fn a_planned_body_that_still_names_the_old_path_trips_the_residue_check() {
        let error = verify(&[check("# Linker\n\n- [[old]]\n", Vec::new())])
            .expect_err("a surviving reference to the old path must abort the move");
        assert!(
            matches!(
                &error,
                DocError::InboundIncomplete { path, class, .. }
                    if path == "docs/linker.md" && *class == InboundClass::Unmatched
            ),
            "the abort names the planned file and its class, got: {error:?}"
        );
    }

    #[test]
    fn a_planned_body_whose_only_surviving_reference_is_id_form_passes() {
        // The id form is a named exception: it still resolves to the same
        // document after the move, so it is not residue.
        verify(&[check(
            "# Linker\n\n- [[TEST-old01]]\n",
            vec![Emitted::WikiStem("new".to_string())],
        )])
        .expect("an id-form reference is preserved, not residue");
    }

    #[test]
    fn a_planned_destination_that_does_not_name_the_new_path_trips_the_destination_check() {
        let error = verify(&[check(
            "# Linker\n\n- [[new]]\n",
            vec![Emitted::WikiStem("somewhere-else".to_string())],
        )])
        .expect_err("a destination that names another file must abort the move");
        assert!(
            matches!(
                &error,
                DocError::InboundIncomplete { path, .. } if path == "docs/linker.md"
            ),
            "the abort names the planned file, got: {error:?}"
        );
    }

    #[test]
    fn a_markdown_destination_is_read_from_the_emitting_directory() {
        // The emitted URI is source-relative to the body's own directory,
        // so the check resolves it the same way the graph will.
        verify(&[check(
            "# Linker\n\n- [Old](./new.md)\n",
            vec![Emitted::Markdown("./new.md".to_string())],
        )])
        .expect("a canonical source-relative destination names the new path");
        let error = verify(&[check(
            "# Linker\n\n- [Old](./other.md)\n",
            vec![Emitted::Markdown("./other.md".to_string())],
        )])
        .expect_err("a destination naming another file is caught");
        assert!(
            matches!(error, DocError::InboundIncomplete { .. }),
            "got: {error:?}"
        );
    }

    #[test]
    fn a_stem_the_move_does_not_change_is_not_residue() {
        // A category move relocates without renaming: a stem reference
        // still names the document, so it is a named exception.
        let before = graph();
        let after = before.relocated("docs/old.md", "docs/nested/old.md");
        verify_planned_rewrites(
            &before,
            &after,
            "docs/old.md",
            "docs/nested/old.md",
            &[check("# Linker\n\n- [[old]]\n", Vec::new())],
        )
        .expect("an unchanged stem still names the document after the move");
    }

    #[test]
    fn a_stem_two_documents_share_is_an_ambiguous_destination() {
        // A rename that lands a stem two surviving documents share leaves
        // the rewritten reference resolving to nothing: the destination
        // check must catch it before anything is written.
        let before = build_graph(&[
            (
                "docs/collision.md".to_string(),
                "---\nid: TEST-col01\ntype: doc\ntitle: Collision\n---\n\n# Collision\n\n- [[collision]]\n"
                    .to_string(),
            ),
            (
                "docs/b/bar.md".to_string(),
                "---\nid: TEST-bar01\ntype: doc\ntitle: Bar B\n---\n\n# Bar B\n".to_string(),
            ),
            (
                "docs/c/bar.md".to_string(),
                "---\nid: TEST-bar02\ntype: doc\ntitle: Bar C\n---\n\n# Bar C\n".to_string(),
            ),
        ]);
        let after = before.relocated("docs/collision.md", "docs/bar.md");
        let error = verify_planned_rewrites(
            &before,
            &after,
            "docs/collision.md",
            "docs/bar.md",
            &[check(
                "# Collision\n\n- [[bar]]\n",
                vec![Emitted::WikiStem("bar".to_string())],
            )],
        )
        .expect_err("a shared stem is not a destination that resolves");
        assert!(
            matches!(error, DocError::InboundIncomplete { .. }),
            "got: {error:?}"
        );
    }

    #[test]
    fn a_legacy_stem_markdown_residue_trips_the_no_residue_check() {
        // A markdown destination that names the document by its bare stem
        // from ANOTHER directory resolves through the graph's stem
        // fallback — not through lexical normalisation. A residue check
        // that only normalised the bytes would call it clean.
        let before = build_graph(&[
            (
                "docs/foo.md".to_string(),
                "---\nid: TEST-foo01\ntype: doc\ntitle: Foo\n---\n\n# Foo\n".to_string(),
            ),
            (
                "docs/other/note.md".to_string(),
                "---\nid: TEST-not01\ntype: doc\ntitle: Note\n---\n\n# Note\n\n- [x](foo.md)\n"
                    .to_string(),
            ),
        ]);
        let after = before.relocated("docs/foo.md", "docs/new.md");
        let mut check = check("# Note\n\n- [x](foo.md)\n", Vec::new());
        check.resolution_source = "docs/other/note.md".to_string();
        check.emit_source = "docs/other/note.md".to_string();
        let error =
            verify_planned_rewrites(&before, &after, "docs/foo.md", "docs/new.md", &[check])
                .expect_err("an unrewritten legacy-stem destination is residue");
        assert!(
            matches!(error, DocError::InboundIncomplete { .. }),
            "got: {error:?}"
        );
    }

    #[test]
    fn a_path_shaped_target_bound_by_the_stem_tier_is_residue_until_rewritten() {
        // `[[nested/old]]` has no exact path to bind; it names the document
        // through the stem tier. Rewritten to the new stem it passes, and
        // left alone it is residue — the check re-guesses nothing from the
        // target's shape.
        verify(&[check(
            "# Linker\n\n- [[new]]\n",
            vec![Emitted::WikiStem("new".to_string())],
        )])
        .expect("the rewritten stem resolves to the destination");
        let error = verify(&[check("# Linker\n\n- [[nested/old]]\n", Vec::new())])
            .expect_err("a path-shaped target bound by the stem tier is residue");
        assert!(
            matches!(error, DocError::InboundIncomplete { .. }),
            "got: {error:?}"
        );
    }

    /// A graph with the moved document, a third-file target beside it, and
    /// a target that only exists inside the destination directory.
    fn reanchor_graph() -> crate::graph::Graph {
        build_graph(&[
            (
                "docs/old.md".to_string(),
                "---\nid: TEST-old02\ntype: doc\ntitle: Old\n---\n\n# Old\n".to_string(),
            ),
            (
                "docs/target.md".to_string(),
                "---\nid: TEST-tgt01\ntype: doc\ntitle: Target\n---\n\n# Target\n".to_string(),
            ),
            (
                "docs/nested/x.md".to_string(),
                "---\nid: TEST-nst01\ntype: doc\ntitle: Nested\n---\n\n# Nested\n".to_string(),
            ),
        ])
    }

    /// The moved-body check: the body reads at `docs/old.md` and is written
    /// from `docs/nested/old.md`.
    fn moved_check(text: &str, emitted: Vec<Emitted>) -> PlannedCheck {
        // The production rewrite records each emission's span as it writes
        // it; the fixture starts from the final text, so it derives the same
        // spans by locating each emitted destination. That is exact when the
        // emitted texts are distinct and picks the first occurrence when two
        // links share text — matching which link the rewrite produced. The
        // fixture cannot reproduce a mis-shifted span (it starts after the
        // shifts); the integration rows carry that half.
        let rewritten_spans = emitted
            .iter()
            .filter(|emitted| matches!(emitted, Emitted::Markdown(_) | Emitted::Reanchored { .. }))
            .filter_map(|emitted| {
                let uri = emitted.destination()?;
                let link = crate::parse::extract_markdown_links(text)
                    .into_iter()
                    .find(|link| link.uri == uri)?;
                super::markdown_uri_span(text, link.start, link.end)
            })
            .collect();
        PlannedCheck {
            path: "docs/old.md".to_string(),
            resolution_source: "docs/old.md".to_string(),
            emit_source: "docs/nested/old.md".to_string(),
            context: ProtectionContext::new(
                crate::target::TargetKind::ImportedDoc,
                crate::target::RegisterMembership::Unregistered,
            ),
            text: text.to_string(),
            emitted,
            rewritten_spans,
        }
    }

    fn verify_moved(planned: &[PlannedCheck]) -> Result<(), DocError> {
        let before = reanchor_graph();
        let after = before.relocated("docs/old.md", "docs/nested/old.md");
        verify_planned_rewrites(
            &before,
            &after,
            "docs/old.md",
            "docs/nested/old.md",
            planned,
        )
    }

    #[test]
    fn a_reanchored_destination_is_proved_against_the_target_it_names() {
        // The moved body's forward destination is proved by the target it
        // resolves to — never by the moved document, which it does not
        // name.
        verify_moved(&[moved_check(
            "# Old\n\n- [Target](../target.md)\n",
            vec![Emitted::Reanchored {
                uri: "../target.md".to_string(),
                target: "docs/target.md".to_string(),
            }],
        )])
        .expect("a re-anchored destination names its own target");

        let error = verify_moved(&[moved_check(
            "# Old\n\n- [Target](../target.md)\n",
            vec![Emitted::Reanchored {
                uri: "../target.md".to_string(),
                target: "docs/elsewhere.md".to_string(),
            }],
        )])
        .expect_err("a re-anchored destination must resolve to the target it claims");
        assert!(
            matches!(
                &error,
                DocError::InboundIncomplete { path, .. } if path == "docs/old.md"
            ),
            "got: {error:?}"
        );
    }

    #[test]
    fn an_emitted_destination_is_excluded_from_the_retarget_audit() {
        // `../target.md` is dead when read from the old directory and live
        // from the new one — the audit's trigger shape. Emitted, it is
        // proved by identity and excluded; the same bytes without the
        // emitted proof abort the move.
        let text = "# Old\n\n- [Target](../target.md)\n";
        verify_moved(&[moved_check(
            text,
            vec![Emitted::Reanchored {
                uri: "../target.md".to_string(),
                target: "docs/target.md".to_string(),
            }],
        )])
        .expect("an emitted destination is proved by identity");

        let error = verify_moved(&[moved_check(text, Vec::new())])
            .expect_err("an un-emitted destination that resolves differently aborts the move");
        assert!(
            matches!(
                &error,
                DocError::ReanchorRetargets { path, uri, resolves_to }
                    if path == "docs/old.md"
                        && uri == "../target.md"
                        && resolves_to == "docs/target.md"
            ),
            "got: {error:?}"
        );
    }

    #[test]
    fn an_emitted_destination_does_not_mask_another_link_with_the_same_text() {
        // The rewrite emits `../target.md` for `[C]`; the author's
        // `[Ghost](../target.md)` was dead when read from the old
        // directory and would name `docs/target.md` from the new one. The
        // two links now read the same text, so only the recorded span
        // tells the rewrite's output from the author's dead destination.
        let text = "# Old\n\n- [C](../target.md)\n- [Ghost](../target.md)\n";
        let error = verify_moved(&[moved_check(
            text,
            vec![Emitted::Reanchored {
                uri: "../target.md".to_string(),
                target: "docs/target.md".to_string(),
            }],
        )])
        .expect_err("the author's dead destination must not be masked by the emitted text");
        assert!(
            matches!(
                &error,
                DocError::ReanchorRetargets { path, uri, resolves_to }
                    if path == "docs/old.md"
                        && uri == "../target.md"
                        && resolves_to == "docs/target.md"
            ),
            "got: {error:?}"
        );
    }

    #[test]
    fn two_emitted_destinations_are_both_excluded_from_the_retarget_audit() {
        // Two emissions in one body, each dead when read from the old
        // directory and live from the destination. Each is excluded by its
        // own recorded span; a missed span on either would refuse the move.
        let text = "# Old\n\n- [Target](../target.md)\n- [Nested](./x.md)\n";
        verify_moved(&[moved_check(
            text,
            vec![
                Emitted::Reanchored {
                    uri: "../target.md".to_string(),
                    target: "docs/target.md".to_string(),
                },
                Emitted::Reanchored {
                    uri: "./x.md".to_string(),
                    target: "docs/nested/x.md".to_string(),
                },
            ],
        )])
        .expect("both emitted destinations are proved by identity");
    }

    #[test]
    fn a_destination_the_move_would_make_live_aborts_the_audit() {
        // Dead from the old directory, live from the destination: the
        // author's text would silently come to name another file.
        let error = verify_moved(&[moved_check("# Old\n\n- [Nested](x.md)\n", Vec::new())])
            .expect_err("a dead destination the move would make live aborts it");
        assert!(
            matches!(
                &error,
                DocError::ReanchorRetargets { path, uri, resolves_to }
                    if path == "docs/old.md"
                        && uri == "x.md"
                        && resolves_to == "docs/nested/x.md"
            ),
            "got: {error:?}"
        );
    }

    #[test]
    fn a_dead_destination_that_stays_dead_is_left_alone() {
        verify_moved(&[moved_check(
            "# Old\n\n- [Missing](missing.md)\n",
            Vec::new(),
        )])
        .expect("dead before and dead after is not a retarget");
    }
}

#[cfg(test)]
mod control_fixtures {
    //! Conformant doc text written directly, so a concurrency control
    //! exercises the operation under test rather than the create path.

    use crate::vault::Vault;
    use std::error::Error;
    use std::fs;
    use std::path::PathBuf;

    pub(super) fn plain_doc_text(id: &str, title: &str, related: Option<&str>) -> String {
        let entry = related.map_or_else(String::new, |link| format!("- {link}\n"));
        format!(
            "---\nid: {id}\ntype: doc\ntitle: {title}\ncreated: 2026-01-01T00:00:00Z\n\
             updated: 2026-01-01T00:00:00Z\n---\n\n# {title}\n\n## Summary\n\nsummary\n\n\
             ## Context\n\ncontext\n\n## Details\n\ndetails\n\n## Related\n\n{entry}"
        )
    }

    pub(super) fn research_note_text(
        id: &str,
        title: &str,
        category: &str,
        summary: &str,
    ) -> String {
        format!(
            "---\nid: {id}\ntype: research-note\ntitle: {title}\ncategory: {category}\n\
             created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
             ## {title}\n\n### Summary\n\n{summary}\n\n### Research Questions\n\nquestions\n\n\
             ### Methodology\n\nmethod\n\n### Findings\n\nfindings\n\n\
             ### Recommendations\n\nrecommendations\n\n### Trade-offs\ntrade-offs\n\n\
             ### Open Questions\n\nopen\n\n### Sources\n\nsources\n\n## Related\n\n"
        )
    }

    /// A vault holding one plain doc under `docs/`, a doc that links it,
    /// and one live issue that links it. A move of the plain doc plans a
    /// path-keyed inbound rewrite (the doc) and an issue-keyed one (the
    /// issue), so a control can hold the issue key and observe whether the
    /// transaction takes it.
    pub(super) fn mixed_plan_vault(
        leaf: &str,
    ) -> Result<(Vault, PathBuf, crate::issue::Issue, PathBuf), Box<dyn Error>> {
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-mixed-control-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        fs::create_dir_all(vault.docs_dir())?;
        let plain = vault.docs_dir().join("plain-doc.md");
        fs::write(&plain, plain_doc_text("NASK-mix001", "Plain Doc", None))?;
        let linker = vault.docs_dir().join("linker.md");
        fs::write(
            &linker,
            plain_doc_text("NASK-mix002", "Linker", Some("[[plain-doc]]")),
        )?;
        let issue = crate::issue::create_issue(
            &vault,
            "Mixed plan linker",
            Some("links to [[plain-doc]]"),
        )?;
        Ok((vault, plain, issue, linker))
    }

    /// The live markdown path of `id` — the file an inbound issue rewrite
    /// lands in.
    pub(super) fn live_issue_path(vault: &Vault, id: &str) -> Result<PathBuf, Box<dyn Error>> {
        Ok(crate::issue::find_issue_path(vault, id)?)
    }

    /// A vault holding one plain doc under `docs/` and one research-note
    /// under `docs/research/cat-src/`.
    pub(super) fn controls_vault(leaf: &str) -> Result<(Vault, PathBuf, PathBuf), Box<dyn Error>> {
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-control-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        fs::create_dir_all(vault.docs_dir())?;
        let plain = vault.docs_dir().join("plain-doc.md");
        fs::write(&plain, plain_doc_text("NASK-dir001", "Plain Doc", None))?;
        // One inbound file per landing arm, so a control can assert the
        // plan's rewrites have not committed while the key is held.
        let linker = vault.docs_dir().join("linker.md");
        fs::write(
            &linker,
            plain_doc_text("NASK-dir003", "Linker", Some("[[plain-doc]]")),
        )?;
        let research_linker = vault.docs_dir().join("research-linker.md");
        fs::write(
            &research_linker,
            plain_doc_text(
                "NASK-dir004",
                "Research Linker",
                Some("[research-doc](research/cat-src/research-doc.md)"),
            ),
        )?;
        let research = vault.docs_dir().join("research/cat-src/research-doc.md");
        let research_parent = research.parent().ok_or("the research path has a parent")?;
        fs::create_dir_all(research_parent)?;
        fs::write(
            &research,
            research_note_text("NASK-dir002", "Research Doc", "cat-src", "body"),
        )?;
        Ok((vault, plain, research))
    }

    /// [`research_note_text`] with one `## Related` entry: the forward
    /// destination a travelling body re-anchors.
    pub(super) fn research_note_with_link(
        id: &str,
        title: &str,
        category: &str,
        link: &str,
    ) -> String {
        research_note_text(id, title, category, "body").replacen(
            "## Related\n\n",
            &format!("## Related\n\n- {link}\n"),
            1,
        )
    }

    /// The vault-relative, `/`-separated path of an absolute path.
    pub(super) fn relative_to_root(vault: &Vault, path: &std::path::Path) -> String {
        path.strip_prefix(&vault.root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    }

    /// A travelling note at `docs/research/cat-src/note.md` that links
    /// `docs/third.md` one way: a rename to `docs/note-two.md` re-anchors
    /// the destination, and the target is the plan's only forward member.
    pub(super) fn forward_path_vault(
        leaf: &str,
    ) -> Result<(Vault, PathBuf, PathBuf), Box<dyn Error>> {
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-forward-path-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        fs::create_dir_all(vault.docs_dir())?;
        let third = vault.docs_dir().join("third.md");
        fs::write(&third, plain_doc_text("NASK-fp0003", "Third", None))?;
        let note = vault.docs_dir().join("research/cat-src/note.md");
        let note_parent = note.parent().ok_or("the note path has a parent")?;
        fs::create_dir_all(note_parent)?;
        let link =
            crate::link_form::canonical_relative("docs/research/cat-src/note.md", "docs/third.md");
        fs::write(
            &note,
            plain_doc_text(
                "NASK-fp0001",
                "Forward Path",
                Some(&format!("[Third]({link})")),
            ),
        )?;
        Ok((vault, note, third))
    }

    /// A vault whose docs root is a symlink to a directory inside the
    /// vault — the alias configuration the docs route permits. The walk
    /// spells every document lexically (`docs/<stem>.md`); resolving the
    /// same path yields `<storage>/<stem>.md`. Returns the vault, the real
    /// storage directory, and the one document reached through both
    /// spellings.
    #[cfg(unix)]
    pub(super) fn symlinked_docs_root_vault(
        leaf: &str,
    ) -> Result<(Vault, PathBuf, PathBuf), Box<dyn Error>> {
        use std::os::unix::fs::symlink;

        let root = crate::test_support::scratch_path(format!(
            "nask-doc-symlink-root-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        let storage = vault.root.join("storage");
        if fs::symlink_metadata(vault.docs_dir()).is_ok() {
            fs::rename(vault.docs_dir(), &storage)?;
        } else {
            fs::create_dir_all(&storage)?;
        }
        symlink(&storage, vault.docs_dir())?;
        let document = storage.join("knowledge/alpha.md");
        fs::create_dir_all(document.parent().ok_or("the document path has a parent")?)?;
        fs::write(
            &document,
            plain_doc_text("NASK-sym001", "Alpha Document", None),
        )?;
        // One inbound file, so a move of `alpha` plans a walk-spelled path
        // member as well as its source and destination.
        fs::write(
            storage.join("linker.md"),
            plain_doc_text("NASK-sym002", "Linker", Some("[[alpha]]")),
        )?;
        Ok((vault, storage, document))
    }

    /// A travelling note `A` at `docs/research/cat-src/a.md` that links a
    /// live issue `I` by markdown destination, plus one docs-tree linker
    /// that names `A`. `I` links neither: the issue key is the plan's
    /// forward member alone.
    pub(super) fn forward_issue_vault(
        leaf: &str,
    ) -> Result<(Vault, PathBuf, PathBuf, crate::issue::Issue), Box<dyn Error>> {
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-forward-issue-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        fs::create_dir_all(vault.docs_dir())?;
        let issue = crate::issue::create_issue(&vault, "Forward Issue Target", Some("body"))?;
        let issue_rel =
            relative_to_root(&vault, &crate::issue::find_issue_path(&vault, &issue.id)?);
        let linker = vault.docs_dir().join("linker.md");
        fs::write(
            &linker,
            plain_doc_text("NASK-fi0002", "Linker", Some("[A](research/cat-src/a.md)")),
        )?;
        let note = vault.docs_dir().join("research/cat-src/a.md");
        let note_parent = note.parent().ok_or("the note path has a parent")?;
        fs::create_dir_all(note_parent)?;
        let link = crate::link_form::canonical_relative("docs/research/cat-src/a.md", &issue_rel);
        fs::write(
            &note,
            plain_doc_text(
                "NASK-fi0001",
                "Forward Issue",
                Some(&format!("[Issue]({link})")),
            ),
        )?;
        Ok((vault, note, linker, issue))
    }

    /// A travelling note at `docs/research/cat-src/note.md` that links an
    /// issues-root file carrying no frontmatter id: the target is
    /// representable and keyed by its path, never refused.
    pub(super) fn forward_id_less_issue_vault(
        leaf: &str,
    ) -> Result<(Vault, PathBuf, PathBuf), Box<dyn Error>> {
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-forward-id-less-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        fs::create_dir_all(vault.docs_dir())?;
        fs::create_dir_all(vault.issues_dir().join("open"))?;
        let loose = vault.issues_dir().join("open/loose-target.md");
        fs::write(&loose, "# Loose Target\n\nbody\n")?;
        let note = vault.docs_dir().join("research/cat-src/note.md");
        let note_parent = note.parent().ok_or("the note path has a parent")?;
        fs::create_dir_all(note_parent)?;
        let link = crate::link_form::canonical_relative(
            "docs/research/cat-src/note.md",
            "issues/open/loose-target.md",
        );
        fs::write(
            &note,
            plain_doc_text(
                "NASK-fl0001",
                "Forward Loose",
                Some(&format!("[Loose]({link})")),
            ),
        )?;
        Ok((vault, note, loose))
    }

    /// The acquisition-order pair: a research note `U` under
    /// `docs/research/zeta/` that is renamed to the docs root, and a
    /// research note `Q` under `docs/research/cat-src/` that is moved to
    /// the non-root category `cat-y`. `U` links `Q` one way, so the
    /// category move's source is the rename's forward path member and the
    /// rename's source is an inbound path member of the category move; one
    /// live issue links both, so both transactions carry the same
    /// `issue:<id>` key. The two movers take different directory keys
    /// (`docs` and `docs/research/cat-y`), so their file passes can
    /// interleave.
    ///
    /// The relative order of the four content paths is fixed and is what
    /// the row's schedule relies on: `cat-src/q.md` (the category source)
    /// < `cat-y/q.md` (its destination) < `zeta/u.md` (the rename source)
    /// < `u2.md` (the rename destination).
    ///
    /// The issue names both docs by path-form wikilink. A bare-stem
    /// wikilink would survive the category move (the stem does not change),
    /// so the category transaction would plan no issue rewrite and the
    /// issue key would not be in its set — the two movers must share a key
    /// that both actually acquire.
    pub(super) fn acquisition_order_pair_vault(
        leaf: &str,
    ) -> Result<(Vault, PathBuf, PathBuf, crate::issue::Issue), Box<dyn Error>> {
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-acquisition-order-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        fs::create_dir_all(vault.docs_dir())?;
        let renamed_rel = "docs/research/zeta/u.md";
        let category_rel = "docs/research/cat-src/q.md";
        let renamed = vault.root.join(renamed_rel);
        let category = vault.root.join(category_rel);
        for path in [&renamed, &category] {
            let parent = path.parent().ok_or("the fixture path has a parent")?;
            fs::create_dir_all(parent)?;
        }
        let to_category = crate::link_form::canonical_relative(renamed_rel, category_rel);
        fs::write(
            &renamed,
            plain_doc_text(
                "NASK-ao0002",
                "Renamed Mover",
                Some(&format!("[Q]({to_category})")),
            ),
        )?;
        fs::write(
            &category,
            research_note_text("NASK-ao0001", "Category Mover", "cat-src", "body"),
        )?;
        let issue = crate::issue::create_issue(
            &vault,
            "Acquisition order linker",
            Some("links to [[docs/research/zeta/u]] and [[docs/research/cat-src/q]]"),
        )?;
        Ok((vault, renamed, category, issue))
    }
}

#[cfg(test)]
mod forward_target_plan_tests {
    //! The plan carries the moved body's re-anchored destinations as the
    //! lock addresses the transaction holds: one member per distinct
    //! target, classified by the graph's own root rule, with the id the
    //! graph read at plan time. An empty set would leave every abort row
    //! green, so the set itself is asserted here.
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]

    use super::control_fixtures::plain_doc_text;
    use super::{DocError, ForwardTarget, move_plan_for_test};
    use crate::vault::Vault;
    use std::fmt::Write as _;
    use std::fs;
    use std::path::{Path, PathBuf};

    /// A research note whose `## Related` list carries `links`, one item
    /// each, with the type's shape-satisfying sections above it.
    fn note_with_links(id: &str, title: &str, category: &str, links: &[String]) -> String {
        let mut entries = String::new();
        for link in links {
            let _ = writeln!(entries, "- {link}");
        }
        format!(
            "---\nid: {id}\ntype: research-note\ntitle: {title}\ncategory: {category}\n\
             created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
             ## {title}\n\n### Summary\n\nsummary\n\n### Research Questions\n\nquestions\n\n\
             ### Methodology\n\nmethod\n\n### Findings\n\nfindings\n\n\
             ### Recommendations\n\nrecommendations\n\n### Trade-offs\ntrade-offs\n\n\
             ### Open Questions\n\nopen\n\n### Sources\n\nsources\n\n## Related\n\n{entries}"
        )
    }

    /// The vault-relative, `/`-separated path of an absolute path.
    fn rel_to(vault: &Vault, path: &Path) -> String {
        path.strip_prefix(&vault.root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    }

    /// A travelling note at `docs/research/cat-src/note.md`: its body names
    /// `docs/third.md` twice (two fragments, one target) and one live issue
    /// by markdown destination. A rename to `docs/note-two.md` re-anchors
    /// all three destinations.
    fn forward_target_vault(name: &str) -> (Vault, PathBuf, crate::issue::Issue) {
        let root = crate::test_support::scratch_path(format!(
            "nask-g2c-plan-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK").unwrap();
        fs::create_dir_all(vault.docs_dir()).unwrap();
        fs::create_dir_all(vault.issues_dir()).unwrap();
        let note_rel = "docs/research/cat-src/note.md";
        let third = vault.docs_dir().join("third.md");
        fs::write(&third, plain_doc_text("NASK-ft0003", "Third", None)).unwrap();
        let issue =
            crate::issue::create_issue(&vault, "Forward target issue", Some("body")).unwrap();
        let issue_rel = rel_to(
            &vault,
            &crate::issue::find_issue_path(&vault, &issue.id).unwrap(),
        );
        let to_third = crate::link_form::canonical_relative(note_rel, "docs/third.md");
        let to_issue = crate::link_form::canonical_relative(note_rel, &issue_rel);
        let note = vault.root.join(note_rel);
        fs::create_dir_all(note.parent().unwrap()).unwrap();
        fs::write(
            &note,
            note_with_links(
                "NASK-ft0001",
                "Forward Targets",
                "cat-src",
                &[
                    format!("[Third]({to_third})"),
                    format!("[Third again]({to_third}#details)"),
                    format!("[Issue]({to_issue})"),
                    "[Gone](../../gone.md)".to_string(),
                ],
            ),
        )
        .unwrap();
        (vault, note, issue)
    }

    #[test]
    fn a_move_plan_carries_the_expected_forward_targets() {
        let (vault, _note, issue) = forward_target_vault("carry");
        let old_rel = "docs/research/cat-src/note.md";
        let new_rel = "docs/note-two.md";
        let plan = move_plan_for_test(&vault, old_rel, new_rel).expect("the plan must build");
        let targets = &plan.forward_targets;
        assert_eq!(
            targets.len(),
            2,
            "one member per distinct target, deduplicated by target: {targets:?}"
        );
        let graph = crate::graph::build_vault_graph(&vault).expect("the graph must build");
        let third = targets
            .iter()
            .find(|target| matches!(target, ForwardTarget::Path { .. }))
            .expect("the docs-tree target is a Path member");
        match third {
            ForwardTarget::Path { uri, target, abs } => {
                assert_eq!(target, "docs/third.md");
                assert_eq!(
                    abs,
                    &vault.docs_dir().join("third.md"),
                    "the member carries the absolute lock path"
                );
                assert_eq!(
                    graph.resolve_md_uri(new_rel, uri),
                    Some("docs/third.md"),
                    "the retained destination resolves from the new directory: {uri}"
                );
            }
            ForwardTarget::Issue { .. } => {
                unreachable!("the classifier put a docs node in the issue class")
            }
        }
        let issue_rel = rel_to(
            &vault,
            &crate::issue::find_issue_path(&vault, &issue.id).expect("the issue file must resolve"),
        );
        let member = targets
            .iter()
            .find(|target| matches!(target, ForwardTarget::Issue { .. }))
            .expect("the issue target is an Issue member");
        match member {
            ForwardTarget::Issue {
                uri,
                id,
                target,
                abs,
            } => {
                assert_eq!(id, &issue.id, "the id is the graph's, read at plan time");
                assert_eq!(target, &issue_rel);
                assert!(abs.is_file(), "the member carries the absolute lock path");
                assert_eq!(
                    graph.resolve_md_uri(new_rel, uri),
                    Some(issue_rel.as_str()),
                    "the retained destination resolves from the new directory: {uri}"
                );
            }
            ForwardTarget::Path { .. } => {
                unreachable!("the classifier put an issues node in the path class")
            }
        }
        assert!(
            !targets
                .iter()
                .any(|target| matches!(target, ForwardTarget::Issue { target, .. } if target == "docs/third.md")),
            "no member sits in the wrong class: {targets:?}"
        );
        assert!(
            !targets
                .iter()
                .any(|target| target.target() == "docs/gone.md"),
            "a destination that resolves to nothing emits no member: {targets:?}"
        );
        let _ = fs::remove_dir_all(&vault.root);
    }

    /// The abort's rendered text is the user's contract: it names the moved
    /// document, the emitted destination and the target, and carries no
    /// band letter or tracker id.
    #[test]
    fn reanchor_target_changed_names_the_target_and_carries_no_band_or_issue_label() {
        let error = DocError::ReanchorTargetChanged {
            path: "docs/research/cat-src/note.md".to_string(),
            uri: "../third.md".to_string(),
            target: "docs/third.md".to_string(),
            reason: "it was moved or deleted",
        };
        let message = error.to_string();
        assert!(
            message.contains("docs/research/cat-src/note.md"),
            "{message}"
        );
        assert!(message.contains("../third.md"), "{message}");
        assert!(message.contains("docs/third.md"), "{message}");
        assert!(message.contains("it was moved or deleted"), "{message}");
        assert!(message.contains("nothing was written"), "{message}");
        assert!(!message.contains("A1b"), "no band letter: {message}");
        assert!(!message.contains("NASK-"), "no tracker id: {message}");
    }
}

#[cfg(test)]
mod move_key_mutual_exclusion_tests {
    //! Every key a landing transaction holds, and the entry point that key
    //! must exclude: the destination directory key (create and rename on
    //! `docs/`, both category arms on `research/<category>`), the source and
    //! destination file keys (rename and the checked category arm), and the
    //! issue key of a planned issue-keyed inbound target (rename). The
    //! destination directory key is the whole of create-vs-move
    //! exclusion — `create_doc` takes no file key and writes after a plain
    //! existence check — while the file keys are what keep two concurrent
    //! moves from sharing a path, and the issue key is what keeps a
    //! concurrent issue mutation out of the batch's preflight-to-write
    //! window.
    //!
    //! A key-hold control is deterministic in both directions: the test
    //! holds exactly one key and acquires nothing under it, so an entry
    //! point either blocks (it takes the key) or completes (it does not).
    //! A stripped member is therefore observed as a completion while the
    //! hold is live, never inferred from a timing guess.

    use super::control_fixtures::{
        acquisition_order_pair_vault, controls_vault, forward_id_less_issue_vault,
        forward_issue_vault, forward_path_vault, live_issue_path, mixed_plan_vault,
        symlinked_docs_root_vault,
    };
    use super::{
        DocError, ForwardTarget, InboundRewrite, apply_inbound_rewrites_for_test, create_doc,
        doc_rename_checked, move_plan_for_test, plan_inbound_rewrites_for_test, read_doc,
        set_doc_category, set_doc_category_checked, set_doc_category_checked_inner,
    };
    use crate::vault::Vault;
    use std::error::Error;
    use std::fs;
    use std::path::Path;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    /// Run `operation` while `key`'s flock is held: it must not report
    /// until the hold is released — a completion under the hold means the
    /// entry point does not acquire that key — and must then complete.
    /// A planned inbound file named by `phase_file` must be byte-identical
    /// while the key is held: the pass precedes every rewrite.
    fn assert_key_excludes(
        vault: &Vault,
        key: &Path,
        phase_file: Option<&Path>,
        operation: impl FnOnce(&Vault) -> Result<(), String> + Send + 'static,
    ) -> Result<(), Box<dyn Error>> {
        let hold = crate::edit_batch::lock_target_path(vault, key)?;
        assert_hold_excludes(hold, vault, phase_file, operation)
    }

    /// [`assert_key_excludes`] for a key the caller acquired through the
    /// issue seam: the same control, over `issue:<id>` instead of a path.
    fn assert_hold_excludes(
        hold: std::fs::File,
        vault: &Vault,
        phase_file: Option<&Path>,
        operation: impl FnOnce(&Vault) -> Result<(), String> + Send + 'static,
    ) -> Result<(), Box<dyn Error>> {
        let before = phase_file.map(fs::read).transpose()?;
        let root = vault.root.clone();
        let (sender, receiver) = mpsc::channel();
        let handle = thread::spawn(move || {
            let result = Vault::discover(&root)
                .map_err(|error| error.to_string())
                .and_then(|vault| operation(&vault));
            let _ = sender.send(result);
        });
        match receiver.recv_timeout(Duration::from_secs(1)) {
            Ok(result) => {
                return Err(format!(
                    "an entry point completed while the key under test was held: {result:?}"
                )
                .into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let (Some(path), Some(before)) = (phase_file, &before) {
                    assert_eq!(
                        &fs::read(path)?,
                        before,
                        "a planned inbound file must be unchanged while the key is held"
                    );
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("the entry point panicked before reporting".into());
            }
        }
        drop(hold);
        match receiver.recv_timeout(Duration::from_secs(30)) {
            Ok(Ok(())) => {}
            Ok(Err(message)) => return Err(format!("the entry point failed: {message}").into()),
            Err(error) => return Err(format!("the entry point did not report: {error}").into()),
        }
        handle
            .join()
            .map_err(|_| "the entry point thread panicked")?;
        Ok(())
    }

    #[test]
    fn create_doc_waits_for_the_target_directory_key() -> Result<(), Box<dyn Error>> {
        let (vault, _plain, _research) = controls_vault("create")?;
        assert_key_excludes(&vault, &vault.docs_dir().join("knowledge"), None, |vault| {
            create_doc(vault, "doc", "Fresh Title", None)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        assert!(
            vault.docs_dir().join("knowledge/fresh-title.md").is_file(),
            "the create lands after the hold is released"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn doc_rename_checked_waits_for_the_destination_directory_key() -> Result<(), Box<dyn Error>> {
        // The rename lands under the type's directory, so that directory's
        // key — not the docs root's — is the namespace the landing is
        // excluded on.
        let (vault, plain, _research) = controls_vault("rename-dir")?;
        let token = read_doc(&vault, &plain.display().to_string())?.version();
        let linker = vault.docs_dir().join("linker.md");
        let source = plain.clone();
        assert_key_excludes(
            &vault,
            &vault.docs_dir().join("knowledge"),
            Some(&linker),
            move |vault| {
                doc_rename_checked(
                    vault,
                    &source.display().to_string(),
                    "plain-doc-two",
                    &token,
                )
                .map(|_| ())
                .map_err(|error| error.to_string())
            },
        )?;
        assert!(!plain.exists(), "the rename leaves no copy at its source");
        assert!(
            vault
                .docs_dir()
                .join("knowledge/plain-doc-two.md")
                .is_file(),
            "the rename lands at its destination"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn doc_rename_checked_does_not_wait_for_the_docs_root_key() -> Result<(), Box<dyn Error>> {
        // The negative control: a destination below the docs root is not
        // excluded by the docs root's key. Without this row, keeping the
        // root key beside the destination key would pass every other lock
        // row while serialising writers that never share a namespace.
        let (vault, plain, _research) = controls_vault("rename-root")?;
        let token = read_doc(&vault, &plain.display().to_string())?.version();
        let hold = crate::edit_batch::lock_target_path(&vault, &vault.docs_dir())?;
        let root = vault.root.clone();
        let source = plain;
        let (sender, receiver) = mpsc::channel();
        let handle = thread::spawn(move || {
            let result = Vault::discover(&root)
                .map_err(|error| error.to_string())
                .and_then(|vault| {
                    doc_rename_checked(
                        &vault,
                        &source.display().to_string(),
                        "plain-doc-two",
                        &token,
                    )
                    .map(|_| ())
                    .map_err(|error| error.to_string())
                });
            let _ = sender.send(result);
        });
        match receiver.recv_timeout(Duration::from_secs(30)) {
            Ok(Ok(())) => {}
            Ok(Err(message)) => return Err(format!("the rename failed: {message}").into()),
            Err(error) => {
                return Err(format!(
                    "the rename waited on a docs-root key it must not take: {error}"
                )
                .into());
            }
        }
        handle.join().map_err(|_| "the rename thread panicked")?;
        assert!(
            vault
                .docs_dir()
                .join("knowledge/plain-doc-two.md")
                .is_file(),
            "the rename lands while the docs root's key is held"
        );
        drop(hold);
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn doc_rename_checked_waits_for_the_source_file_key() -> Result<(), Box<dyn Error>> {
        let (vault, plain, _research) = controls_vault("rename-file-source")?;
        let token = read_doc(&vault, &plain.display().to_string())?.version();
        let linker = vault.docs_dir().join("linker.md");
        let source = plain.clone();
        assert_key_excludes(&vault, &plain, Some(&linker), move |vault| {
            doc_rename_checked(
                vault,
                &source.display().to_string(),
                "plain-doc-two",
                &token,
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })?;
        assert!(!plain.exists(), "the rename leaves no copy at its source");
        assert!(
            vault
                .docs_dir()
                .join("knowledge/plain-doc-two.md")
                .is_file(),
            "the rename lands at its destination"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn doc_rename_checked_waits_for_the_destination_file_key() -> Result<(), Box<dyn Error>> {
        let (vault, plain, _research) = controls_vault("rename-file-destination")?;
        let token = read_doc(&vault, &plain.display().to_string())?.version();
        let linker = vault.docs_dir().join("linker.md");
        let destination = vault.docs_dir().join("knowledge/plain-doc-two.md");
        let source = plain.clone();
        assert_key_excludes(&vault, &destination, Some(&linker), move |vault| {
            doc_rename_checked(
                vault,
                &source.display().to_string(),
                "plain-doc-two",
                &token,
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })?;
        assert!(!plain.exists(), "the rename leaves no copy at its source");
        assert!(destination.is_file(), "the rename lands at its destination");
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn tokenless_category_move_waits_for_the_destination_directory_key()
    -> Result<(), Box<dyn Error>> {
        let (vault, _plain, research) = controls_vault("category-tokenless-dir")?;
        let linker = vault.docs_dir().join("research-linker.md");
        let destination = vault.docs_dir().join("research/cat-tgt/research-doc.md");
        let source = research.clone();
        assert_key_excludes(
            &vault,
            &vault.docs_dir().join("research/cat-tgt"),
            Some(&linker),
            move |vault| {
                set_doc_category(vault, &source.display().to_string(), "cat-tgt")
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            },
        )?;
        assert!(!research.exists(), "the move leaves no copy at its source");
        assert!(destination.is_file(), "the move lands at its destination");
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn checked_category_move_waits_for_the_destination_directory_key() -> Result<(), Box<dyn Error>>
    {
        let (vault, _plain, research) = controls_vault("category-checked-dir")?;
        let token = read_doc(&vault, &research.display().to_string())?.version();
        let linker = vault.docs_dir().join("research-linker.md");
        let destination = vault.docs_dir().join("research/cat-tgt/research-doc.md");
        let source = research.clone();
        assert_key_excludes(
            &vault,
            &vault.docs_dir().join("research/cat-tgt"),
            Some(&linker),
            move |vault| {
                set_doc_category_checked_inner(
                    vault,
                    &source.display().to_string(),
                    &token,
                    "cat-tgt",
                    None,
                    &|_, _| {},
                )
                .map(|_| ())
                .map_err(|error| error.to_string())
            },
        )?;
        assert!(!research.exists(), "the move leaves no copy at its source");
        assert!(destination.is_file(), "the move lands at its destination");
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn checked_category_move_waits_for_the_source_file_key() -> Result<(), Box<dyn Error>> {
        let (vault, _plain, research) = controls_vault("category-file-source")?;
        let token = read_doc(&vault, &research.display().to_string())?.version();
        let linker = vault.docs_dir().join("research-linker.md");
        let destination = vault.docs_dir().join("research/cat-tgt/research-doc.md");
        let source = research.clone();
        assert_key_excludes(&vault, &research, Some(&linker), move |vault| {
            set_doc_category_checked(vault, &source.display().to_string(), &token, "cat-tgt")
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        assert!(!research.exists(), "the move leaves no copy at its source");
        assert!(destination.is_file(), "the move lands at its destination");
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn checked_category_move_waits_for_the_destination_file_key() -> Result<(), Box<dyn Error>> {
        let (vault, _plain, research) = controls_vault("category-file-destination")?;
        let token = read_doc(&vault, &research.display().to_string())?.version();
        let linker = vault.docs_dir().join("research-linker.md");
        let destination = vault.docs_dir().join("research/cat-tgt/research-doc.md");
        let source = research.clone();
        assert_key_excludes(&vault, &destination, Some(&linker), move |vault| {
            set_doc_category_checked(vault, &source.display().to_string(), &token, "cat-tgt")
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        assert!(!research.exists(), "the move leaves no copy at its source");
        assert!(destination.is_file(), "the move lands at its destination");
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn doc_rename_checked_waits_for_a_planned_issue_key() -> Result<(), Box<dyn Error>> {
        // The transaction holds its planned issue keys, so a concurrent
        // issue writer cannot land between the batch preflight and the
        // issue's write — the window a path-keyed target written earlier
        // would otherwise be committed across. The control holds the issue
        // key and observes the path-keyed inbound file: an untouched file
        // while the hold is live means the transaction took the key before
        // any rewrite committed.
        let (vault, plain, issue, linker) = mixed_plan_vault("rename-issue")?;
        let token = read_doc(&vault, &plain.display().to_string())?.version();
        let issue_path = live_issue_path(&vault, &issue.id)?;
        let hold = crate::edit_batch::lock_issue(&vault, &issue.id)?;
        let source = plain.clone();
        assert_hold_excludes(hold, &vault, Some(&linker), move |vault| {
            doc_rename_checked(
                vault,
                &source.display().to_string(),
                "plain-doc-two",
                &token,
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })?;
        assert!(!plain.exists(), "the rename leaves no copy at its source");
        assert!(
            vault
                .docs_dir()
                .join("knowledge/plain-doc-two.md")
                .is_file(),
            "the rename lands at its destination"
        );
        let linker_after = fs::read_to_string(&linker)?;
        assert!(
            linker_after.contains("plain-doc-two"),
            "the path-keyed inbound file is rewritten after the hold is released: {linker_after}"
        );
        let issue_after = fs::read_to_string(&issue_path)?;
        assert!(
            issue_after.contains("plain-doc-two"),
            "the issue-keyed inbound file is rewritten after the hold is released: {issue_after}"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn inbound_batch_aborts_before_any_path_write_when_the_issue_target_moved()
    -> Result<(), Box<dyn Error>> {
        // A mutation that lands before the batch's preflight aborts the
        // batch with NO path-keyed inbound file written. With the issue
        // keys held by the transaction, the same abort is the only outcome
        // of a concurrent issue mutation: it lands before the pass and
        // aborts here, or it is blocked until the transaction completes —
        // there is no window in which it lands after path-keyed rewrites
        // have committed.
        let (vault, _plain, issue, linker) = mixed_plan_vault("issue-abort")?;
        let plan =
            plan_inbound_rewrites_for_test(&vault, "docs/plain-doc.md", "docs/plain-doc-two.md")?;
        assert!(
            plan.iter()
                .any(|(address, _, _, _)| matches!(address, InboundRewrite::Issue(_))),
            "the plan carries the issue target: {plan:?}"
        );
        assert!(
            plan.iter()
                .any(|(address, _, _, _)| matches!(address, InboundRewrite::Doc(_))),
            "the plan carries a path-keyed target: {plan:?}"
        );
        let linker_before = fs::read(&linker)?;

        let issue_path = live_issue_path(&vault, &issue.id)?;
        let issue_text = fs::read_to_string(&issue_path)?;
        fs::write(
            &issue_path,
            issue_text.replace("links to", "concurrently edited links to"),
        )?;

        let err = match apply_inbound_rewrites_for_test(&vault, &plan) {
            Ok(()) => return Err("a stale issue token must abort the batch".into()),
            Err(error) => error,
        };
        assert!(
            matches!(err, DocError::Precondition(_)),
            "expected the precondition class, got: {err:?}"
        );
        assert_eq!(
            fs::read(&linker)?,
            linker_before,
            "no path-keyed inbound file may be written when the batch aborts"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn c1b_a_forward_path_key_excludes_a_second_move() -> Result<(), Box<dyn Error>> {
        // The moving body re-anchors a destination naming a docs-tree file
        // that is NOT an inbound file of the move, so the target's file key
        // is the plan's forward member alone. Holding that key must keep
        // the rename out; releasing it must let the rename land with the
        // destination re-anchored.
        let (vault, note, target) = forward_path_vault("forward-path-key")?;
        let token = read_doc(&vault, &note.display().to_string())?.version();
        let source = note.clone();
        assert_key_excludes(&vault, &target, Some(&note), move |vault| {
            doc_rename_checked(vault, &source.display().to_string(), "note-two", &token)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        assert!(!note.exists(), "the rename leaves no copy at its source");
        let landed = vault.docs_dir().join("knowledge/note-two.md");
        assert!(landed.is_file(), "the rename lands at its destination");
        let text = fs::read_to_string(&landed)?;
        assert!(
            text.contains("(../third.md)"),
            "the forwarded destination is re-anchored from the new directory: {text}"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn c1c_a_forward_issue_key_excludes_a_consistent_writer() -> Result<(), Box<dyn Error>> {
        // One-way geometry: `A` links the issue `I`; `I` links nothing.
        // The issue key is therefore the plan's forward member alone, and
        // holding it must keep the rename out. A mutual link would make `I`
        // an inbound target and the row would pass with the forward member
        // stripped.
        let (vault, note, linker, issue) = forward_issue_vault("forward-issue-key")?;
        let token = read_doc(&vault, &note.display().to_string())?.version();
        let hold = crate::edit_batch::lock_issue(&vault, &issue.id)?;
        let source = note.clone();
        assert_hold_excludes(hold, &vault, Some(&linker), move |vault| {
            doc_rename_checked(vault, &source.display().to_string(), "a-two", &token)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        assert!(!note.exists(), "the rename leaves no copy at its source");
        let landed = vault.docs_dir().join("knowledge/a-two.md");
        assert!(landed.is_file(), "the rename lands at its destination");
        let text = fs::read_to_string(&landed)?;
        assert!(
            text.contains("../issues/"),
            "the forwarded issue destination is re-anchored from the docs root: {text}"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn c13_an_id_less_issue_target_is_locked_by_path() -> Result<(), Box<dyn Error>> {
        // An issues-root node carrying no frontmatter id has no id to key
        // on, so the plan classifies it by its path and holds that key. A
        // design that unwrapped the id would hold `issue:` and this hold
        // would exclude nothing.
        let (vault, note, loose) = forward_id_less_issue_vault("id-less-issue")?;
        let token = read_doc(&vault, &note.display().to_string())?.version();
        let source = note.clone();
        assert_key_excludes(&vault, &loose, Some(&note), move |vault| {
            doc_rename_checked(vault, &source.display().to_string(), "note-two", &token)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        assert!(!note.exists(), "the rename leaves no copy at its source");
        assert!(
            vault.docs_dir().join("knowledge/note-two.md").is_file(),
            "the rename lands at its destination"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_same_stem_rename_under_a_symlinked_docs_root_is_a_no_op() -> Result<(), Box<dyn Error>> {
        // The write path is resolved while the destination is derived from
        // the walked docs root, so the two spellings differ for a document
        // nobody moved. A string equality between them is false, and the
        // next existence check then refuses the document's own path. A
        // no-op is a no-op: the operation reports the path and the version
        // it read and writes nothing.
        let (vault, storage, _document) = symlinked_docs_root_vault("no-op")?;
        let walked = vault.docs_dir().join("knowledge/alpha.md");
        let linker = storage.join("linker.md");
        let before_text = fs::read(&walked)?;
        let before_linker = fs::read(&linker)?;
        let current = read_doc(&vault, &walked.display().to_string())?;
        let outcome = super::doc_rename_checked_inner(
            &vault,
            "alpha",
            "alpha",
            &current.version(),
            &|| {},
            &|_| {},
        )?;
        assert_eq!(
            outcome.path, walked,
            "the no-op reports the document's own address"
        );
        assert_eq!(
            outcome.version,
            current.version(),
            "the no-op reports the version unchanged"
        );
        assert!(
            outcome.rewritten.is_empty(),
            "a no-op rewrites nothing: {:?}",
            outcome.rewritten
        );
        assert!(walked.is_file(), "the document is still at its path");
        assert_eq!(
            fs::read(&walked)?,
            before_text,
            "the document is byte-identical"
        );
        assert_eq!(
            fs::read(&linker)?,
            before_linker,
            "the linker is byte-identical"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_docs_root_excludes_a_rename_under_either_key_spelling()
    -> Result<(), Box<dyn Error>> {
        // One file, one lock file. The hold names the document by the
        // resolved path in one arm and by the walked path in the other; the
        // rename names it by the stem. All three must reach the same key, so
        // an entry point that takes its key from either spelling is excluded
        // by a hold on the other.
        for (leaf, hold_resolved) in [("lock-resolved", true), ("lock-walked", false)] {
            let (vault, storage, _document) = symlinked_docs_root_vault(leaf)?;
            let walked = vault.docs_dir().join("knowledge/alpha.md");
            let resolved = storage.join("knowledge/alpha.md");
            assert_ne!(walked, resolved, "the fixture carries two spellings");
            let token = read_doc(&vault, &walked.display().to_string())?.version();
            let key = if hold_resolved {
                resolved
            } else {
                walked.clone()
            };
            let source = walked.clone();
            assert_key_excludes(&vault, &key, None, move |vault| {
                doc_rename_checked(vault, &source.display().to_string(), "alpha-two", &token)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            })?;
            assert!(
                vault.docs_dir().join("knowledge/alpha-two.md").is_file(),
                "the rename lands once the one key is free ({leaf})"
            );
            assert!(
                !walked.exists(),
                "the rename leaves no copy at its source ({leaf})"
            );
            let _ = fs::remove_dir_all(&vault.root);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_docs_root_lands_one_move_when_two_movers_name_one_file()
    -> Result<(), Box<dyn Error>> {
        // Two movers, one file, one landing path, two spellings: one mover
        // names the source through the walked docs root, the other through
        // the resolved directory. A destination key taken from the walk
        // spelling alone lets a mover land inside the other's
        // check-to-rename window, where the filesystem rename replaces a
        // file nobody agreed to replace. Exactly one move may land and
        // exactly one file may survive.
        let (vault, storage, _document) = symlinked_docs_root_vault("replace")?;
        let walked = vault.docs_dir().join("knowledge/alpha.md");
        let resolved = storage.join("knowledge/alpha.md");
        let landing = storage.join("knowledge/alpha-two.md");
        assert_ne!(walked, resolved, "the fixture carries two spellings");
        assert_eq!(
            super::resolve_existing_prefix(&vault.docs_dir().join("knowledge/alpha-two.md")),
            Some(landing.clone()),
            "the movers and the hold name one landing path"
        );
        let token = read_doc(&vault, &walked.display().to_string())?.version();

        let hold = crate::edit_batch::lock_target_path(&vault, &landing)?;
        let (sender, receiver) = mpsc::channel::<(&'static str, Result<(), String>)>();
        let spawn_mover =
            |label: &'static str,
             source: std::path::PathBuf,
             sender: mpsc::Sender<(&'static str, Result<(), String>)>| {
                let root = vault.root.clone();
                let token = token.clone();
                thread::spawn(move || {
                    let result = Vault::discover(&root)
                        .map_err(|error| error.to_string())
                        .and_then(|vault| {
                            doc_rename_checked(
                                &vault,
                                &source.display().to_string(),
                                "alpha-two",
                                &token,
                            )
                            .map(|_| ())
                            .map_err(|error| error.to_string())
                        });
                    let _ = sender.send((label, result));
                })
            };
        let first = spawn_mover("walked", walked.clone(), sender.clone());
        let second = spawn_mover("resolved", resolved, sender.clone());
        for _ in 0..2 {
            match receiver.recv_timeout(Duration::from_secs(1)) {
                Ok((mover, result)) => {
                    return Err(format!(
                        "the {mover} mover landed while the one landing key was held: {result:?}"
                    )
                    .into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("a mover thread panicked before reporting".into());
                }
            }
        }
        drop(hold);
        drop(sender);

        let mut outcomes = Vec::new();
        for _ in 0..2 {
            match receiver.recv_timeout(Duration::from_secs(30)) {
                Ok((mover, result)) => outcomes.push((mover, result)),
                Err(error) => return Err(format!("a mover did not report: {error}").into()),
            }
        }
        first.join().map_err(|_| "a mover thread panicked")?;
        second.join().map_err(|_| "a mover thread panicked")?;

        let landed: Vec<&str> = outcomes
            .iter()
            .filter_map(|(mover, result)| result.is_ok().then_some(*mover))
            .collect();
        assert_eq!(landed.len(), 1, "exactly one mover may land: {outcomes:?}");
        let surviving: Vec<std::ffi::OsString> = fs::read_dir(storage.join("knowledge"))?
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .filter(|name| name == "alpha-two.md")
            .collect();
        assert_eq!(
            surviving.len(),
            1,
            "exactly one file survives at the landing path"
        );
        assert!(!walked.exists(), "the source left no copy behind");
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_docs_root_renders_one_file_as_one_key_set() -> Result<(), Box<dyn Error>> {
        // The walk spells a document lexically (`docs/<stem>.md`) and the
        // resolver hands out the resolved path for the same file. Every
        // path-keyed lock renders through one helper, so the two spellings
        // must produce the same key set: exclusion is canonical while the
        // graph and the report keep the walked spelling.
        let (vault, storage, document) = symlinked_docs_root_vault("keys")?;
        let lexical = vault.docs_dir().join("knowledge/alpha.md");
        let canonical = storage.join("knowledge/alpha.md");
        assert_eq!(document, canonical, "the fixture's one real entry");
        assert_ne!(lexical, canonical, "the fixture carries two spellings");
        assert_eq!(
            crate::vault::comparison_form(&lexical),
            canonical,
            "both spellings name one file"
        );
        let plan = move_plan_for_test(
            &vault,
            "docs/knowledge/alpha.md",
            "docs/knowledge/alpha-two.md",
        )?;
        let from_lexical = crate::edit_batch::move_transaction_keys(
            &lexical,
            &vault.docs_dir().join("knowledge/alpha-two.md"),
            &plan.rewrites,
            &plan.forward_targets,
        );
        let from_canonical = crate::edit_batch::move_transaction_keys(
            &canonical,
            &storage.join("knowledge/alpha-two.md"),
            &plan.rewrites,
            &plan.forward_targets,
        );
        assert_eq!(
            from_lexical, from_canonical,
            "one file renders one key set whichever spelling it is named by"
        );
        assert!(
            from_lexical.contains(&format!("path:{}", canonical.display())),
            "the source renders as its canonical spelling: {from_lexical:?}"
        );
        assert!(
            from_lexical.contains(&format!(
                "path:{}",
                storage.join("knowledge/alpha-two.md").display()
            )),
            "a destination that does not exist yet resolves through its parent: {from_lexical:?}"
        );
        assert!(
            from_lexical.contains(&format!("path:{}", storage.join("linker.md").display())),
            "a walk-spelled inbound member renders canonically: {from_lexical:?}"
        );
        assert!(
            !from_lexical.contains(&format!(
                "path:{}",
                vault.docs_dir().join("linker.md").display()
            )),
            "no walk-spelled path key remains in the pass: {from_lexical:?}"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_move_addresses_the_document_the_way_the_graph_does() -> Result<(), Box<dyn Error>> {
        // A document has three addresses and they are never the same value:
        // the write path is resolved, the lock key is canonical, and the
        // graph names the document by the spelling the content walk reports.
        // Deriving the move's addresses from the write path yields the
        // resolved prefix — an address no node carries — so the search for
        // the files that link the document finds nothing and the rename
        // leaves every linker stale.
        let (vault, storage, _document) = symlinked_docs_root_vault("address")?;
        let walked = vault.docs_dir().join("knowledge/alpha.md");
        let linker = storage.join("linker.md");
        let pre_text = fs::read_to_string(&walked)?;
        let current = read_doc(&vault, &walked.display().to_string())?;
        let outcome = super::doc_rename_checked_inner(
            &vault,
            &walked.display().to_string(),
            "alpha-two",
            &current.version(),
            &|| {},
            &|_| {},
        )?;
        assert_eq!(
            outcome.rewritten,
            vec!["docs/linker.md".to_string()],
            "the inbound file is planned under its graph address"
        );
        let linker_after = fs::read_to_string(&linker)?;
        assert!(
            linker_after.contains("alpha-two"),
            "the linker is repointed at the destination: {linker_after}"
        );
        let report = crate::graph::rename_report(
            &vault,
            &walked,
            &outcome.path,
            crate::graph::RenameCoverage::rewritten_only(&outcome.rewritten),
            &pre_text,
        );
        assert!(
            report.all_resolved,
            "every inbound reference resolves after the move: {report:?}"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_move_on_a_real_docs_root_addresses_the_document_the_way_the_graph_does()
    -> Result<(), Box<dyn Error>> {
        // The same move on a docs root that needs no resolution: the walked
        // spelling is already the graph's address, so nothing about the move
        // changes.
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-real-root-address-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        fs::create_dir_all(vault.docs_dir())?;
        let document = vault.docs_dir().join("alpha.md");
        fs::write(
            &document,
            super::control_fixtures::plain_doc_text("NASK-adr001", "Alpha Document", None),
        )?;
        let linker = vault.docs_dir().join("linker.md");
        fs::write(
            &linker,
            super::control_fixtures::plain_doc_text("NASK-adr002", "Linker", Some("[[alpha]]")),
        )?;
        let current = read_doc(&vault, "alpha")?;
        let outcome = super::doc_rename_checked_inner(
            &vault,
            "alpha",
            "alpha-two",
            &current.version(),
            &|| {},
            &|_| {},
        )?;
        assert_eq!(
            outcome.rewritten,
            vec!["docs/linker.md".to_string()],
            "the inbound file is planned under its graph address"
        );
        assert!(
            fs::read_to_string(&linker)?.contains("alpha-two"),
            "the linker is repointed at the destination"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_move_refuses_a_document_the_content_walk_does_not_index() -> Result<(), Box<dyn Error>> {
        // A document under a hidden component is reachable by its exact
        // path but is not content, so the graph holds no node at its
        // address and no linker can be found. Renaming it would succeed and
        // leave every link behind, so it refuses before anything is written
        // and names the path.
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-unindexed-move-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        let hidden = vault.docs_dir().join(".hidden");
        fs::create_dir_all(&hidden)?;
        let document = hidden.join("note.md");
        let body = super::control_fixtures::plain_doc_text("NASK-hid001", "Hidden", None);
        fs::write(&document, &body)?;
        let current = read_doc(&vault, &document.display().to_string())?;
        let Err(error) = super::doc_rename_checked_inner(
            &vault,
            &document.display().to_string(),
            "note-two",
            &current.version(),
            &|| {},
            &|_| {},
        ) else {
            return Err("a document the walk does not index must not be renamed".into());
        };
        assert!(
            matches!(error, DocError::MoveSourceNotIndexed { ref path } if path == "docs/.hidden/note.md"),
            "the refusal names the address: {error:?}"
        );
        assert_eq!(
            fs::read_to_string(&document)?,
            body,
            "the refused move writes nothing"
        );
        assert!(
            !vault.docs_dir().join("note-two.md").exists(),
            "no destination is created"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_move_refusal_states_what_the_vault_lists_and_renders_on_one_line()
    -> Result<(), Box<dyn Error>> {
        // The refusal is reachable only for a path the resolver accepts as a
        // document and the content walk does not report — a hidden or
        // storage-root component. The message must state that condition, not
        // tell the user the file is outside the documents tree it is sitting
        // in, and it must render as one line rather than carrying a broken
        // string continuation.
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-unlisted-move-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        let hidden = vault.docs_dir().join(".hidden");
        fs::create_dir_all(&hidden)?;
        let document = hidden.join("note.md");
        fs::write(
            &document,
            super::control_fixtures::plain_doc_text("NASK-hid002", "Hidden", None),
        )?;
        let current = read_doc(&vault, &document.display().to_string())?;
        let Err(error) = super::doc_rename_checked_inner(
            &vault,
            &document.display().to_string(),
            "note-two",
            &current.version(),
            &|| {},
            &|_| {},
        ) else {
            return Err("a document the walk does not list must not be renamed".into());
        };
        assert!(
            matches!(error, DocError::MoveSourceNotIndexed { .. }),
            "the refusal is the unlisted-source class: {error:?}"
        );
        let text = error.to_string();
        assert!(
            text.contains("the documents the vault lists"),
            "the refusal names the real condition: {text}"
        );
        assert!(
            !text.contains("  "),
            "the message renders as one line: {text}"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    /// Wait until `key` is held through another open file description, or
    /// fail after a bounded wait. [`crate::edit_batch::key_is_held`] never
    /// acquires while the key is held and releases immediately when it is
    /// free, so the wait observes the holder without perturbing it.
    fn wait_until_held(vault: &Vault, key: &str, mover: &str) -> Result<(), Box<dyn Error>> {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if crate::edit_batch::key_is_held(vault, key)? {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(2));
        }
        Err(format!("{mover} did not park on {key} within 10 s").into())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one linear schedule: fixture guards, two movers, and the bounded join"
    )]
    fn c1d_a_separate_forward_key_pass_deadlocks() -> Result<(), Box<dyn Error>> {
        // The acquisition-order row: a rename and a category move whose
        // transactions share two file keys and one issue key, taken in
        // ascending order by one merged list. A rename-versus-rename pair
        // cannot carry this row — both renames hold the same
        // docs-directory key for the whole transaction, so the second
        // blocks before either reaches a file pass and no order defect is
        // observable. The pair must stay mixed: `U` is renamed from
        // `docs/research/zeta/u.md` to `docs/u2.md` (directory key
        // `docs`), `Q` is category-moved from
        // `docs/research/cat-src/q.md` to `docs/research/cat-y/q.md`
        // (directory key `docs/research/cat-y`). `U` links `Q` one way,
        // so `Q`'s source is the rename's forward path member and `U`'s
        // source is an inbound path member of the category move; issue
        // `I` links both, so both carry `issue:<I>`.
        //
        // Path order, by graph address: q (category source) < q2 (category
        // destination) < u (rename source), and U's destination `u2` sorts
        // FIRST — it is `docs/knowledge/u2.md`, beneath the type base the
        // rename re-homes the document to. The merged file passes are
        // therefore U: [u2, q, u] and Q: [q, q2, u]; a third forward-key
        // pass would make U's [u2, u] then issue then [q].
        //
        // Schedule. Hold `u`, start U, and wait until `u2` and `q` are both
        // held: U has taken its pass prefix and is parked on its source.
        // The forward member `q` being held at that point is the row's
        // discriminator — a third pass defers it past the issue block and
        // leaves it free. The issue key must not be held either: an
        // acquisition split that takes the issue block before the path
        // block keeps the returned key list byte-identical and reds on that
        // probe. Then start Q (merged: it parks on `q`; third pass: it takes
        // `q`) and release `u`. Merged: U takes `u` and `issue:<I>`, lands,
        // and Q then reports on the inbound source U has left. Third pass: U
        // holds `u2` and `issue:<I>` and wants `q`; Q holds `q` and `q2` and
        // wants `u` — a cycle neither can leave, observed below only as a
        // bounded failure, never as a hang.
        let (vault, renamed, category, issue) = acquisition_order_pair_vault("c1d")?;
        let renamed_rel = "docs/research/zeta/u.md";
        let category_rel = "docs/research/cat-src/q.md";
        // Guard the fixture's two memberships: without the forward path
        // member a third pass changes nothing the row can observe, and
        // without Q's inbound member the cycle has no second edge.
        let rename_plan = move_plan_for_test(&vault, renamed_rel, "docs/knowledge/u2.md")?;
        assert!(
            rename_plan.forward_targets.iter().any(|target| matches!(
                target,
                ForwardTarget::Path { target, .. } if target == category_rel
            )),
            "the rename's forward set must carry the category source: {:?}",
            rename_plan.forward_targets
        );
        let category_plan = move_plan_for_test(&vault, category_rel, "docs/research/cat-y/q.md")?;
        assert!(
            category_plan
                .rewrites
                .iter()
                .any(|(address, _, _, _)| address.path_target() == Some(renamed.as_path())),
            "the category move's inbound set must carry the rename source: {:?}",
            category_plan.rewrites
        );
        assert!(
            category_plan.rewrites.iter().any(
                |(address, _, _, _)| matches!(address, InboundRewrite::Issue(id) if id == &issue.id)
            ),
            "both movers must carry the issue key: {:?}",
            category_plan.rewrites
        );

        let renamed_token = read_doc(&vault, &renamed.display().to_string())?.version();
        let category_token = read_doc(&vault, &category.display().to_string())?.version();
        let destination = vault.docs_dir().join("knowledge/u2.md");
        let category_key = format!("path:{}", category.display());
        let destination_key = format!("path:{}", destination.display());

        let hold = crate::edit_batch::lock_target_path(&vault, &renamed)?;
        let (sender, receiver) = mpsc::channel::<(&'static str, Result<(), String>)>();
        let rename = {
            let root = vault.root.clone();
            let sender = sender.clone();
            let source = renamed.clone();
            thread::spawn(move || {
                let result = Vault::discover(&root)
                    .map_err(|error| error.to_string())
                    .and_then(|vault| {
                        doc_rename_checked(
                            &vault,
                            &source.display().to_string(),
                            "u2",
                            &renamed_token,
                        )
                        .map(|_| ())
                        .map_err(|error| error.to_string())
                    });
                let _ = sender.send(("rename", result));
            })
        };
        wait_until_held(&vault, &destination_key, "the rename")?;
        wait_until_held(&vault, &category_key, "the rename")?;
        assert!(
            crate::edit_batch::key_is_held(&vault, &category_key)?,
            "the forward member is acquired inside the path block, not after it"
        );
        // The acquisition cut: the rename is parked in its path block, so
        // the one list must not yet hold its issue key. A split of the
        // list into an issue-block acquisition followed by a path-block
        // acquisition keeps `move_transaction_keys`' returned list
        // byte-identical while violating the class order this row pins.
        assert!(
            !crate::edit_batch::key_is_held(&vault, &format!("issue:{}", issue.id))?,
            "the whole path block must be acquired before any issue key"
        );
        let category_move = {
            let root = vault.root.clone();
            let sender = sender.clone();
            thread::spawn(move || {
                let result = Vault::discover(&root)
                    .map_err(|error| error.to_string())
                    .and_then(|vault| {
                        set_doc_category_checked(
                            &vault,
                            &category.display().to_string(),
                            &category_token,
                            "cat-y",
                        )
                        .map(|_| ())
                        .map_err(|error| error.to_string())
                    });
                let _ = sender.send(("category", result));
            })
        };
        wait_until_held(&vault, &category_key, "the category move")?;
        drop(hold);
        drop(sender);

        let mut rename_result = None;
        let mut category_result = None;
        for _ in 0..2 {
            match receiver.recv_timeout(Duration::from_secs(30)) {
                Ok(("rename", result)) => rename_result = Some(result),
                Ok(("category", result)) => category_result = Some(result),
                Ok((name, _)) => return Err(format!("unexpected mover {name}").into()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!(
                        "deadlock: a mover blocked past the 30 s bound — a forward key was \
                         acquired after keys the other transaction already held"
                    );
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("a mover thread panicked before reporting");
                }
            }
        }
        rename.join().map_err(|_| "the rename thread panicked")?;
        category_move
            .join()
            .map_err(|_| "the category move thread panicked")?;

        let rename_result = rename_result.ok_or("the rename did not report")?;
        assert!(
            rename_result.is_ok(),
            "the rename must land once its destination key is free: {rename_result:?}"
        );
        assert!(
            category_result.is_some(),
            "the category move must report once the cycle's keys are free"
        );
        assert!(!renamed.exists(), "the rename leaves no copy at its source");
        assert!(destination.is_file(), "the rename lands at its destination");
        let issue_after = fs::read_to_string(live_issue_path(&vault, &issue.id)?)?;
        assert!(
            issue_after.contains("u2"),
            "the issue-keyed inbound file is rewritten under the transaction: {issue_after}"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }
}

#[cfg(test)]
mod tokenless_category_recompute_tests {
    //! The tokenless category move must write the category-updated bytes
    //! taken from the re-read under the transaction's file-key pass, not
    //! the bytes read before it: the pass can wait behind a held key, so a
    //! concurrent writer during that wait would otherwise be overwritten
    //! with the pre-pass content. The pre-pass computation stays as the
    //! refusal-before-side-effects gate, and the movement itself is bound
    //! by the destination re-checks.

    use super::set_doc_category;
    use crate::vault::Vault;
    use std::error::Error;
    use std::fs;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    const CONCURRENT_BODY: &str = "concurrent body";

    fn research_note_text(id: &str, title: &str, category: &str, summary: &str) -> String {
        super::control_fixtures::research_note_text(id, title, category, summary)
    }

    #[test]
    fn tokenless_category_move_writes_the_bytes_re_read_under_the_pass()
    -> Result<(), Box<dyn Error>> {
        let root =
            crate::test_support::scratch_path(format!("nask-doc-recompute-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        let source = vault.root.join("docs/research/cat-src/recompute.md");
        let source_parent = source.parent().ok_or("the source path has a parent")?;
        fs::create_dir_all(source_parent)?;
        let original = research_note_text("NASK-rec001", "Recompute", "cat-src", "original body");
        fs::write(&source, &original)?;

        // Hold the source file key the transaction's pass requests: the
        // pre-pass read and the plan complete while the pass waits here,
        // so the write below lands between the two reads.
        let blocker = crate::edit_batch::lock_target_path(&vault, &source)?;
        let (sender, receiver) = mpsc::channel();
        let thread_root = vault.root.clone();
        let thread_source = source.clone();
        let handle = thread::spawn(move || {
            let result = (|| -> Result<(), String> {
                let vault = Vault::discover(&thread_root).map_err(|error| error.to_string())?;
                set_doc_category(&vault, &thread_source.display().to_string(), "cat-tgt")
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            })();
            let _ = sender.send(result);
        });
        thread::sleep(Duration::from_secs(1));
        let concurrent = research_note_text("NASK-rec001", "Recompute", "cat-src", CONCURRENT_BODY);
        fs::write(&source, &concurrent)?;
        drop(blocker);

        match receiver.recv_timeout(Duration::from_secs(30)) {
            Ok(Ok(())) => {}
            Ok(Err(message)) => return Err(format!("the category move failed: {message}").into()),
            Err(error) => {
                return Err(format!("the category move did not report: {error}").into());
            }
        }
        handle
            .join()
            .map_err(|_| "the category move thread panicked")?;

        let landed = vault.root.join("docs/research/cat-tgt/recompute.md");
        let text = fs::read_to_string(&landed)?;
        assert!(
            text.contains(CONCURRENT_BODY),
            "the write must carry the bytes re-read under the pass: {text}"
        );
        let landed_doc = super::read_doc(&vault, &landed.display().to_string())?;
        assert_eq!(
            landed_doc.field_str("category").as_deref(),
            Some("cat-tgt"),
            "the landing carries the category"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }
}

#[cfg(test)]
mod protected_account_tests {
    //! The protected-reference account: one register read per command, the
    //! scan's candidates carried out of the transaction, and one
    //! revalidation at report emission — outside the move's directory key.
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]
    use super::control_fixtures::{plain_doc_text, research_note_text};
    use super::{
        MovePhase, read_doc, set_doc_category_checked,
        set_doc_category_checked_with_move_hook_for_test,
    };
    use crate::graph::{RenameCoverage, rename_report, vault_relative_path};
    use crate::vault::Vault;
    use std::cell::Cell;
    use std::fs;
    use std::path::PathBuf;

    /// A vault with `inbound` docs-tree files that each carry one body
    /// reference to the moved research note, plus a managed-`## Comments`
    /// candidate: the shape the cycle-4 scaling measurement used.
    fn scaling_vault(name: &str, inbound: usize) -> (Vault, PathBuf) {
        let root = crate::test_support::scratch_path(format!(
            "nask-register-scaling-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK").unwrap();
        fs::create_dir_all(vault.docs_dir().join("research/cat-src")).unwrap();
        let target = vault.docs_dir().join("research/cat-src/account-target.md");
        fs::write(
            &target,
            research_note_text("NASK-pa0001", "Account Target", "cat-src", "body"),
        )
        .unwrap();
        for index in 0..inbound {
            fs::write(
                vault.docs_dir().join(format!("body-linker-{index}.md")),
                plain_doc_text(
                    &format!("NASK-pb{index:04}"),
                    &format!("Body Linker {index}"),
                    Some("[[docs/research/cat-src/account-target]]"),
                ),
            )
            .unwrap();
        }
        (vault, target)
    }

    /// A vault whose only reference to the moved note sits inside a managed
    /// `## Comments` span, path-spelled so a category move would change it.
    /// `noise` further documents carry no reference at all: they are the
    /// nodes the account must NOT walk.
    fn account_vault(name: &str, noise: usize) -> (Vault, PathBuf, PathBuf) {
        let root = crate::test_support::scratch_path(format!(
            "nask-protected-account-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK").unwrap();
        fs::create_dir_all(vault.docs_dir().join("research/cat-src")).unwrap();
        let target = vault.docs_dir().join("research/cat-src/account-target.md");
        fs::write(
            &target,
            research_note_text("NASK-pa0001", "Account Target", "cat-src", "body"),
        )
        .unwrap();
        let linker = vault.docs_dir().join("span-linker.md");
        let section = crate::comment::comment_add(
            "",
            "See [[docs/research/cat-src/account-target]] for details.",
            "Alice <alice@example.com>",
            "2026-10-12T20:13:32Z",
            None,
        )
        .unwrap()
        .text;
        fs::write(
            &linker,
            format!(
                "---\nid: NASK-pa0002\ntype: doc\ntitle: Span Linker\n\
                 created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
                 # Span Linker\n\n{section}"
            ),
        )
        .unwrap();
        for index in 0..noise {
            fs::write(
                vault.docs_dir().join(format!("noise-{index}.md")),
                plain_doc_text(
                    &format!("NASK-pa1{index:03}"),
                    &format!("Noise {index}"),
                    None,
                ),
            )
            .unwrap();
        }
        (vault, target, linker)
    }

    /// One register read inside the transaction window, whatever the
    /// inbound count. The window is `set_doc_category_checked` plus
    /// `rename_report`: in it the command reads once for a path or an id
    /// subject, twice for a bare stem. Transport resolution
    /// (`unified::edit_elements`'s two `target::resolve` calls,
    /// `Target::protection_context`, `doc::read_doc`) and CLI/vault config
    /// sit outside the window and predate the band.
    #[test]
    fn a_move_reads_the_register_once_whatever_the_inbound_count() {
        let mut command_reads = Vec::new();
        for inbound in [1usize, 10, 50] {
            let (vault, target) = scaling_vault(&format!("category-{inbound}"), inbound);
            let pre_text = fs::read_to_string(&target).unwrap();
            let token = read_doc(&vault, &target.display().to_string())
                .unwrap()
                .version();
            let register = crate::target::register_read_count();
            let change =
                set_doc_category_checked(&vault, &target.display().to_string(), &token, "cat-tgt")
                    .unwrap();
            let report = rename_report(
                &vault,
                &change.from,
                &change.to,
                RenameCoverage {
                    rewritten: &change.rewritten,
                    skipped: &change.skipped,
                    managed_write: change.managed_write,
                    register: Some(&change.register),
                    stale_forward_targets: &[],
                },
                &pre_text,
            );
            assert_eq!(
                change.rewritten.len(),
                inbound,
                "every inbound reference is rewritten"
            );
            assert!(report.all_resolved, "the account is clean: {report:?}");
            command_reads.push(crate::target::register_read_count() - register);
            fs::remove_dir_all(&vault.root).ok();
        }
        assert_eq!(
            command_reads,
            vec![1, 1, 1],
            "one register read per command at 1 / 10 / 50 inbound files: {command_reads:?}"
        );
    }

    /// The rename arm reads the register once inside the same window —
    /// `doc_rename_checked_reporting` plus `rename_report` — through the
    /// inbound checked writes, the confirmation read and the report graph.
    #[test]
    fn a_rename_reads_the_register_once_whatever_the_inbound_count() {
        let mut command_reads = Vec::new();
        for inbound in [1usize, 10, 50] {
            let (vault, target) = scaling_vault(&format!("rename-{inbound}"), inbound);
            let pre_text = fs::read_to_string(&target).unwrap();
            let token = read_doc(&vault, &target.display().to_string())
                .unwrap()
                .version();
            let register = crate::target::register_read_count();
            let outcome = super::doc_rename_checked_reporting(
                &vault,
                &target.display().to_string(),
                "account-target2",
                &token,
            )
            .unwrap();
            assert_eq!(
                outcome.rewritten.len(),
                inbound,
                "every inbound reference is rewritten through the checked batch"
            );
            let report = rename_report(
                &vault,
                &target,
                &outcome.path,
                RenameCoverage {
                    rewritten: &outcome.rewritten,
                    skipped: &outcome.skipped,
                    managed_write: outcome.managed_write,
                    register: Some(&outcome.register),
                    stale_forward_targets: &[],
                },
                &pre_text,
            );
            assert!(report.all_resolved, "the account is clean: {report:?}");
            command_reads.push(crate::target::register_read_count() - register);
            fs::remove_dir_all(&vault.root).ok();
        }
        assert_eq!(
            command_reads,
            vec![1, 1, 1],
            "one register read per rename at 1 / 10 / 50 inbound files: {command_reads:?}"
        );
    }

    /// The account is assembled at report emission, after the transaction
    /// has released its directory key: the pause hook — which runs while the
    /// key is held — sees no revalidation, and the report performs exactly
    /// one, bounded by the candidate count rather than the node count.
    #[test]
    fn the_account_runs_outside_the_moves_directory_key() {
        let (vault, target, linker) = account_vault("pause", 24);
        let pre_text = fs::read_to_string(&target).unwrap();
        let token = read_doc(&vault, &target.display().to_string())
            .unwrap()
            .version();
        let candidate = vault_relative_path(&vault, &linker);
        let before = super::protected_revalidation_count();
        let pauses = Cell::new(0usize);
        let change = set_doc_category_checked_with_move_hook_for_test(
            &vault,
            &target.display().to_string(),
            &token,
            "cat-tgt",
            &|phase, _path| {
                pauses.set(pauses.get() + 1);
                assert!(
                    matches!(phase, MovePhase::Moved | MovePhase::DestinationWritten),
                    "the hook observes a commit point: {phase:?}"
                );
                assert_eq!(
                    super::protected_revalidation_count() - before,
                    0,
                    "no account work under the directory key ({phase:?})"
                );
            },
        )
        .unwrap();
        assert!(pauses.get() > 0, "the hook ran under the held key");
        assert_eq!(
            change.skipped,
            vec![candidate.clone()],
            "the transaction carries the scan's candidate out"
        );
        assert_eq!(
            super::protected_revalidation_count() - before,
            0,
            "the transaction performs no account work"
        );

        let register = crate::target::register_read_count();
        let report = rename_report(
            &vault,
            &target,
            &change.to,
            RenameCoverage {
                rewritten: &change.rewritten,
                skipped: &change.skipped,
                managed_write: change.managed_write,
                register: Some(&change.register),
                stale_forward_targets: &[],
            },
            &pre_text,
        );
        assert_eq!(
            crate::target::register_read_count() - register,
            0,
            "the account reuses the command's snapshot: no second register read"
        );
        assert_eq!(
            super::protected_revalidation_count() - before,
            1,
            "one emission-time revalidation, bounded by the candidate count"
        );
        assert_eq!(
            report.unresolved,
            vec![candidate],
            "the standing candidate is named"
        );
        assert!(
            !report.all_resolved,
            "a protected reference fails the check"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The emission revalidation is authoritative: a candidate whose
    /// reference disappeared between the scan and the report is not named.
    #[test]
    fn a_candidate_whose_reference_disappears_before_emission_is_not_named() {
        let (vault, target, linker) = account_vault("vanish", 2);
        let pre_text = fs::read_to_string(&target).unwrap();
        let token = read_doc(&vault, &target.display().to_string())
            .unwrap()
            .version();
        let candidate = vault_relative_path(&vault, &linker);
        let linker_text = fs::read_to_string(&linker).unwrap();
        let change = set_doc_category_checked_with_move_hook_for_test(
            &vault,
            &target.display().to_string(),
            &token,
            "cat-tgt",
            &|_phase, _path| {
                // The pause window: the reference is gone before emission.
                let without = linker_text.replace(
                    "See [[docs/research/cat-src/account-target]] for details.",
                    "The reference is gone.",
                );
                assert_ne!(without, linker_text, "the fixture carries the reference");
                fs::write(&linker, without).unwrap();
            },
        )
        .unwrap();
        assert_eq!(
            change.skipped,
            vec![candidate],
            "the scan still names the candidate it saw"
        );
        let report = rename_report(
            &vault,
            &target,
            &change.to,
            RenameCoverage {
                rewritten: &change.rewritten,
                skipped: &change.skipped,
                managed_write: change.managed_write,
                register: None,
                stale_forward_targets: &[],
            },
            &pre_text,
        );
        assert_eq!(
            report.unresolved,
            Vec::<String>::new(),
            "a reference that disappeared before emission is not named"
        );
        assert!(report.all_resolved, "the confirmed account is clean");
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[cfg(test)]
mod listing_paths_tests {
    //! The listing enumeration is the docs tree plus the resolvable
    //! register entries, sorted and de-duplicated; the docs-tree id
    //! namespace the import check reads is unmoved.
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]

    use super::{DocRegister, doc_listing_paths, doc_paths};
    use crate::vault::Vault;
    use std::fs;

    fn registered_vault(name: &str) -> Vault {
        let root =
            crate::test_support::scratch_path(format!("nask-doc-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let vault = Vault::init(&root, "NASK").unwrap();
        fs::write(vault.root.join("README.md"), "# Readme\n\nAuthored body.\n").unwrap();
        let config_path = vault.root.join(".nask/nask.yaml");
        let mut config = fs::read_to_string(&config_path).unwrap();
        if !config.ends_with('\n') {
            config.push('\n');
        }
        // The stale key names no file, so it joins neither enumeration.
        config.push_str("managed_paths:\n  README.md: raw\n  GONE.md: raw\n");
        fs::write(&config_path, config).unwrap();
        vault
    }

    /// The register is a per-corpus input, so one listing reads it once:
    /// the document count changes how many files the listing parses, never
    /// how often it consults `nask.yaml`. The docs-tree listing does not
    /// consult the register at all — a register key cannot sit under the
    /// docs root.
    #[test]
    fn a_listing_reads_the_register_once() {
        let vault = registered_vault("listing-reads");
        fs::create_dir_all(vault.docs_dir()).unwrap();
        for index in 0..8 {
            fs::write(
                vault.docs_dir().join(format!("note-{index}.md")),
                format!(
                    "---\nid: NASK-rd{index:04}\ntype: doc\ntitle: Note {index}\n\
                     created: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n\
                     # Note {index}\n\nBody.\n"
                ),
            )
            .unwrap();
        }

        let before = crate::config::config_read_count();
        let report = super::list_docs(&vault, Some("doc")).unwrap();
        assert_eq!(report.docs.len(), 8, "the fixtures are nask docs");
        assert_eq!(
            crate::config::config_read_count() - before,
            1,
            "one listing reads the register once, whatever its document count"
        );

        // Twice the corpus, the same one register read.
        for index in 8..16 {
            fs::write(
                vault.docs_dir().join(format!("note-{index}.md")),
                format!(
                    "---\nid: NASK-rd{index:04}\ntype: doc\ntitle: Note {index}\n\
                     created: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n\
                     # Note {index}\n\nBody.\n"
                ),
            )
            .unwrap();
        }
        let before = crate::config::config_read_count();
        let report = super::list_docs(&vault, Some("doc")).unwrap();
        assert_eq!(report.docs.len(), 16, "the second batch is listed too");
        assert_eq!(
            crate::config::config_read_count() - before,
            1,
            "the count does not follow the document count"
        );

        let before = crate::config::config_read_count();
        let _ = super::list_docs_tree(&vault, None).unwrap();
        assert_eq!(
            crate::config::config_read_count() - before,
            0,
            "the docs-tree listing consults no register"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    /// The rows a transport builds answer from the snapshot the listing
    /// used: the row's id, type and status cost no config read per
    /// document, and the snapshot agrees with the per-target helpers on
    /// every row.
    #[test]
    fn the_listing_rows_answer_from_the_loaded_snapshot() {
        let vault = registered_vault("listing-row-reads");
        fs::create_dir_all(vault.docs_dir()).unwrap();
        for index in 0..6 {
            fs::write(
                vault.docs_dir().join(format!("note-{index}.md")),
                format!(
                    "---\nid: NASK-rr{index:04}\ntype: doc\ntitle: Note {index}\nstatus: draft\n\
                     created: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n\
                     # Note {index}\n\nBody.\n"
                ),
            )
            .unwrap();
        }

        let register = super::DocRegister::load(&vault);
        let report = super::list_docs_with_register(&vault, &register, None).unwrap();
        assert_eq!(report.docs.len(), 7, "six docs-tree docs and the entry");

        // One answer, whether it comes from the snapshot or a single-target
        // helper.
        for doc in &report.docs {
            assert_eq!(
                register.reported_type(doc),
                super::reported_type(&vault, doc),
                "the snapshot reports the type the per-target helper does"
            );
            assert_eq!(
                register.reported_id(doc),
                super::reported_id(&vault, doc),
                "the snapshot reports the identity the per-target helper does"
            );
        }
        let entry = report
            .docs
            .iter()
            .find(|doc| register.is_registered(&doc.path))
            .expect("the register entry lists");
        assert_eq!(
            register.reported_id(entry),
            None,
            "the entry is the identity"
        );
        assert_eq!(register.reported_type(entry), "raw");
        assert_eq!(register.reported_status(entry), None, "no entry, no status");
        let tree = report
            .docs
            .iter()
            .find(|doc| !register.is_registered(&doc.path))
            .expect("a docs-tree doc lists");
        assert_eq!(
            register.reported_status(tree).as_deref(),
            Some("draft"),
            "a docs-tree row keeps its status"
        );

        let before = crate::config::config_read_count();
        for doc in &report.docs {
            let _ = register.reported_id(doc);
            let _ = register.reported_type(doc);
            let _ = register.reported_status(doc);
        }
        assert_eq!(
            crate::config::config_read_count() - before,
            0,
            "the rows answer from the snapshot, not from the config file"
        );
        fs::remove_dir_all(&vault.root).ok();
    }

    #[test]
    fn the_listing_enumeration_adds_the_resolvable_register_paths_only() {
        let vault = registered_vault("listing-paths");
        fs::create_dir_all(vault.docs_dir()).unwrap();
        let note = vault.docs_dir().join("note.md");
        fs::write(
            &note,
            "---\nid: NASK-lp0001\ntype: doc\ntitle: Note\n\
             created: 2026-08-01T10:00:00Z\nupdated: 2026-08-01T10:00:00Z\n---\n\n\
             # Note\n",
        )
        .unwrap();
        let readme = vault.root.join("README.md");

        assert_eq!(
            doc_paths(&vault).unwrap(),
            vec![note.clone()],
            "the docs-tree id namespace holds the docs tree alone"
        );

        let register = DocRegister::load(&vault);
        assert!(register.is_registered(&readme), "the entry is a member");
        assert_eq!(register.declared_type(&readme), Some("raw"));
        assert!(
            register.declared_type(&note).is_none(),
            "a docs-tree doc is not a member"
        );

        let listing = doc_listing_paths(&vault, &register).unwrap();
        assert_eq!(
            listing,
            vec![readme, note],
            "the listing adds the register path, sorted"
        );
        assert!(
            !listing.iter().any(|path| path.ends_with("GONE.md")),
            "a stale key joins no enumeration: {listing:?}"
        );
        fs::remove_dir_all(&vault.root).ok();
    }
}

#[cfg(test)]
mod create_message_tests {
    use super::parse_create_destination;

    /// A refusal prints one running line: a broken string continuation
    /// must never leave a run of spaces in text a user reads.
    #[test]
    fn every_destination_refusal_prints_one_running_line() {
        for input in [
            "",
            "notes\\K.md",
            "notes/K\u{0}.md",
            "C:K.md",
            "notes /K.md",
            "notes./K.md",
            "/abs/K.md",
            "../K.md",
            "notes/K",
        ] {
            let Err(error) = parse_create_destination(input) else {
                panic!("{input:?} names no destination this vault can hold");
            };
            let message = error.to_string();
            assert!(
                !message.contains("  "),
                "{input:?} must print one running line: {message:?}"
            );
        }
    }
}

#[cfg(test)]
mod move_source_race_tests {
    //! A move's post-lock source re-read answers the doc family's typed
    //! not-found when the source lost the race to a concurrent move, never
    //! the raw parse/io error a plain `Document::parse_file` produces.
    //!
    //! The control holds the source's file key, so the transaction cannot
    //! complete: it parks on the key, the source is removed, and the key is
    //! released. The wait before the removal is a bounded park observation,
    //! not the assertion — a move still in its pre-lock phase would fail on
    //! the pre-lock read with a different class and red this row, so the
    //! row cannot pass for the wrong reason.
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]

    use super::control_fixtures::controls_vault;
    use super::{DocError, read_doc, set_doc_category_checked};
    use crate::vault::Vault;
    use std::error::Error;
    use std::fs;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn c16_a_category_move_that_loses_the_source_race_reports_the_typed_not_found()
    -> Result<(), Box<dyn Error>> {
        let (vault, _plain, research) = controls_vault("source-race")?;
        let token = read_doc(&vault, &research.display().to_string())?.version();
        let linker = vault.docs_dir().join("research-linker.md");
        let linker_before = fs::read(&linker)?;
        let destination = vault.docs_dir().join("research/cat-tgt/research-doc.md");
        let hold = crate::edit_batch::lock_target_path(&vault, &research)?;
        let root = vault.root.clone();
        let source = research.clone();
        let (sender, receiver) = mpsc::channel();
        let handle = thread::spawn(move || {
            let vault = Vault::discover(&root).expect("the fixture vault must discover");
            let result =
                set_doc_category_checked(&vault, &source.display().to_string(), &token, "cat-tgt")
                    .map(|_| ());
            let _ = sender.send(result);
        });
        match receiver.recv_timeout(Duration::from_secs(1)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Ok(result) => {
                return Err(format!(
                    "the move must park on the held source key, reported {result:?}"
                )
                .into());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("the move panicked before reporting".into());
            }
        }
        fs::remove_file(&research)?;
        drop(hold);
        let reported = receiver
            .recv_timeout(Duration::from_secs(30))
            .map_err(|error| format!("the move must report after the hold is released: {error}"))?;
        handle.join().map_err(|_| "the move thread panicked")?;
        match reported {
            Ok(()) => return Err("a vanished source must abort the move".into()),
            Err(error) => {
                let DocError::NotFound(named) = &error else {
                    return Err(format!("expected DocError::NotFound, got {error:?}").into());
                };
                assert!(
                    named.ends_with("research-doc.md"),
                    "the typed error names the vanished source: {named}"
                );
            }
        }
        assert!(!destination.exists(), "the abort writes no destination");
        assert_eq!(
            fs::read(&linker)?,
            linker_before,
            "the abort writes no inbound file"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }
}

#[cfg(test)]
mod forward_target_report_tests {
    //! A move's own report must not read clean when a forward destination
    //! it wrote no longer resolves. The pre-commit revalidation runs under
    //! the holds; an unkeyed writer can relocate a target after it, so the
    //! transaction repeats the check after the commit and the report names
    //! the target, the reason, and the moved document.
    //!
    //! The rows reproduce the window's *state* deterministically through
    //! the arms' `after_move` hooks (they fire after the landing and before
    //! the confirmation read). They do not reproduce a concurrent
    //! process — the window itself is the design's named residual — and the
    //! assertions read only the outcome and the report.
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]

    use super::control_fixtures::{plain_doc_text, research_note_with_link};
    use super::{doc_rename_checked_inner, read_doc, set_doc_category_checked_inner};
    use crate::graph::{
        RenameCoverage, move_verification_notice, rename_report, rename_verification_notice,
    };
    use crate::vault::Vault;
    use std::fs;
    use std::path::PathBuf;

    /// A travelling note at `docs/research/cat-src/note.md` that links
    /// `docs/third.md` one way.
    fn rename_fixture(leaf: &str) -> (Vault, PathBuf, PathBuf) {
        let root = crate::test_support::scratch_path(format!(
            "nask-g2c-report-rename-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK").unwrap();
        fs::create_dir_all(vault.docs_dir()).unwrap();
        let third = vault.docs_dir().join("third.md");
        fs::write(&third, plain_doc_text("NASK-rp0003", "Third", None)).unwrap();
        let note = vault.docs_dir().join("research/cat-src/note.md");
        fs::create_dir_all(note.parent().unwrap()).unwrap();
        fs::write(
            &note,
            plain_doc_text(
                "NASK-rp0001",
                "Report Rename",
                Some("[Third](../../third.md)"),
            ),
        )
        .unwrap();
        (vault, note, third)
    }

    /// A travelling research note at `docs/research/cat-src/note.md` that
    /// links its same-directory neighbour `third.md`.
    fn category_fixture(leaf: &str) -> (Vault, PathBuf, PathBuf) {
        let root = crate::test_support::scratch_path(format!(
            "nask-g2c-report-category-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK").unwrap();
        let dir = vault.docs_dir().join("research/cat-src");
        fs::create_dir_all(&dir).unwrap();
        let third = dir.join("third.md");
        fs::write(&third, plain_doc_text("NASK-rp0013", "Third", None)).unwrap();
        let note = dir.join("note.md");
        fs::write(
            &note,
            research_note_with_link("NASK-rp0011", "Report Note", "cat-src", "[Third](third.md)"),
        )
        .unwrap();
        (vault, note, third)
    }

    #[test]
    fn c17_a_relocated_forward_target_after_the_commit_is_reported_unresolved() {
        let (vault, note, third) = rename_fixture("rename");
        let pre_text = fs::read_to_string(&note).unwrap();
        let version = read_doc(&vault, &note.display().to_string())
            .unwrap()
            .version();
        let relocated = vault.docs_dir().join("elsewhere/third.md");
        let outcome = doc_rename_checked_inner(
            &vault,
            &note.display().to_string(),
            "note-two",
            &version,
            &|| {},
            &|_| {
                fs::create_dir_all(relocated.parent().unwrap()).unwrap();
                fs::rename(&third, &relocated).unwrap();
            },
        )
        .expect("the move commits: the reconciliation window is behind it");
        let report = rename_report(
            &vault,
            &note,
            &outcome.path,
            RenameCoverage {
                rewritten: &outcome.rewritten,
                skipped: &outcome.skipped,
                managed_write: outcome.managed_write,
                register: Some(&outcome.register),
                stale_forward_targets: &outcome.stale_forward_targets,
            },
            &pre_text,
        );
        assert!(
            !report.all_resolved,
            "a destination that no longer resolves must fail the report: {report:?}"
        );
        assert_eq!(
            report.unresolved,
            vec!["docs/knowledge/note-two.md".to_string()],
            "the moved document is named at its destination"
        );
        assert_eq!(
            report.stale_forward_targets,
            vec!["docs/third.md: it was moved or deleted".to_string()],
            "the report names the target and the reason"
        );
        let notice = rename_verification_notice(&vault, &outcome.path, &report)
            .expect("an unresolved report carries a notice");
        assert!(
            notice.contains("docs/third.md"),
            "the notice names the target: {notice}"
        );
        assert!(
            notice.contains("it was moved or deleted"),
            "the notice names the reason: {notice}"
        );
        let _ = fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn c18_the_category_arm_reports_a_relocated_forward_target_after_the_commit() {
        let (vault, note, third) = category_fixture("category");
        let pre_text = fs::read_to_string(&note).unwrap();
        let version = read_doc(&vault, &note.display().to_string())
            .unwrap()
            .version();
        let relocated = vault.root.join("docs/research/cat-src/third-moved.md");
        let change = set_doc_category_checked_inner(
            &vault,
            &note.display().to_string(),
            &version,
            "cat-dst",
            None,
            &|phase, _| {
                if matches!(phase, super::MovePhase::Moved) {
                    fs::rename(&third, &relocated).unwrap();
                }
            },
        )
        .expect("the move commits: the reconciliation window is behind it");
        let report = rename_report(
            &vault,
            &change.from,
            &change.to,
            RenameCoverage {
                rewritten: &change.rewritten,
                skipped: &change.skipped,
                managed_write: change.managed_write,
                register: Some(&change.register),
                stale_forward_targets: &change.stale_forward_targets,
            },
            &pre_text,
        );
        assert!(
            !report.all_resolved,
            "a destination that no longer resolves must fail the report: {report:?}"
        );
        assert_eq!(
            report.unresolved,
            vec!["docs/research/cat-dst/note.md".to_string()],
            "the moved document is named at its destination"
        );
        assert_eq!(
            report.stale_forward_targets,
            vec!["docs/research/cat-src/third.md: it was moved or deleted".to_string()],
            "the report names the target and the reason"
        );
        let notice = move_verification_notice(&vault, &change.to, &report)
            .expect("an unresolved report carries a notice");
        assert!(
            notice.contains("docs/research/cat-src/third.md"),
            "the notice names the target: {notice}"
        );
        assert!(
            notice.contains("it was moved or deleted"),
            "the notice names the reason: {notice}"
        );
        let _ = fs::remove_dir_all(&vault.root);
    }
}

#[cfg(test)]
mod rename_destination_tests {
    //! A rename lands the document under its type's declared directory: the
    //! base from the placement table, the source's own sub-path beneath it
    //! preserved, and the caller's stem. The write path is resolved, the lock
    //! key canonical and the graph address the walked spelling, so a move of
    //! a misplaced document re-homes it while every inbound link follows it.
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]

    use super::control_fixtures::{plain_doc_text, research_note_text};
    use super::{DocError, doc_rename_checked, doc_rename_checked_reporting, read_doc};
    use crate::vault::Vault;
    use std::error::Error;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn fixture(leaf: &str) -> Result<Vault, Box<dyn Error>> {
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-rename-destination-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        Ok(Vault::init(&root, "NASK")?)
    }

    /// Write a conformant document of `doc_type` at a vault-relative path.
    fn write_doc(vault: &Vault, rel: &str, id: &str, doc_type: &str, title: &str) -> PathBuf {
        let path = vault.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = match doc_type {
            "research-note" => research_note_text(id, title, "cat-src", "body"),
            _ => plain_doc_text(id, title, None),
        };
        fs::write(&path, text).unwrap();
        path
    }

    fn rename(vault: &Vault, source: &Path, stem: &str) -> Result<PathBuf, DocError> {
        let token = read_doc(vault, &source.display().to_string())
            .unwrap()
            .version();
        doc_rename_checked(vault, &source.display().to_string(), stem, &token)
    }

    /// A conformant plain document whose `## Related` list carries `links`.
    fn write_doc_with_links(
        vault: &Vault,
        rel: &str,
        id: &str,
        title: &str,
        links: &[&str],
    ) -> PathBuf {
        let path = vault.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let list = links.join("\n- ");
        fs::write(&path, plain_doc_text(id, title, Some(&list))).unwrap();
        path
    }

    #[test]
    fn a_misplaced_document_re_homes_under_its_type_directory() -> Result<(), Box<dyn Error>> {
        // The document sits at the docs root but its type belongs under
        // `knowledge`: a rename moves it beneath the base, which clears the
        // placement finding at the same time as it renames the file.
        let vault = fixture("misplaced-root")?;
        let source = write_doc(&vault, "docs/loose.md", "NASK-rd0001", "doc", "Loose");
        let landed = rename(&vault, &source, "settled")?;
        assert_eq!(landed, vault.docs_dir().join("knowledge/settled.md"));
        assert!(landed.is_file());
        assert!(!source.exists(), "the misplaced source is gone");
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_document_misplaced_beneath_another_base_lands_under_its_own() -> Result<(), Box<dyn Error>>
    {
        let vault = fixture("misplaced-other-base")?;
        let source = write_doc(
            &vault,
            "docs/research/cat-src/study.md",
            "NASK-rd0002",
            "doc",
            "Study",
        );
        let landed = rename(&vault, &source, "settled")?;
        assert_eq!(landed, vault.docs_dir().join("knowledge/settled.md"));
        assert!(landed.is_file());
        assert!(!source.exists());
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_correctly_placed_document_keeps_its_directory() -> Result<(), Box<dyn Error>> {
        let vault = fixture("correctly-placed")?;
        let source = write_doc(
            &vault,
            "docs/knowledge/alpha.md",
            "NASK-rd0003",
            "doc",
            "Alpha",
        );
        let landed = rename(&vault, &source, "beta")?;
        assert_eq!(landed, vault.docs_dir().join("knowledge/beta.md"));
        assert!(!source.exists());
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    /// A research-note at a vault-relative path with its `category` line
    /// removed from the frontmatter.
    fn write_research_note_without_category(
        vault: &Vault,
        rel: &str,
        id: &str,
        title: &str,
    ) -> PathBuf {
        let path = vault.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text =
            research_note_text(id, title, "projects", "body").replace("category: projects\n", "");
        fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_misplaced_research_note_re_homes_under_its_category() -> Result<(), Box<dyn Error>> {
        // A research-note's home is `docs/research/<category>/`: a note
        // sitting outside it re-homes under its own category directory
        // rather than landing bare at the research root.
        let vault = fixture("research-misplaced-category")?;
        let source = vault.root.join("docs/loose.md");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(
            &source,
            research_note_text("NASK-rd0014", "Loose", "projects", "body"),
        )?;
        let landed = rename(&vault, &source, "settled")?;
        assert_eq!(
            landed,
            vault.docs_dir().join("research/projects/settled.md"),
            "the misplaced note lands under its category directory"
        );
        assert!(landed.is_file());
        assert!(!source.exists(), "the misplaced source is gone");
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_misplaced_research_note_without_a_category_lands_at_the_base_and_reports_an_advisory()
    -> Result<(), Box<dyn Error>> {
        // An absent `category` is not a refusal: the note lands at the
        // research base and the result carries a warning naming the missing
        // field and how to set it.
        let vault = fixture("research-missing-category")?;
        let source =
            write_research_note_without_category(&vault, "docs/loose.md", "NASK-rd0016", "Loose");
        let token = read_doc(&vault, &source.display().to_string())?.version();
        let outcome =
            doc_rename_checked_reporting(&vault, &source.display().to_string(), "settled", &token)
                .expect("a missing category never refuses the rename");
        assert_eq!(
            outcome.path,
            vault.docs_dir().join("research/settled.md"),
            "the note lands at the research base"
        );
        assert!(outcome.path.is_file());
        assert!(!source.exists(), "the misplaced source is gone");
        assert_eq!(
            outcome.warnings.len(),
            1,
            "one advisory names the missing category: {:?}",
            outcome.warnings
        );
        let warning = &outcome.warnings[0];
        assert_eq!(warning.rule, "SCHEMA");
        assert_eq!(warning.severity, crate::warning::WarningSeverity::Warning);
        assert_eq!(warning.fix, crate::warning::WarningFix::Edit);
        assert_eq!(warning.path, "docs/research/settled.md");
        assert!(
            warning.message.contains("category"),
            "the advisory names the missing category: {}",
            warning.message
        );
        assert!(
            warning.message.contains("set category"),
            "the advisory suggests the fix: {}",
            warning.message
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_correctly_placed_research_note_keeps_its_directory_and_reports_no_advisory()
    -> Result<(), Box<dyn Error>> {
        let vault = fixture("research-placed")?;
        let source = write_doc(
            &vault,
            "docs/research/cat-src/study.md",
            "NASK-rd0017",
            "research-note",
            "Study",
        );
        let token = read_doc(&vault, &source.display().to_string())?.version();
        let outcome =
            doc_rename_checked_reporting(&vault, &source.display().to_string(), "settled", &token)?;
        assert_eq!(
            outcome.path,
            vault.docs_dir().join("research/cat-src/settled.md"),
            "the preserved sub-path is the category directory"
        );
        assert!(
            outcome.warnings.is_empty(),
            "a correctly placed note needs no advisory: {:?}",
            outcome.warnings
        );
        assert!(!source.exists());
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_misplaced_research_note_with_an_unsafe_category_refuses_without_a_write()
    -> Result<(), Box<dyn Error>> {
        // The category segment comes from frontmatter, so it is validated
        // with the same rule `doc category set` uses: a value that could
        // escape the base refuses before anything is written.
        let vault = fixture("research-unsafe-category")?;
        let source = vault.root.join("docs/loose.md");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(
            &source,
            research_note_text("NASK-rd0015", "Loose", "../escape", "body"),
        )?;
        let before = fs::read_to_string(&source)?;
        let error = rename(&vault, &source, "settled")
            .expect_err("an unsafe category must refuse the rename");
        assert!(
            matches!(error, DocError::InvalidCategory(_)),
            "an unsafe category is the typed refusal: {error:?}"
        );
        assert_eq!(
            fs::read_to_string(&source)?,
            before,
            "the source is untouched"
        );
        assert!(
            !vault.docs_dir().join("research/settled.md").exists(),
            "nothing landed at the research root"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_document_deeper_than_one_group_keeps_its_depth() -> Result<(), Box<dyn Error>> {
        // The depth beneath the base is preserved in full: flattening is the
        // group move's declared normalisation, never a rename's side effect.
        let vault = fixture("depth")?;
        let source = write_doc(
            &vault,
            "docs/research/cat-src/deeper/study.md",
            "NASK-rd0004",
            "research-note",
            "Study",
        );
        let landed = rename(&vault, &source, "settled")?;
        assert_eq!(
            landed,
            vault.docs_dir().join("research/cat-src/deeper/settled.md")
        );
        assert!(!source.exists());
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_same_stem_rename_of_a_misplaced_document_is_a_move() -> Result<(), Box<dyn Error>> {
        // The destination is the base, so the same stem is a move, not a
        // no-op: the document re-homes and its version may change.
        let vault = fixture("same-stem-misplaced")?;
        let source = write_doc(&vault, "docs/loose.md", "NASK-rd0005", "doc", "Loose");
        let landed = rename(&vault, &source, "loose")?;
        assert_eq!(landed, vault.docs_dir().join("knowledge/loose.md"));
        assert!(!source.exists(), "the misplaced source is gone");
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_stem_collision_in_the_resolved_destination_refuses_without_a_write()
    -> Result<(), Box<dyn Error>> {
        // The destination is the type's directory, so an occupied name there
        // refuses — before the plan, so no inbound byte is rewritten.
        let vault = fixture("collision")?;
        let source = write_doc(&vault, "docs/loose.md", "NASK-rd0006", "doc", "Loose");
        let occupied = write_doc(
            &vault,
            "docs/knowledge/settled.md",
            "NASK-rd0007",
            "doc",
            "Settled",
        );
        let source_before = fs::read(&source)?;
        let occupied_before = fs::read(&occupied)?;
        let error =
            rename(&vault, &source, "settled").expect_err("an occupied destination refuses");
        let DocError::Exists(path) = error else {
            panic!("an occupied destination is an `Exists`: {error:?}");
        };
        assert_eq!(path, crate::graph::vault_relative_path(&vault, &occupied));
        assert_eq!(fs::read(&source)?, source_before, "the source is untouched");
        assert_eq!(
            fs::read(&occupied)?,
            occupied_before,
            "the occupying document is untouched"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn an_absent_destination_directory_is_created_before_the_first_write()
    -> Result<(), Box<dyn Error>> {
        // D7: the directory is created under the held key, after the plan's
        // completeness gate and before the first content write. A move into
        // a directory the tree does not have yet therefore lands without the
        // caller creating anything — and a plan that aborts leaves the
        // created directory empty with every byte unchanged.
        let vault = fixture("absent-dir")?;
        let source = write_doc(&vault, "docs/loose.md", "NASK-rd0008", "doc", "Loose");
        let target_dir = vault.docs_dir().join("knowledge");
        assert!(!target_dir.exists(), "the type's directory starts absent");
        let landed = rename(&vault, &source, "settled")?;
        assert_eq!(landed, target_dir.join("settled.md"));
        assert!(landed.is_file());

        let vault = fixture("absent-dir-abort")?;
        write_doc(&vault, "docs/third.md", "NASK-rd0009", "doc", "Third");
        let source = write_doc_with_links(
            &vault,
            "docs/note.md",
            "NASK-rd0010",
            "Note",
            &["[Third](third.md)"],
        );
        // The source is a research note sitting at the docs root with a
        // category, so its destination is `docs/research/cat-src` — a
        // directory the fixture does not have.
        let text = research_note_text("NASK-rd0010", "Note", "cat-src", "summary");
        fs::write(&source, format!("{text}- [Third](third.md)\n"))?;
        let source_before = fs::read(&source)?;
        let target_dir = vault.docs_dir().join("research/cat-src");
        assert!(!target_dir.exists(), "the category directory starts absent");
        let token = read_doc(&vault, &source.display().to_string())?.version();
        let third = vault.docs_dir().join("third.md");
        let error = super::doc_rename_checked_with_hook_for_test(
            &vault,
            &source.display().to_string(),
            "settled",
            &token,
            &|| fs::remove_file(&third).unwrap(),
        )
        .expect_err("a forward target deleted before the batch aborts the move");
        assert!(
            matches!(error, DocError::ReanchorTargetChanged { .. }),
            "the abort names the forward target: {error:?}"
        );
        assert!(
            target_dir.is_dir(),
            "the destination directory was created under its key before the abort"
        );
        assert_eq!(
            fs::read_dir(&target_dir)?.count(),
            0,
            "the abort wrote no content into the created directory"
        );
        assert_eq!(fs::read(&source)?, source_before, "the source is untouched");
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_base_that_is_a_regular_file_refuses_without_a_write() -> Result<(), Box<dyn Error>> {
        // The declared base names a directory; a regular file wearing the
        // base's name is not one, and creating the destination beneath it
        // fails before any content write.
        let vault = fixture("base-is-file")?;
        let source = write_doc(&vault, "docs/loose.md", "NASK-rd0011", "doc", "Loose");
        let holder = vault.docs_dir().join("knowledge");
        fs::write(&holder, "not a directory\n")?;
        let source_before = fs::read(&source)?;
        let error =
            rename(&vault, &source, "settled").expect_err("a base that is a regular file refuses");
        assert_eq!(fs::read(&source)?, source_before, "the source is untouched");
        assert!(holder.is_file(), "the occupying file is untouched");
        assert_eq!(fs::read_to_string(&holder)?, "not a directory\n");
        assert!(
            !holder.join("settled.md").exists(),
            "nothing landed beneath a regular file: {error}"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_registered_file_renames_within_the_register_before_any_docs_tree_move()
    -> Result<(), Box<dyn Error>> {
        // The register-aware rename keeps a registered file where it lives:
        // the new key is its destination and the docs tree is never touched.
        let vault = fixture("registered")?;
        let path = vault.root.join("README.md");
        let before = "# Readme\n\nBody prose.\n";
        fs::write(&path, before)?;
        let config_path = vault.root.join(".nask/nask.yaml");
        let config = fs::read_to_string(&config_path)?;
        fs::write(
            &config_path,
            format!("{config}managed_paths:\n  README.md: raw\n"),
        )?;
        let token = read_doc(&vault, &path.display().to_string())?.version();
        let landed = doc_rename_checked(&vault, "README.md", "settled", &token)?;
        assert_eq!(landed, vault.root.join("settled.md"));
        assert!(!path.exists(), "the old key's file moved");
        assert_eq!(fs::read_to_string(&landed)?, before);
        let config = fs::read_to_string(&config_path)?;
        assert!(
            config.contains("settled.md"),
            "the new key is declared: {config}"
        );
        assert!(
            !config.contains("README.md"),
            "the old key is removed: {config}"
        );
        assert!(
            !vault.docs_dir().join("settled.md").exists(),
            "nothing landed in the docs tree"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    /// A misplaced document and one linker naming it, at a docs root that is
    /// either a real directory or a symlink to one inside the vault.
    #[cfg(unix)]
    fn misplaced_rehome_fixture(
        leaf: &str,
        symlinked: bool,
    ) -> Result<(Vault, PathBuf, PathBuf), Box<dyn Error>> {
        use std::os::unix::fs::symlink;

        let root = crate::test_support::scratch_path(format!(
            "nask-doc-rename-rehome-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let vault = Vault::init(&root, "NASK")?;
        if symlinked {
            let storage = vault.root.join("storage");
            if fs::symlink_metadata(vault.docs_dir()).is_ok() {
                fs::rename(vault.docs_dir(), &storage)?;
            } else {
                fs::create_dir_all(&storage)?;
            }
            symlink(&storage, vault.docs_dir())?;
        }
        let source = write_doc(&vault, "docs/loose.md", "NASK-rd0012", "doc", "Loose");
        let linker = write_doc_with_links(
            &vault,
            "docs/linker.md",
            "NASK-rd0013",
            "Linker",
            &["[[loose]]"],
        );
        Ok((vault, source, linker))
    }

    #[cfg(unix)]
    #[test]
    fn a_misplaced_document_re_homes_under_either_docs_root_spelling() -> Result<(), Box<dyn Error>>
    {
        // The write path is resolved, the lock key canonical and the graph
        // address the walked spelling: the same re-home lands at the same
        // address and rewrites the same inbound link in both configurations.
        for symlinked in [false, true] {
            let (vault, source, linker) =
                misplaced_rehome_fixture(&format!("rehome-{symlinked}"), symlinked)?;
            let landed = rename(&vault, &source, "settled")?;
            assert_eq!(
                landed,
                vault.docs_dir().join("knowledge/settled.md"),
                "the destination is the type's directory (symlinked: {symlinked})"
            );
            assert!(landed.is_file());
            assert!(!source.exists(), "the misplaced source is gone");
            let linker_text = fs::read_to_string(&linker)?;
            assert!(
                !linker_text.contains("[[loose]]"),
                "the inbound link follows the move (symlinked: {symlinked}): {linker_text}"
            );
            let graph = crate::graph::build_vault_graph(&vault)?;
            assert!(
                graph.dangling_links("docs/linker.md").is_empty(),
                "the rewritten link resolves (symlinked: {symlinked}): {:?}",
                graph.dangling_links("docs/linker.md")
            );
            assert!(
                graph
                    .backlinks("docs/knowledge/settled.md")
                    .iter()
                    .any(|linker_path| linker_path == "docs/linker.md"),
                "the moved document keeps its inbound edge (symlinked: {symlinked}): {:?}",
                graph.backlinks("docs/knowledge/settled.md")
            );
            let _ = fs::remove_dir_all(&vault.root);
        }
        Ok(())
    }
}

#[cfg(test)]
mod rename_identity_tests {
    //! An ADR's number is identity, not a name component the caller types: a
    //! rename welds the number into the destination name, refuses a stem that
    //! carries a marker of its own, and allocates the next free number for a
    //! document that claims none — before the plan, because the allocated
    //! name is an input to the destination address.
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]

    use super::{DocError, adr_number_from_file_name, doc_rename_checked, read_doc};
    use crate::vault::Vault;
    use std::error::Error;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn fixture(leaf: &str) -> Result<Vault, Box<dyn Error>> {
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-rename-identity-{leaf}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        Ok(Vault::init(&root, "NASK")?)
    }

    /// A conformant `adr` document at a vault-relative path, carrying
    /// `number` in its `adr` field when it is given one.
    fn write_adr(vault: &Vault, rel: &str, id: &str, number: Option<&str>, title: &str) -> PathBuf {
        let path = vault.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let field = number.map_or_else(String::new, |number| format!("adr: \"{number}\"\n"));
        fs::write(
            &path,
            format!(
                "---\nid: {id}\ntype: adr\ntitle: \"{title}\"\nstatus: \"proposed\"\n{field}\
                 created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n\
                 # {title}\n\n## Context\n\ncontext\n\n## Decision\n\ndecision\n\n\
                 ## Consequences\n\nconsequences\n"
            ),
        )
        .unwrap();
        path
    }

    fn rename(vault: &Vault, source: &Path, stem: &str) -> Result<PathBuf, DocError> {
        let token = read_doc(vault, &source.display().to_string())
            .unwrap()
            .version();
        doc_rename_checked(vault, &source.display().to_string(), stem, &token)
    }

    #[test]
    fn a_numbered_adr_welds_its_prefix_into_the_new_name() -> Result<(), Box<dyn Error>> {
        let vault = fixture("weld")?;
        let source = write_adr(
            &vault,
            "docs/adr/ADR-0001-a.md",
            "NASK-ri0001",
            Some("ADR-0001"),
            "First decision",
        );
        let before = fs::read_to_string(&source)?;
        let landed = rename(&vault, &source, "b")?;
        assert_eq!(landed, vault.docs_dir().join("adr/ADR-0001-b.md"));
        assert!(!source.exists(), "the source is gone");
        let field_line = "adr: \"ADR-0001\"\n";
        assert!(
            before.contains(field_line),
            "the fixture carries the field: {before}"
        );
        let after = fs::read_to_string(&landed)?;
        assert!(
            after.contains(field_line),
            "the `adr` field is byte-identical: {after}"
        );
        assert_eq!(
            read_doc(&vault, &landed.display().to_string())?
                .field_str("adr")
                .as_deref(),
            Some("ADR-0001")
        );
        // The landed name carries the marker, so the file-name scan reads the
        // number beside the field rather than instead of it.
        let name = landed
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .expect("the landed file has a name");
        assert_eq!(adr_number_from_file_name(name).as_deref(), Some("ADR-0001"));
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_field_borne_number_names_the_destination() -> Result<(), Box<dyn Error>> {
        // The claim survives a marker-less file name: the field is the
        // document's own number and the destination wears it.
        let vault = fixture("field")?;
        let source = write_adr(
            &vault,
            "docs/adr/note.md",
            "NASK-ri0002",
            Some("ADR-0003"),
            "Third decision",
        );
        let landed = rename(&vault, &source, "b")?;
        assert_eq!(landed, vault.docs_dir().join("adr/ADR-0003-b.md"));
        let after = fs::read_to_string(&landed)?;
        assert!(
            after.contains("adr: \"ADR-0003\""),
            "the field is unchanged: {after}"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn an_unnumbered_adr_allocates_the_next_free_number_before_the_plan()
    -> Result<(), Box<dyn Error>> {
        // K3: the allocation runs before the plan, because the allocated name
        // is an input to the destination address. A plan built on the
        // pre-allocation name would leave this linker pointing at a file the
        // move never creates.
        let vault = fixture("allocate")?;
        write_adr(
            &vault,
            "docs/adr/ADR-0005-held.md",
            "NASK-ri0003",
            Some("ADR-0005"),
            "Fifth decision",
        );
        let source = write_adr(
            &vault,
            "docs/adr/note.md",
            "NASK-ri0004",
            None,
            "Sixth decision",
        );
        let linker = vault.docs_dir().join("linker.md");
        fs::write(&linker, "# Linker\n\nsee [[note]]\n")?;
        let landed = rename(&vault, &source, "b")?;
        assert_eq!(landed, vault.docs_dir().join("adr/ADR-0006-b.md"));
        let after = fs::read_to_string(&landed)?;
        assert!(
            after.contains("adr: \"ADR-0006\""),
            "the allocated number is written into the field: {after}"
        );
        let linker_text = fs::read_to_string(&linker)?;
        assert!(
            linker_text.contains("ADR-0006-b"),
            "the plan knew the allocated name: {linker_text}"
        );
        let graph = crate::graph::build_vault_graph(&vault)?;
        assert!(
            graph.dangling_links("docs/linker.md").is_empty(),
            "the rewritten link resolves: {:?}",
            graph.dangling_links("docs/linker.md")
        );
        // The next derived create allocates above the number the rename took.
        let created = super::create_doc(&vault, "adr", "Seventh decision", None)?;
        let created_name = created
            .path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .expect("the created file has a name");
        assert_eq!(
            adr_number_from_file_name(created_name).as_deref(),
            Some("ADR-0007"),
            "the create allocates above the rename's number"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_stem_carrying_the_marker_is_refused() -> Result<(), Box<dyn Error>> {
        let vault = fixture("marker-stem")?;
        let source = write_adr(
            &vault,
            "docs/adr/ADR-0001-a.md",
            "NASK-ri0005",
            Some("ADR-0001"),
            "First decision",
        );
        let before = fs::read_to_string(&source)?;
        let error = rename(&vault, &source, "adr-0007-x")
            .expect_err("a stem carrying the marker is refused");
        let DocError::InvalidStem { reason, .. } = error else {
            panic!("a marker-bearing stem is an `InvalidStem`: {error:?}");
        };
        assert!(
            reason.contains("ADR number marker"),
            "the refusal names the prefix rule: {reason}"
        );
        assert_eq!(
            fs::read_to_string(&source)?,
            before,
            "the source is untouched"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_number_another_document_holds_refuses_before_any_write() -> Result<(), Box<dyn Error>> {
        let vault = fixture("held-number")?;
        write_adr(
            &vault,
            "docs/adr/ADR-0002-held.md",
            "NASK-ri0006",
            Some("ADR-0002"),
            "Second decision",
        );
        let source = write_adr(
            &vault,
            "docs/adr/note.md",
            "NASK-ri0007",
            Some("ADR-0002"),
            "Contested decision",
        );
        let linker = vault.docs_dir().join("linker.md");
        fs::write(&linker, "# Linker\n\nsee [[note]]\n")?;
        let before = fs::read_to_string(&source)?;
        let error =
            rename(&vault, &source, "b").expect_err("a number another document holds refuses");
        assert!(
            error.to_string().contains("ADR-0002"),
            "the refusal names the number: {error}"
        );
        assert!(
            error.to_string().contains("ADR-0002-held"),
            "the refusal names the holder: {error}"
        );
        assert_eq!(
            fs::read_to_string(&source)?,
            before,
            "the source is untouched"
        );
        assert_eq!(
            fs::read_to_string(&linker)?,
            "# Linker\n\nsee [[note]]\n",
            "no inbound link was rewritten"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn an_explicit_adr_path_must_carry_the_documents_own_number() -> Result<(), Box<dyn Error>> {
        let vault = fixture("explicit-adr")?;
        let source = write_adr(
            &vault,
            "docs/adr/ADR-0001-a.md",
            "NASK-ri0010",
            Some("ADR-0001"),
            "First decision",
        );
        let before = fs::read_to_string(&source)?;
        let token = read_doc(&vault, &source.display().to_string())?.version();
        for path in ["docs/adr/custom.md", "docs/adr/ADR-0002-b.md"] {
            let error = super::doc_rename_checked_with_destination(
                &vault,
                &source.display().to_string(),
                None,
                Some(path),
                &token,
            )
            .expect_err("an explicit ADR path must carry the document's own marker");
            let message = error.to_string();
            assert!(
                message.contains("ADR-0001"),
                "{path}: the refusal names the expected marker: {message}"
            );
            assert!(
                message.contains("ADR-"),
                "{path}: the expected welded form is named: {message}"
            );
            assert_eq!(
                fs::read_to_string(&source)?,
                before,
                "{path}: the source is untouched"
            );
            assert!(!vault.root.join(path).exists(), "{path}: nothing landed");
        }

        let landed = super::doc_rename_checked_with_destination(
            &vault,
            &source.display().to_string(),
            None,
            Some("docs/adr/ADR-0001-b.md"),
            &token,
        )?;
        assert_eq!(landed, vault.docs_dir().join("adr/ADR-0001-b.md"));
        assert!(landed.is_file());
        assert!(!source.exists());
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn an_unclaimed_explicit_adr_marker_becomes_the_claim() -> Result<(), Box<dyn Error>> {
        let vault = fixture("explicit-adr-unclaimed")?;
        let source = write_adr(
            &vault,
            "docs/adr/note.md",
            "NASK-ri0011",
            None,
            "Unclaimed decision",
        );
        let token = read_doc(&vault, &source.display().to_string())?.version();
        let error = super::doc_rename_checked_with_destination(
            &vault,
            &source.display().to_string(),
            None,
            Some("docs/adr/custom.md"),
            &token,
        )
        .expect_err("a marker-less explicit path is refused");
        assert!(
            error.to_string().contains("ADR-"),
            "the refusal names the expected welded form: {error}"
        );

        let landed = super::doc_rename_checked_with_destination(
            &vault,
            &source.display().to_string(),
            None,
            Some("docs/adr/ADR-0007-first.md"),
            &token,
        )?;
        assert_eq!(landed, vault.docs_dir().join("adr/ADR-0007-first.md"));
        let after = fs::read_to_string(&landed)?;
        assert!(
            after.contains("adr: \"ADR-0007\"") || after.contains("adr: ADR-0007"),
            "the explicit marker becomes the field claim: {after}"
        );

        let second = write_adr(
            &vault,
            "docs/adr/second.md",
            "NASK-ri0012",
            None,
            "Second unclaimed decision",
        );
        let second_token = read_doc(&vault, &second.display().to_string())?.version();
        let error = super::doc_rename_checked_with_destination(
            &vault,
            &second.display().to_string(),
            None,
            Some("docs/adr/ADR-0007-second.md"),
            &second_token,
        )
        .expect_err("a number another document holds refuses the explicit path");
        assert!(
            error.to_string().contains("ADR-0007-first.md"),
            "the refusal names the holder: {error}"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_marker_bearing_stem_is_refused_for_a_document_of_any_type() -> Result<(), Box<dyn Error>> {
        // A file name that spells an ADR number reserves that number whatever
        // the document's type: the ledger reads the name of every document
        // under the docs tree, so a knowledge document called `adr-0007-x`
        // would hold number 7 and refuse the next ADR that claims it. The
        // rule the surface states is a property of the new stem, so it holds
        // for every type.
        let vault = fixture("marker-stem-any-type")?;
        fs::create_dir_all(vault.docs_dir())?;
        let source = vault.docs_dir().join("note.md");
        fs::write(
            &source,
            super::control_fixtures::plain_doc_text("NASK-ri0009", "Plain Note", None),
        )?;
        let token = read_doc(&vault, &source.display().to_string())?.version();
        let before = fs::read_to_string(&source)?;
        let error = super::doc_rename_checked_inner(
            &vault,
            &source.display().to_string(),
            "adr-0007-x",
            &token,
            &|| {},
            &|_| {},
        )
        .expect_err("a stem carrying the ADR marker is refused for every type");
        let DocError::InvalidStem { reason, .. } = error else {
            panic!("a marker-bearing stem is an `InvalidStem`: {error:?}");
        };
        assert!(
            reason.contains("ADR number marker"),
            "the refusal names the prefix rule: {reason}"
        );
        assert_eq!(
            fs::read_to_string(&source)?,
            before,
            "the source is untouched"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[test]
    fn a_failed_adr_field_write_reports_the_move_it_committed() -> Result<(), Box<dyn Error>> {
        // The allocated number is written into the landed document after the
        // rename has committed. A failure there is a partial effect, not a
        // rejection: the document is at its destination, and a caller told
        // the rename failed would look for a file that is no longer where it
        // was. The field write is the only schema read in the transaction, so
        // a malformed schema fails it after the move and before the
        // confirmation read.
        let vault = fixture("field-write-fails")?;
        let source = write_adr(
            &vault,
            "docs/adr/note.md",
            "NASK-ri0008",
            None,
            "Unnumbered decision",
        );
        let token = read_doc(&vault, &source.display().to_string())?.version();
        let error = super::doc_rename_checked_inner(
            &vault,
            &source.display().to_string(),
            "b",
            &token,
            &|| {},
            &|_landed| {
                fs::write(vault.schema_path(), "doc_types: [unclosed\n").unwrap();
            },
        )
        .expect_err("the field write cannot succeed against a malformed schema");
        let DocError::PartialMove(partial) = error else {
            panic!("a post-rename write failure must report as a partial move: {error:?}");
        };
        assert_eq!(partial.from, source, "the pre-move path is carried");
        assert_eq!(
            partial.to,
            vault.docs_dir().join("adr/ADR-0001-b.md"),
            "the destination is carried"
        );
        assert_eq!(
            partial.completed,
            vec![super::MovePhase::Moved],
            "the move completed; no inbound file was rewritten and a rename writes no \
             destination text"
        );
        assert!(
            partial.committed(),
            "the document is at its destination and the caller needs the retry token"
        );
        assert!(
            partial.to.is_file(),
            "the rename landed before the field write failed"
        );
        let _ = fs::remove_dir_all(&vault.root);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn an_adr_keeps_its_own_number_under_either_docs_root_spelling() -> Result<(), Box<dyn Error>> {
        // The claim ledger walks the docs root, so its paths carry the walked
        // spelling while the source carries its resolved write path. Compared
        // as strings the document holds its own number and the rename refuses
        // itself; compared canonically it keeps it, in both configurations.
        use std::os::unix::fs::symlink;

        for symlinked in [false, true] {
            let root = crate::test_support::scratch_path(format!(
                "nask-doc-rename-identity-symlink-{symlinked}-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            let vault = Vault::init(&root, "NASK")?;
            if symlinked {
                let storage = vault.root.join("storage");
                if fs::symlink_metadata(vault.docs_dir()).is_ok() {
                    fs::rename(vault.docs_dir(), &storage)?;
                } else {
                    fs::create_dir_all(&storage)?;
                }
                symlink(&storage, vault.docs_dir())?;
            }
            let source = write_adr(
                &vault,
                "docs/adr/ADR-0001-a.md",
                "NASK-pro0001",
                Some("ADR-0001"),
                "First decision",
            );
            let landed = rename(&vault, &source, "b")?;
            assert_eq!(
                landed,
                vault.docs_dir().join("adr/ADR-0001-b.md"),
                "the document keeps its own number (symlinked: {symlinked})"
            );
            assert!(!source.exists(), "the source is gone");
            let _ = fs::remove_dir_all(&vault.root);
        }
        Ok(())
    }

    #[test]
    fn no_rename_path_produces_a_marker_less_adr_name() -> Result<(), Box<dyn Error>> {
        // K4: the destination name always wears the number. Every rename
        // path — a numbered source, a field-borne number, an allocation —
        // lands a name the file-name scan reads as an ADR.
        for (leaf, rel, number, id) in [
            (
                "k4-numbered",
                "docs/adr/ADR-0001-a.md",
                Some("ADR-0001"),
                "NASK-ri0008",
            ),
            (
                "k4-field",
                "docs/adr/note.md",
                Some("ADR-0004"),
                "NASK-ri0009",
            ),
            ("k4-allocated", "docs/adr/plain.md", None, "NASK-ri0010"),
        ] {
            let vault = fixture(leaf)?;
            let source = write_adr(&vault, rel, id, number, "Decision");
            let landed = rename(&vault, &source, "settled")?;
            let name = landed
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .expect("the landed file has a name");
            assert!(
                adr_number_from_file_name(name).is_some(),
                "the landed name carries its marker: {name}"
            );
            assert_ne!(name, "settled.md", "no plain slug survives the weld");
            let _ = fs::remove_dir_all(&vault.root);
        }
        Ok(())
    }
}

#[cfg(test)]
mod import_candidate_tests {
    //! `import_candidates` enumerates the files an import can land: the
    //! unimported docs-tree Markdown plus the register-route Markdown that
    //! passes the entry boundary and is not already registered.
    #![expect(
        clippy::unwrap_used,
        reason = "tests exercise failure paths and unwrap freely"
    )]

    use super::{ImportRoute, create_doc, import_candidates, resolve_import};
    use crate::vault::Vault;
    use std::fs;

    fn vault_fixture() -> Vault {
        let root = crate::test_support::scratch_path(format!(
            "nask-doc-import-candidates-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        Vault::init(&root, "NASK").unwrap()
    }

    #[test]
    fn candidates_cover_unimported_docs_and_unregistered_root_markdown() {
        let vault = vault_fixture();
        let imported = create_doc(&vault, "doc", "Imported", None).unwrap();
        fs::create_dir_all(vault.docs_dir()).unwrap();
        fs::write(vault.docs_dir().join("plain.md"), "# Plain\n\nbody\n").unwrap();
        fs::write(
            vault.docs_dir().join("broken.md"),
            "---\ntitle: [unclosed\n",
        )
        .unwrap();
        fs::write(
            vault.docs_dir().join("retired.md"),
            "---\nid: NASK-ret001\ntype: bug-report\ntitle: Retired\n\
             created: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\n---\n\n# Retired\n",
        )
        .unwrap();
        fs::write(vault.root.join("README.md"), "# Readme\n\nbody\n").unwrap();
        fs::create_dir_all(vault.root.join("notes")).unwrap();
        fs::write(vault.root.join("notes/guide.md"), "# Guide\n\nbody\n").unwrap();
        fs::write(vault.root.join("notes/skip.txt"), "not markdown").unwrap();
        fs::create_dir_all(vault.root.join(".github")).unwrap();
        fs::write(
            vault.root.join(".github/CONTRIBUTING.md"),
            "# Contributing\n\nbody\n",
        )
        .unwrap();
        fs::write(vault.root.join("REGISTERED.md"), "# Registered\n\nbody\n").unwrap();
        let config_path = vault.root.join(".nask/nask.yaml");
        let mut config = fs::read_to_string(&config_path).unwrap();
        if !config.ends_with('\n') {
            config.push('\n');
        }
        config.push_str("managed_paths:\n  REGISTERED.md: raw\n");
        fs::write(&config_path, config).unwrap();
        crate::issue::create_issue(&vault, "An issue", None).unwrap();

        let candidates = import_candidates(&vault).unwrap();
        assert_eq!(
            candidates,
            vec![
                ".github/CONTRIBUTING.md".to_string(),
                "README.md".to_string(),
                "docs/plain.md".to_string(),
                "notes/guide.md".to_string(),
            ],
            "only unimported docs-tree files and register-route candidates are offered"
        );
        let imported_path = crate::graph::vault_relative_path(&vault, &imported.path);
        assert!(
            !candidates.contains(&imported_path),
            "an imported doc is not a candidate: {candidates:?}"
        );
        for candidate in &candidates {
            let target = resolve_import(&vault, candidate).unwrap();
            let expected = if candidate.starts_with("docs/") {
                ImportRoute::Frontmatter
            } else {
                ImportRoute::Register
            };
            assert_eq!(target.route, expected, "{candidate}");
        }
        let _ = fs::remove_dir_all(&vault.root);
    }
}
