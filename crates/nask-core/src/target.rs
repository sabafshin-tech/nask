// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Shared target resolution and managed-surface policy.
//!
//! A [`Target`] is the stable core-library representation used by later read
//! and edit operations. Resolution is deliberately separate from the CLI and
//! MCP layers: one precedence serves every surface — explicit path, live
//! issue id, archived issue id, doc frontmatter id, unique doc stem — and
//! same-rank collisions are loud. [`resolve_doc`] is the same order for a
//! surface that serves documents, refusing a resolution of another kind by
//! name instead of ranking a different candidate first.
//! The registry in this module is also the single policy surface for fields
//! and body sections that generic editors must not mutate.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_yaml::Value;
use thiserror::Error;

use crate::archive;
use crate::doc;
use crate::issue;
use crate::parse::{self, Document};
use crate::schema::{self, DocSchema, FieldKind};
use crate::vault::Vault;

struct ManagedSectionSpec {
    name: &'static str,
    section: ManagedSection,
    docs: bool,
    issues: bool,
}

const MANAGED_SECTION_SPECS: &[ManagedSectionSpec] = &[
    ManagedSectionSpec {
        name: "History",
        section: ManagedSection::History,
        docs: true,
        issues: true,
    },
    ManagedSectionSpec {
        name: "Comments",
        section: ManagedSection::Comments,
        docs: true,
        issues: true,
    },
    ManagedSectionSpec {
        name: "Related",
        section: ManagedSection::Related,
        docs: true,
        issues: true,
    },
    ManagedSectionSpec {
        name: "Subtasks",
        section: ManagedSection::Subtasks,
        docs: false,
        issues: true,
    },
];

const DOC_SCHEMA_FIELDS: &[&str] = &["type", "title"];
const ISSUE_AUTO_FIELDS: &[&str] = &["created_at", "updated_at"];

/// The kind of content addressed by a [`Target`].
///
/// The wire tokens are the agent-facing vocabulary:
/// `doc | issue | archived | plain` — never the internal Rust variant
/// names. [`Self::wire_name`] is the single source for prose surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, schemars::JsonSchema)]
pub enum TargetKind {
    /// A parsed and schema-conformant Markdown document under `docs/`.
    #[serde(rename = "doc")]
    ImportedDoc,
    /// A parsed issue stored as Markdown under `issues/`.
    #[serde(rename = "issue")]
    LiveIssue,
    /// An issue stored in an archive JSONL record.
    #[serde(rename = "archived")]
    ArchivedIssue,
    /// Markdown that has not been imported as a Nask document or issue.
    #[serde(rename = "plain")]
    PlainMarkdown,
}

impl TargetKind {
    /// The stable lowercase wire token (`doc | issue | archived | plain`)
    /// shared by the JSON DTOs and the human-facing surfaces (one
    /// vocabulary across transports).
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::ImportedDoc => "doc",
            Self::LiveIssue => "issue",
            Self::ArchivedIssue => "archived",
            Self::PlainMarkdown => "plain",
        }
    }

    /// The user-facing noun phrase for this kind, used by the refusals
    /// that name what a reference actually resolved to.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::ImportedDoc => "a doc",
            Self::LiveIssue => "a live issue",
            Self::ArchivedIssue => "an archived issue",
            Self::PlainMarkdown => "a plain Markdown file",
        }
    }
}

/// A resolved content target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// An imported doc, a nask document under `docs/` or declared in the
    /// `managed_paths:` register. `id` is the frontmatter id when the
    /// document carries one; a registered file has none — its register
    /// entry is its address.
    ImportedDoc {
        /// The doc file's path under the vault.
        path: PathBuf,
        /// The frontmatter `id` of the doc, when it carries one.
        id: Option<String>,
    },
    /// A live issue and its frontmatter id.
    LiveIssue {
        /// The issue file's path under the vault.
        path: PathBuf,
        /// The frontmatter `id` of the issue.
        id: String,
    },
    /// An archived issue and the JSONL file containing its effective record.
    ArchivedIssue {
        /// The frontmatter `id` of the archived issue.
        id: String,
        /// The archive JSONL file holding the record.
        archive_path: PathBuf,
    },
    /// An unimported or schema-free Markdown file.
    PlainMarkdown {
        /// The file's path.
        path: PathBuf,
    },
}

impl Target {
    /// Return the target kind.
    #[must_use]
    pub const fn kind(&self) -> TargetKind {
        match self {
            Self::ImportedDoc { .. } => TargetKind::ImportedDoc,
            Self::LiveIssue { .. } => TargetKind::LiveIssue,
            Self::ArchivedIssue { .. } => TargetKind::ArchivedIssue,
            Self::PlainMarkdown { .. } => TargetKind::PlainMarkdown,
        }
    }

    /// Return the canonical path represented by this target.
    ///
    /// For an archived issue this is the archive JSONL path, not a
    /// materialized Markdown path.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::ImportedDoc { path, .. }
            | Self::LiveIssue { path, .. }
            | Self::PlainMarkdown { path } => path,
            Self::ArchivedIssue { archive_path, .. } => archive_path,
        }
    }

    /// Return the stable frontmatter or archive id when this target has one.
    ///
    /// A registered document has none: the register entry is its address,
    /// so its identity is its path.
    #[must_use]
    pub fn identifier(&self) -> Option<&str> {
        match self {
            Self::ImportedDoc { id, .. } => id.as_deref(),
            Self::LiveIssue { id, .. } | Self::ArchivedIssue { id, .. } => Some(id),
            Self::PlainMarkdown { .. } => None,
        }
    }

    /// The protection context of this target in `vault`: its kind, and
    /// whether the vault's `managed_paths:` register declares its path.
    ///
    /// Membership is a verbatim lookup of the path's vault-relative,
    /// `/`-separated form in the register. The loader compares keys
    /// exactly, so a key spelled with a different case than the file is a
    /// finding rather than a member, and a configuration that cannot be
    /// read declares nothing.
    #[must_use]
    pub fn protection_context(&self, vault: &Vault) -> ProtectionContext {
        context_for_path(vault, self.kind(), self.path())
    }
}

/// The protection context of a file the caller holds by kind and path,
/// for seams that reach the file system without a [`Target`] (the doc
/// body writers, the CLI porcelain).
#[must_use]
pub fn context_for_path(vault: &Vault, kind: TargetKind, path: &Path) -> ProtectionContext {
    ProtectionContext::new(kind, register_membership(vault, path))
}

/// Whether `vault`'s register declares `path`.
///
/// The path may be absolute or vault-relative; both spellings name the
/// same key. A configuration that cannot be read declares nothing.
///
/// A caller that asks this question for many paths — a move's per-node
/// account — takes [`RegisterSnapshot`] instead and asks it once per
/// command.
#[must_use]
pub fn register_membership(vault: &Vault, path: &Path) -> RegisterMembership {
    RegisterSnapshot::load(vault).membership(vault, path)
}

/// The number of `nask.yaml` reads this thread has performed through
/// the shared config-read boundary ([`crate::config::read_text`] and the
/// lossy reader the register helpers share) — the seam for tests that
/// pin how often the register helpers open the file.
///
/// It counts every accessor that reaches the boundary, whoever calls it.
/// It does not count a read that bypasses that boundary —
/// [`crate::doc::load_schema`] opens the same file directly — and it
/// says nothing about transport pre-resolution, which runs before the
/// transaction window opens.
#[cfg(test)]
pub(crate) fn register_read_count() -> usize {
    crate::config::config_read_count()
}

/// The vault's `managed_paths:` register, read and parsed once for one
/// command.
///
/// A command that asks register membership for many paths — the move
/// planner asks once per graph node and once per candidate at report
/// emission — takes this snapshot instead of re-reading and re-parsing
/// `nask.yaml` for every question. It is deliberately not a process-wide
/// cache: a new command loads its own snapshot, so a configuration edited
/// between commands is never answered from stale state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegisterSnapshot {
    register: crate::config::ManagedPaths,
    placement: crate::config::PlacementTable,
}

impl RegisterSnapshot {
    /// Read the vault's register once.
    #[must_use]
    pub fn load(vault: &Vault) -> Self {
        let text = crate::config::read_text(vault).unwrap_or_default();
        Self {
            register: crate::config::managed_paths_register(&text),
            placement: crate::config::PlacementTable::from_text(vault.docs_dir(), &text),
        }
    }

    /// The command's placement table: the declared per-type directories,
    /// answered from the same config read that produced the register.
    #[must_use]
    pub const fn placement(&self) -> &crate::config::PlacementTable {
        &self.placement
    }

    /// Whether the snapshot's register declares `path`. The path may be
    /// absolute or vault-relative; both spellings name the same key.
    #[must_use]
    pub fn membership(&self, vault: &Vault, path: &Path) -> RegisterMembership {
        if self.register.is_empty() {
            return RegisterMembership::Unregistered;
        }
        match register_key(vault, path) {
            Some(key) if self.register.get(&key).is_some() => RegisterMembership::Registered,
            _ => RegisterMembership::Unregistered,
        }
    }

