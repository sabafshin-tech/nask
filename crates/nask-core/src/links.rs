// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Tool-generated link management: vault-level orchestration
//! for `## Related` body entries and the ID-based frontmatter
//! `supersedes` / `superseded_by` fields on docs and issues, plus the
//! issue-to-issue `blocked_by` / `blocks` dependency pair.
//!
//! Conventions:
//!
//! - Issue refs in `## Related` are wikilinks `[[PREFIX-xxxx]]`
//!   (live or closed-archived issues resolve; a deleted issue errors
//!   loudly naming the trash archive).
//! - Doc refs are `[label](path)` links written in the canonical
//!   source-relative form (`./foo.md`, `../family/foo.md`), computed
//!   from the containing file's directory; `http(s)://` urls are
//!   allowed. The vault-root form (`docs/...`) is accepted as input and
//!   canonicalised on write.
//! - Frontmatter stays ID-based: `related_issues` / `supersedes` /
//!   `superseded_by` / `blocked_by` / `blocks` hold ids only —
//!   compaction-stable by construction.
//! - `supersedes` is a directed acyclic graph: adding an edge that
//!   closes a cycle is rejected with the cycle path; ADR chains are
//!   monotonic (a superseding ADR carries a higher number).
//! - `blocked_by` is a directed dependency edge between issues,
//!   mirror-maintained with the target's `blocks`. Cycles are legal
//!   writes (`doctor` flags them); only self-edges are rejected.

use std::path::Path;

use serde_yaml::Value;
use thiserror::Error;

use crate::archive;
use crate::doc::{self, Doc};
use crate::edit_ops::{self, LinkTargets, RelatedEntry, RelatedEntryKind};
use crate::graph;
use crate::issue;
use crate::link_form;
use crate::parse;
use crate::vault::Vault;

/// The kind of a `## Related` target, selected per entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelatedKind {
    /// An issue id — written as `[[PREFIX-xxxx]]` (live or
    /// closed-archived resolve; deleted errors loudly).
    Issue,
    /// A `docs/...` path — written as `[label](path)` in the canonical
    /// source-relative form.
    Doc,
    /// An external `http(s)://` url — written as `[label](url)`.
    Uri,
}

impl RelatedKind {
    /// The CLI/MCP-facing name (`issue` | `doc` | `uri`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::Doc => "doc",
            Self::Uri => "uri",
        }
    }
}

impl From<RelatedKind> for RelatedEntryKind {
    fn from(kind: RelatedKind) -> Self {
        match kind {
            RelatedKind::Issue => RelatedEntryKind::Wikilink,
            RelatedKind::Doc | RelatedKind::Uri => RelatedEntryKind::Link,
        }
    }
}

/// The result of `related add`: the written entry line is included so
/// callers can echo it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedAddOut {
    /// The edited doc/issue id.
    pub id: String,
    /// The entry kind.
    pub kind: RelatedKind,
    /// The entry target as written.
    pub target: String,
    /// The label (wikilink alias for issues) as written, when present.
    pub label: Option<String>,
    /// The entry line written into `## Related`.
    pub entry: String,
}

/// The result of `related remove`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedRemoveOut {
    /// The edited doc/issue id.
    pub id: String,
    /// Number of entries removed (0 = no-op).
    pub removed: usize,
}

/// The result of `related list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedListOut {
    /// The doc/issue id.
    pub id: String,
    /// The `## Related` entries in source order.
    pub entries: Vec<RelatedEntry>,
}

/// The result of a supersedes operation: the (possibly empty) frontmatter
/// lists of the edited entity after the operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupersedesOut {
    /// The edited doc/issue id.
    pub id: String,
    /// The target id the operation was about (add/remove only).
    pub target: Option<String>,
    /// Whether the source `supersedes` list changed.
    pub changed: bool,
    /// The source's `supersedes` list after the operation.
    pub supersedes: Vec<String>,
    /// The source's `superseded_by` list after the operation.
    pub superseded_by: Vec<String>,
}

/// The result of a dependency operation: the (possibly empty) frontmatter
/// edge lists of the edited issue after the operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepsOut {
    /// The edited issue id.
    pub id: String,
    /// The target id the operation was about (add/remove only).
    pub target: Option<String>,
    /// Whether the source `blocked_by` list changed.
    pub changed: bool,
    /// The source's `blocked_by` list after the operation.
    pub blocked_by: Vec<String>,
    /// The source's `blocks` list after the operation.
    pub blocks: Vec<String>,
}