    /// The protection context of a file the command holds by kind and
    /// path, answered from this snapshot — the batch form of
    /// [`context_for_path`].
    #[must_use]
    pub fn context(&self, vault: &Vault, kind: TargetKind, path: &Path) -> ProtectionContext {
        ProtectionContext::new(kind, self.membership(vault, path))
    }

    /// Whether the snapshot's register declares `key` verbatim — the
    /// declaration half of the resolvability rule, without the filesystem
    /// walk.
    #[must_use]
    pub fn declares(&self, key: &str) -> bool {
        self.register.get(key).is_some()
    }

    /// The declared type of the register entry for `path`, verbatim.
    ///
    /// No resolvability check and no fallback type: a registered path
    /// takes its entry's type even when the schema no longer knows it, so
    /// the unknown type is reported rather than guessed.
    #[must_use]
    pub fn declared_type(&self, vault: &Vault, path: &Path) -> Option<&str> {
        let key = register_key(vault, path)?;
        self.register
            .get(&key)
            .map(|entry| entry.declared_type.as_str())
    }

    /// The declared entries, in register order.
    #[must_use]
    pub fn entries(&self) -> &[crate::config::ManagedPathEntry] {
        self.register.entries()
    }
}

/// Whether the vault's register declares the file a caller's reference
/// names: an absolute path inside the vault, a vault-relative path, or a
/// `./`-qualified path input. A bare stem is not a register key — the
/// register names paths — so stemming stays the resolver's concern.
#[must_use]
pub fn registered_reference(vault: &Vault, reference: &str) -> bool {
    let normalized = reference.strip_prefix("./").unwrap_or(reference);
    matches!(
        register_membership(vault, Path::new(normalized)),
        RegisterMembership::Registered
    )
}

/// The register key form of `path`: vault-root-relative, `/`-separated.
/// `None` when an absolute path lies outside the vault root.
///
/// Both sides of the comparison are reduced with
/// [`crate::vault::comparison_form`], the form the register loader compares
/// with, so the loader and this context cannot disagree about which key a
/// path maps to. A relative path is joined to the vault root first: the
/// register stores vault-relative keys, and a `./` prefix is not part of
/// one.
pub(crate) fn register_key(vault: &Vault, path: &Path) -> Option<String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        vault.root.join(path)
    };
    let relative = crate::vault::comparison_form(&absolute)
        .strip_prefix(crate::vault::comparison_form(&vault.root))
        .ok()?
        .to_path_buf();
    Some(
        relative
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/"),
    )
}

/// A candidate shown when resolution is ambiguous.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetCandidate {
    /// The candidate's kind.
    pub kind: TargetKind,
    /// The canonical source path.
    pub path: PathBuf,
    /// The candidate id, when it has one.
    pub identifier: Option<String>,
}

/// Errors from target resolution and protected-range calculation.
#[derive(Debug, Error)]
pub enum TargetError {
    /// A filesystem operation failed.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// The input names a path outside the vault or a rejected storage area.
    #[error("invalid target path: {0}")]
    InvalidPath(String),
    /// No target matched the input.
    #[error("target not found: {0}")]
    NotFound(String),
    /// More than one same-rank target matched the input. Every candidate
    /// is named in deterministic path order, so the caller can address
    /// one explicitly.
    #[error(
        "ambiguous target {input:?}: {}",
        candidate_list(candidates, vault_root)
    )]
    Ambiguous {
        /// The original user input.
        input: String,
        /// Matching candidates in deterministic path order.
        candidates: Vec<TargetCandidate>,
        /// The vault root the candidate paths are projected against.
        vault_root: PathBuf,
    },
    /// The input resolved, but not to a doc. A doc-scoped surface
    /// resolves through the shared precedence and then refuses by name;
    /// it never re-orders the candidates to find one of its own kind.
    #[error("{input:?} is outside the {family} family: {} at {}", found.describe(), path.display())]
    WrongKind {
        /// The original user input.
        input: String,
        /// The family the surface serves.
        family: Family,
        /// The kind the input actually resolved to.
        found: TargetKind,
        /// The resolved path, vault-relative when it could be expressed
        /// that way.
        path: PathBuf,
    },
    /// A source document could not be classified safely.
    #[error("target source error: {0}")]
    Source(String),
}

/// Render candidates as `path (id)` entries, comma-separated, in the
/// deterministic order the resolver produced.
fn candidate_list(candidates: &[TargetCandidate], vault_root: &Path) -> String {
    candidates
        .iter()
        .map(|candidate| {
            let path = crate::graph::vault_relative_from_root(vault_root, &candidate.path);
            match &candidate.identifier {
                Some(identifier) => format!("{path} ({identifier})"),
                None => path,
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The class of a frontmatter field for generic read/edit operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldClass {
    /// The field identifies the target and is never generic-editable.
    Identity,
    /// The field is maintained by Nask's canonical writers.
    Auto,
    /// The field belongs to issue lifecycle or graph/workflow state.
    IssueWorkflow,
    /// The field is declared by a doc schema or template contract.
    DocSchemaTemplate,
    /// The field is user-owned passthrough data.
    Custom,
}

/// A body section owned by a dedicated Nask operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagedSection {
    /// Append-only write history.
    History,
    /// Threaded YAML comments.
    Comments,
    /// Tool-managed related links.
    Related,
    /// Issue checklist state.
    Subtasks,
}

/// Whether a vault's `managed_paths:` register declares the target's path.
///
/// The register names repository Markdown files nask manages where they
/// live. Membership is a property of the path, not of the target kind: the
/// same path is a member from the moment its entry exists, whatever the
/// resolver currently classifies it as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RegisterMembership {
    /// The register declares the target's path.
    Registered,
    /// The register does not declare the target's path.
    Unregistered,
}

/// What decides a target's protection: its kind and its register
/// membership.
///
/// Protection follows authorship. A register entry was authored by the
/// repository, not by nask, so it owns no managed section and no
/// frontmatter — its protected set is empty whatever its kind. Plain
/// Markdown owns nothing for the same reason. Both facts are required to
/// answer a protection question, so the only constructor takes both: no
/// caller can answer one from a kind alone or from a membership alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProtectionContext {
    kind: TargetKind,
    register: RegisterMembership,
}

impl ProtectionContext {
    /// Build the context from the two facts that decide protection.
    #[must_use]
    pub const fn new(kind: TargetKind, register: RegisterMembership) -> Self {
        Self { kind, register }
    }

    /// The target kind.
    #[must_use]
    pub const fn kind(self) -> TargetKind {
        self.kind
    }

    /// The register membership.
    #[must_use]
    pub const fn register(self) -> RegisterMembership {
        self.register
    }

    /// Whether the register declares the target's path.
    #[must_use]
    pub const fn is_registered(self) -> bool {
        matches!(self.register, RegisterMembership::Registered)
    }

    /// Whether this context owns nask-managed body sections.
    ///
    /// Only an unregistered structured target owns them: a register entry
    /// is repository-authored, and plain Markdown is not a nask document.
    /// Protected-range resolution, the section classifier, the managed-span
    /// builder and the read compaction all read this one answer, so the
    /// empty set cannot drift between the seams that must agree.
    #[must_use]
    pub const fn owns_managed_sections(self) -> bool {
        matches!(self.register, RegisterMembership::Unregistered)
            && !matches!(self.kind, TargetKind::PlainMarkdown)
    }
}

/// The shared managed-field and managed-section registry.
#[derive(Debug, Clone, Copy, Default)]
pub struct ManagedRegistry;

/// The process-wide immutable registry used by the pure classification APIs.
pub const MANAGED_REGISTRY: ManagedRegistry = ManagedRegistry;

impl ManagedRegistry {
    /// Classify a field for a target kind.
    #[must_use]
    pub fn classify_field(self, kind: TargetKind, name: &str) -> FieldClass {
        classify_field_impl(kind, name)
    }

    /// Classify a body section for a target's protection context.
    #[must_use]
    pub fn classify_section(
        self,
        context: ProtectionContext,
        title: &str,
    ) -> Option<ManagedSection> {
        classify_section_impl(context, title)
    }
}

/// The protected range category returned by [`protected_ranges`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtectedRangeKind {
    /// One opening or closing frontmatter fence line.
    FrontmatterFence,
    /// One managed top-level frontmatter field line.
    FrontmatterField(String),
    /// One managed body section, including its heading and descendants.
    Section(ManagedSection),
}

/// One half-open byte range that generic edit operations must treat as
/// read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedRange {
    /// Inclusive byte offset in the complete Markdown text.
    pub start: usize,
    /// Exclusive byte offset in the complete Markdown text.
    pub end: usize,
    /// Why the range is protected.
    pub kind: ProtectedRangeKind,
}

impl ProtectedRange {
    /// Whether this range overlaps another half-open byte range.
    #[must_use]
    pub const fn overlaps(&self, start: usize, end: usize) -> bool {
        if start == end {
            self.start <= start && start < self.end
        } else {
            self.start < end && start < self.end
        }
    }
}

/// Resolve an input using the shared deterministic precedence rules.
///
/// The one precedence, applied by every surface: an explicit path (hard — a
/// path is a path, and it is never reduced to a name), then a live issue
/// id, then an archived issue id, then a doc frontmatter id, then a unique
/// doc stem over one candidate set (docs-tree documents and resolvable
/// register keys at any depth). Same-rank candidates are rejected instead
/// of depending on filesystem iteration order.
///
/// # Errors
///
/// Returns [`TargetError::InvalidPath`] for unsafe paths,
/// [`TargetError::Ambiguous`] for same-rank collisions, and
/// [`TargetError::NotFound`] when no target exists.
pub fn resolve(vault: &Vault, input: &str) -> Result<Target, TargetError> {
    resolve_family(vault, input, Family::Any, None)
}

/// [`resolve`] answered from the command's register snapshot: one command
/// that resolves many paths — a move's inbound set — reads `nask.yaml`
/// once, because the path leg's register question is answered from the
/// snapshot instead of a fresh read per file.
///
/// # Errors
///
/// The errors of [`resolve`].
pub fn resolve_with(
    vault: &Vault,
    input: &str,
    register: &RegisterSnapshot,
) -> Result<Target, TargetError> {
    resolve_family(vault, input, Family::Any, Some(register))
}

/// Which target kinds a surface serves. The precedence order never
/// changes with the family — only which candidates are eligible at each
/// rank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Every target kind (the kind-agnostic surfaces).
    Any,
    /// The doc family: a document whose canonical path is inside the docs
    /// tree, or a repository file the vault's `managed_paths:` register
    /// declares.
    Doc,
    /// The issue family: live and archived records.
    Issue,
}

impl std::fmt::Display for Family {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Any => "target",
            Self::Doc => "doc",
            Self::Issue => "issue",
        })
    }
}

/// Resolve an input for a surface that serves documents.
///
/// The precedence order is the shared one; the doc family decides
/// *eligibility inside each rank*. A reference a doc legitimately holds
/// is therefore never denied by a higher-ranked candidate the surface
/// would refuse: the refused candidate is skipped, the rank is not
/// re-ordered, and no different name is tried. A reference that names
/// only a non-doc is refused by name ([`TargetError::WrongKind`]).
///
/// # Errors
///
/// The errors of [`resolve`], plus [`TargetError::WrongKind`] when the
/// input resolves only to an issue or to Markdown outside the docs tree.
pub fn resolve_doc(vault: &Vault, input: &str) -> Result<Target, TargetError> {
    resolve_in_family(vault, input, Family::Doc)
}

/// [`resolve_doc`] answered from the command's register snapshot: the
/// doc-scoped twin of [`resolve_with`], for a command that also resolves
/// its inbound files.
///
/// # Errors
///
/// The errors of [`resolve_doc`].
pub fn resolve_doc_with(
    vault: &Vault,
    input: &str,
    register: &RegisterSnapshot,
) -> Result<Target, TargetError> {
    resolve_in_family_with(vault, input, Family::Doc, Some(register))
}

/// Resolve an input for a surface that serves issues.
///
/// The mirror of [`resolve_doc`]: the shared precedence order, with the
/// issue family deciding eligibility inside each rank. A reference that
/// names only a document or plain Markdown is refused by name.
///
/// # Errors
///
/// The errors of [`resolve`], plus [`TargetError::WrongKind`] when the
/// input resolves only to a target outside the issue family.
pub fn resolve_issue(vault: &Vault, input: &str) -> Result<Target, TargetError> {
    resolve_in_family(vault, input, Family::Issue)
}

/// One typed surface's resolution: the family-scoped ranks, then — on a
/// miss — the kind-agnostic resolution so a reference that names another
/// kind is refused by name instead of reported as missing.
fn resolve_in_family(vault: &Vault, input: &str, family: Family) -> Result<Target, TargetError> {
    resolve_in_family_with(vault, input, family, None)
}