/// Errors from the tool-generated link operations.
#[derive(Debug, Error)]
pub enum LinksError {
    /// The source doc/issue could not be read or lacks an id.
    #[error("{0}")]
    NotFound(String),
    /// The target is a trashed issue (deleted; never a valid target).
    /// The archive display path is carried per occurrence so the message
    /// names the CONFIGURED trash archive under custom `paths.issues`
    /// layouts, never the default literal.
    #[error("target {target} references a deleted issue (in {archive}) — deleted issues are gone")]
    Deleted {
        /// The trashed issue id.
        target: String,
        /// The configured trash-archive display path.
        archive: String,
    },
    /// The target resolves to the source itself.
    #[error("target {0} is a self-link: an entity may not relate to itself")]
    SelfLink(String),
    /// Adding the edge would close a supersedes cycle; the message is
    /// the cycle path (`A -> B -> A`).
    #[error("supersedes cycle: {0}")]
    Cycle(String),
    /// An ADR doc may only supersede ADRs with lower numbers.
    #[error(
        "ADR monotonicity: {0} cannot supersede {1} (a superseding ADR must have a higher number)"
    )]
    AdrMonotonic(String, String),
    /// The target does not resolve to any doc or issue in the vault.
    #[error("target {0} does not resolve to any doc or issue in the vault")]
    TargetNotFound(String),
    /// An `--issue` target that is not an issue.
    #[error("target {0} does not resolve to any issue in the vault (live or closed-archived)")]
    NotAnIssue(String),
    /// A doc operation failed.
    #[error("doc error: {0}")]
    Doc(#[from] doc::DocError),
    /// The vault config (`nask.yaml`) `doc_sections:` block is
    /// malformed.
    #[error("config error: {0}")]
    Config(String),
    /// The `## Related` section is disabled for this doc type in the
    /// `doc_sections:` config.
    #[error("the `related` section is disabled for doc type `{0}` (nask.yaml doc_sections:)")]
    SectionDisabled(String),
    /// An issue operation failed.
    #[error("issue error: {0}")]
    Issue(#[from] issue::IssueError),
    /// An archive read failed.
    #[error("archive error: {0}")]
    Archive(#[from] archive::ArchiveError),
    /// The vault graph (link targets) could not be built.
    #[error("graph error: {0}")]
    Graph(#[from] crate::graph::GraphError),
    /// A body/frontmatter edit failed.
    #[error("edit error: {0}")]
    Edit(#[from] parse::ParseError),
    /// A mutation precondition failed (the ONE policy seam,
    /// [`crate::mutation`]): the caller's version token was required and
    /// absent (`precondition_required`) or supplied and stale
    /// (`precondition_failed`). Carries the current token and the named
    /// recovery call.
    #[error(transparent)]
    Precondition(#[from] crate::mutation::PreconditionError),
}

/// The vault-relative path of an absolute path (for link self-checks).
fn vault_relative(vault: &Vault, path: &Path) -> String {
    path.strip_prefix(&vault.root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// The configured trash-archive display path (vault-relative): deleted
/// target messages name the REAL archive under custom `paths.issues`
/// layouts, never the default literal.
fn trash_archive_display(vault: &Vault) -> String {
    vault_relative(vault, &archive::trash_archive_path(vault))
}

/// The vault's link-validation context: live node paths, closed-archived
/// issue ids, and trashed issue ids.
fn link_targets(vault: &Vault) -> Result<LinkTargets, LinksError> {
    let lists = graph::vault_link_targets(vault)?;
    Ok(LinkTargets {
        paths: lists.paths,
        doc_ids: lists.doc_ids,
        archived: lists.archived,
        trashed: lists.trashed,
        issues_prefix: graph::vault_relative_path(vault, &vault.issues_dir()),
        trash_archive: trash_archive_display(vault),
    })
}

/// A resolved link target node.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Node {
    /// A live doc (canonical frontmatter id).
    Doc(String),
    /// A live issue (id).
    Issue(String),
    /// A closed-archived issue (id).
    Archived(String),
    /// A trashed (deleted) issue (id) — never a valid target.
    Deleted(String),
}

impl Node {
    /// The canonical id of a resolvable node.
    #[must_use]
    fn id(&self) -> Option<&str> {
        match self {
            Self::Doc(id) | Self::Issue(id) | Self::Archived(id) => Some(id),
            Self::Deleted(_) => None,
        }
    }
}

/// Resolve an id (or doc stem/path) to a vault node. Resolution order:
/// trashed issue → live issue → closed-archived issue → doc. `None` when
/// nothing matches.
fn resolve_node(vault: &Vault, id_or_path: &str) -> Result<Option<Node>, LinksError> {
    let normalized = graph::normalize_target(id_or_path);
    if archive::trash_effective_records(vault)?
        .iter()
        .any(|record| record.id == normalized)
    {
        return Ok(Some(Node::Deleted(normalized)));
    }
    if issue::find_issue_path(vault, &normalized).is_ok() {
        return Ok(Some(Node::Issue(normalized)));
    }
    if let Some(record) = archive::read_closed_archived(vault, &normalized)? {
        return Ok(Some(Node::Archived(record.id)));
    }
    if let Ok(doc) = doc::read_doc(vault, id_or_path)
        && let Some(doc_id) = doc.field_str("id")
    {
        return Ok(Some(Node::Doc(doc_id)));
    }
    Ok(None)
}

/// Validate a supersedes target for an add: it must resolve, must not be
/// deleted, and must not be the source itself. Returns the resolved node.
fn validate_supersedes_target(
    vault: &Vault,
    source_id: &str,
    target: &str,
) -> Result<Node, LinksError> {
    let Some(node) = resolve_node(vault, target)? else {
        return Err(LinksError::TargetNotFound(target.to_string()));
    };
    match &node {
        Node::Deleted(_) => Err(LinksError::Deleted {
            target: target.to_string(),
            archive: trash_archive_display(vault),
        }),
        Node::Doc(id) | Node::Issue(id) | Node::Archived(id) if id == source_id => {
            Err(LinksError::SelfLink(id.clone()))
        }
        _ => Ok(node),
    }
}

/// Validate a dependency target for an add: dependency edges are
/// issue-to-issue, so the target must resolve to a live or
/// closed-archived ISSUE (a doc is not an issue), must not be deleted,
/// and must not be the source itself. Returns the resolved node.
fn validate_deps_target(vault: &Vault, source_id: &str, target: &str) -> Result<Node, LinksError> {
    let Some(node) = resolve_node(vault, target)? else {
        return Err(LinksError::TargetNotFound(target.to_string()));
    };
    match &node {
        Node::Deleted(_) => Err(LinksError::Deleted {
            target: target.to_string(),
            archive: trash_archive_display(vault),
        }),
        Node::Doc(_) => Err(LinksError::NotAnIssue(target.to_string())),
        Node::Issue(id) | Node::Archived(id) if id == source_id => {
            Err(LinksError::SelfLink(id.clone()))
        }
        _ => Ok(node),
    }
}

/// The `supersedes` edge list of a node (empty for deleted/unresolvable
/// nodes — the walk terminates there).
fn node_supersedes(vault: &Vault, node: &Node) -> Result<Vec<String>, LinksError> {
    match node {
        Node::Deleted(_) => Ok(Vec::new()),
        Node::Issue(id) | Node::Archived(id) => Ok(issue::read_issue(vault, id)?.supersedes),
        Node::Doc(id) => Ok(doc_string_list(&doc::read_doc(vault, id)?, "supersedes")),
    }
}

/// Depth-first walk from `target` along `supersedes` edges: when `source`
/// is reachable, adding `source -> target` closes a cycle. Returns the
/// cycle path (`[source, target, ..., source]`).
fn find_cycle(
    vault: &Vault,
    source: &str,
    target: &str,
) -> Result<Option<Vec<String>>, LinksError> {
    let mut path = vec![target.to_string()];
    find_cycle_dfs(vault, source, &mut path)
}

fn find_cycle_dfs(
    vault: &Vault,
    source: &str,
    path: &mut Vec<String>,
) -> Result<Option<Vec<String>>, LinksError> {
    let Some(current) = path.last() else {
        return Ok(None);
    };
    let Some(node) = resolve_node(vault, current)? else {
        return Ok(None);
    };
    for next in node_supersedes(vault, &node)? {
        if next == source {
            let mut cycle = vec![source.to_string()];
            cycle.extend(path.iter().cloned());
            cycle.push(source.to_string());
            return Ok(Some(cycle));
        }
        if path.contains(&next) {
            // An ancestor already on the path: revisiting it cannot lead
            // to a new source path (and would loop forever).
            continue;
        }
        path.push(next);
        if let Some(cycle) = find_cycle_dfs(vault, source, path)? {
            return Ok(Some(cycle));
        }
        path.pop();
    }
    Ok(None)
}

/// The ADR number of a doc (frontmatter `adr: "ADR-NNNN"`), when present.
fn adr_number(doc: &Doc) -> Option<u32> {
    let adr = doc.field_str("adr")?;
    let digits = adr.strip_prefix("ADR-")?;
    digits.parse::<u32>().ok()
}

/// The ADR monotonicity rule: a superseding ADR must carry a HIGHER
/// number than the superseded one. Applies only when both ends are ADR
/// docs (documents with an `adr` number).
fn check_adr_monotonic(
    source: &Doc,
    source_id: &str,
    target: &Doc,
    target_id: &str,
) -> Result<(), LinksError> {
    let (Some(source_number), Some(target_number)) = (adr_number(source), adr_number(target))
    else {
        return Ok(());
    };
    if source_number > target_number {
        return Ok(());
    }
    let source_adr = source
        .field_str("adr")
        .unwrap_or_else(|| source_id.to_string());
    let target_adr = target
        .field_str("adr")
        .unwrap_or_else(|| target_id.to_string());
    Err(LinksError::AdrMonotonic(source_adr, target_adr))
}

/// A string-list frontmatter field of a doc (absent → empty).
/// `pub(crate)`: the links seam reuses it for the supersedes edge — one
/// extraction site, no duplicate frontmatter walk.
pub(crate) fn doc_string_list(doc: &Doc, key: &str) -> Vec<String> {
    let Some(frontmatter) = doc.doc.frontmatter.as_ref() else {
        return Vec::new();
    };
    let Some(seq) = frontmatter
        .get(Value::String(key.to_string()))
        .and_then(Value::as_sequence)
    else {
        return Vec::new();
    };
    seq.iter()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect()
}

/// Set a string-list frontmatter field of a doc through the canonical
/// checked write path: validates the caller-supplied version against the
/// just-read doc before any write. Used
/// by the inverse-side helpers (`add_superseded_by` /
/// `remove_superseded_by`) which carry the target's current version
/// from a same-call re-read — the inverse-side token is NOT a
/// fresh-version substitution; it is the version the inverse target had
/// when the supersedes source was validated, so the caller's source
/// token and the inverse target's token bind to the same call's reads.
fn doc_set_string_list(
    vault: &Vault,
    id: &str,
    key: &str,
    values: &[String],
    expected_version: &str,
) -> Result<(), LinksError> {
    let doc = doc::read_doc(vault, id)?;
    doc::validate_version(&doc, expected_version)?;
    let text = doc.doc.to_markdown();
    let seq: Vec<Value> = values
        .iter()
        .map(|value| Value::String(value.clone()))
        .collect();
    let out = parse::set_frontmatter_key(&text, key, Value::Sequence(seq))?;
    doc::write_doc_text_checked(vault, id, expected_version, &out)?;
    Ok(())
}

/// Push an id when absent; returns whether it changed.
fn push_unique(list: &mut Vec<String>, id: &str) -> bool {
    if list.iter().any(|existing| existing == id) {
        return false;
    }
    list.push(id.to_string());
    true
}

/// Remove an id when present; returns whether it changed.
fn remove_id(list: &mut Vec<String>, id: &str) -> bool {
    if let Some(position) = list.iter().position(|existing| existing == id) {
        list.remove(position);
        true
    } else {
        false
    }
}

/// Add `source_id` to the target node's `superseded_by` (the inverse of
/// a supersedes edge), through the canonical write path. The inverse
/// target's version is captured by a same-call re-read of the target
/// and threaded through the checked writers, so the inverse-side write
/// is a true read-modify-write against the version the source-side
/// validation observed — no internal fresh-version substitution.
fn add_superseded_by(vault: &Vault, node: &Node, source_id: &str) -> Result<(), LinksError> {
    match node {
        Node::Doc(target_doc_id) => {
            let target_doc = doc::read_doc(vault, target_doc_id)?;
            let target_version = target_doc.version();
            let mut superseded_by = doc_string_list(&target_doc, "superseded_by");
            if push_unique(&mut superseded_by, source_id) {
                doc_set_string_list(
                    vault,
                    target_doc_id,
                    "superseded_by",
                    &superseded_by,
                    &target_version,
                )?;
            }
        }
        Node::Issue(target_issue_id) | Node::Archived(target_issue_id) => {
            let mut target_issue = issue::read_issue(vault, target_issue_id)?;
            let target_version = target_issue.version();
            if push_unique(&mut target_issue.superseded_by, source_id) {
                target_issue.record_change(
                    &issue::now_rfc3339(),
                    &format!("superseded_by: {source_id}"),
                );
                issue::write_issue_checked(vault, &target_issue, &target_version)?;
            }
        }
        Node::Deleted(_) => {}
    }
    Ok(())
}

/// Remove `source_id` from the target node's `superseded_by`. Same
/// checked-seam contract as [`add_superseded_by`].
fn remove_superseded_by(vault: &Vault, node: &Node, source_id: &str) -> Result<(), LinksError> {
    match node {
        Node::Doc(target_doc_id) => {
            let target_doc = doc::read_doc(vault, target_doc_id)?;
            let target_version = target_doc.version();
            let mut superseded_by = doc_string_list(&target_doc, "superseded_by");
            if remove_id(&mut superseded_by, source_id) {
                doc_set_string_list(
                    vault,
                    target_doc_id,
                    "superseded_by",
                    &superseded_by,
                    &target_version,
                )?;
            }
        }
        Node::Issue(target_issue_id) | Node::Archived(target_issue_id) => {
            let mut target_issue = issue::read_issue(vault, target_issue_id)?;
            let target_version = target_issue.version();
            if remove_id(&mut target_issue.superseded_by, source_id) {
                target_issue.record_change(
                    &issue::now_rfc3339(),
                    &format!("superseded_by: -{source_id}"),
                );
                issue::write_issue_checked(vault, &target_issue, &target_version)?;
            }
        }
        Node::Deleted(_) => {}
    }
    Ok(())
}

/// Add `source_id` to the target issue's `blocks` (the inverse of a
/// `blocked_by` edge), through the canonical checked write path. The
/// inverse target's version is captured by a same-call re-read and
/// threaded through the checked writer — no internal fresh-version
/// substitution. Docs and deleted nodes carry no managed `blocks`
/// field and are skipped.
fn add_blocks(vault: &Vault, node: &Node, source_id: &str) -> Result<(), LinksError> {
    match node {
        Node::Issue(target_issue_id) | Node::Archived(target_issue_id) => {
            let mut target_issue = issue::read_issue(vault, target_issue_id)?;
            let target_version = target_issue.version();
            if push_unique(&mut target_issue.blocks, source_id) {
                target_issue.record_change(&issue::now_rfc3339(), &format!("blocks: {source_id}"));
                issue::write_issue_checked(vault, &target_issue, &target_version)?;
            }
        }
        Node::Doc(_) | Node::Deleted(_) => {}
    }
    Ok(())
}

/// Remove `source_id` from the target issue's `blocks`. Same checked-seam
/// contract as [`add_blocks`].
fn remove_blocks(vault: &Vault, node: &Node, source_id: &str) -> Result<(), LinksError> {
    match node {
        Node::Issue(target_issue_id) | Node::Archived(target_issue_id) => {
            let mut target_issue = issue::read_issue(vault, target_issue_id)?;
            let target_version = target_issue.version();
            if remove_id(&mut target_issue.blocks, source_id) {
                target_issue.record_change(&issue::now_rfc3339(), &format!("blocks: -{source_id}"));
                issue::write_issue_checked(vault, &target_issue, &target_version)?;
            }
        }
        Node::Doc(_) | Node::Deleted(_) => {}
    }
    Ok(())
}

/// Validate an `--issue` related target: it must resolve to a live or
/// closed-archived issue; a trashed issue errors loudly naming the trash
/// archive.
///
/// # Errors
///
/// [`LinksError::Deleted`] when the target is a trashed (deleted) issue;
/// [`LinksError::NotAnIssue`] when it resolves to nothing issue-like;
/// [`LinksError::Archive`] when the archive reads fail.
pub fn assert_issue_target(vault: &Vault, target: &str) -> Result<(), LinksError> {
    let normalized = graph::normalize_target(target);
    if archive::trash_effective_records(vault)?
        .iter()
        .any(|record| record.id == normalized)
    {
        return Err(LinksError::Deleted {
            target: target.to_string(),
            archive: trash_archive_display(vault),
        });
    }
    if issue::find_issue_path(vault, &normalized).is_ok() {
        return Ok(());
    }
    if archive::read_closed_archived(vault, &normalized)?.is_some() {
        return Ok(());
    }
    Err(LinksError::NotAnIssue(target.to_string()))
}

/// The written `## Related` entry line for a kind/target/label combo
/// (mirrors what the edit ops append).
#[must_use]
pub fn related_entry_line(kind: RelatedKind, target: &str, label: Option<&str>) -> String {
    match kind {
        RelatedKind::Issue => match label {
            Some(label) => format!("- [[{target}|{label}]]\n"),
            None => format!("- [[{target}]]\n"),
        },
        RelatedKind::Doc | RelatedKind::Uri => {
            let label = label.unwrap_or(target);
            format!("- [{label}]({target})\n")
        }
    }
}

/// The default label for a `--doc` target without an explicit label: the
/// target doc's title when readable, else the path file stem.
#[must_use]
pub fn default_doc_label(vault: &Vault, target: &str) -> String {
    if let Ok(target_doc) = doc::read_doc(vault, target)
        && let Some(title) = target_doc.field_str("title")
    {
        return title;
    }
    Path::new(target)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(target)
        .to_string()
}

/// Add a `## Related` entry to a DOC (`related add`): `--issue` writes a
/// wikilink, `--doc` a path link, `--uri` an external link; the section
/// is created before `## History`/`## Comments` when missing. Targets are
/// validated (archive-aware for issues; self-links and deleted issues
/// rejected).
///
/// `expected_version` is the caller-supplied token from a prior
/// numbered read; the seam validates the token against the just-read
/// snapshot before any byte on disk is touched. An empty token is
/// rejected as
/// [`LinksError::Precondition`]
/// (class `precondition_required`) before the doc is read; a stale token
/// is rejected as [`LinksError::Precondition`] (class `precondition_failed`) before the body write.
///
/// # Errors
///
/// [`LinksError::NotFound`] when the doc does not exist;
/// [`LinksError::NotAnIssue`] / [`LinksError::Deleted`] / [`LinksError::Edit`]
/// for invalid targets and edit failures; [`LinksError::Precondition`]
/// (class `precondition_required`)
/// when `expected_version` is empty; [`LinksError::Precondition`]
/// (class `precondition_failed`) when
/// the caller's token does not match the current doc.
pub fn doc_related_add(
    vault: &Vault,
    id: &str,
    kind: RelatedKind,
    target: &str,
    label: Option<&str>,
    expected_version: &str,
) -> Result<RelatedAddOut, LinksError> {
    if expected_version.is_empty() {
        return Err(LinksError::Precondition(
            crate::mutation::PreconditionError::required(id),
        ));
    }
    let doc = doc::read_doc(vault, id)?;
    doc::validate_version(&doc, expected_version)?;
    // The `## Related` section is config-gated (doc_sections config):
    // a doc type with `doc_sections.related: false` cannot receive
    // entries — the section would be created or extended against the
    // vault's config. The type is the one the read surfaces attribute:
    // a register entry's declared type, else the frontmatter type.
    let doc_type = crate::doc::reported_type(vault, &doc);
    let sections = vault
        .doc_sections_config()
        .map_err(|error| LinksError::Config(error.to_string()))?;
    if !sections.enabled(&doc_type, crate::doc_sections::Section::Related) {
        return Err(LinksError::SectionDisabled(doc_type));
    }
    let doc_id = doc_identity(vault, &doc);
    let self_target = vault_relative(vault, &doc.path);
    let targets = link_targets(vault)?;
    // Targets are written trimmed — the read-back list
    // and verify compare the parsed, trimmed form (a verbatim write of
    // padded input would fail the A4 verify after a successful write).
    // The trimmed form is the canonical target everywhere downstream
    // (`related_entry_line`, validation, verify, remove, label-default).
    let target = target.trim();
    // The write persists the canonical source-relative destination for
    // path targets; an issue id or URL passes through unchanged. The
    // report, the entry line, and the read-back verify all name the
    // persisted form.
    let written_target = match kind {
        RelatedKind::Issue => target.to_string(),
        RelatedKind::Doc | RelatedKind::Uri => link_form::emit(&self_target, target),
    };
    let label = match kind {
        RelatedKind::Issue => label.map(str::to_string),
        RelatedKind::Doc => {
            Some(label.map_or_else(|| default_doc_label(vault, target), str::to_string))
        }
        RelatedKind::Uri => Some(label.map_or_else(|| written_target.clone(), str::to_string)),
    };
    let entry = related_entry_line(kind, &written_target, label.as_deref());
    let span = edit_ops::SpanOwnership::for_context(crate::target::context_for_path(
        vault,
        crate::target::TargetKind::ImportedDoc,
        &doc.path,
    ));
    let out = match kind {
        RelatedKind::Issue => {
            assert_issue_target(vault, target)?;
            edit_ops::related_add_issue(
                &doc.doc.body,
                target,
                label.as_deref(),
                &self_target,
                &targets,
                span,
            )?
        }
        RelatedKind::Doc | RelatedKind::Uri => {
            // The write validates the caller's input (the issue-path
            // convention check keys on it) and emits the canonical form.
            let label = label.as_deref().unwrap_or(&written_target);
            edit_ops::related_add(&doc.doc.body, label, target, &self_target, &targets, span)?
        }
    };
    if out != doc.doc.body {
        doc::write_doc_body_checked(vault, id, expected_version, &out)?;
    }
    // No false success. After the write — or when the
    // produced body was byte-identical to the current one (an
    // idempotent/no-op path) — the entry MUST be present on read-back.
    // A success result without a persisted entry is a false success and
    // is reported as a loud, specific error instead. This also covers
    // writer/resolver quirks that could silently drop the entry.
    verify_related_added(vault, id, kind, &written_target)?;
    Ok(RelatedAddOut {
        id: doc_id,
        kind,
        target: written_target,
        label,
        entry,
    })
}

/// The identity a related-links report carries: the frontmatter id when
/// the doc has one, else the doc's vault-relative path. A register entry's
/// identity is its path, so the related body family serves it without
/// inventing an id for the file.
fn doc_identity(vault: &Vault, doc: &doc::Doc) -> String {
    crate::doc::reported_id(vault, doc).unwrap_or_else(|| vault_relative(vault, &doc.path))
}

/// Verify that a `related add` entry is actually present in the doc on
/// read-back guarantee: the entry must be listed by
/// [`doc_related_list`]. Returns a loud, specific error when it is
/// absent.
///
/// # Errors
///
/// [`LinksError::Edit`] with a message naming the section and the
/// missing entry when the entry is not present after the add.
fn verify_related_added(
    vault: &Vault,
    id: &str,
    kind: RelatedKind,
    target: &str,
) -> Result<(), LinksError> {
    let listed = doc_related_list(vault, id)?;
    let present = listed.entries.iter().any(|entry| {
        entry.target == target
            && matches!(
                (kind, entry.kind),
                (RelatedKind::Issue, RelatedEntryKind::Wikilink)
                    | (RelatedKind::Doc | RelatedKind::Uri, RelatedEntryKind::Link)
            )
    });
    if present {
        return Ok(());
    }
    Err(LinksError::Edit(parse::ParseError::EditFailed {
        op: "related_add",
        message: format!(
            "success reported but the `## Related` entry for {target:?} is not present \
             in the doc after the write — the section could not be addressed; \
             re-read the doc and retry"
        ),
    }))
}

/// Add a `## Related` entry to an ISSUE (mirror of [`doc_related_add`]).
/// Works on live and archived issues (archived records materialize and
/// re-compact through the canonical writer).
///
/// `expected_version` is the caller-supplied token from a prior
/// numbered read; the seam validates the token against the just-read
/// issue before any byte on disk is touched. An empty token is rejected
/// as [`LinksError::Precondition`]
/// (class `precondition_required`)
/// before the issue is read; a stale token is rejected as
/// [`LinksError::Precondition`] (class `precondition_failed`) before the body write.
///
/// # Errors
///
/// [`LinksError::Issue`] when the issue does not exist;
/// [`LinksError::NotAnIssue`] / [`LinksError::Deleted`] / [`LinksError::Edit`]
/// for invalid targets and edit failures; [`LinksError::Precondition`]
/// (class `precondition_required`)
/// when `expected_version` is empty; [`LinksError::Precondition`]
/// (class `precondition_failed`) when
/// the caller's token does not match the current rendered issue.
pub fn issue_related_add(
    vault: &Vault,
    id: &str,
    kind: RelatedKind,
    target: &str,
    label: Option<&str>,
    expected_version: &str,
) -> Result<RelatedAddOut, LinksError> {
    if expected_version.is_empty() {
        return Err(LinksError::Precondition(
            crate::mutation::PreconditionError::required(id),
        ));
    }
    let mut issue = issue::read_issue(vault, id)?;
    issue::validate_issue_version_on_disk(vault, &issue, expected_version)?;
    let issue_id = issue.id.clone();
    // Explicit self-link check: the target must not resolve to the issue
    // being edited (the general validate_wikilink_target check
    // can miss this when the issue is both materialized and archived).
    if kind == RelatedKind::Issue {
        let normalized_target = graph::normalize_target(target);
        if normalized_target == issue_id {
            return Err(LinksError::Edit(parse::ParseError::EditFailed {
                op: "issue_related_add",
                message: format!(
                    "target {target:?} is a self-link: an issue may not relate to itself"
                ),
            }));
        }
    }
    // The issue's own configured path: derived through the
    // canonical path builder, so custom `paths.issues` layouts and
    // project layouts match the real file the link targets carry.
    let self_target = crate::graph::vault_relative_path(
        vault,
        &crate::issue::issue_path_for(
            vault,
            issue.project.as_deref(),
            issue.status,
            &issue.id,
            &issue.slug,
        ),
    );
    let targets = link_targets(vault)?;
    // Targets are written trimmed (mirror of the
    // doc-side seam) — the read-back verify compares the parsed,
    // trimmed form, so the trimmed target is canonical downstream
    // (entry line, validation, verify, remove, label-default).
    let target = target.trim();
    // The write persists the canonical source-relative destination for
    // path targets; an issue id or URL passes through unchanged (the
    // mirror of the doc-side seam).
    let written_target = match kind {
        RelatedKind::Issue => target.to_string(),
        RelatedKind::Doc | RelatedKind::Uri => link_form::emit(&self_target, target),
    };
    let label = match kind {
        RelatedKind::Issue => label.map(str::to_string),
        RelatedKind::Doc => {
            Some(label.map_or_else(|| default_doc_label(vault, target), str::to_string))
        }
        RelatedKind::Uri => Some(label.map_or_else(|| written_target.clone(), str::to_string)),
    };
    let entry = related_entry_line(kind, &written_target, label.as_deref());
    let span = edit_ops::SpanOwnership::for_context(crate::target::context_for_path(
        vault,
        crate::target::TargetKind::LiveIssue,
        std::path::Path::new(&self_target),
    ));
    let out = match kind {
        RelatedKind::Issue => {
            assert_issue_target(vault, target)?;
            edit_ops::related_add_issue(
                &issue.body,
                target,
                label.as_deref(),
                &self_target,
                &targets,
                span,
            )?
        }
        RelatedKind::Doc | RelatedKind::Uri => {
            // The write validates the caller's input (the issue-path
            // convention check keys on it) and emits the canonical form.
            let label = label.as_deref().unwrap_or(&written_target);
            edit_ops::related_add(&issue.body, label, target, &self_target, &targets, span)?
        }
    };
    if out != issue.body {
        issue.body = out;
        issue.record_change(
            &issue::now_rfc3339(),
            &format!("related: {} {written_target}", kind.as_str()),
        );
        issue::write_issue_checked(vault, &issue, expected_version)?;
    }
    // No false success — the entry must be present on
    // read-back after a success (mirror of the doc-side verification).
    verify_issue_related_added(vault, id, kind, &written_target)?;
    Ok(RelatedAddOut {
        id: issue_id,
        kind,
        target: written_target,
        label,
        entry,
    })
}

/// Verify that a `related add` entry is actually present in the issue on
/// read-back guarantee (mirror of
/// [`verify_related_added`]).
///
/// # Errors
///
/// [`LinksError::Edit`] naming the section and the missing entry when
/// the entry is not present after the add.
fn verify_issue_related_added(
    vault: &Vault,
    id: &str,
    kind: RelatedKind,
    target: &str,
) -> Result<(), LinksError> {
    let listed = issue_related_list(vault, id)?;
    let present = listed.entries.iter().any(|entry| {
        entry.target == target
            && matches!(
                (kind, entry.kind),
                (RelatedKind::Issue, RelatedEntryKind::Wikilink)
                    | (RelatedKind::Doc | RelatedKind::Uri, RelatedEntryKind::Link)
            )
    });
    if present {
        return Ok(());
    }
    Err(LinksError::Edit(parse::ParseError::EditFailed {
        op: "issue_related_add",
        message: format!(
            "success reported but the `## Related` entry for {target:?} is not present \
             in the issue after the write — the section could not be addressed; \
             re-read the issue and retry"
        ),
    }))
}

/// Remove every `## Related` entry of the given kind matching the target
/// from a DOC. No match is a no-op.
///
/// `expected_version` is the caller-supplied token from a prior
/// numbered read; the seam validates the token against the just-read
/// doc before any byte on disk is touched. A no-op match is also gated:
/// the token is validated even
/// when nothing on disk changes, so a stale token surfaces loudly
/// instead of silently succeeding.
///
/// # Errors
///
/// [`LinksError::NotFound`] when the doc does not exist;
/// [`LinksError::Precondition`] (class `precondition_required`) when `expected_version` is empty;
/// [`LinksError::Precondition`]
/// (class `precondition_failed`) when the caller's token does not match
/// the current doc.
pub fn doc_related_remove(
    vault: &Vault,
    id: &str,
    kind: RelatedKind,
    target: &str,
    expected_version: &str,
) -> Result<RelatedRemoveOut, LinksError> {
    if expected_version.is_empty() {
        return Err(LinksError::Precondition(
            crate::mutation::PreconditionError::required(id),
        ));
    }
    let doc = doc::read_doc(vault, id)?;
    doc::validate_version(&doc, expected_version)?;
    let doc_id = doc_identity(vault, &doc);
    let self_target = vault_relative(vault, &doc.path);
    let (out, removed) =
        edit_ops::related_remove(&doc.doc.body, kind.into(), target, &self_target)?;
    if removed > 0 {
        doc::write_doc_body_checked(vault, id, expected_version, &out)?;
    }
    Ok(RelatedRemoveOut {
        id: doc_id,
        removed,
    })
}

/// Remove every `## Related` entry of the given kind matching the target
/// from an ISSUE. Same checked-seam contract as [`doc_related_remove`].
///
/// # Errors
///
/// [`LinksError::Issue`] when the issue does not exist;
/// [`LinksError::Precondition`] (class `precondition_required`) when `expected_version` is empty;
/// [`LinksError::Precondition`]
/// (class `precondition_failed`) when the caller's token does not match
/// the current rendered issue.
pub fn issue_related_remove(
    vault: &Vault,
    id: &str,
    kind: RelatedKind,
    target: &str,
    expected_version: &str,
) -> Result<RelatedRemoveOut, LinksError> {
    if expected_version.is_empty() {
        return Err(LinksError::Precondition(
            crate::mutation::PreconditionError::required(id),
        ));
    }
    let mut issue = issue::read_issue(vault, id)?;
    issue::validate_issue_version_on_disk(vault, &issue, expected_version)?;
    let issue_id = issue.id.clone();
    // The issue's own configured path — the resolution
    // base for the removal matching (mirror of the add seam).
    let self_target = crate::graph::vault_relative_path(
        vault,
        &crate::issue::issue_path_for(
            vault,
            issue.project.as_deref(),
            issue.status,
            &issue.id,
            &issue.slug,
        ),
    );
    let (out, removed) = edit_ops::related_remove(&issue.body, kind.into(), target, &self_target)?;
    if removed > 0 {
        issue.body = out;
        issue.record_change(
            &issue::now_rfc3339(),
            &format!("related: -{} {target}", kind.as_str()),
        );
        issue::write_issue_checked(vault, &issue, expected_version)?;
    }
    Ok(RelatedRemoveOut {
        id: issue_id,
        removed,
    })
}

/// List a DOC's `## Related` entries in source order.
///
/// # Errors
///
/// [`LinksError::NotFound`] when the doc does not exist.
pub fn doc_related_list(vault: &Vault, id: &str) -> Result<RelatedListOut, LinksError> {
    let doc = doc::read_doc(vault, id)?;
    let doc_id = doc_identity(vault, &doc);
    Ok(RelatedListOut {
        id: doc_id,
        entries: edit_ops::related_list(&doc.doc.body),
    })
}

/// List an ISSUE's `## Related` entries in source order.
///
/// # Errors
///
/// [`LinksError::Issue`] when the issue does not exist.
pub fn issue_related_list(vault: &Vault, id: &str) -> Result<RelatedListOut, LinksError> {
    let issue = issue::read_issue(vault, id)?;
    Ok(RelatedListOut {
        id: issue.id,
        entries: edit_ops::related_list(&issue.body),
    })
}

/// Add a supersedes edge to a DOC: `supersedes: [target]` on the source
/// and `superseded_by: [source]` on the target (both ID-based). Validated:
/// the target must resolve (archive-aware for issues; deleted rejected),
/// no self-links, no cycles (the error names the cycle path), and ADR
/// chains stay monotonic. Idempotent: re-adding the same edge is a
/// no-op.
///
/// `expected_version` is the caller-supplied token from a prior
/// numbered read; the seam validates the token against the just-read
/// source doc before any byte on disk is touched. The inverse target
/// write uses the target's
/// same-call re-read version (no fresh-version substitution).
///
/// # Errors
///
/// [`LinksError::NotFound`] / [`LinksError::TargetNotFound`] /
/// [`LinksError::Deleted`] / [`LinksError::SelfLink`] /
/// [`LinksError::Cycle`] / [`LinksError::AdrMonotonic`] /
/// [`LinksError::Doc`] / [`LinksError::Precondition`] (class `precondition_required`) /
/// [`LinksError::Precondition`] (class `precondition_failed`) — see each variant.
pub fn doc_supersedes_add(
    vault: &Vault,
    id: &str,
    target: &str,
    expected_version: &str,
) -> Result<SupersedesOut, LinksError> {
    if expected_version.is_empty() {
        return Err(LinksError::Precondition(
            crate::mutation::PreconditionError::required(id),
        ));
    }
    let source = doc::read_doc(vault, id)?;
    doc::validate_version(&source, expected_version)?;
    let source_id = source
        .field_str("id")
        .ok_or_else(|| LinksError::NotFound(format!("doc {id} has no id field")))?;
    let node = validate_supersedes_target(vault, &source_id, target)?;
    let target_id = node
        .id()
        .ok_or_else(|| LinksError::Deleted {
            target: target.to_string(),
            archive: trash_archive_display(vault),
        })?
        .to_string();
    if let Some(cycle) = find_cycle(vault, &source_id, &target_id)? {
        return Err(LinksError::Cycle(cycle.join(" -> ")));
    }
    if let Node::Doc(target_doc_id) = &node {
        let target_doc = doc::read_doc(vault, target_doc_id)?;
        check_adr_monotonic(&source, &source_id, &target_doc, target_doc_id)?;
    }
    let mut supersedes = doc_string_list(&source, "supersedes");
    let changed = push_unique(&mut supersedes, &target_id);
    if changed {
        doc_set_string_list(vault, id, "supersedes", &supersedes, expected_version)?;
    }
    add_superseded_by(vault, &node, &source_id)?;
    let after = doc::read_doc(vault, id)?;
    Ok(SupersedesOut {
        id: source_id,
        target: Some(target_id),
        changed,
        supersedes: doc_string_list(&after, "supersedes"),
        superseded_by: doc_string_list(&after, "superseded_by"),
    })
}

/// Add a supersedes edge to an ISSUE (mirror of
/// [`doc_supersedes_add`]). Issues carry no ADR number, so the
/// monotonicity rule does not apply. Works on archived issues
/// (materialize + re-compact).
///
/// `expected_version` is the caller-supplied token from a prior
/// numbered read; the seam validates the token against the just-read
/// source issue before any byte on disk is touched. The inverse target
/// write uses the target's same-call re-read version (no fresh-version
/// substitution).
///
/// # Errors
///
/// [`LinksError::Issue`] / [`LinksError::TargetNotFound`] /
/// [`LinksError::Deleted`] / [`LinksError::SelfLink`] /
/// [`LinksError::Cycle`] / [`LinksError::Precondition`] (class `precondition_required`) /
/// [`LinksError::Precondition`] (class `precondition_failed`).
pub fn issue_supersedes_add(
    vault: &Vault,
    id: &str,
    target: &str,
    expected_version: &str,
) -> Result<SupersedesOut, LinksError> {
    if expected_version.is_empty() {
        return Err(LinksError::Precondition(
            crate::mutation::PreconditionError::required(id),
        ));
    }
    let mut source = issue::read_issue(vault, id)?;
    issue::validate_issue_version_on_disk(vault, &source, expected_version)?;
    let source_id = source.id.clone();
    let node = validate_supersedes_target(vault, &source_id, target)?;
    let target_id = node
        .id()
        .ok_or_else(|| LinksError::Deleted {
            target: target.to_string(),
            archive: trash_archive_display(vault),
        })?
        .to_string();
    if let Some(cycle) = find_cycle(vault, &source_id, &target_id)? {
        return Err(LinksError::Cycle(cycle.join(" -> ")));
    }
    let changed = push_unique(&mut source.supersedes, &target_id);
    if changed {
        source.record_change(&issue::now_rfc3339(), &format!("supersedes: {target_id}"));
        issue::write_issue_checked(vault, &source, expected_version)?;
    }
    add_superseded_by(vault, &node, &source_id)?;
    let after = issue::read_issue(vault, id)?;
    Ok(SupersedesOut {
        id: source_id,
        target: Some(target_id),
        changed,
        supersedes: after.supersedes,
        superseded_by: after.superseded_by,
    })
}

/// Remove a supersedes edge from a DOC: the target leaves the source's
/// `supersedes` and, when the target still resolves, the source leaves
/// the target's `superseded_by`. No-op when the edge is absent. The
/// target is resolved to its canonical id first (a stem/path argument
/// removes the edge written with the id).
///
/// `expected_version` is the caller-supplied token from a prior
/// numbered read; the seam validates the token against the just-read
/// source doc before any byte on disk is touched. A no-op match is also
/// gated: the token is
/// validated even when nothing on disk changes.
///
/// # Errors
///
/// [`LinksError::NotFound`] when the doc does not exist;
/// [`LinksError::Precondition`] (class `precondition_required`) when `expected_version` is empty;
/// [`LinksError::Precondition`]
/// (class `precondition_failed`) when the caller's token does not match
/// the current doc.
pub fn doc_supersedes_remove(
    vault: &Vault,
    id: &str,
    target: &str,
    expected_version: &str,
) -> Result<SupersedesOut, LinksError> {
    if expected_version.is_empty() {
        return Err(LinksError::Precondition(
            crate::mutation::PreconditionError::required(id),
        ));
    }
    let source = doc::read_doc(vault, id)?;
    doc::validate_version(&source, expected_version)?;
    let source_id = source
        .field_str("id")
        .ok_or_else(|| LinksError::NotFound(format!("doc {id} has no id field")))?;
    let node = resolve_node(vault, target)?;
    let target_id = node
        .as_ref()
        .and_then(Node::id)
        .map_or_else(|| graph::normalize_target(target), str::to_string);
    let mut supersedes = doc_string_list(&source, "supersedes");
    let changed = remove_id(&mut supersedes, &target_id);
    if changed {
        doc_set_string_list(vault, id, "supersedes", &supersedes, expected_version)?;
    }
    if let Some(node) = node {
        remove_superseded_by(vault, &node, &source_id)?;
    }
    let after = doc::read_doc(vault, id)?;
    Ok(SupersedesOut {
        id: source_id,
        target: Some(target_id),
        changed,
        supersedes: doc_string_list(&after, "supersedes"),
        superseded_by: doc_string_list(&after, "superseded_by"),
    })
}

/// Remove a supersedes edge from an ISSUE (mirror of
/// [`doc_supersedes_remove`]). Same checked-seam contract.
///
/// # Errors
///
/// [`LinksError::Issue`] when the issue does not exist;
/// [`LinksError::Precondition`] (class `precondition_required`) when `expected_version` is empty;
/// [`LinksError::Precondition`]
/// (class `precondition_failed`) when the caller's token does not match
/// the current rendered issue.
pub fn issue_supersedes_remove(
    vault: &Vault,
    id: &str,
    target: &str,
    expected_version: &str,
) -> Result<SupersedesOut, LinksError> {
    if expected_version.is_empty() {
        return Err(LinksError::Precondition(
            crate::mutation::PreconditionError::required(id),
        ));
    }
    let mut source = issue::read_issue(vault, id)?;
    issue::validate_issue_version_on_disk(vault, &source, expected_version)?;
    let source_id = source.id.clone();
    let node = resolve_node(vault, target)?;
    let target_id = node
        .as_ref()
        .and_then(Node::id)
        .map_or_else(|| graph::normalize_target(target), str::to_string);
    let changed = remove_id(&mut source.supersedes, &target_id);
    if changed {
        source.record_change(&issue::now_rfc3339(), &format!("supersedes: -{target_id}"));
        issue::write_issue_checked(vault, &source, expected_version)?;
    }
    if let Some(node) = node {
        remove_superseded_by(vault, &node, &source_id)?;
    }
    let after = issue::read_issue(vault, id)?;
    Ok(SupersedesOut {
        id: source_id,
        target: Some(target_id),
        changed,
        supersedes: after.supersedes,
        superseded_by: after.superseded_by,
    })
}

/// List a DOC's `supersedes` / `superseded_by` frontmatter lists.
///
/// # Errors
///
/// [`LinksError::NotFound`] when the doc does not exist.
pub fn doc_supersedes_list(vault: &Vault, id: &str) -> Result<SupersedesOut, LinksError> {
    let source = doc::read_doc(vault, id)?;
    let source_id = source
        .field_str("id")
        .ok_or_else(|| LinksError::NotFound(format!("doc {id} has no id field")))?;
    Ok(SupersedesOut {
        id: source_id,
        target: None,
        changed: false,
        supersedes: doc_string_list(&source, "supersedes"),
        superseded_by: doc_string_list(&source, "superseded_by"),
    })
}

/// List an ISSUE's `supersedes` / `superseded_by` frontmatter lists.
///
/// # Errors
///
/// [`LinksError::Issue`] when the issue does not exist.
pub fn issue_supersedes_list(vault: &Vault, id: &str) -> Result<SupersedesOut, LinksError> {
    let source = issue::read_issue(vault, id)?;
    Ok(SupersedesOut {
        id: source.id,
        target: None,
        changed: false,
        supersedes: source.supersedes,
        superseded_by: source.superseded_by,
    })
}

/// Add a `blocked_by` edge to an ISSUE: the source gains the target in
/// its `blocked_by` list and the target gains the source in its `blocks`
/// list — the mirror-maintained directed dependency pair. The target
/// must resolve to a live or closed-archived issue (dependency edges are
/// issue-to-issue; docs and deleted issues are rejected loudly). Cycles
/// are legal writes — `doctor` flags them — and only a self-edge is
/// rejected at the operation. Works on archived issues (materialize +
/// re-compact).
///
/// `expected_version` is the caller-supplied token from a prior numbered
/// read; the seam validates the token against the just-read source issue
/// before any byte on disk is touched. The inverse target write uses the
/// target's same-call re-read version (no fresh-version substitution).
///
/// # Errors
///
/// [`LinksError::Issue`] / [`LinksError::TargetNotFound`] /
/// [`LinksError::Deleted`] / [`LinksError::NotAnIssue`] /
/// [`LinksError::SelfLink`] / [`LinksError::Precondition`] (class
/// `precondition_required`) / [`LinksError::Precondition`] (class
/// `precondition_failed`).
pub fn issue_deps_add(
    vault: &Vault,
    id: &str,
    target: &str,
    expected_version: &str,
) -> Result<DepsOut, LinksError> {
    if expected_version.is_empty() {
        return Err(LinksError::Precondition(
            crate::mutation::PreconditionError::required(id),
        ));
    }
    let mut source = issue::read_issue(vault, id)?;
    issue::validate_issue_version_on_disk(vault, &source, expected_version)?;
    let source_id = source.id.clone();
    let node = validate_deps_target(vault, &source_id, target)?;
    let target_id = node
        .id()
        .ok_or_else(|| LinksError::Deleted {
            target: target.to_string(),
            archive: trash_archive_display(vault),
        })?
        .to_string();
    let changed = push_unique(&mut source.blocked_by, &target_id);
    if changed {
        source.record_change(&issue::now_rfc3339(), &format!("blocked_by: {target_id}"));
        issue::write_issue_checked(vault, &source, expected_version)?;
    }
    add_blocks(vault, &node, &source_id)?;
    let after = issue::read_issue(vault, id)?;
    Ok(DepsOut {
        id: source_id,
        target: Some(target_id),
        changed,
        blocked_by: after.blocked_by,
        blocks: after.blocks,
    })
}

/// Remove a `blocked_by` edge from an ISSUE: the target leaves the
/// source's `blocked_by` and, when the target still resolves, the source
/// leaves the target's `blocks`. No-op when the edge is absent. The
/// target is resolved to its canonical id first (a stem/path argument
/// removes the edge written with the id); an unresolvable target removes
/// the normalized id from the source only.
///
/// `expected_version` is the caller-supplied token from a prior numbered
/// read; the seam validates the token against the just-read source issue
/// before any byte on disk is touched. A no-op match is also gated: the
/// token is validated even when nothing on disk changes.
///
/// # Errors
///
/// [`LinksError::Issue`] when the issue does not exist;
/// [`LinksError::Precondition`] (class `precondition_required`) when
/// `expected_version` is empty; [`LinksError::Precondition`] (class
/// `precondition_failed`) when the caller's token does not match the
/// current rendered issue.
pub fn issue_deps_remove(
    vault: &Vault,
    id: &str,
    target: &str,
    expected_version: &str,
) -> Result<DepsOut, LinksError> {
    if expected_version.is_empty() {
        return Err(LinksError::Precondition(
            crate::mutation::PreconditionError::required(id),
        ));
    }
    let mut source = issue::read_issue(vault, id)?;
    issue::validate_issue_version_on_disk(vault, &source, expected_version)?;
    let source_id = source.id.clone();
    let node = resolve_node(vault, target)?;
    let target_id = node
        .as_ref()
        .and_then(Node::id)
        .map_or_else(|| graph::normalize_target(target), str::to_string);
    let changed = remove_id(&mut source.blocked_by, &target_id);
    if changed {
        source.record_change(&issue::now_rfc3339(), &format!("blocked_by: -{target_id}"));
        issue::write_issue_checked(vault, &source, expected_version)?;
    }
    if let Some(node) = node {
        remove_blocks(vault, &node, &source_id)?;
    }
    let after = issue::read_issue(vault, id)?;
    Ok(DepsOut {
        id: source_id,
        target: Some(target_id),
        changed,
        blocked_by: after.blocked_by,
        blocks: after.blocks,
    })
}

/// List an ISSUE's `blocked_by` / `blocks` frontmatter lists.
///
/// # Errors
///
/// [`LinksError::Issue`] when the issue does not exist.
pub fn issue_deps_list(vault: &Vault, id: &str) -> Result<DepsOut, LinksError> {
    let source = issue::read_issue(vault, id)?;
    Ok(DepsOut {
        id: source.id,
        target: None,
        changed: false,
        blocked_by: source.blocked_by,
        blocks: source.blocks,
    })
}