/// [`resolve_in_family`] answered from the command's register snapshot: the
/// path leg's register question costs no `nask.yaml` read.
fn resolve_in_family_with(
    vault: &Vault,
    input: &str,
    family: Family,
    register: Option<&RegisterSnapshot>,
) -> Result<Target, TargetError> {
    match resolve_family(vault, input, family, register) {
        Ok(target) => Ok(target),
        Err(error @ (TargetError::NotFound(_) | TargetError::Source(_))) => {
            // Nothing in the family matched. A skipped miss is a miss too:
            // when nothing else answers, its own error (naming the files
            // the scan could not classify) stands.
            match resolve_family(vault, input, Family::Any, register) {
                Ok(target) if target_in_family(family, vault, &target) => Ok(target),
                Ok(target) => Err(TargetError::WrongKind {
                    input: input.to_string(),
                    family,
                    found: target.kind(),
                    path: PathBuf::from(crate::graph::vault_relative_path(vault, target.path())),
                }),
                Err(_) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

fn resolve_family(
    vault: &Vault,
    input: &str,
    family: Family,
    register: Option<&RegisterSnapshot>,
) -> Result<Target, TargetError> {
    validate_input(input)?;

    if let Some(target) = resolve_direct_path(vault, input, family, register)? {
        return Ok(target);
    }
    // The path leg is hard: a path resolves exactly one file or nothing.
    // It is never reinterpreted against the docs tree and never reduced to
    // a bare name — one spelling names one file, and a miss stays a miss.
    if is_path_shaped(input) {
        return Err(TargetError::NotFound(input.to_string()));
    }

    let name = lookup_name(input);
    if name.is_empty() {
        return Err(TargetError::NotFound(input.to_string()));
    }

    // A suffix means the input names a file, not an id: `ID.md` is the
    // file and `ID` is the issue. The issue ranks therefore run for the
    // suffix-less spelling alone — an id never carries a file suffix, and
    // a suffix may not reach the issue's prefix rank either.
    let stem = stem_name(&name);
    let file_spelling = stem != name;
    // Issue ids are not doc addresses: a doc surface skips those ranks
    // entirely rather than ranking a candidate it must then refuse. A doc
    // scan never answers an issue surface either.
    if family != Family::Doc && !file_spelling {
        let candidates = live_issue_candidates(vault, &name)?;
        if !candidates.is_empty() {
            return finish_candidates(vault, input, candidates);
        }
        let candidates = archived_issue_candidates(vault, &name, None)?;
        if !candidates.is_empty() {
            return finish_candidates(vault, input, candidates);
        }
    }

    if family == Family::Issue {
        return Err(TargetError::NotFound(input.to_string()));
    }

    // A bare name is ONE stem tier: with or without a `.md` suffix it is
    // reduced to its stem and resolved against one candidate set. The
    // suffix-less spelling alone reaches the frontmatter-id rank.
    let id_needle = (!file_spelling).then_some(name.as_str());
    let lookup = doc_lookup(vault, id_needle, stem, family)?;
    if lookup.candidates.is_empty() && !lookup.skipped.is_empty() {
        // An unreadable document must not become an unaddressable one
        // without anyone noticing: the miss names what it could not
        // classify, and why.
        return Err(TargetError::Source(format!(
            "no address matches {input:?}; skipped {} unreadable document(s): {}",
            lookup.skipped.len(),
            skip_list(vault, &lookup.skipped),
        )));
    }
    finish_candidates(vault, input, lookup.candidates)
}

/// Whether the input is an explicit path: absolute, or qualified with a
/// path separator / a `./` prefix. Such an input never reaches the name
/// ranks.
fn is_path_shaped(input: &str) -> bool {
    let path = Path::new(input.split_once('#').map_or(input, |(path, _)| path));
    path.is_absolute() || input.contains('/')
}

/// Render the recorded skips for a miss — bounded, so a systematically
/// unreadable tree cannot produce an unbounded message.
fn skip_list(vault: &Vault, skipped: &[(PathBuf, String)]) -> String {
    const SHOWN: usize = 5;
    let mut lines: Vec<String> = skipped
        .iter()
        .take(SHOWN)
        .map(|(path, reason)| {
            format!(
                "{}: {reason}",
                crate::graph::vault_relative_path(vault, path)
            )
        })
        .collect();
    if let Some(rest) = skipped.len().checked_sub(SHOWN).filter(|rest| *rest > 0) {
        lines.push(format!("and {rest} more"));
    }
    lines.join("; ")
}

/// Whether a resolved target belongs to the doc family: a document whose
/// canonical path is inside the docs tree, or a repository file the
/// vault's `managed_paths:` register declares and the resolver can place.
/// Both doc kinds are contained — a `docs/` entry that canonicalises
/// outside the tree (a symlink into `issues/` or `notes/`) is not a doc,
/// so no doc surface can address, rename or trash it.
fn target_in_family(family: Family, vault: &Vault, target: &Target) -> bool {
    match family {
        Family::Any => true,
        Family::Doc => is_doc_target(vault, target),
        Family::Issue => matches!(
            target.kind(),
            TargetKind::LiveIssue | TargetKind::ArchivedIssue
        ),
    }
}

fn is_doc_target(vault: &Vault, target: &Target) -> bool {
    candidate_in_family(Family::Doc, vault, target.kind(), target.path())
}

/// Whether a resolved path belongs to the doc family. The ONE containment
/// predicate the doc surfaces share: a resolved target is contained when
/// its kind is a doc kind and this returns true, and a surface holding only
/// a kind and a path (the doc-scoped read alias) applies it directly.
///
/// The docs tree and the register are the two homes of a doc: a path is a
/// doc path when it sits under the docs root **or** when it is a resolvable
/// register key. A stale key names no file — the loader reports it — so it
/// adds no doc path and can make no name ambiguous.
#[must_use]
pub fn is_doc_path(vault: &Vault, path: &Path) -> bool {
    if path.starts_with(canonical_docs_root(vault)) {
        return true;
    }
    register_key(vault, path).is_some_and(|key| crate::config::managed_path_resolvable(vault, &key))
}

/// Whether a resolvable candidate of `kind` at `path` belongs to `family`.
/// The one family gate: the resolver's ranks and the doc-only filter use
/// it, so a register key cannot be a candidate on one leg and refused on
/// the next.
fn candidate_in_family(family: Family, vault: &Vault, kind: TargetKind, path: &Path) -> bool {
    match family {
        Family::Any => true,
        Family::Doc => {
            matches!(kind, TargetKind::ImportedDoc | TargetKind::PlainMarkdown)
                && is_doc_path(vault, path)
        }
        Family::Issue => matches!(kind, TargetKind::LiveIssue | TargetKind::ArchivedIssue),
    }
}

/// Classify a field using the static shared registry.
#[must_use]
pub fn classify_field(kind: TargetKind, name: &str) -> FieldClass {
    MANAGED_REGISTRY.classify_field(kind, name)
}

fn classify_field_impl(kind: TargetKind, name: &str) -> FieldClass {
    if name == "id" && kind != TargetKind::PlainMarkdown {
        return FieldClass::Identity;
    }
    match kind {
        TargetKind::ImportedDoc => {
            if schema::AUTO_FIELDS.contains(&name) {
                FieldClass::Auto
            } else if DOC_SCHEMA_FIELDS.contains(&name)
                || schema::builtin_schema()
                    .doc_types
                    .values()
                    .any(|doc_type| doc_type.fields.contains_key(name))
            {
                FieldClass::DocSchemaTemplate
            } else {
                FieldClass::Custom
            }
        }
        TargetKind::LiveIssue | TargetKind::ArchivedIssue => {
            if ISSUE_AUTO_FIELDS.contains(&name) {
                FieldClass::Auto
            } else if issue::RESERVED_ISSUE_KEYS.contains(&name) {
                FieldClass::IssueWorkflow
            } else {
                FieldClass::Custom
            }
        }
        TargetKind::PlainMarkdown => FieldClass::Custom,
    }
}

/// Classify a field with the resolved doc's effective schema applied.
///
/// This supplements [`classify_field`] for per-vault `doc_types:` fields;
/// nested `params.*` and `custom.*` names remain custom unless the literal
/// top-level key is declared by the effective schema.
///
/// # Errors
///
/// Returns [`TargetError::Source`] when the target cannot be re-read or its
/// effective schema cannot be loaded.
pub fn classify_field_for(
    vault: &Vault,
    target: &Target,
    name: &str,
) -> Result<FieldClass, TargetError> {
    let static_class = classify_field(target.kind(), name);
    if target.kind() != TargetKind::ImportedDoc
        || matches!(static_class, FieldClass::Identity | FieldClass::Auto)
    {
        return Ok(static_class);
    }
    // A registered document carries no frontmatter fields: its declared
    // type comes from the register entry and its field inventory is
    // empty. Refining a name against the doc schema would answer a
    // question the target does not have.
    if target.protection_context(vault).is_registered() {
        return Ok(static_class);
    }
    let document = Document::parse_file(target.path())
        .map_err(|error| TargetError::Source(error.to_string()))?;
    let doc_type = document
        .frontmatter
        .as_ref()
        .and_then(|frontmatter| frontmatter.get(Value::String("type".to_string())))
        .and_then(Value::as_str)
        .unwrap_or("doc");
    let schema = doc::load_schema(vault).map_err(|error| TargetError::Source(error.to_string()))?;
    Ok(classify_doc_field_with_schema(
        &schema,
        doc_type,
        name,
        static_class,
    ))
}

/// Classify a doc field against the vault's effective schema from a
/// document's in-memory text.
///
/// This is [`classify_field_for`] for a caller that already holds the
/// document text: the declared `type` is read from the frontmatter,
/// defaulting to `doc`, and the effective schema is applied to the
/// static classification.
///
/// # Errors
///
/// Returns [`TargetError::Source`] when the frontmatter cannot be parsed
/// or the effective schema cannot be loaded.
pub(crate) fn classify_field_for_doc_text(
    vault: &Vault,
    text: &str,
    name: &str,
) -> Result<FieldClass, TargetError> {
    let static_class = classify_field(TargetKind::ImportedDoc, name);
    if matches!(static_class, FieldClass::Identity | FieldClass::Auto) {
        return Ok(static_class);
    }
    let (frontmatter, _) =
        parse::parse_frontmatter(text).map_err(|error| TargetError::Source(error.to_string()))?;
    let doc_type = frontmatter
        .as_ref()
        .and_then(|frontmatter| frontmatter.get(Value::String("type".to_string())))
        .and_then(Value::as_str)
        .unwrap_or("doc");
    let schema = doc::load_schema(vault).map_err(|error| TargetError::Source(error.to_string()))?;
    Ok(classify_doc_field_with_schema(
        &schema,
        doc_type,
        name,
        static_class,
    ))
}

/// Refine a doc field's static classification with the effective
/// schema's declaration for the document's type.
#[must_use]
fn classify_doc_field_with_schema(
    schema: &DocSchema,
    doc_type: &str,
    name: &str,
    static_class: FieldClass,
) -> FieldClass {
    match schema
        .doc_types
        .get(doc_type)
        .and_then(|spec| spec.fields.get(name))
        .map(|spec| spec.kind)
    {
        Some(FieldKind::Auto) => FieldClass::Auto,
        Some(FieldKind::Mandatory | FieldKind::Optional) => FieldClass::DocSchemaTemplate,
        None if name == "type" => FieldClass::DocSchemaTemplate,
        None if name == "title" => static_class,
        Some(FieldKind::Custom) | None => FieldClass::Custom,
    }
}

/// Classify a body section for a target's protection context.
#[must_use]
pub fn classify_section(context: ProtectionContext, title: &str) -> Option<ManagedSection> {
    MANAGED_REGISTRY.classify_section(context, title)
}

fn classify_section_impl(context: ProtectionContext, title: &str) -> Option<ManagedSection> {
    if !context.owns_managed_sections() {
        return None;
    }
    let normalized = title.trim();
    MANAGED_SECTION_SPECS
        .iter()
        .find(|spec| {
            spec.name.eq_ignore_ascii_case(normalized)
                && match context.kind() {
                    TargetKind::ImportedDoc => spec.docs,
                    TargetKind::LiveIssue | TargetKind::ArchivedIssue => spec.issues,
                    TargetKind::PlainMarkdown => false,
                }
        })
        .map(|spec| spec.section)
}

/// Compute protected ranges for a target's protection context.
///
/// Ranges are byte offsets into the complete input text. A context that
/// owns no managed section — plain Markdown or any register entry — has no
/// protected range at all, its frontmatter fence and field ranges included.
///
/// # Errors
///
/// Returns [`TargetError::Source`] when frontmatter or Markdown structure is
/// malformed.
pub fn protected_ranges(
    text: &str,
    context: ProtectionContext,
) -> Result<Vec<ProtectedRange>, TargetError> {
    protected_ranges_with_classifier(text, context, |field| {
        Ok(classify_field(context.kind(), field))
    })
}

/// Compute protected ranges with the effective per-vault field registry.
///
/// This is the later edit layer's preferred API for imported docs: declared
/// mandatory/optional schema fields are protected even when they are custom
/// to the current vault. The target's protection context is derived from
/// `vault`, so a registered path carries its empty set here without the
/// caller restating it.
///
/// # Errors
///
/// Returns [`TargetError::Source`] when the target or Markdown cannot be
/// read/parsed.
pub fn protected_ranges_for(
    vault: &Vault,
    target: &Target,
    text: &str,
) -> Result<Vec<ProtectedRange>, TargetError> {
    protected_ranges_in(vault, target, target.protection_context(vault), text)
}

/// [`protected_ranges_for`] for a caller that already holds the context.
///
/// The context must be the target's own: resolving it twice would read the
/// register twice and could answer from two different configurations.
pub(crate) fn protected_ranges_in(
    vault: &Vault,
    target: &Target,
    context: ProtectionContext,
    text: &str,
) -> Result<Vec<ProtectedRange>, TargetError> {
    protected_ranges_with_classifier(text, context, |field| {
        classify_field_for(vault, target, field)
    })
}

fn protected_ranges_with_classifier(
    text: &str,
    context: ProtectionContext,
    classify: impl Fn(&str) -> Result<FieldClass, TargetError>,
) -> Result<Vec<ProtectedRange>, TargetError> {
    if !context.owns_managed_sections() {
        return Ok(Vec::new());
    }
    let (frontmatter, body) =
        parse::parse_frontmatter(text).map_err(|error| TargetError::Source(error.to_string()))?;
    let body_start = text.len() - body.len();
    let mut ranges = Vec::new();
    if frontmatter.is_some() {
        ranges.extend(frontmatter_fence_ranges(text, body_start));
        ranges.extend(frontmatter_field_ranges(text, body_start, &classify)?);
    }
    for heading in parse::flat_headings(body) {
        if heading.level >= 2
            && let Some(section) = classify_section(context, &heading.title)
        {
            let widened = crate::fold::widen_to_folded_block(body, heading.start, heading.end);
            // A BARE `## Comments` heading takes its end from the shared v2
            // span ([`crate::comment::comments_span`] — the same authority
            // the fold and codeblock seams read): a legal level-1/2
            // heading line in a comment body closes the heading-tree
            // section range but never the section, so the tree range
            // would leave the post-heading span lines unprotected. A
            // folded block keeps the widened range — the wrapper is the
            // boundary, and the widen returns the input unchanged when
            // the heading is not inside a folded block.
            let (start, end) =
                if section == ManagedSection::Comments && widened == (heading.start, heading.end) {
                    let span_end = crate::comment::comments_span(body)
                        .filter(|(span_start, _)| *span_start == heading.start)
                        .map_or(heading.end, |(_, span_end)| span_end);
                    (widened.0, span_end)
                } else {
                    widened
                };
            ranges.push(ProtectedRange {
                start: body_start + start,
                end: body_start + end,
                kind: ProtectedRangeKind::Section(section),
            });
        }
    }
    // Summary-clause folded managed blocks (canonical marker in the
    // `<summary>`, no inner managed heading) protect the whole block:
    // the read surface recognizes them via
    // [`crate::fold::folded_managed_sections`] and the edit surface
    // must agree. Dedupe with the heading-derived ranges
    // above — a block with an inner heading already widened to the
    // whole block.
    for folded in crate::fold::folded_managed_sections(body) {
        let (start, end) = (body_start + folded.start, body_start + folded.end);
        let covered = ranges.iter().any(|range| {
            matches!(range.kind, ProtectedRangeKind::Section(_))
                && range.start == start
                && range.end == end
        });
        if !covered {
            ranges.push(ProtectedRange {
                start,
                end,
                kind: ProtectedRangeKind::Section(folded.section),
            });
        }
    }
    Ok(ranges)
}

fn frontmatter_fence_ranges(text: &str, body_start: usize) -> Vec<ProtectedRange> {
    let mut lines = text[..body_start].split_inclusive('\n');
    let Some(opening) = lines.next() else {
        return Vec::new();
    };
    let mut ranges = vec![ProtectedRange {
        start: 0,
        end: opening.len(),
        kind: ProtectedRangeKind::FrontmatterFence,
    }];
    let mut offset = opening.len();
    let mut closing = None;
    for line in lines {
        closing = Some((offset, offset + line.len()));
        offset += line.len();
    }
    if let Some((start, end)) = closing {
        ranges.push(ProtectedRange {
            start,
            end,
            kind: ProtectedRangeKind::FrontmatterFence,
        });
    }
    ranges
}

fn frontmatter_field_ranges(
    text: &str,
    body_start: usize,
    classify: &impl Fn(&str) -> Result<FieldClass, TargetError>,
) -> Result<Vec<ProtectedRange>, TargetError> {
    let frontmatter = &text[..body_start];
    let mut fields = Vec::new();
    let mut lines = frontmatter.split_inclusive('\n');
    let Some(opening) = lines.next() else {
        return Ok(Vec::new());
    };
    let mut offset = opening.len();
    for line in lines {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if !trimmed.starts_with(char::is_whitespace) {
            if trimmed == "---" || trimmed == "..." {
                break;
            }
            if let Some(colon) = trimmed.find(':') {
                let raw_name = trimmed[..colon].trim();
                if !raw_name.is_empty() {
                    fields.push((normalize_frontmatter_key(raw_name), offset));
                }
            }
        }
        offset += line.len();
    }
    let closing_start = offset;
    let mut ranges = Vec::new();
    for (index, (name, start)) in fields.iter().enumerate() {
        if classify(name)? == FieldClass::Custom {
            continue;
        }
        let end = fields
            .get(index + 1)
            .map_or(closing_start, |(_, next_start)| *next_start);
        ranges.push(ProtectedRange {
            start: *start,
            end,
            kind: ProtectedRangeKind::FrontmatterField(name.clone()),
        });
    }
    Ok(ranges)
}

fn normalize_frontmatter_key(raw_name: &str) -> String {
    serde_yaml::from_str::<Value>(raw_name)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| raw_name.to_string())
}

fn resolve_direct_path(
    vault: &Vault,
    input: &str,
    family: Family,
    register: Option<&RegisterSnapshot>,
) -> Result<Option<Target>, TargetError> {
    if family == Family::Any
        && let Some((archive_input, id)) = input.split_once('#')
        && std::path::Path::new(archive_input)
            .extension()
            .is_some_and(|extension| extension == "jsonl")
    {
        let archive_path = path_from_reference(vault, archive_input)?;
        validate_lexical_path(vault, &archive_path)?;
        if !archive_path.exists() {
            return Err(TargetError::NotFound(input.to_string()));
        }
        let archive_path = canonical_target_path(vault, &archive_path, true)?;
        if !archive_path.is_file() {
            return Err(TargetError::NotFound(input.to_string()));
        }
        let matches = archived_issue_candidates(vault, id, Some(&archive_path))?;
        return finish_candidates(vault, input, matches).map(Some);
    }
    // One spelling names one file: the only list here is the docs tree's
    // advertised suffix-less address — `docs/<name>`, completed once with
    // `.md` when the exact name is absent. The first existing candidate
    // the surface can SERVE wins; a candidate it cannot serve is skipped
    // and the completion is tried, so the omitted suffix never denies a
    // doc the same spelling names.
    for candidate in path_references(vault, input) {
        validate_lexical_path(vault, &candidate)?;
        if !candidate.exists() {
            continue;
        }
        let canonical = canonical_target_path(vault, &candidate, false)?;
        if !canonical.is_file() {
            continue;
        }
        if canonical
            .extension()
            .is_none_or(|extension| extension != "md")
        {
            continue;
        }
        let target = target_from_markdown_path_with(vault, &canonical, register)?;
        if !target_in_family(family, vault, &target) {
            continue;
        }
        return Ok(Some(target));
    }
    Ok(None)
}

pub(crate) fn target_from_markdown_path(vault: &Vault, path: &Path) -> Result<Target, TargetError> {
    target_from_markdown_path_with(vault, path, None)
}

/// [`target_from_markdown_path`] answered from the command's register
/// snapshot: the register question costs no `nask.yaml` read.
pub(crate) fn target_from_markdown_path_with(
    vault: &Vault,
    path: &Path,
    register: Option<&RegisterSnapshot>,
) -> Result<Target, TargetError> {
    if path.starts_with(vault.issues_dir())
        && let Ok(text) = fs::read_to_string(path)
        && let Ok(parsed) =
            issue::parse_issue(&crate::graph::vault_relative_path(vault, path), &text)
    {
        return Ok(Target::LiveIssue {
            path: path.to_path_buf(),
            id: parsed.id,
        });
    }
    // The register is the classifier's first question: a resolvable entry
    // owns the file's identity, so the path is a doc before any
    // frontmatter is consulted. Its declared type comes from the entry and
    // it carries no frontmatter id.
    if let Some(key) = register_key(vault, path)
        && crate::config::managed_path_resolvable_with(vault, &key, register)
    {
        return Ok(Target::ImportedDoc {
            path: path.to_path_buf(),
            id: None,
        });
    }
    match doc_identity_lenient(vault, path)? {
        Some(id) => Ok(Target::ImportedDoc {
            path: path.to_path_buf(),
            id: Some(id),
        }),
        None => Ok(Target::PlainMarkdown {
            path: path.to_path_buf(),
        }),
    }
}

/// The register's resolvable entries as register keys paired with the
/// declared type each names, in register order — the enumeration the
/// graph scan and the index walk take their third source from.
///
/// A key is resolvable when its file exists, is a regular file and has no
/// symlinked component below the canonical vault root; a stale key joins no
/// candidate set and is reported by the loader instead. Order is the
/// register's own, so a caller that lists or counts these entries is
/// deterministic.
///
/// The register is read and parsed once for the whole enumeration: a
/// caller that classifies or reports many documents takes this snapshot
/// rather than asking about each path in turn.
#[must_use]
pub fn resolvable_register_keys(vault: &Vault) -> Vec<(String, String)> {
    resolvable_register_keys_with(vault, &RegisterSnapshot::load(vault))
}

/// [`resolvable_register_keys`] answered from the command's register
/// snapshot: the same enumeration (declaration order, the same
/// resolvability filter), with no `nask.yaml` read. A graph built for one
/// command takes this form, so the command reads the register once.
#[must_use]
pub fn resolvable_register_keys_with(
    vault: &Vault,
    register: &RegisterSnapshot,
) -> Vec<(String, String)> {
    register
        .entries()
        .iter()
        .filter(|entry| crate::config::key_is_resolvable(vault, &entry.key))
        .map(|entry| (entry.key.clone(), entry.declared_type.clone()))
        .collect()
}

/// The register's resolvable entries as canonical file paths paired with
/// the declared type each names, in register order — the enumeration the
/// resolver's stem tier and the doc listings share.
///
/// A key is resolvable when its file exists, is a regular file and has no
/// symlinked component below the canonical vault root; a stale key joins no
/// candidate set and is reported by the loader instead. Order is the
/// register's own, so a caller that lists or counts these entries is
/// deterministic.
#[must_use]
pub fn resolvable_register_entries(vault: &Vault) -> Vec<(PathBuf, String)> {
    let root = crate::vault::comparison_form(&vault.root);
    resolvable_register_keys(vault)
        .into_iter()
        .filter_map(|(key, declared_type)| {
            fs::canonicalize(vault.root.join(&key))
                .ok()
                .map(|path| (normalize_verbatim(&path), declared_type))
        })
        .filter(|(path, _)| path.starts_with(&root))
        .collect()
}

/// The register's resolvable keys as canonical file paths, in register
/// order — [`resolvable_register_entries`] without the declared types.
#[must_use]
pub fn resolvable_register_paths(vault: &Vault) -> Vec<PathBuf> {
    resolvable_register_entries(vault)
        .into_iter()
        .map(|(path, _)| path)
        .collect()
}

/// The candidates the bare spelling of a stem can reach: the docs-tree
/// documents at any depth, the resolvable register keys at any depth, and
/// the three id legs a name lookup consults — the live issue id, the
/// archived issue id, and a docs-tree document's own frontmatter id.
///
/// This is the report's set, computed for a caller that has to tell a user
/// what an entry's stem now reaches. It is not the resolver's data
/// structure: the resolver keeps its own lookup, with a family filter and
/// per-candidate identity, so the two agree on the classes they share and
/// are computed independently. A stale register key joins no class — it
/// names no file — and a directory is never a candidate. The id legs match
/// an exact id spelling only, and they answer from the vault's own ledgers,
/// so a broken document elsewhere in the tree is not this question's
/// subject and does not fail it. The id legs rank live before archived: a
/// live record shadows the archive record of the same id, so an archived
/// leg is reported only when no live record carries it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StemTier {
    /// Docs-tree documents at any depth whose file stem is the name.
    pub docs_tree: Vec<PathBuf>,
    /// Resolvable register keys at any depth whose file stem is the name.
    pub register: Vec<PathBuf>,
    /// The live issue id equal to the name, when one exists.
    pub live_issue: Option<String>,
    /// The archived issue id equal to the name, when one exists and no
    /// live record carries that id.
    pub archived_issue: Option<String>,
    /// Docs-tree documents whose frontmatter id equals the name.
    pub doc_id: Vec<PathBuf>,
}

impl StemTier {
    /// The number of documents the bare spelling reaches.
    #[must_use]
    pub fn len(&self) -> usize {
        self.docs_tree.len()
            + self.register.len()
            + self.doc_id.len()
            + usize::from(self.live_issue.is_some())
            + usize::from(self.archived_issue.is_some())
    }

    /// Whether the bare spelling reaches nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The candidate set [`StemTier`] describes, for `stem`.
///
/// # Errors
///
/// [`TargetError::Io`] when the docs tree cannot be walked.
pub fn stem_tier(vault: &Vault, stem: &str) -> Result<StemTier, TargetError> {
    let walk = doc_walk(vault)?;
    let register = resolvable_register_paths(vault)
        .into_iter()
        .filter(|path| path.file_stem().and_then(|name| name.to_str()) == Some(stem))
        .collect();
    let id_shaped = crate::doc::is_valid_id(vault, stem);
    let live_issue = id_shaped
        .then(|| {
            crate::issue::list_issues(vault)
                .unwrap_or_default()
                .into_iter()
                .find(|issue| issue.id == stem)
                .map(|issue| issue.id)
        })
        .flatten();
    let archived_issue = if live_issue.is_some() {
        // The live record shadows the archive record of the same id, so
        // the archived leg is not a second candidate.
        None
    } else {
        id_shaped
            .then(|| {
                crate::archive::read_archived(vault, stem)
                    .ok()
                    .flatten()
                    .map(|issue| issue.id)
            })
            .flatten()
    };
    // The third id leg: a docs-tree document whose own frontmatter id is
    // the name. Only an id-shaped name walks the documents, because only
    // then can one carry this id.
    let doc_id = if id_shaped {
        match crate::doc::load_schema(vault) {
            Ok(schema) => walk
                .paths
                .iter()
                .filter(
                    |path| matches!(doc_identity_strict(&schema, path), Ok(Some(id)) if id == stem),
                )
                .cloned()
                .collect(),
            Err(_) => Vec::new(),
        }
    } else {
        Vec::new()
    };
    Ok(StemTier {
        docs_tree: walk.by_stem.get(stem).cloned().unwrap_or_default(),
        register,
        live_issue,
        archived_issue,
        doc_id,
    })
}

/// The docs-tree walk: every Markdown path under the docs root, bucketed
/// by file stem. Directory reads only — no document is opened here.
struct DocWalk {
    paths: Vec<PathBuf>,
    by_stem: std::collections::BTreeMap<String, Vec<PathBuf>>,
}

fn doc_walk(vault: &Vault) -> Result<DocWalk, TargetError> {
    // The walk's exclusion is the resolver's own storage guard, applied by
    // `safe_canonical_path` per entry: the storage set is stated once
    // ([`crate::storage`]) and the stem tier inherits it here.
    let paths = safe_markdown_paths(vault, &vault.docs_dir())?;
    let mut by_stem: std::collections::BTreeMap<String, Vec<PathBuf>> =
        std::collections::BTreeMap::new();
    for path in &paths {
        if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
            by_stem
                .entry(stem.to_string())
                .or_default()
                .push(path.clone());
        }
    }
    Ok(DocWalk { paths, by_stem })
}

/// The candidates a name lookup produced, plus the files the id scan
/// could not classify — each with the reason, so a miss can name them.
struct DocLookup {
    candidates: Vec<TargetCandidate>,
    skipped: Vec<(PathBuf, String)>,
}

/// The doc ranks: frontmatter id first, then a unique stem. The id rank
/// runs only for a vault-shaped needle without a file suffix — an id never
/// carries one — and returns the skipped files so a miss can name them.
/// The stem tier then resolves against ONE candidate set: every docs-tree
/// document at any depth and every resolvable register key, both filtered
/// through the family gate.
fn doc_lookup(
    vault: &Vault,
    id_needle: Option<&str>,
    stem: &str,
    family: Family,
) -> Result<DocLookup, TargetError> {
    let walk = doc_walk(vault)?;
    let mut skipped = Vec::new();

    if let Some(needle) = id_needle
        && doc::is_valid_id(vault, needle)
    {
        let schema =
            doc::load_schema(vault).map_err(|error| TargetError::Source(error.to_string()))?;
        let mut candidates = Vec::new();
        for path in &walk.paths {
            match doc_identity_strict(&schema, path) {
                Ok(Some(id)) if id.as_str() == needle => {
                    if candidate_in_family(family, vault, TargetKind::ImportedDoc, path) {
                        candidates.push(TargetCandidate {
                            kind: TargetKind::ImportedDoc,
                            path: path.clone(),
                            identifier: Some(id),
                        });
                    }
                }
                Ok(_) => {}
                Err(reason) => skipped.push((path.clone(), reason)),
            }
        }
        if !candidates.is_empty() {
            return Ok(DocLookup {
                candidates,
                skipped,
            });
        }
    }

    let mut candidates = Vec::new();
    if let Some(paths) = walk.by_stem.get(stem) {
        for path in paths {
            if !candidate_in_family(family, vault, TargetKind::PlainMarkdown, path) {
                continue;
            }
            let candidate = match doc_identity_lenient(vault, path)? {
                Some(id) => TargetCandidate {
                    kind: TargetKind::ImportedDoc,
                    path: path.clone(),
                    identifier: Some(id),
                },
                None => TargetCandidate {
                    kind: TargetKind::PlainMarkdown,
                    path: path.clone(),
                    identifier: None,
                },
            };
            candidates.push(candidate);
        }
    }
    // A register key's file name minus `.md` is its stem. Its register
    // entry is its identity, so the candidate carries no frontmatter id.
    for path in resolvable_register_paths(vault) {
        if path.file_stem().and_then(|stem| stem.to_str()) != Some(stem) {
            continue;
        }
        if !candidate_in_family(family, vault, TargetKind::ImportedDoc, &path) {
            continue;
        }
        candidates.push(TargetCandidate {
            kind: TargetKind::ImportedDoc,
            path,
            identifier: None,
        });
    }
    Ok(DocLookup {
        candidates,
        skipped,
    })
}

/// The docs-tree root in canonical form, for the containment test.
fn canonical_docs_root(vault: &Vault) -> PathBuf {
    fs::canonicalize(vault.docs_dir())
        .map_or_else(|_| vault.docs_dir(), |path| normalize_verbatim(&path))
}

/// The identity a parsed document carries: a frontmatter id beside a
/// **declared** doc type. Neither schema conformance nor the id shape is
/// consulted here — the kind belongs to the declared type, so a document
/// that fails validation or carries a hand-written id is still a doc on
/// every kind-gated surface. Whether that id is an *address* is the id
/// rank's question alone ([`doc_lookup`], gated on
/// [`doc::is_valid_id`]).
fn doc_identity<'a>(document: &'a Document, schema: &DocSchema) -> Option<&'a str> {
    let declared = frontmatter_string(document, "type")?;
    if !schema.doc_types.contains_key(declared) {
        return None;
    }
    frontmatter_string(document, "id")
}

/// Identity for a path the surface selected: a read or parse failure is
/// not an identity. The file stays plain Markdown for addressing, and the
/// operation that reads it reports the real error.
fn doc_identity_lenient(vault: &Vault, path: &Path) -> Result<Option<String>, TargetError> {
    let Ok(document) = Document::parse_file(path) else {
        return Ok(None);
    };
    let schema = doc::load_schema(vault).map_err(|error| TargetError::Source(error.to_string()))?;
    Ok(doc_identity(&document, &schema).map(str::to_string))
}

/// Classify one document for the id scan. Any failure is a recorded skip,
/// never an abort: one unreadable sibling must not take the whole vault's
/// id resolution down. The skip is reported (with its path) when the
/// lookup misses, so a broken or vanished file never disappears silently.
fn doc_identity_strict(schema: &DocSchema, path: &Path) -> Result<Option<String>, String> {
    match Document::parse_file(path) {
        Ok(document) => Ok(doc_identity(&document, schema).map(str::to_string)),
        Err(parse::ParseError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            Err("vanished during the scan".to_string())
        }
        Err(error) => Err(error.to_string()),
    }
}

/// One non-empty string frontmatter field, borrowed from the document.
fn frontmatter_string<'a>(document: &'a Document, name: &str) -> Option<&'a str> {
    document
        .frontmatter
        .as_ref()?
        .get(Value::String(name.to_string()))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

fn live_issue_candidates(vault: &Vault, needle: &str) -> Result<Vec<TargetCandidate>, TargetError> {
    // Same exclusion as the docs walk: the resolver's storage guard, so an
    // issue under the issues tree's own `templates/` directory resolves by
    // id exactly as one under any other subdirectory does.
    let files = safe_markdown_paths(vault, &vault.issues_dir())?;
    let exact = issue_file_candidates(vault, &files, needle, true)?;
    if !exact.is_empty() {
        return Ok(exact);
    }
    issue_file_candidates(vault, &files, needle, false)
}

fn issue_file_candidates(
    vault: &Vault,
    files: &[PathBuf],
    needle: &str,
    exact: bool,
) -> Result<Vec<TargetCandidate>, TargetError> {
    let mut candidates = Vec::new();
    for path in files {
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        let matches = if exact {
            stem == needle
        } else {
            stem.starts_with(&format!("{needle}-"))
        };
        if !matches {
            continue;
        }
        let canonical = canonical_target_path(vault, path, false)?;
        let text = fs::read_to_string(&canonical)?;
        let parsed =
            issue::parse_issue(&crate::graph::vault_relative_path(vault, &canonical), &text)
                .map_err(|error| TargetError::Source(error.to_string()))?;
        // The frontmatter-id guard applies to PREFIX matches only,
        // where the needle is a bare id and a mismatched frontmatter id would
        // be a stale-copy false positive. An EXACT stem match (`stem ==
        // needle`) is the full slug addressing form `<ID>-<slug>` that
        // `issue show` (via `issue::find_issue_path`) already accepts — here
        // the stem, not the frontmatter id, is the authoritative address, so
        // dropping candidates on `parsed.id != needle` made `issue read` /
        // `nask read` diverge from `show` on the same slug-stem input.
        if !exact && parsed.id != needle {
            continue;
        }
        candidates.push(TargetCandidate {
            kind: TargetKind::LiveIssue,
            path: canonical,
            identifier: Some(parsed.id),
        });
    }
    candidates.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(candidates)
}

fn archived_issue_candidates(
    vault: &Vault,
    needle: &str,
    only_path: Option<&Path>,
) -> Result<Vec<TargetCandidate>, TargetError> {
    // Trash first: exact-name discovery, one file per log, never
    // segmented.
    let mut trash: Vec<PathBuf> = safe_canonical_paths(
        vault,
        archive::all_archive_paths(vault)
            .into_iter()
            .filter(|path| archive::is_trash_log(path)),
        true,
    )?;
    trash.sort();
    trash.dedup();
    if let Some(only_path) = only_path {
        trash.retain(|path| same_archive_path(path, only_path));
    }
    let trash_candidates = archive_candidates_from_paths(needle, &trash)?;
    if !trash_candidates.is_empty() {
        return Ok(trash_candidates);
    }

    // Closed logs are LOG SETS (`closed.jsonl` + sealed segments): the id
    // may sit in any segment, and the fold spans the whole set. The
    // candidate names the logical current file — the append target, the
    // index document key, and the lock key — never the segment it was
    // read from.
    let mut candidates = Vec::new();
    for log in archive::all_closed_logs(vault) {
        // The symlink-escape guard, unchanged: an archive file resolving
        // outside the vault is never a candidate. The current file may be
        // absent (a segment-only log still resolves).
        if !closed_log_is_safe(vault, &log)? {
            continue;
        }
        let relevant = only_path.is_none_or(|only_path| {
            log.paths()
                .iter()
                .any(|path| same_archive_path(path, only_path))
        });
        if !relevant {
            continue;
        }
        if archive::effective_record_in_log(&log, needle)
            .map_err(|error| TargetError::Io(std::io::Error::other(error.to_string())))?
            .is_some()
        {
            candidates.push(TargetCandidate {
                kind: TargetKind::ArchivedIssue,
                path: log.current().to_path_buf(),
                identifier: Some(needle.to_string()),
            });
        }
    }
    candidates.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(candidates)
}

/// Whether every EXISTING file of `log` stays inside the vault, and at
/// least one exists. An escaping symlink rejects the whole log (a segment
/// escape is as bad as a current-file escape).
fn closed_log_is_safe(vault: &Vault, log: &archive::ClosedLog) -> Result<bool, TargetError> {
    let mut any = false;
    for path in log.paths() {
        match canonical_target_path(vault, &path, true) {
            Ok(_) => any = true,
            Err(TargetError::InvalidPath(_)) => return Ok(false),
            Err(TargetError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(any)
}

/// Whether two archive paths name the same file — canonicalized when both
/// resolve, so a symlinked vault root does not defeat the match.
fn same_archive_path(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

fn archive_candidates_from_paths(
    needle: &str,
    paths: &[PathBuf],
) -> Result<Vec<TargetCandidate>, TargetError> {
    let mut candidates = Vec::new();
    for path in paths {
        if last_archive_record(path, needle)?.is_some() {
            candidates.push(TargetCandidate {
                kind: TargetKind::ArchivedIssue,
                path: path.clone(),
                identifier: Some(needle.to_string()),
            });
        }
    }
    candidates.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(candidates)
}

fn last_archive_record(path: &Path, id: &str) -> Result<Option<issue::Issue>, TargetError> {
    if !path.is_file() {
        return Ok(None);
    }
    // Fold-aware: a delta-heavy log still resolves the id (the last
    // archived line for it may be a delta, which a snapshot-only parse
    // would silently skip and make the archived target unrecognizable).
    archive::effective_record_in(path, id)
        .map_err(|error| TargetError::Io(std::io::Error::other(error.to_string())))
}

/// The doc-family candidates of a name: a doc frontmatter id outranks a
/// stem, and a stem only competes when no id matched. Every same-rank
/// match is kept, so a duplicate stem is ambiguous rather than a pick.
fn finish_candidates(
    vault: &Vault,
    input: &str,
    candidates: Vec<TargetCandidate>,
) -> Result<Target, TargetError> {
    if candidates.is_empty() {
        return Err(TargetError::NotFound(input.to_string()));
    }
    if candidates.len() > 1 {
        return Err(TargetError::Ambiguous {
            input: input.to_string(),
            candidates,
            vault_root: vault.root.clone(),
        });
    }
    let Some(candidate) = candidates.into_iter().next() else {
        return Err(TargetError::NotFound(input.to_string()));
    };
    candidate_to_target(candidate)
}

fn candidate_to_target(candidate: TargetCandidate) -> Result<Target, TargetError> {
    match (candidate.kind, candidate.identifier) {
        (TargetKind::ImportedDoc, Some(id)) => Ok(Target::ImportedDoc {
            path: candidate.path,
            id: Some(id),
        }),
        // A doc candidate without a frontmatter id is a registered file:
        // its register entry is the address, so the path alone is a
        // complete target.
        (TargetKind::ImportedDoc, None) => Ok(Target::ImportedDoc {
            path: candidate.path,
            id: None,
        }),
        (TargetKind::LiveIssue, Some(id)) => Ok(Target::LiveIssue {
            path: candidate.path,
            id,
        }),
        (TargetKind::ArchivedIssue, Some(id)) => Ok(Target::ArchivedIssue {
            id,
            archive_path: candidate.path,
        }),
        (TargetKind::PlainMarkdown, None) => Ok(Target::PlainMarkdown {
            path: candidate.path,
        }),
        _ => Err(TargetError::Source(
            "resolver produced a target candidate without a valid identity".to_string(),
        )),
    }
}

fn validate_input(input: &str) -> Result<(), TargetError> {
    if input.trim().is_empty() {
        return Err(TargetError::NotFound(input.to_string()));
    }
    let path = Path::new(input.split_once('#').map_or(input, |(path, _)| path));
    if input.contains('\\')
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(TargetError::InvalidPath(input.to_string()));
    }
    Ok(())
}

/// Windows verbatim-path normalization: `fs::canonicalize`
/// returns `\\?\C:\…` (disk) or `\\?\UNC\server\share\…` (UNC) verbatim
/// prefixes on Windows, and mixing a verbatim path with a plain
/// `PathBuf` makes [`Path::starts_with`] silently false — a containment
/// check that rejects every path. [`normalize_verbatim`] strips the
/// verbatim prefix so both comparison sides share one form. Plain paths
/// (and every real unix path) pass through unchanged, so the helper is
/// safe to apply unconditionally and unit-testable on unix with
/// synthetic verbatim input. Non-UTF-8 paths pass through unchanged
/// (no lossy corruption).
#[must_use]
pub fn normalize_verbatim(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

fn canonical_target_path(
    vault: &Vault,
    path: &Path,
    archive_path: bool,
) -> Result<PathBuf, TargetError> {
    let root = fs::canonicalize(&vault.root)?;
    if !path.is_absolute()
        && path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(TargetError::InvalidPath(path.display().to_string()));
    }
    let canonical = fs::canonicalize(path)?;
    if !canonical.starts_with(&root) {
        return Err(TargetError::InvalidPath(path.display().to_string()));
    }
    if rejected_storage_path(vault, &canonical, archive_path) {
        return Err(TargetError::InvalidPath(path.display().to_string()));
    }
    Ok(canonical)
}

fn safe_canonical_paths(
    vault: &Vault,
    paths: impl IntoIterator<Item = PathBuf>,
    archive_path: bool,
) -> Result<Vec<PathBuf>, TargetError> {
    paths
        .into_iter()
        .filter_map(
            |path| match canonical_target_path(vault, &path, archive_path) {
                Ok(canonical) => Some(Ok(canonical)),
                Err(TargetError::InvalidPath(_)) => None,
                Err(TargetError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => Some(Err(error)),
            },
        )
        .collect()
}

fn safe_markdown_paths(vault: &Vault, root: &Path) -> Result<Vec<PathBuf>, TargetError> {
    match fs::symlink_metadata(root) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(TargetError::Io(error)),
    }
    // The walk root is the one candidate this whole-tree walk resolves;
    // everything below derives its comparison form from a canonical parent.
    let context = WalkContext::for_vault(vault)?;
    let root = match fs::canonicalize(root) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(TargetError::Io(error)),
    };
    if !root.starts_with(&context.root) || context.storage.is_storage(&root) {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    let mut visited = HashSet::new();
    collect_safe_markdown_paths(&context, &root, &mut visited, &mut paths)?;
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// A whole-tree walk's fixed context, resolved ONCE per walk: the canonical
/// vault root and the storage comparison forms. Each entry's comparison form
/// then comes from its canonical parent plus the entry name — a lexical
/// composition, not a filesystem probe — so a walk costs a constant handful
/// of resolutions however large the tree is. Only a symlink is resolved,
/// because its target is the path the walk must classify.
struct WalkContext {
    /// The canonical vault root: a path outside it is refused, exactly as
    /// [`canonical_target_path`] refuses one.
    root: PathBuf,
    /// The storage roots, in the same comparison form.
    storage: crate::storage::StorageRoots,
}

impl WalkContext {
    fn for_vault(vault: &Vault) -> Result<Self, TargetError> {
        Ok(Self {
            root: fs::canonicalize(&vault.root)?,
            storage: crate::storage::StorageRoots::for_vault(vault),
        })
    }

    /// The comparison form of one directory entry, or `None` when the walk
    /// refuses it — outside the vault root, or inside a storage tree. The
    /// resolver's storage guard is the authority; this is its whole-tree
    /// spelling, so the walk skips exactly the trees [`crate::storage`]
    /// names, never a second list of names.
    fn entry_form(
        &self,
        parent: &Path,
        entry: &fs::DirEntry,
    ) -> Result<Option<PathBuf>, TargetError> {
        let entry_path = parent.join(entry.file_name());
        let path = match entry.file_type() {
            Ok(file_type) if !file_type.is_symlink() => entry_path,
            Ok(_) => match fs::canonicalize(&entry_path) {
                Ok(target) => target,
                // A broken link names nothing: the walk skips it, as the
                // candidate guard skips a vanished path.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(TargetError::Io(error)),
            },
            Err(error) => return Err(TargetError::Io(error)),
        };
        if !path.starts_with(&self.root) || self.storage.is_storage(&path) {
            return Ok(None);
        }
        Ok(Some(path))
    }
}

fn collect_safe_markdown_paths(
    context: &WalkContext,
    directory: &Path,
    visited: &mut HashSet<PathBuf>,
    paths: &mut Vec<PathBuf>,
) -> Result<(), TargetError> {
    if !visited.insert(directory.to_path_buf()) {
        return Ok(());
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let Some(path) = context.entry_form(directory, &entry)? else {
            continue;
        };
        if path.is_dir() {
            collect_safe_markdown_paths(context, &path, visited, paths)?;
        } else if path.is_file() && path.extension().is_some_and(|extension| extension == "md") {
            paths.push(path);
        }
    }
    Ok(())
}

fn validate_lexical_path(vault: &Vault, path: &Path) -> Result<(), TargetError> {
    let root = fs::canonicalize(&vault.root)?;
    if path.is_absolute() && !path.starts_with(&root) {
        return Err(TargetError::InvalidPath(path.display().to_string()));
    }
    Ok(())
}

/// The resolver's storage guard: whether `path` lies inside one of nask's
/// storage trees ([`crate::storage`]).
///
/// An `archive_path` reference addresses the issues archive itself — that
/// tree is the target, not a storage path to refuse — so only the other
/// storage trees refuse it.
fn rejected_storage_path(vault: &Vault, path: &Path, archive_path: bool) -> bool {
    match crate::storage::StorageTree::containing(vault, path) {
        Some(crate::storage::StorageTree::IssuesArchive) => !archive_path,
        Some(_) => true,
        None => false,
    }
}

/// The explicit-path candidates of a reference.
///
/// A path is a path: the reference is vault-root-relative (the configured
/// docs and issues roots map onto their trees), and it names exactly one
/// file. A `./`-qualified path is the same vault-root-relative path with
/// the prefix removed — it is not also a docs-relative name, and it is
/// never completed against the docs tree. The ONE completion is the docs
/// tree's advertised suffix-less address: `docs/<name>` may omit `.md`, so
/// the completion is tried only when the exact path is absent and it names
/// at most one file either way.
fn path_references(vault: &Vault, input: &str) -> Vec<PathBuf> {
    let input_path = Path::new(input);
    if input_path.is_absolute() {
        return vec![input_path.to_path_buf()];
    }
    let normalized = input.strip_prefix("./").unwrap_or(input);
    let docs_prefix = crate::doc::docs_root_prefix(vault);
    if !docs_prefix.is_empty()
        && let Some(relative) = normalized.strip_prefix(docs_prefix.as_str())
    {
        let mut candidates = vec![vault.docs_dir().join(relative)];
        if Path::new(relative).extension().is_none() {
            candidates.push(vault.docs_dir().join(format!("{relative}.md")));
        }
        return candidates;
    }
    if let Some(relative) = normalized.strip_prefix("issues/") {
        return vec![vault.issues_dir().join(relative)];
    }
    if input.starts_with("./") || normalized.contains('/') {
        return vec![vault.root.join(normalized)];
    }
    Vec::new()
}

fn path_from_reference(vault: &Vault, input: &str) -> Result<PathBuf, TargetError> {
    let path = Path::new(input);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let normalized = input.strip_prefix("./").unwrap_or(input);
    if let Some(relative) = normalized.strip_prefix("docs/") {
        return Ok(vault.docs_dir().join(relative));
    }
    if let Some(relative) = normalized.strip_prefix("issues/") {
        return Ok(vault.issues_dir().join(relative));
    }
    Err(TargetError::InvalidPath(input.to_string()))
}

/// The bare name of a non-path reference: its last `/` segment, verbatim.
/// The id ranks read this spelling and match it exactly — an id never
/// carries a file suffix.
fn lookup_name(input: &str) -> String {
    let normalized = input.strip_prefix("./").unwrap_or(input);
    normalized
        .rsplit('/')
        .next()
        .unwrap_or(normalized)
        .to_string()
}

/// A name reduced to its stem: exactly one trailing `.md` removed. A file
/// name minus `.md` is how the stem tier and a register key name the same
/// document.
fn stem_name(name: &str) -> &str {
    name.strip_suffix(".md").unwrap_or(name)
}
