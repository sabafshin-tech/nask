// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Folded element operations of the unified edit surface: the
//! frontmatter/category family, the link/wikilink mutation sextet, the
//! block-elements family (sections, tables, items, callouts, code
//! blocks, details), the relationships family (related/supersedes
//! edges and comment adds over docs AND issues), and the line-surgery
//! trio.
//!
//! The dedicated body-mutation tools are exposed as typed [`ElementOp`]
//! variants through the general `edit` tool. The conventions below are
//! THE PATTERN every element family follows:
//!
//! - **Discriminator convention**:
//!   the enum is serde-internally tagged with `"op"` +
//!   `snake_case` names, so schemars emits `oneOf` members whose
//!   `properties.op` carries a `const` discriminator — the
//!   machine-readable route surface the surface-eval harness extracts.
//! - **Single-site validation**: the value parsing, reserved-key
//!   guards, and text transforms live ONCE, in
//!   [`ElementOp::prepare_text`] — one
//!   constructor per variant, consumed by both frontends through the
//!   shared seam ([`crate::unified::edit_elements`]).
//! - **Family scope**: only MUTATION members fold. The reads of the
//!   same families live in the read surface (element listings →
//!   `elements`, the doc read family → `read`'s views, the entity
//!   listings → `list`).

use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::edit_batch::EditKind;
use crate::parse;
use crate::vault::Vault;

const FRONTMATTER_RESERVED_SUGGESTION: &str = "choose an unreserved field name (id/type/title and the auto fields are managed); ids are tool-generated";

/// One folded element operation of a unified edit batch. Internally tagged ("op": <name>); variant structs are the wire shapes the golden schema freezes. Adding a family's ops means adding variants HERE plus their executor arm in the unified seam — never a second tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[expect(
    clippy::doc_markdown,
    reason = "model-facing schema text is plain prose with no markdown backticks"
)]
#[expect(
    rustdoc::broken_intra_doc_links,
    reason = "model-facing schema text is plain prose; bracket examples are literal text"
)]
#[expect(
    rustdoc::invalid_html_tags,
    reason = "model-facing schema text is plain prose; angle-bracket examples are literal text"
)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ElementOp {
    /// Set one frontmatter field of a doc.
    FrontmatterSet(FrontmatterSetOp),
    /// Merge a JSON object into a doc's frontmatter.
    FrontmatterSetJson(FrontmatterSetJsonOp),
    /// Remove one frontmatter field of a doc.
    FrontmatterRemove(FrontmatterRemoveOp),
    /// Relocate a research-note doc into another category directory (frontmatter + directory placement, atomic).
    CategorySet(CategorySetOp),
    /// Add a markdown link to the target section, or to the ## Related section when related is set (mutually exclusive with path).
    LinkAdd(LinkAddOp),
    /// Replace the label and/or uri of a markdown link by index.
    LinkEdit(LinkEditOp),
    /// Remove a markdown link by index.
    LinkRemove(LinkRemoveOp),
    /// Add a [[target]] wikilink to the target section.
    WikilinkAdd(WikilinkAddOp),
    /// Replace the target and/or alias of a wikilink by index.
    WikilinkEdit(WikilinkEditOp),
    /// Remove a wikilink by index.
    WikilinkRemove(WikilinkRemoveOp),
    /// Insert a new section after the section named by path (or at the end of the target's body with position: "end").
    SectionAdd(SectionAddOp),
    /// Move a section (with its children) so it follows another section.
    SectionMove(SectionMoveOp),
    /// Remove a section by heading path (children included).
    SectionDelete(SectionDeleteOp),
    /// Append a row to the first GFM table of the target section.
    TableInsertRow(TableInsertRowOp),
    /// Append a column to the first GFM table of the target section.
    TableInsertColumn(TableInsertColumnOp),
    /// Append a list item to the last list of the target section.
    ItemAdd(ItemAddOp),
    /// Append a > [!KIND] callout at the end of the target section.
    CalloutAdd(CalloutAddOp),
    /// Add a fenced code block to the target's body (the MD040 language rule applies).
    CodeblockAdd(CodeblockAddOp),
    /// Replace the language and/or content of a fenced code block.
    CodeblockEdit(CodeblockEditOp),
    /// Remove a fenced code block by index.
    CodeblockRemove(CodeblockRemoveOp),
    /// Add a collapsible <details> block to the target's body.
    DetailsAdd(DetailsAddOp),
    /// Replace the summary and/or content of a details block.
    DetailsEdit(DetailsEditOp),
    /// Remove a details block by index.
    DetailsRemove(DetailsRemoveOp),
    /// Append a ## Related entry to the batch target's body — a doc OR an issue. The related-target trio grammar (exactly one of issue / doc / uri) is enforced at one constructor site.
    RelatedAdd(RelatedAddOp),
    /// Remove every ## Related entry of the given kind matching the trio target from the batch target's body (doc or issue). An entry is its list item: a matched item's whole line is removed — every link the item carries and any trailing annotation go with it, so a multi-link or annotated item is never left mangled.
    RelatedRemove(RelatedRemoveOp),
    /// Add a supersedes edge to the batch target's frontmatter and keep the target's inverse superseded_by in sync (two entities written — the op runs ALONE in its batch).
    SupersedesAdd(SupersedesAddOp),
    /// Remove a supersedes edge from the batch target's frontmatter (and the target's inverse list when it still resolves). Runs ALONE like supersedes_add.
    SupersedesRemove(SupersedesRemoveOp),
    /// Add a blocked_by edge to the batch target issue's frontmatter and keep the target's inverse blocks in sync (two entities written — the op runs ALONE in its batch; issues only).
    DepsAdd(DepsAddOp),
    /// Remove a blocked_by edge from the batch target issue's frontmatter (and the target's inverse blocks when it still resolves). Runs ALONE like deps_add.
    DepsRemove(DepsRemoveOp),
    /// Append a comment (or nested reply) to the target's managed
    /// `## Comments` — a doc body section OR an issue's struct-threaded
    /// comments. NOT an `edit` wire op: comment writes travel through the
    /// `comments` tool (`op: add`) and the `doc|issue comment add`
    /// porcelain, which both route through this seam — one door per job.
    #[serde(skip_serializing, skip_deserializing)]
    CommentAdd(CommentAddOp),
    /// Replace an existing comment's body on the target's managed
    /// `## Comments` — a doc body section OR an issue's struct-threaded
    /// comments (live or archived). The comment's id, author, and
    /// creation time are preserved; an issue records the edit in its
    /// history. NOT an `edit` wire op: the `comments` tool's `update` op
    /// owns the write.
    #[serde(skip_serializing, skip_deserializing)]
    CommentUpdate(CommentUpdateOp),
    /// Insert line(s) after (or, with before, before) a target line of the batch target's text — doc or issue. The address is resolved tolerantly against a fresh snapshot, so the op runs ALONE in its batch.
    LineInsert(LineInsertOp),
    /// Replace the full content of a target line (doc or issue). Runs ALONE like line_insert.
    LineReplace(LineReplaceOp),
    /// Remove a target line entirely (doc or issue). Runs ALONE like line_insert.
    LineRemove(LineRemoveOp),
}

/// Payload of [`ElementOp::FrontmatterSet`]: mirrors `nask doc
/// frontmatter set` exactly (YAML-parsed value, `string` verbatim
/// escape hatch).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrontmatterSetOp {
    /// Frontmatter field name.
    pub field: String,
    /// The value, parsed as YAML — flow scalars, lists, and maps ([a, b] stores a list, 3 stores a number). Values that parse to null only because they are comments (# hash) are stored as strings.
    pub value: String,
    /// Store the value verbatim as a scalar string (no YAML parsing).
    #[serde(default)]
    pub string: Option<bool>,
}

/// Payload of [`ElementOp::FrontmatterSetJson`]: mirrors `nask doc
/// frontmatter set-json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrontmatterSetJsonOp {
    /// A JSON object merged into the frontmatter (converted to YAML via serde — no hand-rolled conversion; nested objects become nested mappings).
    pub json: String,
}

/// Payload of [`ElementOp::FrontmatterRemove`]: mirrors `nask doc
/// frontmatter remove`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrontmatterRemoveOp {
    /// Frontmatter field name.
    pub field: String,
}

/// Payload of [`ElementOp::CategorySet`]: mirrors `nask doc category
/// set`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CategorySetOp {
    /// The category subdir under docs/research/ — one safe path segment (no whitespace, separators, .., or leading dot).
    pub category: String,
}

/// Payload of [`ElementOp::LinkAdd`]: mirrors `nask doc link add`
/// (label/uri parsed and validated like the dedicated tool it folded;
/// `related` lands the link in the `## Related` section instead of the
/// heading-path-named one — the two are mutually exclusive).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkAddOp {
    /// Link label (single line, no brackets).
    pub label: String,
    /// Link destination: an http(s):// URL or a path that resolves to an existing doc — a vault-root-relative path like docs/foo.md, or the canonical source-relative form (./foo.md, ../family/foo.md). The written link uses the canonical source-relative form; self-links are rejected.
    pub uri: String,
    /// Add to the ## Related section instead (created at the end of the doc when missing); mutually exclusive with path.
    #[serde(default)]
    pub related: Option<bool>,
    /// Heading path segments of the target section.
    #[serde(default)]
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::LinkEdit`]: mirrors `nask doc link edit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkEditOp {
    /// 1-based link index within the section.
    pub index: usize,
    /// New label; omitted keeps the current one.
    #[serde(default)]
    pub label: Option<String>,
    /// New uri (validated like link_add; written in the canonical source-relative form); omitted keeps the current one.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub uri: Option<String>,
    /// Heading path segments of the target section.
    #[serde(default)]
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::LinkRemove`]: mirrors `nask doc link remove`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkRemoveOp {
    /// 1-based link index within the section.
    pub index: usize,
    /// Heading path segments of the target section.
    #[serde(default)]
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::WikilinkAdd`]: mirrors `nask doc wikilink
/// add`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WikilinkAddOp {
    /// Link target (must resolve to a doc or issue in the vault, exact path or stem match, or a closed-archived issue id; self-links are rejected).
    pub target: String,
    /// Optional alias shown in place of the target.
    #[serde(default)]
    pub alias: Option<String>,
    /// Heading path segments of the target section.
    #[serde(default)]
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::WikilinkEdit`]: mirrors `nask doc wikilink
/// edit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WikilinkEditOp {
    /// 1-based wikilink index within the section.
    pub index: usize,
    /// New target (validated like wikilink_add); omitted keeps the current one.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub target: Option<String>,
    /// New alias; an empty value clears the alias; omitted keeps the current one.
    #[serde(default)]
    pub alias: Option<String>,
    /// Heading path segments of the target section.
    #[serde(default)]
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::WikilinkRemove`]: mirrors `nask doc
/// wikilink remove`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WikilinkRemoveOp {
    /// 1-based wikilink index within the section.
    pub index: usize,
    /// Heading path segments of the target section.
    #[serde(default)]
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::SectionAdd`]: mirrors `nask doc section
/// add`. The insert position stays a plain `String` on the wire (the
/// accepted values are validated ONCE in
/// [`crate::params::resolve_section_position`] — the single site both
/// frontends share).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SectionAddOp {
    /// Section content: must contain a heading; the level of its first heading is normalized to the derived level.
    pub content: String,
    /// Where to insert: after the section named by path (default; errors when the path resolves to nothing) or end of the document. At end the section is a sibling of the last H2+ content section (level matches it; falls back to level 2 with no H2+ section) and lands before the managed History/Comments tail.
    #[serde(default)]
    pub position: Option<String>,
    /// Heading path segments of the section to insert after (required with after; errors when the path resolves to nothing).
    #[serde(default)]
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::SectionMove`]: mirrors `nask doc section
/// move`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SectionMoveOp {
    /// Heading path segments of the section to move (with its children).
    #[serde(default)]
    pub from: Vec<String>,
    /// Heading path segments of the section to move after.
    #[serde(default)]
    pub to: Vec<String>,
}

/// Payload of [`ElementOp::SectionDelete`]: mirrors `nask doc section
/// delete`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SectionDeleteOp {
    /// Heading path segments of the section to delete (with its children).
    #[serde(default)]
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::TableInsertRow`]: mirrors `nask doc table
/// insert-row`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TableInsertRowOp {
    /// One cell per column (the table's column count); the row is appended after the last data row.
    pub row: Vec<String>,
    /// Heading path segments of the section containing the table (required — the op is section-scoped).
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::TableInsertColumn`]: mirrors `nask doc table
/// insert-column`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TableInsertColumnOp {
    /// New column header (must not already exist in the table).
    pub header: String,
    /// Exactly one cell per existing data row.
    #[serde(default)]
    pub values: Vec<String>,
    /// Heading path segments of the section containing the table (required — the op is section-scoped).
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::ItemAdd`]: mirrors `nask doc item add`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemAddOp {
    /// Item text (single line; must not be empty).
    pub item: String,
    /// List marker: -, *, +, or a numbered marker like 1. (default -).
    #[serde(default)]
    pub bullet: Option<String>,
    /// Heading path segments of the target section (required — the op is section-scoped).
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::CalloutAdd`]: mirrors `nask doc callout
/// add`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CalloutAddOp {
    /// Callout kind: NOTE, TIP, WARNING, DANGER (case-insensitive).
    pub kind: String,
    /// Callout text (may span lines; blank lines become a bare >).
    pub text: String,
    /// Heading path segments of the target section (required — the op is section-scoped).
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::CodeblockAdd`]: mirrors `nask doc codeblock
/// add`. `lang` is REQUIRED at the single site (MD040 — a fenced code
/// block must carry an info string; the curated list is enforced by the
/// core transform).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeblockAddOp {
    /// Insert before block index (1-based); omitted appends at the end. Mutually exclusive with path.
    #[serde(default)]
    pub index: Option<usize>,
    /// Block language from the curated list — REQUIRED (MD040); the list is enumerated at nask://reference/op.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub lang: Option<String>,
    /// Block content (free text; may be empty).
    pub content: String,
    /// Root-anchored heading path of the section to receive the block: the block lands at the end of that section, clamped against the managed History/Comments tail. Omit to keep the document-end / index behaviors. Mutually exclusive with index.
    #[serde(default)]
    pub path: Vec<String>,
}

/// Payload of [`ElementOp::CodeblockEdit`]: mirrors `nask doc codeblock
/// edit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeblockEditOp {
    /// 1-based block index.
    pub index: usize,
    /// New language from the curated list (when omitted, guessed from the new content); the list is enumerated at nask://reference/op.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub lang: Option<String>,
    /// New block content (when omitted, the current content is kept).
    #[serde(default)]
    pub content: Option<String>,
}

/// Payload of [`ElementOp::CodeblockRemove`]: mirrors `nask doc
/// codeblock remove`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeblockRemoveOp {
    /// 1-based block index.
    pub index: usize,
}

/// Payload of [`ElementOp::DetailsAdd`]: mirrors `nask doc details
/// add`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DetailsAddOp {
    /// Insert before block index (1-based); omitted appends at the end.
    #[serde(default)]
    pub index: Option<usize>,
    /// Summary text (single line; must not be empty).
    pub summary: String,
    /// Block content (free text; may be empty).
    pub content: String,
}

/// Payload of [`ElementOp::DetailsEdit`]: mirrors `nask doc details
/// edit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DetailsEditOp {
    /// 1-based block index.
    pub index: usize,
    /// New summary (an empty string removes the summary; when omitted, the current summary is kept).
    #[serde(default)]
    pub summary: Option<String>,
    /// New content (when omitted, the current content is kept).
    #[serde(default)]
    pub content: Option<String>,
}

/// Payload of [`ElementOp::DetailsRemove`]: mirrors `nask doc details
/// remove`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DetailsRemoveOp {
    /// 1-based block index.
    pub index: usize,
}

/// Payload of [`ElementOp::RelatedAdd`]: the related-target trio
/// (exactly one of `issue` / `doc` / `uri` — enforced at the
/// constructor through the shared [`crate::params::resolve_related_target`]
/// resolver) plus the optional entry label. Field names mirror the
/// folded tools' wire keys so the retired golden shapes stay comparable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RelatedAddOp {
    /// Issue id (PREFIX-xxxx): written as [[PREFIX-xxxx]] — live or closed-archived issues resolve; deleted issues are rejected.
    #[serde(default)]
    pub issue: Option<String>,
    /// Vault-root-relative docs/... path (the source-relative form is accepted too): written as [label](path) in the canonical source-relative form (must resolve; no self-links).
    #[serde(default)]
    #[expect(
        rustdoc::broken_intra_doc_links,
        reason = "model-facing schema text is plain prose; bracket examples are literal text"
    )]
    pub doc: Option<String>,
    /// External http(s):// url: written as [label](url).
    #[serde(default)]
    #[expect(
        rustdoc::broken_intra_doc_links,
        reason = "model-facing schema text is plain prose; bracket examples are literal text"
    )]
    pub uri: Option<String>,
    /// Entry label (the wikilink alias for issue); defaults to the target doc's title (doc) or the uri (uri).
    #[serde(default)]
    pub label: Option<String>,
}

/// Payload of [`ElementOp::RelatedRemove`]: the same trio grammar as
/// [`RelatedAddOp`], matching entries (wikilink targets for `issue`,
/// link uris for `doc`/`uri`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RelatedRemoveOp {
    /// Issue id (matches [[PREFIX-xxxx]] wikilink entries).
    #[serde(default)]
    pub issue: Option<String>,
    /// Vault-root-relative docs/... path (matches link entries written in either the vault-root or the source-relative form).
    #[serde(default)]
    pub doc: Option<String>,
    /// External http(s):// url (matches link entries).
    #[serde(default)]
    pub uri: Option<String>,
}

/// Payload of [`ElementOp::SupersedesAdd`]: the superseded entity
/// (doc id / issue id — resolves archive-aware; deleted rejected).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SupersedesAddOp {
    /// The superseded doc id / issue id (PREFIX-xxxx).
    pub target: String,
}

/// Payload of [`ElementOp::SupersedesRemove`]: the edge target to
/// remove (resolved to its canonical id first).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SupersedesRemoveOp {
    /// The superseded doc id / issue id (PREFIX-xxxx).
    pub target: String,
}

/// Payload of [`ElementOp::DepsAdd`]: the blocking issue
/// (live or closed-archived — resolved archive-aware; deleted rejected;
/// docs rejected — dependency edges are issue-to-issue).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DepsAddOp {
    /// The blocking issue id (PREFIX-xxxx).
    pub target: String,
}

/// Payload of [`ElementOp::DepsRemove`]: the edge target to remove
/// (resolved to its canonical id first).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DepsRemoveOp {
    /// The blocking issue id (PREFIX-xxxx).
    pub target: String,
}

/// Payload of [`ElementOp::CommentAdd`]: mirrors `nask doc comment add`
/// / `nask issue comment add`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommentAddOp {
    /// Comment body (free text; may span lines).
    pub body: String,
    /// Reply to an existing top-level comment id (e.g. `c1`); replies
    /// nest one level deep.
    #[serde(default)]
    pub reply_to: Option<String>,
}

/// Payload of [`ElementOp::CommentUpdate`]: replaces the body of an
/// existing comment identified by its id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommentUpdateOp {
    /// The comment id to update (`c1`, `c2`, ...; a reply is `c1-r1`).
    pub comment_id: String,
    /// The replacement comment body (free text; may span lines).
    pub body: String,
}

/// Payload of [`ElementOp::LineInsert`]: mirrors `nask doc line insert`.
/// The single definition BOTH frontends desugar
/// through — the wire shape of the `edit` tool's `line_insert` op and
/// the clap grammar of the CLI porcelain verb. Converts onto the
/// unified line IR ([`crate::unified::LineEditOp`]) at the seam.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct LineInsertOp {
    /// Unique anchor substring of the target line (alternative to line). An anchor matching nothing or several lines is a loud error; the ambiguity error lists the candidates.
    #[serde(default)]
    #[arg(long)]
    pub anchor: Option<String>,
    /// 1-based line number of the target line (alternative to anchor; when both are given they must resolve to the same line).
    #[serde(default)]
    #[arg(long)]
    pub line: Option<usize>,
    /// The new line content (multi-line allowed; a trailing newline is not doubled).
    pub content: String,
    /// Insert before the target line instead of after it (default false).
    #[serde(default)]
    #[arg(long)]
    pub before: bool,
}

/// Payload of [`ElementOp::LineReplace`]: mirrors `nask doc line
/// replace` — the same single definition as
/// [`LineInsertOp`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct LineReplaceOp {
    /// Unique anchor substring of the target line (alternative to line).
    #[serde(default)]
    #[arg(long)]
    pub anchor: Option<String>,
    /// 1-based line number of the target line (alternative to anchor; when both are given they must resolve to the same line).
    #[serde(default)]
    #[arg(long)]
    pub line: Option<usize>,
    /// The new line content (multi-line allowed; a trailing newline is not doubled).
    pub content: String,
}

/// Payload of [`ElementOp::LineRemove`]: mirrors `nask doc line remove`
/// — the same single definition as
/// [`LineInsertOp`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct LineRemoveOp {
    /// Unique anchor substring of the target line (alternative to line).
    #[serde(default)]
    #[arg(long)]
    pub anchor: Option<String>,
    /// 1-based line number of the target line (alternative to anchor; when both are given they must resolve to the same line).
    #[serde(default)]
    #[arg(long)]
    pub line: Option<usize>,
}

impl From<LineInsertOp> for crate::unified::LineEditOp {
    fn from(op: LineInsertOp) -> Self {
        if op.before {
            Self::insert_before(op.anchor, op.line, op.content)
        } else {
            Self::insert_after(op.anchor, op.line, op.content)
        }
    }
}

impl From<LineReplaceOp> for crate::unified::LineEditOp {
    fn from(op: LineReplaceOp) -> Self {
        Self::replace(op.anchor, op.line, op.content)
    }
}

impl From<LineRemoveOp> for crate::unified::LineEditOp {
    fn from(op: LineRemoveOp) -> Self {
        Self::remove(op.anchor, op.line)
    }
}

impl ElementOp {
    /// The stable `snake_case` discriminator tag of this op — the value
    /// the oneOf `const` carries on the wire and the route key the
    /// op-map records.
    #[must_use]
    pub const fn tag(&self) -> &'static str {
        match self {
            Self::FrontmatterSet(_) => "frontmatter_set",
            Self::FrontmatterSetJson(_) => "frontmatter_set_json",
            Self::FrontmatterRemove(_) => "frontmatter_remove",
            Self::CategorySet(_) => "category_set",
            Self::LinkAdd(_) => "link_add",
            Self::LinkEdit(_) => "link_edit",
            Self::LinkRemove(_) => "link_remove",
            Self::WikilinkAdd(_) => "wikilink_add",
            Self::WikilinkEdit(_) => "wikilink_edit",
            Self::WikilinkRemove(_) => "wikilink_remove",
            Self::SectionAdd(_) => "section_add",
            Self::SectionMove(_) => "section_move",
            Self::SectionDelete(_) => "section_delete",
            Self::TableInsertRow(_) => "table_insert_row",
            Self::TableInsertColumn(_) => "table_insert_column",
            Self::ItemAdd(_) => "item_add",
            Self::CalloutAdd(_) => "callout_add",
            Self::CodeblockAdd(_) => "codeblock_add",
            Self::CodeblockEdit(_) => "codeblock_edit",
            Self::CodeblockRemove(_) => "codeblock_remove",
            Self::DetailsAdd(_) => "details_add",
            Self::DetailsEdit(_) => "details_edit",
            Self::DetailsRemove(_) => "details_remove",
            Self::RelatedAdd(_) => "related_add",
            Self::RelatedRemove(_) => "related_remove",
            Self::SupersedesAdd(_) => "supersedes_add",
            Self::SupersedesRemove(_) => "supersedes_remove",
            Self::DepsAdd(_) => "deps_add",
            Self::DepsRemove(_) => "deps_remove",
            Self::CommentAdd(_) => "comment_add",
            Self::CommentUpdate(_) => "comment_update",
            Self::LineInsert(_) => "line_insert",
            Self::LineReplace(_) => "line_replace",
            Self::LineRemove(_) => "line_remove",
        }
    }

    /// The closest batch-kind label carried on verdicts and results
    /// (the rejection shape `{ops[{op, kind, ...}]}` keeps one `kind`
    /// vocabulary across both coordinate and element ops).
    #[must_use]
    pub const fn edit_kind(&self) -> EditKind {
        match self {
            Self::FrontmatterSet(_)
            | Self::FrontmatterSetJson(_)
            | Self::CategorySet(_)
            | Self::LinkEdit(_)
            | Self::WikilinkEdit(_)
            | Self::SectionMove(_)
            | Self::CodeblockEdit(_)
            | Self::DetailsEdit(_)
            | Self::CommentUpdate(_)
            | Self::LineReplace(_) => EditKind::Update,
            Self::LinkAdd(_)
            | Self::WikilinkAdd(_)
            | Self::SectionAdd(_)
            | Self::TableInsertRow(_)
            | Self::TableInsertColumn(_)
            | Self::ItemAdd(_)
            | Self::CalloutAdd(_)
            | Self::CodeblockAdd(_)
            | Self::DetailsAdd(_)
            | Self::RelatedAdd(_)
            | Self::SupersedesAdd(_)
            | Self::DepsAdd(_)
            | Self::CommentAdd(_)
            | Self::LineInsert(_) => EditKind::Insert,
            Self::FrontmatterRemove(_)
            | Self::LinkRemove(_)
            | Self::WikilinkRemove(_)
            | Self::SectionDelete(_)
            | Self::CodeblockRemove(_)
            | Self::DetailsRemove(_)
            | Self::RelatedRemove(_)
            | Self::SupersedesRemove(_)
            | Self::DepsRemove(_)
            | Self::LineRemove(_) => EditKind::Delete,
        }
    }

    /// Whether a register entry refuses this operation outright.
    ///
    /// A registered file was authored by the repository: it carries no
    /// frontmatter and no managed comment thread, so the frontmatter family
    /// (which would create or rewrite that block) and the comment-write
    /// pair (which would create or rewrite the managed `## Comments`
    /// section) cannot apply to it. The body-content family is not in this
    /// set — a registered file's body is its own, and the write path bounds
    /// it with the produced-text frontmatter invariant instead.
    #[must_use]
    pub const fn refused_on_registered(&self) -> bool {
        matches!(
            self,
            Self::FrontmatterSet(_)
                | Self::FrontmatterSetJson(_)
                | Self::FrontmatterRemove(_)
                | Self::SupersedesAdd(_)
                | Self::SupersedesRemove(_)
                | Self::DepsAdd(_)
                | Self::DepsRemove(_)
                | Self::CommentAdd(_)
                | Self::CommentUpdate(_)
        )
    }

    /// True when this op executes through its OWN dedicated seam after
    /// (or instead of) the text chain and therefore composes with
    /// nothing — it runs as the sole operation of its batch:
    ///
    /// - [`ElementOp::CategorySet`] relocates the FILE (the move
    ///   re-reads the doc from disk, so composing it with other ops'
    ///   uncommitted text would silently drop the others);
    /// - [`ElementOp::SupersedesAdd`] / [`ElementOp::SupersedesRemove`]
    ///   write TWO entities (the source's frontmatter list plus the
    ///   target's inverse `superseded_by`) through the links seam, each
    ///   a full read-validate-write cycle against disk state;
    /// - [`ElementOp::DepsAdd`] / [`ElementOp::DepsRemove`] write two
    ///   entities the same way (the source's `blocked_by` plus the
    ///   target's inverse `blocks`);
    /// - the line trio resolves its address against
    ///   a FRESH snapshot and persists through the unified line seam —
    ///   the retired tools' entity-agnostic semantics, preserved by
    ///   delegating rather than re-implementing the tolerant cascade
    ///   and protected-range checks on the text chain.
    #[must_use]
    pub const fn delegated(&self) -> bool {
        matches!(
            self,
            Self::CategorySet(_)
                | Self::SupersedesAdd(_)
                | Self::SupersedesRemove(_)
                | Self::DepsAdd(_)
                | Self::DepsRemove(_)
                | Self::LineInsert(_)
                | Self::LineReplace(_)
                | Self::LineRemove(_)
        )
    }

    /// True when this op is a FILE-moving op (category placement) — the
    /// delegation reason is a file move rather than a cross-entity
    /// write (kept distinct for the delegation gate's message).
    #[must_use]
    pub const fn file_move(&self) -> bool {
        matches!(self, Self::CategorySet(_))
    }

    /// True when the op consumes the batch-level link-target context
    /// (the hoist: the vault-wide scan is computed once per batch —
    /// only when at least one op needs it — and threaded into every
    /// `prepare_text` call).
    #[must_use]
    pub const fn needs_targets(&self) -> bool {
        matches!(
            self,
            Self::LinkAdd(_)
                | Self::LinkEdit(_)
                | Self::WikilinkAdd(_)
                | Self::WikilinkEdit(_)
                | Self::RelatedAdd(_)
        )
    }

    /// The section paths the op addresses, for the span-door pre-check
    /// over a target kind whose body-content seam is region-scoped (an
    /// issue's body-content family addresses the description region, so
    /// the door is computed against the full render, where the managed
    /// span lives). Index- and entity-addressed ops carry none.
    #[must_use]
    pub(crate) fn section_paths(&self) -> Vec<&[String]> {
        match self {
            Self::LinkAdd(op) => vec![op.path.as_slice()],
            Self::LinkEdit(op) => vec![op.path.as_slice()],
            Self::LinkRemove(op) => vec![op.path.as_slice()],
            Self::WikilinkAdd(op) => vec![op.path.as_slice()],
            Self::WikilinkEdit(op) => vec![op.path.as_slice()],
            Self::WikilinkRemove(op) => vec![op.path.as_slice()],
            Self::SectionAdd(op) => vec![op.path.as_slice()],
            Self::SectionMove(op) => vec![op.from.as_slice(), op.to.as_slice()],
            Self::SectionDelete(op) => vec![op.path.as_slice()],
            Self::TableInsertRow(op) => vec![op.path.as_slice()],
            Self::TableInsertColumn(op) => vec![op.path.as_slice()],
            Self::ItemAdd(op) => vec![op.path.as_slice()],
            Self::CalloutAdd(op) => vec![op.path.as_slice()],
            Self::CodeblockAdd(op) => vec![op.path.as_slice()],
            _ => Vec::new(),
        }
    }

    /// Whether the op supports the resolved target entity. Every op
    /// applies to docs EXCEPT the dependency pair (issue-to-issue
    /// edges); on issues, the relationships family, the line
    /// trio (the retired tools' entity-agnostic contract — the unified
    /// line seam handles docs AND issues), the link family, and the
    /// body-content family apply to LIVE issues (archived records keep
    /// the relationships, line, and comment ops). Frontmatter and
    /// category stay doc-only: the issue entity's own dedicated
    /// `issue_update` tool owns field edits and its `subtask` op.
    #[must_use]
    pub const fn supports(&self, kind: crate::target::TargetKind) -> bool {
        match kind {
            crate::target::TargetKind::ImportedDoc => {
                !matches!(self, Self::DepsAdd(_) | Self::DepsRemove(_))
            }
            crate::target::TargetKind::LiveIssue => {
                matches!(
                    self,
                    Self::RelatedAdd(_)
                        | Self::RelatedRemove(_)
                        | Self::SupersedesAdd(_)
                        | Self::SupersedesRemove(_)
                        | Self::DepsAdd(_)
                        | Self::DepsRemove(_)
                        | Self::CommentAdd(_)
                        | Self::CommentUpdate(_)
                        | Self::LineInsert(_)
                        | Self::LineReplace(_)
                        | Self::LineRemove(_)
                        | Self::LinkAdd(_)
                        | Self::LinkEdit(_)
                        | Self::LinkRemove(_)
                        | Self::WikilinkAdd(_)
                        | Self::WikilinkEdit(_)
                        | Self::WikilinkRemove(_)
                        | Self::SectionAdd(_)
                        | Self::SectionMove(_)
                        | Self::SectionDelete(_)
                        | Self::TableInsertRow(_)
                        | Self::TableInsertColumn(_)
                        | Self::ItemAdd(_)
                        | Self::CalloutAdd(_)
                        | Self::CodeblockAdd(_)
                        | Self::CodeblockEdit(_)
                        | Self::CodeblockRemove(_)
                        | Self::DetailsAdd(_)
                        | Self::DetailsEdit(_)
                        | Self::DetailsRemove(_)
                )
            }
            crate::target::TargetKind::ArchivedIssue => {
                matches!(
                    self,
                    Self::RelatedAdd(_)
                        | Self::RelatedRemove(_)
                        | Self::SupersedesAdd(_)
                        | Self::SupersedesRemove(_)
                        | Self::DepsAdd(_)
                        | Self::DepsRemove(_)
                        | Self::CommentAdd(_)
                        | Self::CommentUpdate(_)
                        | Self::LineInsert(_)
                        | Self::LineReplace(_)
                        | Self::LineRemove(_)
                )
            }
            crate::target::TargetKind::PlainMarkdown => false,
        }
    }

    /// The mutation-freshness class of this op — THE one class table (the
    /// seam and both transports consume it, never a per-transport fork).
    ///
    /// Relaxed (token optional; absence proceeds on the file's current
    /// bytes; a supplied token is still
    /// enforced): `comment_add`, `item_add`, `callout_add`,
    /// `related_add`, `link_add`, `wikilink_add`, `table_insert_row`,
    /// `section_add`, append-mode `codeblock_add` / `details_add`,
    /// anchored `line_insert`.
    ///
    /// Everything else (whole-object writes, coordinate splices,
    /// index-addressed ops, the set/remove family, `delete`/`rename`,
    /// multi-entity `supersedes_*`, delegated `line_replace` /
    /// `line_remove` / `category_set`) stays mandatory.
    #[must_use]
    pub const fn guard_class(&self) -> crate::mutation::GuardClass {
        use crate::mutation::GuardClass;
        let relaxed_append = matches!(
            self,
            Self::CommentAdd(_)
                | Self::ItemAdd(_)
                | Self::CalloutAdd(_)
                | Self::RelatedAdd(_)
                | Self::LinkAdd(_)
                | Self::WikilinkAdd(_)
                | Self::TableInsertRow(_)
                | Self::SectionAdd(_)
        );
        if relaxed_append {
            return GuardClass::OptionalHonoured;
        }
        match self {
            // Append-mode only: an index-addressed add stays mandatory.
            Self::CodeblockAdd(op) => {
                if op.index.is_none() {
                    GuardClass::OptionalHonoured
                } else {
                    GuardClass::Mandatory
                }
            }
            Self::DetailsAdd(op) => {
                if op.index.is_none() {
                    GuardClass::OptionalHonoured
                } else {
                    GuardClass::Mandatory
                }
            }
            // Anchored line insert only: a line-number-only address stays
            // mandatory (the address is the coordinate-splice form).
            Self::LineInsert(op) => {
                if op.anchor.is_some() {
                    GuardClass::OptionalHonoured
                } else {
                    GuardClass::Mandatory
                }
            }
            _ => GuardClass::Mandatory,
        }
    }

    /// The unified line-seam IR op when this variant IS a line op:
    /// the delegated execution arms convert the wire payload onto
    /// [`crate::unified::LineEditOp`] — the exact IR the retired tools
    /// ran — once, at the seam boundary.
    #[must_use]
    pub fn line_edit_op(&self) -> Option<crate::unified::LineEditOp> {
        match self {
            Self::LineInsert(op) => Some(crate::unified::LineEditOp::from(op.clone())),
            Self::LineReplace(op) => Some(crate::unified::LineEditOp::from(op.clone())),
            Self::LineRemove(op) => Some(crate::unified::LineEditOp::from(op.clone())),
            _ => None,
        }
    }
}

/// The heading-path segments as borrowed `&str` slices for the body
/// edit ops.
fn path_refs(path: &[String]) -> Vec<&str> {
    path.iter().map(String::as_str).collect()
}

/// The cell-list fields (table rows/column values) as borrowed `&str`
/// slices.
fn str_refs(items: &[String]) -> Vec<&str> {
    items.iter().map(String::as_str).collect()
}

/// The recovery suggestion for a codeblock transform failure (the
/// read that shows valid indices, or the offending-content guidance).
fn codeblock_suggestion(error: &crate::codeblock::CodeBlockError) -> String {
    use crate::codeblock::CodeBlockError;
    match error {
        CodeBlockError::IndexOutOfRange { .. } => {
            "list the doc's codeblocks (view: codeblock) for the valid \
             1-based block indices"
                .to_string()
        }
        CodeBlockError::InvalidLang { .. } => {
            "pick a language from the curated list — text for plain code with \
             no highlighting"
                .to_string()
        }
        CodeBlockError::ClosingFenceInContent { .. } => {
            "remove or re-fence the offending line so it cannot close the block's fence".to_string()
        }
        CodeBlockError::ProtectedComments { .. } | CodeBlockError::ProtectedCommentsSpan { .. } => {
            "post to the comment thread through the dedicated doc comment add \
             operation instead"
                .to_string()
        }
        CodeBlockError::ProtectedCommentsAdd => {
            "post to the comment thread through the dedicated doc comment add \
             operation instead, or add the block to a section outside the comments \
             span"
                .to_string()
        }
        CodeBlockError::SectionNotFound(_) => {
            "name a root-anchored section path that exists in the doc (the section \
             must be addressable by heading title)"
                .to_string()
        }
    }
}

/// The recovery suggestion for a details transform failure.
fn details_suggestion(error: &crate::details::DetailsError) -> String {
    use crate::details::DetailsError;
    match error {
        DetailsError::IndexOutOfRange { .. } => {
            "list the doc's details blocks (view: details) for the valid \
             1-based block indices"
                .to_string()
        }
        DetailsError::EmptySummary => {
            "provide a non-empty summary (edit with an empty string to remove one)".to_string()
        }
        DetailsError::SummaryMultiline => "provide a single-line summary".to_string(),
        DetailsError::ClosingTagInContent { .. } => {
            "remove or restructure the offending line so it cannot close the block".to_string()
        }
        DetailsError::ProtectedTail { .. } => {
            "edit the wrapped History/Comments section through the dedicated \
             nask history/comment operations instead"
                .to_string()
        }
    }
}

/// The History-action-safe rendering of a related target: URI targets
/// embed as `<...>` autolinks (MD034-clean inside the managed History
/// line); issue/doc ids and paths embed verbatim (they are plain text).
fn history_safe_target(kind: crate::links::RelatedKind, target: &str) -> String {
    if kind == crate::links::RelatedKind::Uri {
        format!("<{target}>")
    } else {
        target.to_string()
    }
}

/// The vault's link-validation context for the link-family ops: live
/// markdown paths, closed-archived issue ids, and trashed issue ids.
pub(crate) fn link_targets(vault: &Vault) -> Result<crate::edit_ops::LinkTargets, ElementOpError> {
    let lists =
        crate::graph::vault_link_targets(vault).map_err(|error| ElementOpError::Failed {
            reason: error.to_string(),
            suggestion: "retry the batch; the vault-wide link-target scan failed".to_string(),
        })?;
    Ok(crate::edit_ops::LinkTargets {
        paths: lists.paths,
        doc_ids: lists.doc_ids,
        archived: lists.archived,
        trashed: lists.trashed,
        issues_prefix: crate::graph::vault_relative_path(vault, &vault.issues_dir()),
        trash_archive: crate::graph::vault_relative_path(
            vault,
            &crate::archive::trash_archive_path(vault),
        ),
    })
}

/// Run a body-level mutation against the full document text: split
/// frontmatter from body (the raw block round-trips byte-for-byte),
/// apply the mutation to the body, and reassemble. The op name names
/// the failing site in the rejection reason; `fallback_suggestion` is
/// the family-specific recovery guidance for non-`SectionNotFound`
/// parse failures.
fn prepare_body(
    text: &str,
    mutate: impl FnOnce(&str) -> Result<String, crate::parse::ParseError>,
    fallback_suggestion: &str,
) -> Result<(bool, String), ElementOpError> {
    let mut document =
        crate::parse::Document::parse(text).map_err(|error| ElementOpError::Failed {
            reason: error.to_string(),
            suggestion: "re-read the doc before editing".to_string(),
        })?;
    let out_body = mutate(&document.body).map_err(|error| ElementOpError::Failed {
        reason: error.to_string(),
        suggestion: match error {
            crate::parse::ParseError::SectionNotFound { .. } => {
                "re-read the doc: section paths are root-anchored and headings match exactly"
                    .to_string()
            }
            _ => fallback_suggestion.to_string(),
        },
    })?;
    let changed = out_body != document.body;
    document.body = out_body;
    Ok((changed, document.to_markdown()))
}

/// The family fallback suggestion for the link/wikilink arms: the
/// reads that show a section's indexed links. Transport-neutral.
/// The phrasing names the `view:` listing vocabulary
/// (the `elements` surface) — never the CLI verbs.
const LINK_FALLBACK: &str = "fix the rejected link input; list the section's links \
     (view: link) or wikilinks (view: wikilink) for the valid indexes";

/// The family fallback suggestion for the block-elements arms: the
/// reads that show a section's content and its table. Transport-neutral
/// The phrasing names the read VIEWS, which both the MCP
/// `read` tool and the CLI porcelain route through — never the CLI
/// verbs.
pub(crate) const BLOCK_FALLBACK: &str = "fix the rejected input; read the section (view: section) to \
     inspect its content; view: table shows the section's table";

/// The family fallback suggestion for the relationships arms: the
/// reads that show the `## Related` thread and the comment thread.
/// Transport-neutral: the phrasing names the element views and the
/// comments surface — never the CLI verbs.
const RELATIONS_FALLBACK: &str = "fix the rejected input; the managed threads \
     list as view: related and the comments tool";
/// The batch-level link-target context for consuming arms (the
/// hoist): resolved once per batch by the seam (pre-scanning
/// [`ElementOp::needs_targets`]); an absent context is an
/// internal-contract breach, surfaced loudly rather than silently
/// recomputed (recomputing would restore the O(ops x vault) behavior
/// the hoist removed).
fn batch_targets<'a>(
    ctx: &'a PrepareCtx<'a>,
) -> Result<&'a crate::edit_ops::LinkTargets, ElementOpError> {
    ctx.targets.ok_or_else(|| ElementOpError::Failed {
        reason: "internal: the batch-level link-target context was not resolved".to_string(),
        suggestion: "retry the batch; the vault-wide link-target scan failed".to_string(),
    })
}

/// The O2 boundary on issue targets: the link family never addresses the
/// managed `## Related` or `## Subtasks` sections — related entries stay
/// with the relationships ops and the checklist with the subtask op.
/// Docs keep their existing placement rules.
fn reject_managed_issue_section(
    ctx: &PrepareCtx<'_>,
    tag: &str,
    path: &[String],
) -> Result<(), ElementOpError> {
    if ctx.entity == crate::target::TargetKind::ImportedDoc {
        return Ok(());
    }
    match path.first().map(String::as_str) {
        Some("Related") => Err(ElementOpError::Failed {
            reason: format!(
                "{tag} cannot address the managed ## Related section of an issue: \
                 related entries stay with related_add"
            ),
            suggestion: "use related_add or related_remove for ## Related; address a body \
                         section by heading path instead"
                .to_string(),
        }),
        Some("Subtasks") => Err(ElementOpError::Failed {
            reason: format!(
                "{tag} cannot address the managed ## Subtasks section of an issue: the \
                 checklist stays with issue_update's subtask op"
            ),
            suggestion: "use issue_update's subtask op for the ## Subtasks checklist; \
                         address a body section by heading path instead"
                .to_string(),
        }),
        _ => Ok(()),
    }
}

/// The recovery suggestion for a comment transform failure.
pub(crate) fn comment_suggestion(error: &crate::comment::CommentError) -> String {
    use crate::comment::CommentError;
    match error {
        CommentError::EmptyBody => "write a non-empty comment body".to_string(),
        CommentError::Malformed(_) => {
            "re-read the doc: the ## Comments section must stay in its canonical \
             form (one heading per comment with an attribution line); fix or remove \
             the hand-edited content"
                .to_string()
        }
        CommentError::ReplyNotFound(_) => {
            "list the comment thread (comments {op: list}) to see the valid \
             top-level ids"
                .to_string()
        }
        CommentError::NestedReply(_) => {
            "replies nest one level deep — reply to the top-level parent instead".to_string()
        }
        CommentError::CommentNotFound(_) => {
            "list the comment thread to see the valid ids, then update an \
             existing one"
                .to_string()
        }
    }
}

/// The `doc_sections` config gate for the managed-section-writing
/// relationships arms (`related_add` / `comment_add` on docs): the
/// section must be enabled for the doc's type or the op is rejected —
/// the retired seams' rule, enforced once here at the constructor (the
/// issue side has no `doc_sections` config and skips this gate). The
/// type is the one the read surfaces attribute: a register entry's
/// declared type, else the frontmatter `type` of the text being edited.
fn ensure_doc_section_enabled(
    vault: &Vault,
    path: &Path,
    text: &str,
    section: crate::doc_sections::Section,
) -> Result<(), ElementOpError> {
    let (frontmatter, _) =
        crate::parse::parse_frontmatter(text).map_err(|error| ElementOpError::Failed {
            reason: error.to_string(),
            suggestion: "re-read the doc before editing".to_string(),
        })?;
    let frontmatter_type = frontmatter.as_ref().and_then(|fm| {
        fm.get(serde_yaml::Value::String("type".to_string()))
            .and_then(serde_yaml::Value::as_str)
    });
    let doc_type = crate::doc::reported_type_at(vault, path, frontmatter_type);
    let sections = vault
        .doc_sections_config()
        .map_err(|error| ElementOpError::Failed {
            reason: format!("config error: {error}"),
            suggestion: "fix the nask.yaml doc_sections: block".to_string(),
        })?;
    if !sections.enabled(&doc_type, section) {
        return Err(ElementOpError::Failed {
            reason: format!(
                "the {} section is disabled for doc type {doc_type} (nask.yaml doc_sections:)",
                section.key()
            ),
            suggestion: format!(
                "enable the {} section in nask.yaml doc_sections: or write elsewhere",
                section.key()
            ),
        });
    }
    Ok(())
}

/// The prepared outcome of one element op against a document text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedElementOp {
    /// Whether the op changes any bytes of the document.
    pub changed: bool,
    /// The post-op document text (always present for text mutations —
    /// identical to the input on a no-op).
    pub text: String,
    /// Human-readable outcome lines (the exact phrases the CLI porcelain
    /// prints for this op, byte-stable; also a useful diagnostic on the
    /// MCP side).
    pub details: Vec<String>,
    /// The merged keys, for `frontmatter_set_json`.
    pub keys: Vec<String>,
    /// The issue-side history action to record on the `Issue` struct
    /// when the batch entity is an issue and the op changed something
    /// (`related: issue X-123`); `None` for doc-side ops and no-op
    /// outcomes. The issue seam calls `Issue::record_change` with it —
    /// the retired issue tools appended the same entries.
    pub history_action: Option<String>,
}

/// Per-batch context threaded into [`ElementOp::prepare_text`] (the
/// generalization): the op constructor reads what its family needs.
///
/// `targets` is the hoist — the vault-wide link-target context is
/// resolved ONCE per batch (only when some op consumes it) instead of
/// per link-family op; consuming arms handle the absent context with a
/// loud internal error rather than recomputing.
pub struct PrepareCtx<'a> {
    /// The vault (config gates, author resolution, label defaulting,
    /// issue-target validation).
    pub vault: &'a Vault,
    /// The edited entity's vault-relative path — the self-link
    /// rejection reference for link/related writes.
    pub self_target: &'a str,
    /// The edited entity's canonical id when it has one (the issue-side
    /// self-link check for materialized+archived issues).
    pub self_id: Option<&'a str>,
    /// The resolved entity kind of the batch target (docs vs issues —
    /// `doc_sections` config gates apply to docs only).
    pub entity: crate::target::TargetKind,
    /// The target's span ownership: whether a managed `## Comments` span
    /// and the managed History/Comments tail exist on this target. Derived
    /// from the target's protection context, so an authored heading on a
    /// registered file stays ordinary content.
    pub span: crate::edit_ops::SpanOwnership,
    /// The batch-level link-target context (`None` when no op in the
    /// batch needs it).
    pub targets: Option<&'a crate::edit_ops::LinkTargets>,
}

/// Errors from the single-site element-op constructor: the two halves
/// of a structured verdict failure.
///
/// Every prepare method returns these halves directly so callers never
/// re-stringify typed errors into ad-hoc messages (the old duplicated
/// practice).
#[derive(Debug, Error)]
pub enum ElementOpError {
    /// A rejected input with guidance.
    #[error("{reason}")]
    Failed {
        /// What went wrong.
        reason: String,
        /// How to recover.
        suggestion: String,
    },
}

impl ElementOpError {
    /// What went wrong (the verdict's `reason` half).
    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Self::Failed { reason, .. } => reason,
        }
    }

    /// How to recover (the verdict's `suggestion` half).
    #[must_use]
    pub fn suggestion(&self) -> &str {
        match self {
            Self::Failed { suggestion, .. } => suggestion,
        }
    }
}

impl ElementOp {
    /// THE single-site constructor for the folded text mutations:
    /// value parsing, reserved-key guards, placement
    /// exclusions, link-target validation, and the text transforms live
    /// HERE and nowhere else.
    ///
    /// The batch context ([`PrepareCtx`]) carries the vault, the edited
    /// entity's path/id, the resolved entity kind, and the
    /// batch-level link-target context.
    ///
    /// `category_set` and the supersedes pair do not produce text
    /// mutations (they execute through their own delegated seams) —
    /// calling this on them yields a loud `Failed` telling the caller
    /// to run them alone through the seam.
    ///
    /// # Errors
    ///
    /// [`ElementOpError::Failed`] with actionable reason/suggestion
    /// halves on every rejected input — the exact halves surfaced in
    /// the rejection verdict `{ops[{op, kind, reason, suggestion}]}`.
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per variant keeps THE single-site constructor auditable;                   splitting would scatter the family's validation again"
    )]
    pub fn prepare_text(
        &self,
        text: &str,
        ctx: &PrepareCtx<'_>,
    ) -> Result<PreparedElementOp, ElementOpError> {
        let fail =
            |reason: String, suggestion: String| Err(ElementOpError::Failed { reason, suggestion });
        let vault = ctx.vault;
        match self {
            Self::FrontmatterSet(op) => {
                let value = match parse::parse_frontmatter_value(&op.value, op.string.unwrap_or(false))
                {
                    Ok(value) => value,
                    Err(error) => {
                        return fail(
                            format!("invalid frontmatter value {:?}: {error}", op.value),
                            "fix the YAML scalar, list, or map syntax — or pass \
                             string: true to store the value verbatim"
                                .to_string(),
                        );
                    }
                };
                // Reserved keys and malformed id values are
                // rejected before any write — the shared core guard.
                if let Err(error) = crate::doc::validate_frontmatter_set_key(vault, &op.field, &value) {
                    return fail(
                        error.to_string(),
                        FRONTMATTER_RESERVED_SUGGESTION.to_string(),
                    );
                }
                let out = match parse::set_frontmatter_key(text, &op.field, value.clone()) {
                    Ok(out) => out,
                    Err(error) => {
                        return fail(error.to_string(), "re-read the doc before editing frontmatter".to_string());
                    }
                };
                let changed = out != text;
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![parse::render_frontmatter_value(&value)],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::FrontmatterSetJson(op) => {
                let object: serde_json::Value = match serde_json::from_str(&op.json) {
                    Ok(object) => object,
                    Err(error) => {
                        return fail(
                            format!("JSON does not parse: {error}"),
                            "send a JSON object whose keys merge into the frontmatter".to_string(),
                        );
                    }
                };
                if let Some(object) = object.as_object() {
                    for (key, value) in object {
                        let yaml = match serde_yaml::to_value(value) {
                            Ok(yaml) => yaml,
                            Err(error) => {
                                return fail(
                                    format!("invalid JSON value for {key:?}: {error}"),
                                    "send JSON-compatible values (objects, arrays, scalars)"
                                        .to_string(),
                                );
                            }
                        };
                        if let Err(error) = crate::doc::validate_frontmatter_set_key(vault, key, &yaml)
                        {
                            return fail(
                                error.to_string(),
                                format!("the merged object must avoid reserved keys ({key:?} rejected)"),
                            );
                        }
                    }
                }
                let out = match parse::merge_frontmatter_json(text, &object) {
                    Ok(out) => out,
                    Err(error) => {
                        return fail(
                            error.to_string(),
                            "re-read the doc before editing frontmatter".to_string(),
                        );
                    }
                };
                let keys: Vec<String> = object
                    .as_object()
                    .map_or_default(|object| object.keys().cloned().collect());
                Ok(PreparedElementOp {
                    changed: out != text,
                    text: out,
                    details: vec![format!("merged {} frontmatter field(s)", keys.len())],
                    keys,
                    history_action: None,
                })
            }
            Self::FrontmatterRemove(op) => {
                if let Err(error) =
                    crate::doc::validate_frontmatter_remove_key(vault, text, &op.field)
                {
                    return fail(
                        error.to_string(),
                        FRONTMATTER_RESERVED_SUGGESTION.to_string(),
                    );
                }
                let out = match parse::remove_frontmatter_key(text, &op.field) {
                    Ok(out) => out,
                    Err(error) => {
                        return fail(
                            error.to_string(),
                            "re-read the doc before editing frontmatter".to_string(),
                        );
                    }
                };
                let changed = out != text;
                let phrase = if changed {
                    format!("removed frontmatter field {}", op.field)
                } else {
                    format!("frontmatter field {} not present (unchanged)", op.field)
                };
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::CategorySet(_) => Err(ElementOpError::Failed {
                reason: "category_set relocates the file and runs through the move seam, not the text pipeline".to_string(),
                suggestion:
                    "send category_set alone as the sole op of its own edit call; it cannot compose with other ops"
                        .to_string(),
            }),
            Self::LineInsert(_) | Self::LineReplace(_) | Self::LineRemove(_) => {
                Err(ElementOpError::Failed {
                    reason: "line edits resolve their address against a fresh snapshot and \
                             run through the unified line seam, not the text pipeline"
                        .to_string(),
                    suggestion: "send the line op alone as the sole op of its own edit \
                                 call; it cannot compose with other ops"
                        .to_string(),
                })
            }
            Self::LinkAdd(op) => {
                let placement = crate::params::resolve_link_placement(
                    op.related.unwrap_or(false),
                    &op.path,
                )
                .map_err(|error| ElementOpError::Failed {
                    reason: error.to_string(),
                    suggestion: "drop the heading path when using related, or omit \
                                 related to address the section by heading path"
                        .to_string(),
                })?;
                // O2 on issue targets: the managed `## Related` section
                // stays with the relationships ops.
                if ctx.entity != crate::target::TargetKind::ImportedDoc
                    && placement == crate::params::LinkPlacement::Related
                {
                    return fail(
                        "link_add cannot target the managed ## Related section of an \
                         issue: related entries stay with related_add"
                            .to_string(),
                        "use related_add for issue related entries; place the link in a \
                         body section by heading path instead"
                            .to_string(),
                    );
                }
                reject_managed_issue_section(ctx, self.tag(), &op.path)?;
                let targets = batch_targets(ctx)?;
                let emitted_uri = crate::link_form::emit(ctx.self_target, &op.uri);
                let mutate = |body: &str| match placement {
                    crate::params::LinkPlacement::Related => {
                        crate::edit_ops::related_add(
                            body,
                            &op.label,
                            &op.uri,
                            ctx.self_target,
                            targets,
                            ctx.span,
                        )
                    }
                    crate::params::LinkPlacement::Section => crate::edit_ops::link_add(
                        body,
                        &path_refs(&op.path),
                        &op.label,
                        &op.uri,
                        ctx.self_target,
                        targets,
                        ctx.span,
                    ),
                };
                let phrase = match placement {
                    crate::params::LinkPlacement::Related => {
                        format!("added link [{}]({}) to ## Related", op.label, emitted_uri)
                    }
                    crate::params::LinkPlacement::Section => {
                        format!("added link [{}]({})", op.label, emitted_uri)
                    }
                };
                let (changed, out) = prepare_body(text, mutate, LINK_FALLBACK)?;
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::LinkEdit(op) => {
                reject_managed_issue_section(ctx, self.tag(), &op.path)?;
                let targets = batch_targets(ctx)?;
                let mutate = |body: &str| {
                    crate::edit_ops::link_edit(
                        body,
                        &path_refs(&op.path),
                        op.index,
                        op.label.as_deref(),
                        op.uri.as_deref(),
                        ctx.self_target,
                        targets,
                        ctx.span,
                    )
                };
                let (changed, out) = prepare_body(text, mutate, LINK_FALLBACK)?;
                let phrase = if changed {
                    format!("updated link {} in section {:?}", op.index, op.path)
                } else {
                    format!("link {} unchanged", op.index)
                };
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::LinkRemove(op) => {
                reject_managed_issue_section(ctx, self.tag(), &op.path)?;
                let mutate = |body: &str| {
                    crate::edit_ops::link_remove(body, &path_refs(&op.path), op.index, ctx.span)
                };
                let (changed, out) = prepare_body(text, mutate, LINK_FALLBACK)?;
                let phrase = if changed {
                    format!("removed link {} from section {:?}", op.index, op.path)
                } else {
                    format!("link {} not present (unchanged)", op.index)
                };
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::WikilinkAdd(op) => {
                reject_managed_issue_section(ctx, self.tag(), &op.path)?;
                let targets = batch_targets(ctx)?;
                let mutate = |body: &str| {
                    crate::edit_ops::wikilink_add(
                        body,
                        &path_refs(&op.path),
                        &op.target,
                        op.alias.as_deref(),
                        ctx.self_target,
                        targets,
                        ctx.span,
                    )
                };
                let (changed, out) = prepare_body(text, mutate, LINK_FALLBACK)?;
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![format!(
                        "added wikilink [[{}]] to section {:?}",
                        op.target, op.path
                    )],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::WikilinkEdit(op) => {
                reject_managed_issue_section(ctx, self.tag(), &op.path)?;
                let targets = batch_targets(ctx)?;
                let mutate = |body: &str| {
                    crate::edit_ops::wikilink_edit(
                        body,
                        &path_refs(&op.path),
                        op.index,
                        op.target.as_deref(),
                        op.alias.as_deref(),
                        ctx.self_target,
                        targets,
                        ctx.span,
                    )
                };
                let (changed, out) = prepare_body(text, mutate, LINK_FALLBACK)?;
                let phrase = if changed {
                    format!("updated wikilink {} in section {:?}", op.index, op.path)
                } else {
                    format!("wikilink {} unchanged", op.index)
                };
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::WikilinkRemove(op) => {
                reject_managed_issue_section(ctx, self.tag(), &op.path)?;
                let mutate = |body: &str| {
                    crate::edit_ops::wikilink_remove(
                        body,
                        &path_refs(&op.path),
                        op.index,
                        ctx.span,
                    )
                };
                let (changed, out) = prepare_body(text, mutate, LINK_FALLBACK)?;
                let phrase = if changed {
                    format!("removed wikilink {} from section {:?}", op.index, op.path)
                } else {
                    format!("wikilink {} not present (unchanged)", op.index)
                };
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::SectionAdd(op) => {
                // The insert-position spelling is validated ONCE here
                // (the shared resolver in params.rs — the CLI params
                // and this constructor are the same rule).
                let position = crate::params::resolve_section_position(op.position.as_deref())
                    .map_err(|error| ElementOpError::Failed {
                        reason: error.to_string(),
                        suggestion: "use \"after\" (the default) or \"end\" as the position"
                            .to_string(),
                    })?;
                let mutate = |body: &str| {
                    crate::edit_ops::section_add(
                        body,
                        &path_refs(&op.path),
                        &op.content,
                        position,
                        ctx.span,
                    )
                };
                let (changed, out) = prepare_body(text, mutate, BLOCK_FALLBACK)?;
                // The porcelain phrase names the first heading (the
                // transform already rejected heading-less content).
                let heading = crate::parse::headings(&op.content)
                    .first()
                    .map_or_else(
                        || "(no heading)".to_string(),
                        |heading| heading.title.clone(),
                    );
                let placement = match position {
                    crate::edit_ops::SectionPosition::After if !op.path.is_empty() => {
                        format!("after {:?}", op.path)
                    }
                    _ => "at end of document".to_string(),
                };
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![format!("added section {heading:?} {placement}")],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::SectionMove(op) => {
                let mutate = |body: &str| {
                    crate::edit_ops::section_move(
                        body,
                        &path_refs(&op.from),
                        &path_refs(&op.to),
                        ctx.span,
                    )
                };
                let (changed, out) = prepare_body(text, mutate, BLOCK_FALLBACK)?;
                let phrase = if changed {
                    format!("moved section {:?} after {:?}", op.from, op.to)
                } else {
                    format!(
                        "section {:?} already follows {:?} (unchanged)",
                        op.from, op.to
                    )
                };
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::SectionDelete(op) => {
                let mutate = |body: &str| {
                    crate::edit_ops::section_delete(body, &path_refs(&op.path), ctx.span)
                };
                let (changed, out) = prepare_body(text, mutate, BLOCK_FALLBACK)?;
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![format!("deleted section {:?}", op.path)],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::TableInsertRow(op) => {
                let mutate = |body: &str| {
                    crate::edit_ops::table_insert_row(
                        body,
                        &path_refs(&op.path),
                        &str_refs(&op.row),
                        ctx.span,
                    )
                };
                let (changed, out) = prepare_body(text, mutate, BLOCK_FALLBACK)?;
                let phrase = if changed {
                    format!("inserted row into table in section {:?}", op.path)
                } else {
                    "row already present (unchanged)".to_string()
                };
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::TableInsertColumn(op) => {
                let mutate = |body: &str| {
                    crate::edit_ops::table_insert_column(
                        body,
                        &path_refs(&op.path),
                        &op.header,
                        &str_refs(&op.values),
                        ctx.span,
                    )
                };
                let (changed, out) = prepare_body(text, mutate, BLOCK_FALLBACK)?;
                let phrase = if changed {
                    format!(
                        "inserted column {:?} into table in section {:?}",
                        op.header, op.path
                    )
                } else {
                    format!("column {:?} already present (unchanged)", op.header)
                };
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::ItemAdd(op) => {
                let bullet = op.bullet.as_deref().unwrap_or("-");
                let mutate = |body: &str| {
                    crate::edit_ops::list_item_add(
                        body,
                        &path_refs(&op.path),
                        &op.item,
                        bullet,
                        ctx.span,
                    )
                };
                let (changed, out) = prepare_body(text, mutate, BLOCK_FALLBACK)?;
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![format!(
                        "added list item {:?} to section {:?}",
                        op.item, op.path
                    )],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::CalloutAdd(op) => {
                let mutate = |body: &str| {
                    crate::edit_ops::callout_add(
                        body,
                        &path_refs(&op.path),
                        &op.kind,
                        &op.text,
                        ctx.span,
                    )
                };
                let (changed, out) = prepare_body(text, mutate, BLOCK_FALLBACK)?;
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![format!(
                        "added {} callout to section {:?}",
                        op.kind.trim().to_uppercase(),
                        op.path
                    )],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::CodeblockAdd(op) => {
                // The add
                // surface REQUIRES the language — MD040 requires a
                // fence info string, and this surface never guesses one
                // (the curated list is also enforced by the transform).
                let Some(lang) = op.lang.as_deref() else {
                    return fail(
                        format!(
                            "codeblock_add requires a fence language (MD040: fenced \
                             code blocks must carry an info string); valid: {}",
                            crate::codeblock::CODEBLOCK_LANGS.join(", ")
                        ),
                        "pass lang from the curated list — text for plain code \
                         with no highlighting"
                            .to_string(),
                    );
                };
                // `index` (document-end / before-block)
                // and `path` (section-targeted) are mutually exclusive
                // ways to choose the insertion point.
                if op.index.is_some() && !op.path.is_empty() {
                    return fail(
                        "codeblock_add cannot combine index and path: they select \
                         different insertion points"
                            .to_string(),
                        "drop index when sending a path, or drop path when \
                         sending an index"
                            .to_string(),
                    );
                }
                let change = if op.path.is_empty() {
                    crate::codeblock::codeblock_add(text, op.index, Some(lang), &op.content)
                } else {
                    crate::codeblock::codeblock_add_to_section(
                        text,
                        &path_refs(&op.path),
                        Some(lang),
                        &op.content,
                        ctx.span,
                    )
                }
                .map_err(|error| ElementOpError::Failed {
                    reason: error.to_string(),
                    suggestion: codeblock_suggestion(&error),
                })?;
                let where_phrase = if op.path.is_empty() {
                    String::new()
                } else {
                    format!(", into section {:?}", op.path)
                };
                Ok(PreparedElementOp {
                    changed: change.changed,
                    text: change.text,
                    details: vec![format!(
                        "added code block {} (lang: {}{}{})",
                        change.index,
                        change.lang,
                        if change.suggested { ", suggested" } else { "" },
                        where_phrase
                    )],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::CodeblockEdit(op) => {
                let change = crate::codeblock::codeblock_edit(
                    text,
                    op.index,
                    op.lang.as_deref(),
                    op.content.as_deref(),
                )
                .map_err(|error| ElementOpError::Failed {
                    reason: error.to_string(),
                    suggestion: codeblock_suggestion(&error),
                })?;
                let phrase = if change.changed {
                    format!(
                        "updated code block {} (lang: {}{})",
                        change.index,
                        change.lang,
                        if change.suggested { ", suggested" } else { "" }
                    )
                } else {
                    format!("code block {} unchanged", op.index)
                };
                Ok(PreparedElementOp {
                    changed: change.changed,
                    text: change.text,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::CodeblockRemove(op) => {
                let change = crate::codeblock::codeblock_remove(text, op.index)
                    .map_err(|error| ElementOpError::Failed {
                        reason: error.to_string(),
                        suggestion: codeblock_suggestion(&error),
                    })?;
                Ok(PreparedElementOp {
                    changed: change.changed,
                    text: change.text,
                    details: vec![format!("removed code block {}", change.index)],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::DetailsAdd(op) => {
                let change = crate::details::details_add(
                    text,
                    op.index,
                    &op.summary,
                    &op.content,
                    ctx.span,
                )
                    .map_err(|error| ElementOpError::Failed {
                        reason: error.to_string(),
                        suggestion: details_suggestion(&error),
                    })?;
                Ok(PreparedElementOp {
                    changed: change.changed,
                    text: change.text,
                    details: vec![format!(
                        "added details block {} ({:?})",
                        change.index, change.summary
                    )],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::DetailsEdit(op) => {
                let change = crate::details::details_edit(
                    text,
                    op.index,
                    op.summary.as_deref(),
                    op.content.as_deref(),
                )
                .map_err(|error| ElementOpError::Failed {
                    reason: error.to_string(),
                    suggestion: details_suggestion(&error),
                })?;
                let phrase = if change.changed {
                    format!("updated details block {} ({:?})", change.index, change.summary)
                } else {
                    format!("details block {} unchanged", op.index)
                };
                Ok(PreparedElementOp {
                    changed: change.changed,
                    text: change.text,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::DetailsRemove(op) => {
                let change = crate::details::details_remove(text, op.index)
                    .map_err(|error| ElementOpError::Failed {
                        reason: error.to_string(),
                        suggestion: details_suggestion(&error),
                    })?;
                Ok(PreparedElementOp {
                    changed: change.changed,
                    text: change.text,
                    details: vec![format!("removed details block {}", change.index)],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::RelatedAdd(op) => {
                // THE trio exactly-one-of site (row-253 binding): the
                // shared resolver in params.rs — the CLI params and this
                // constructor are the same rule.
                let (kind, raw_target) = crate::params::resolve_related_target(
                    op.issue.as_ref(),
                    op.doc.as_ref(),
                    op.uri.as_ref(),
                )
                .map_err(|error| ElementOpError::Failed {
                    reason: error.to_string(),
                    suggestion: "pass exactly one of issue, doc, or uri \
                                 (the related-target grammar)"
                        .to_string(),
                })?;
                let targets = batch_targets(ctx)?;
                // Targets are written trimmed — the
                // parsed, trimmed form is canonical downstream (entry
                // line, validation, list, remove).
                let target = raw_target.trim();
                // `--issue` targets must resolve as issues (live or
                // closed-archived); a trashed id errors loudly naming
                // the trash archive — the retired seam's rule, kept
                // single-sited in links.rs.
                if kind == crate::links::RelatedKind::Issue {
                    crate::links::assert_issue_target(vault, target).map_err(|error| {
                        ElementOpError::Failed {
                            reason: error.to_string(),
                            suggestion: format!(
                                "check the issue id {target:?}: live and closed-archived \
                                 issues resolve, deleted issues are gone"
                            ),
                        }
                    })?;
                    // An entity may not relate to itself even
                    // when the path-based self check misses the
                    // materialized+archived issue case.
                    if ctx.self_id.is_some_and(|self_id| {
                        crate::graph::normalize_target(target) == self_id
                    }) {
                        return fail(
                            format!(
                                "target {target:?} is a self-link: an entity may not relate to itself"
                            ),
                            "relate a different issue; self-links are rejected".to_string(),
                        );
                    }
                }
                // Docs: the `## Related` section is config-gated
                // (doc_sections:); issues always carry the section.
                if ctx.entity == crate::target::TargetKind::ImportedDoc {
                    ensure_doc_section_enabled(
                        vault,
                        Path::new(ctx.self_target),
                        text,
                        crate::doc_sections::Section::Related,
                    )?;
                }
                // Label defaulting (the retired seams' canonical rules).
                let label: Option<String> = match kind {
                    crate::links::RelatedKind::Issue => op.label.clone(),
                    crate::links::RelatedKind::Doc => Some(
                        op.label
                            .clone()
                            .unwrap_or_else(|| crate::links::default_doc_label(vault, target)),
                    ),
                    crate::links::RelatedKind::Uri => {
                        Some(op.label.clone().unwrap_or_else(|| target.to_string()))
                    }
                };
                // The write persists the canonical source-relative
                // destination for path targets; an issue id or URL
                // passes through unchanged. The phrase and the history
                // entry report the persisted form.
                let written_target = match kind {
                    crate::links::RelatedKind::Issue => target.to_string(),
                    crate::links::RelatedKind::Doc | crate::links::RelatedKind::Uri => {
                        crate::link_form::emit(ctx.self_target, target)
                    }
                };
                let entry = crate::links::related_entry_line(kind, &written_target, label.as_deref());
                let mutate = |body: &str| match kind {
                    crate::links::RelatedKind::Issue => {
                        crate::edit_ops::related_add_issue(
                            body,
                            target,
                            label.as_deref(),
                            ctx.self_target,
                            targets,
                            ctx.span,
                        )
                    }
                    crate::links::RelatedKind::Doc | crate::links::RelatedKind::Uri => {
                        crate::edit_ops::related_add(
                            body,
                            label.as_deref().unwrap_or(target),
                            target,
                            ctx.self_target,
                            targets,
                            ctx.span,
                        )
                    }
                };
                let (changed, out) = prepare_body(text, mutate, RELATIONS_FALLBACK)?;
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![format!(
                        "added {} entry: {}",
                        kind.as_str(),
                        entry.trim_end()
                    )],
                    keys: Vec::new(),
                    // Issue-side history entry — the retired
                    // issue_related_add recorded the same action. URI
                    // targets render as `<...>` autolinks (MD034): a bare
                    // URL inside the History line is a lint finding the
                    // write gate would then reject forever.
                    history_action: (changed
                        && matches!(
                            ctx.entity,
                            crate::target::TargetKind::LiveIssue
                                | crate::target::TargetKind::ArchivedIssue
                        ))
                    .then(|| {
                        format!(
                            "related: {} {}",
                            kind.as_str(),
                            history_safe_target(kind, &written_target)
                        )
                    }),
                })
            }
            Self::RelatedRemove(op) => {
                // THE trio exactly-one-of site (the shared resolver).
                let (kind, target) = crate::params::resolve_related_target(
                    op.issue.as_ref(),
                    op.doc.as_ref(),
                    op.uri.as_ref(),
                )
                .map_err(|error| ElementOpError::Failed {
                    reason: error.to_string(),
                    suggestion: "pass exactly one of issue, doc, or uri \
                                 (the related-target grammar)"
                        .to_string(),
                })?;
                // Removal matches by resolved target: the vault-root and
                // the emitted source-relative form of one entry match
                // each other; non-path targets match byte-wise.
                let mutate = |body: &str| {
                    crate::edit_ops::related_remove(body, kind.into(), &target, ctx.self_target)
                };
                let (changed_body, out, removed) = {
                    let mut document = crate::parse::Document::parse(text).map_err(|error| {
                        ElementOpError::Failed {
                            reason: error.to_string(),
                            suggestion: "re-read the doc before editing".to_string(),
                        }
                    })?;
                    let (out_body, removed) = mutate(&document.body).map_err(|error| {
                        ElementOpError::Failed {
                            reason: error.to_string(),
                            suggestion: RELATIONS_FALLBACK.to_string(),
                        }
                    })?;
                    let changed = out_body != document.body;
                    document.body = out_body;
                    (changed, document.to_markdown(), removed)
                };
                let phrase = if removed > 0 {
                    format!(
                        "removed {} {} entr{} from ## Related",
                        removed,
                        kind.as_str(),
                        if removed == 1 { "y" } else { "ies" }
                    )
                } else {
                    format!("no matching {} entry in ## Related", kind.as_str())
                };
                Ok(PreparedElementOp {
                    changed: changed_body,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    // URI targets here render as `<...>` autolinks too —
                    // the remove action embeds the target the same way
                    // (MD034-clean History line).
                    history_action: (removed > 0
                        && matches!(
                            ctx.entity,
                            crate::target::TargetKind::LiveIssue
                                | crate::target::TargetKind::ArchivedIssue
                        ))
                    .then(|| {
                        format!(
                            "related: -{} {}",
                            kind.as_str(),
                            history_safe_target(kind, &target)
                        )
                    }),
                })
            }
            Self::SupersedesAdd(_) | Self::SupersedesRemove(_) => Err(ElementOpError::Failed {
                reason: "supersedes ops write both entities (the source's frontmatter \
                         list plus the target's inverse superseded_by) and run through \
                         the links seam, not the text pipeline"
                    .to_string(),
                suggestion:
                    "send supersedes_add / supersedes_remove alone as the sole op of its \
                     own edit call; it cannot compose with other ops"
                        .to_string(),
            }),
            Self::DepsAdd(_) | Self::DepsRemove(_) => Err(ElementOpError::Failed {
                reason: "deps ops write both entities (the source's blocked_by \
                         list plus the target's inverse blocks) and run through \
                         the links seam, not the text pipeline"
                    .to_string(),
                suggestion:
                    "send deps_add / deps_remove alone as the sole op of its \
                     own edit call; it cannot compose with other ops"
                        .to_string(),
            }),
            Self::CommentAdd(op) => {
                // Issue comments are struct-threaded (the issue body
                // carries no `## Comments` section — the canonical
                // render owns it): the issue seam applies the op through
                // `Issue::add_comment`, which drives the same core
                // function. This arm is the doc-side body transform.
                if ctx.entity != crate::target::TargetKind::ImportedDoc {
                    return fail(
                        "comment_add on an issue is applied through the issue struct \
                         (Issue::add_comment), not the body-text pipeline"
                            .to_string(),
                        "route the batch at the issue target; the issue seam applies \
                         comment ops directly"
                            .to_string(),
                    );
                }
                // The `## Comments` section is config-gated
                // (doc_sections:).
                ensure_doc_section_enabled(
                    vault,
                    Path::new(ctx.self_target),
                    text,
                    crate::doc_sections::Section::Comments,
                )?;
                // The author is resolved through the git-identity chain:
                // NASK_ACTOR env, then the vault `author:` config, then
                // git user.name — never the OS user.
                let author = crate::author::resolve(vault).map_err(|error| {
                    ElementOpError::Failed {
                        reason: error.to_string(),
                        suggestion: "set NASK_ACTOR, the vault author: config, or \
                                     git user.name so the identity resolves"
                            .to_string(),
                    }
                })?;
                let at = crate::issue::now_rfc3339();
                let mut document = crate::parse::Document::parse(text).map_err(|error| {
                    ElementOpError::Failed {
                        reason: error.to_string(),
                        suggestion: "re-read the doc before editing".to_string(),
                    }
                })?;
                let change = crate::comment::comment_add(
                    &document.body,
                    &op.body,
                    &author,
                    &at,
                    op.reply_to.as_deref(),
                )
                .map_err(|error| ElementOpError::Failed {
                    reason: error.to_string(),
                    suggestion: comment_suggestion(&error),
                })?;
                let changed = change.text != document.body;
                document.body = change.text;
                let out = document.to_markdown();
                let reply = op
                    .reply_to
                    .as_deref()
                    .map_or_else(String::new, |parent| format!(" (reply to {parent})"));
                // The porcelain phrase: the entity id prefixes the line
                // when the seam carries one (byte-stable CLI shape);
                // bare in constructor-level diagnostics.
                let phrase = ctx.self_id.map_or_else(
                    || format!("comment {}{reply} added by {author}", change.comment.id),
                    |id| format!("{id} comment {}{reply} added by {author}", change.comment.id),
                );
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
            Self::CommentUpdate(op) => {
                // Issue comments are struct-threaded; this arm is the
                // doc-side body transform (the issue seam applies the op
                // through `Issue::update_comment`).
                if ctx.entity != crate::target::TargetKind::ImportedDoc {
                    return fail(
                        "comment_update on an issue is applied through the issue struct \
                         (Issue::update_comment), not the body-text pipeline"
                            .to_string(),
                        "route the batch at the issue target; the issue seam applies \
                         comment ops directly"
                            .to_string(),
                    );
                }
                // The `## Comments` section is config-gated
                // (doc_sections:).
                ensure_doc_section_enabled(
                    vault,
                    Path::new(ctx.self_target),
                    text,
                    crate::doc_sections::Section::Comments,
                )?;
                let mut document = crate::parse::Document::parse(text).map_err(|error| {
                    ElementOpError::Failed {
                        reason: error.to_string(),
                        suggestion: "re-read the doc before editing".to_string(),
                    }
                })?;
                let change = crate::comment::comment_update(
                    &document.body,
                    &op.comment_id,
                    &op.body,
                )
                .map_err(|error| ElementOpError::Failed {
                    reason: error.to_string(),
                    suggestion: comment_suggestion(&error),
                })?;
                let changed = change.text != document.body;
                document.body = change.text;
                let out = document.to_markdown();
                // The porcelain phrase: the entity id prefixes the line
                // when the seam carries one (byte-stable CLI shape);
                // bare in constructor-level diagnostics.
                let phrase = ctx.self_id.map_or_else(
                    || format!("comment {} updated", change.comment.id),
                    |id| format!("{id} comment {} updated", change.comment.id),
                );
                Ok(PreparedElementOp {
                    changed,
                    text: out,
                    details: vec![phrase],
                    keys: Vec::new(),
                    history_action: None,
                })
            }
        }
    }
}

/// The category-move porcelain phrases (`nask doc category set`
/// byte-stability): `(moved, phrase)` — the moved-from/moved-to pair or
/// the unchanged note, vault-relative.
#[must_use]
pub fn category_details(vault: &crate::vault::Vault, from: &Path, to: &Path) -> (bool, String) {
    let from_display = crate::graph::vault_relative_path(vault, from);
    let to_display = crate::graph::vault_relative_path(vault, to);
    if from == to {
        (false, format!("category unchanged: {to_display}"))
    } else {
        (true, format!("moved {from_display} -> {to_display}"))
    }
}

/// One applied element op's result summary — persisted on the unified
/// edit result so both frontends render identical outcome details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ElementOpReport {
    /// The op discriminator tag (`frontmatter_set`, ...).
    pub op: String,
    /// Whether this op changed any bytes of the target.
    pub changed: bool,
    /// Human-readable outcome lines (the porcelain phrases).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
    /// Merged keys (for `frontmatter_set_json`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    /// The moved-from path (for `category_set`), vault-relative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The moved-to path (for `category_set`), vault-relative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

impl ElementOpReport {
    /// A report for a text mutation (set / set-json / remove).
    #[must_use]
    pub fn text(tag: &str, prepared: &PreparedElementOp) -> Self {
        Self {
            op: tag.to_string(),
            changed: prepared.changed,
            details: prepared.details.clone(),
            keys: prepared.keys.clone(),
            from: None,
            to: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests — single-site constructor contract (written first)
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests unwrap freely
mod tests {
    use super::*;

    /// Test-side wrapper preserving the earlier call shape: resolves the
    /// batch-level link-target context for ops that consume it (the
    /// seam's `needs_targets` pre-scan, inlined) and prepares against a
    /// doc entity at `docs/t.md`.
    trait Prep {
        fn prep(&self, vault: &Vault, text: &str) -> Result<PreparedElementOp, ElementOpError>;
    }

    impl Prep for ElementOp {
        fn prep(&self, vault: &Vault, text: &str) -> Result<PreparedElementOp, ElementOpError> {
            let targets = self
                .needs_targets()
                .then(|| link_targets(vault))
                .transpose()?;
            let ctx = PrepareCtx {
                vault,
                self_target: "docs/knowledge/t.md",
                self_id: None,
                entity: crate::target::TargetKind::ImportedDoc,
                span: crate::edit_ops::SpanOwnership::Managed,
                targets: targets.as_ref(),
            };
            self.prepare_text(text, &ctx)
        }
    }

    fn vault(name: &str) -> Vault {
        let dir = crate::test_support::scratch_path(format!(
            "nask-element-ops-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Vault::init(&dir, "TEST").expect("vault init")
    }

    /// Minimal doc shape exercising the frontmatter pipeline (parse +
    /// reserved-key guard + transform on real doc text).
    const DOC_TEXT: &str = "---\ntype: doc\ntitle: T\n---\n\n# T\n\nbody\n";

    #[test]
    fn set_parses_yaml_scalars_and_lists_through_one_site() {
        let vault = vault("parses_yaml");
        let op = ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "tags".to_string(),
            value: "[a, b]".to_string(),
            string: None,
        });
        let prepared = op.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["- a\n- b"],
            "the rendered YAML list is the CLI-ready detail line"
        );
        assert!(prepared.text.contains("tags:"));
        assert!(
            prepared.text.contains("- \"a\""),
            "list stored, not quoted scalar"
        );
    }

    #[test]
    fn set_string_flag_stores_verbatim_scalar() {
        let vault = vault("string_flag");
        let op = ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "note".to_string(),
            value: "[a, b]".to_string(),
            string: Some(true),
        });
        let prepared = op.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert!(
            !prepared.text.contains("- a"),
            "the value is stored verbatim, not parsed into a list: {}",
            prepared.text
        );
        assert!(
            prepared.text.contains("[a, b]"),
            "verbatim string stored with quoting: {}",
            prepared.text
        );
    }

    #[test]
    fn set_reserved_key_fails_with_reason_and_suggestion_halves() {
        let vault = vault("reserved_key");
        let op = ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "id".to_string(),
            value: "nope".to_string(),
            string: None,
        });
        let ElementOpError::Failed { reason, suggestion } = op.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(
            reason.contains("invalid id format") || reason.contains("reserved"),
            "reason names the guard: {reason}"
        );
        assert!(
            !suggestion.is_empty(),
            "every constructor failure carries recovery guidance"
        );
    }

    #[test]
    fn set_malformed_id_value_reports_format_problem() {
        let vault = vault("malformed_id");
        let op = ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "id".to_string(),
            value: "\"NOT-AN-ID\"".to_string(),
            string: None,
        });
        let ElementOpError::Failed { reason, .. } = op.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(reason.contains("invalid id format"), "{reason}");
    }

    #[test]
    fn set_unparsable_value_suggests_the_verbatim_escape_hatch() {
        let vault = vault("unparsable");
        let op = ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "x".to_string(),
            value: "[".to_string(),
            string: None,
        });
        let ElementOpError::Failed { suggestion, .. } = op.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(
            suggestion.contains("string"),
            "guidance mentions the verbatim escape hatch: {suggestion}"
        );
    }

    #[test]
    fn set_noop_returns_unchanged_text_with_detail_intact() {
        let vault = vault("noop");
        let setup = ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "k".to_string(),
            value: "v".to_string(),
            string: None,
        })
        .prep(&vault, DOC_TEXT)
        .unwrap();
        let repeat = setup.text;
        let prepared = ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "k".to_string(),
            value: "v".to_string(),
            string: None,
        })
        .prep(&vault, &repeat)
        .unwrap();
        assert!(!prepared.changed, "a no-op set touches nothing");
        assert_eq!(prepared.details.len(), 1, "detail line still present");
    }

    #[test]
    fn set_json_rejects_bad_json_at_the_single_site() {
        let vault = vault("bad_json");
        let op = ElementOp::FrontmatterSetJson(FrontmatterSetJsonOp {
            json: "{not json}".to_string(),
        });
        let ElementOpError::Failed { reason, suggestion } = op.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(reason.contains("JSON does not parse"), "{reason}");
        assert_ne!(suggestion, "");
    }

    #[test]
    fn set_json_validates_every_merged_key_once() {
        let vault = vault("every_key");
        let op = ElementOp::FrontmatterSetJson(FrontmatterSetJsonOp {
            json: r#"{"ok": 1, "title": "reserved!"}"#.to_string(),
        });
        let ElementOpError::Failed { reason, .. } = op.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(
            reason.contains("title"),
            "the offending key is named: {reason}"
        );
    }

    #[test]
    fn remove_phrases_both_outcomes_for_porcelain_byte_stability() {
        let vault = vault("remove_phrases");
        let seeded =
            parse::set_frontmatter_key(DOC_TEXT, "gone", serde_yaml::Value::from("x")).unwrap();
        let removed = ElementOp::FrontmatterRemove(FrontmatterRemoveOp {
            field: "gone".to_string(),
        })
        .prep(&vault, &seeded)
        .unwrap();
        assert!(removed.changed);
        assert_eq!(
            removed.details,
            vec!["removed frontmatter field gone".to_string()],
        );
        let absent = ElementOp::FrontmatterRemove(FrontmatterRemoveOp {
            field: "never-there".to_string(),
        })
        .prep(&vault, DOC_TEXT)
        .unwrap();
        assert!(!absent.changed);
        assert_eq!(
            absent.details,
            vec!["frontmatter field never-there not present (unchanged)".to_string()],
        );
    }

    #[test]
    fn remove_refuses_reserved_and_schema_declared_keys() {
        let default_vault = vault("remove_guards");
        for key in ["id", "type", "title", "created", "updated"] {
            let op = ElementOp::FrontmatterRemove(FrontmatterRemoveOp {
                field: key.to_string(),
            });
            let ElementOpError::Failed { reason, suggestion } =
                op.prep(&default_vault, DOC_TEXT).unwrap_err();
            assert!(
                reason.contains(key) && reason.contains("reserved (tool-managed)"),
                "the reserved key {key} is named: {reason}"
            );
            assert!(
                suggestion.contains("choose an unreserved field name"),
                "the reserved-field suggestion rides the verdict: {suggestion}"
            );
        }
        let status = ElementOp::FrontmatterRemove(FrontmatterRemoveOp {
            field: "status".to_string(),
        });
        let ElementOpError::Failed { reason, suggestion } =
            status.prep(&default_vault, DOC_TEXT).unwrap_err();
        assert!(
            reason.contains("status") && reason.contains("schema-declared"),
            "the schema-declared field is refused: {reason}"
        );
        assert!(
            suggestion.contains("choose an unreserved field name"),
            "the reserved-field suggestion rides the verdict: {suggestion}"
        );

        let configured = vault("remove_guards_effective_schema");
        std::fs::write(
            configured.root.join(".nask").join("nask.yaml"),
            "version: \"1\"\nprefix: TEST\ndoc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n      owner:\n        kind: mandatory\n",
        )
        .unwrap();
        let owner = ElementOp::FrontmatterRemove(FrontmatterRemoveOp {
            field: "owner".to_string(),
        });
        let ElementOpError::Failed { reason, .. } = owner.prep(&configured, DOC_TEXT).unwrap_err();
        assert!(
            reason.contains("owner") && reason.contains("schema-declared"),
            "an effective-schema field is refused: {reason}"
        );
        let custom = parse::set_frontmatter_key(
            DOC_TEXT,
            "custom_field",
            serde_yaml::Value::from("editable"),
        )
        .unwrap();
        let removed = ElementOp::FrontmatterRemove(FrontmatterRemoveOp {
            field: "custom_field".to_string(),
        })
        .prep(&configured, &custom)
        .unwrap();
        assert!(removed.changed, "a custom field remains removable");
    }

    #[test]
    fn category_set_is_not_a_text_mutation_and_runs_alone() {
        let vault = vault("category_alone");
        let op = ElementOp::CategorySet(CategorySetOp {
            category: "projects".to_string(),
        });
        let ElementOpError::Failed { reason, suggestion } = op.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(reason.contains("move seam"), "{reason}");
        assert!(suggestion.contains("alone"), "{suggestion}");
        assert!(op.file_move(), "category_set is the file-moving op");
        assert!(
            !ElementOp::FrontmatterSet(FrontmatterSetOp {
                field: "f".into(),
                value: "v".into(),
                string: None
            })
            .file_move()
        );
    }

    #[test]
    fn tags_are_stable_snake_case_discriminators() {
        assert_eq!(
            ElementOp::CategorySet(CategorySetOp {
                category: "c".into()
            })
            .tag(),
            "category_set"
        );
        assert_eq!(
            ElementOp::FrontmatterSet(FrontmatterSetOp {
                field: "f".into(),
                value: "v".into(),
                string: None
            })
            .tag(),
            "frontmatter_set"
        );
        assert_eq!(
            ElementOp::FrontmatterSetJson(FrontmatterSetJsonOp { json: "{}".into() }).tag(),
            "frontmatter_set_json"
        );
        assert_eq!(
            ElementOp::FrontmatterRemove(FrontmatterRemoveOp { field: "f".into() }).tag(),
            "frontmatter_remove"
        );
    }

    #[test]
    fn wire_round_trip_carries_the_op_tag() {
        let json = serde_json::json!({
            "op": "frontmatter_set",
            "field": "status",
            "value": "draft",
            "string": true,
        });
        let op: ElementOp = serde_json::from_value(json).expect("tagged wire form parses");
        assert_eq!(op.tag(), "frontmatter_set");
        // Strictness parity: unknown fields are denied per-variant.
        assert!(
            serde_json::from_value::<ElementOp>(serde_json::json!({
                "op": "frontmatter_remove", "field": "f", "bogus": true
            }))
            .is_err()
        );
        // Unknown op tags are rejected loudly.
        assert!(
            serde_json::from_value::<ElementOp>(serde_json::json!({
                "op": "frontmatter_delete", "field": "f"
            }))
            .is_err()
        );
    }

    #[test]
    fn schemars_emits_oneof_const_discriminators_for_schema_extraction() {
        // The serde-tag convention makes op-level extraction work from
        // the unified inputSchema; the union covers the frontmatter,
        // link, block-elements, and relationships families, plus the
        // line-surgery trio.
        let schema = serde_json::to_value(schemars::schema_for!(ElementOp)).unwrap();
        let members = schema["oneOf"].as_array().expect("oneOf at top level");
        assert_eq!(
            members.len(),
            32,
            "thirty-two fold variants: the comment pair is not an edit-wire op — \
             comment writes travel through the `comments` tool"
        );
        for member in members {
            let tag = &member["properties"]["op"]["const"];
            assert!(
                tag.is_string(),
                "each oneOf member carries an `op` const discriminator: {member}"
            );
        }
        let tags: Vec<&str> = members
            .iter()
            .map(|m| m["properties"]["op"]["const"].as_str().unwrap())
            .collect();
        for expected in [
            "frontmatter_set",
            "frontmatter_set_json",
            "frontmatter_remove",
            "category_set",
            "link_add",
            "link_edit",
            "link_remove",
            "wikilink_add",
            "wikilink_edit",
            "wikilink_remove",
            "section_add",
            "section_move",
            "section_delete",
            "table_insert_row",
            "table_insert_column",
            "item_add",
            "callout_add",
            "codeblock_add",
            "codeblock_edit",
            "codeblock_remove",
            "details_add",
            "details_edit",
            "details_remove",
            "line_insert",
            "line_replace",
            "line_remove",
        ] {
            assert!(
                tags.contains(&expected),
                "missing const tag {expected}: {tags:?}"
            );
        }
        // The retired comment pair does not surface on the wire; the
        // ops remain internal seams for the `comments` tool.
        for retired in ["comment_add", "comment_update"] {
            assert!(
                !tags.contains(&retired),
                "retired wire op {retired} must not surface: {tags:?}"
            );
            assert!(
                serde_json::from_value::<ElementOp>(serde_json::json!({
                    "op": retired, "body": "b"
                }))
                .is_err(),
                "the retired op {retired} must reject deserialization"
            );
        }
    }

    /// A seed vault whose `peer` doc gives the link family a resolvable
    /// target, and whose `t` doc stands in for the edited file's own
    /// path (`docs/t.md`).
    fn vault_with_peer(name: &str) -> Vault {
        let vault = vault(name);
        crate::doc::create_doc_with_fields(&vault, "doc", "Peer", Some("peer body"), None, &[])
            .expect("seed peer doc");
        crate::doc::create_doc_with_fields(&vault, "doc", "T", Some("t body"), None, &[])
            .expect("seed self doc");
        vault
    }

    #[test]
    fn link_add_rejects_related_with_path_at_the_single_site() {
        // The related∧¬path exclusion now has
        // ONE enforcement site — the folded op constructor — reused by
        // both frontends from params.rs.
        let vault = vault("link_exclusion");
        let op = ElementOp::LinkAdd(LinkAddOp {
            label: "l".to_string(),
            uri: "https://example.test".to_string(),
            related: Some(true),
            path: vec!["Notes".to_string()],
        });
        let ElementOpError::Failed { reason, suggestion } = op.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(
            reason.contains("no heading path allowed"),
            "exclusion message names the conflict: {reason}"
        );
        assert!(!suggestion.is_empty(), "recovery guidance present");
    }

    #[test]
    fn link_add_details_carry_the_porcelain_phrases_byte_stable() {
        let vault = vault_with_peer("link_add_phrases");
        let section = ElementOp::LinkAdd(LinkAddOp {
            label: "site".to_string(),
            uri: "https://example.test".to_string(),
            related: None,
            path: vec!["T".to_string()],
        });
        let prepared = section.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["added link [site](https://example.test)".to_string()],
            "section placement: the exact `nask doc link add` stdout line"
        );
        let related = ElementOp::LinkAdd(LinkAddOp {
            label: "site".to_string(),
            uri: "https://example.test".to_string(),
            related: Some(true),
            path: Vec::new(),
        });
        let prepared = related.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["added link [site](https://example.test) to ## Related".to_string()],
            "related placement: the exact `nask doc link add --related` stdout line"
        );
    }

    #[test]
    fn link_edit_and_remove_details_carry_the_porcelain_phrases() {
        let vault = vault("link_edit_phrases");
        let seeded = ElementOp::LinkAdd(LinkAddOp {
            label: "old".to_string(),
            uri: "https://example.test".to_string(),
            related: None,
            path: vec!["T".to_string()],
        })
        .prep(&vault, DOC_TEXT)
        .unwrap()
        .text;
        let edited = ElementOp::LinkEdit(LinkEditOp {
            index: 1,
            label: Some("new".to_string()),
            uri: None,
            path: vec!["T".to_string()],
        })
        .prep(&vault, &seeded)
        .unwrap();
        assert!(edited.changed);
        assert_eq!(
            edited.details,
            vec![r#"updated link 1 in section ["T"]"#.to_string()],
        );
        let noop = ElementOp::LinkEdit(LinkEditOp {
            index: 1,
            label: Some("new".to_string()),
            uri: None,
            path: vec!["T".to_string()],
        })
        .prep(&vault, &edited.text)
        .unwrap();
        assert!(!noop.changed, "same-value edit is a byte-stable no-op");
        assert_eq!(noop.details, vec!["link 1 unchanged".to_string()]);
        let removed = ElementOp::LinkRemove(LinkRemoveOp {
            index: 1,
            path: vec!["T".to_string()],
        })
        .prep(&vault, &edited.text)
        .unwrap();
        assert!(removed.changed);
        assert_eq!(
            removed.details,
            vec![r#"removed link 1 from section ["T"]"#.to_string()],
        );
        // An out-of-range index is a loud constructor failure (the
        // dedicated tool's behavior, preserved verbatim).
        let oob = ElementOp::LinkRemove(LinkRemoveOp {
            index: 9,
            path: vec!["T".to_string()],
        })
        .prep(&vault, &edited.text)
        .unwrap_err();
        assert!(
            oob.reason().contains("link 9 not found"),
            "out-of-range remove rejected: {oob}"
        );
    }

    #[test]
    fn wikilink_add_resolves_targets_and_rejects_self_links() {
        let vault = vault_with_peer("wikilink_add");
        let op = ElementOp::WikilinkAdd(WikilinkAddOp {
            target: "peer".to_string(),
            alias: Some("Peer".to_string()),
            path: vec!["T".to_string()],
        });
        let prepared = op.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec![r#"added wikilink [[peer]] to section ["T"]"#.to_string()],
        );
        assert!(prepared.text.contains("[[peer|Peer]]"), "{}", prepared.text);
        // Self-link rejection: the target resolves to the edited doc.
        let op = ElementOp::WikilinkAdd(WikilinkAddOp {
            target: "t".to_string(),
            alias: None,
            path: vec!["T".to_string()],
        });
        let ElementOpError::Failed { reason, suggestion } = op.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(reason.contains("self"), "self-link named: {reason}");
        assert_ne!(suggestion, "");
    }

    #[test]
    fn wikilink_edit_and_remove_details_carry_the_porcelain_phrases() {
        let vault = vault_with_peer("wikilink_edit_phrases");
        let seeded = ElementOp::WikilinkAdd(WikilinkAddOp {
            target: "peer".to_string(),
            alias: None,
            path: vec!["T".to_string()],
        })
        .prep(&vault, DOC_TEXT)
        .unwrap()
        .text;
        let edited = ElementOp::WikilinkEdit(WikilinkEditOp {
            index: 1,
            target: None,
            alias: Some("Alias".to_string()),
            path: vec!["T".to_string()],
        })
        .prep(&vault, &seeded)
        .unwrap();
        assert!(edited.changed);
        assert_eq!(
            edited.details,
            vec![r#"updated wikilink 1 in section ["T"]"#.to_string()],
        );
        let removed = ElementOp::WikilinkRemove(WikilinkRemoveOp {
            index: 1,
            path: vec!["T".to_string()],
        })
        .prep(&vault, &edited.text)
        .unwrap();
        assert!(removed.changed);
        assert_eq!(
            removed.details,
            vec![r#"removed wikilink 1 from section ["T"]"#.to_string()],
        );
        // An out-of-range index is a loud constructor failure.
        let oob = ElementOp::WikilinkRemove(WikilinkRemoveOp {
            index: 9,
            path: vec!["T".to_string()],
        })
        .prep(&vault, &edited.text)
        .unwrap_err();
        assert!(
            oob.reason().contains("wikilink 9 not found"),
            "out-of-range remove rejected: {oob}"
        );
    }

    #[test]
    fn link_family_tags_are_stable_snake_case_discriminators() {
        let mk = |which: &str| -> ElementOp {
            match which {
                "link_add" => ElementOp::LinkAdd(LinkAddOp {
                    label: "l".into(),
                    uri: "https://e.test".into(),
                    related: None,
                    path: Vec::new(),
                }),
                "link_edit" => ElementOp::LinkEdit(LinkEditOp {
                    index: 1,
                    label: None,
                    uri: None,
                    path: Vec::new(),
                }),
                "link_remove" => ElementOp::LinkRemove(LinkRemoveOp {
                    index: 1,
                    path: Vec::new(),
                }),
                "wikilink_add" => ElementOp::WikilinkAdd(WikilinkAddOp {
                    target: "t".into(),
                    alias: None,
                    path: Vec::new(),
                }),
                "wikilink_edit" => ElementOp::WikilinkEdit(WikilinkEditOp {
                    index: 1,
                    target: None,
                    alias: None,
                    path: Vec::new(),
                }),
                _ => ElementOp::WikilinkRemove(WikilinkRemoveOp {
                    index: 1,
                    path: Vec::new(),
                }),
            }
        };
        for tag in [
            "link_add",
            "link_edit",
            "link_remove",
            "wikilink_add",
            "wikilink_edit",
            "wikilink_remove",
        ] {
            assert_eq!(mk(tag).tag(), tag, "tag of {tag}");
            assert!(!mk(tag).file_move(), "{tag} is not a file move");
        }
    }

    #[test]
    fn link_ops_round_trip_through_the_tagged_wire_form() {
        let op: ElementOp = serde_json::from_value(serde_json::json!({
            "op": "wikilink_add", "target": "peer", "alias": "P", "path": ["T"]
        }))
        .expect("tagged wire form parses");
        assert_eq!(op.tag(), "wikilink_add");
        // Strictness parity: unknown fields are denied per-variant.
        assert!(
            serde_json::from_value::<ElementOp>(serde_json::json!({
                "op": "link_remove", "index": 1, "bogus": true
            }))
            .is_err()
        );
    }

    #[test]
    fn category_details_matches_porcelain_phrases() {
        let vault = crate::vault::Vault {
            root: std::path::PathBuf::from("/v"),
            prefix: "NASK".to_string(),
            paths: crate::vault::PathsConfig::default(),
        };
        let a = Path::new("/v/docs/research/projects/n.md");
        let b = Path::new("/v/docs/research/deep/n.md");
        let (moved, phrase) = category_details(&vault, a, b);
        assert!(moved);
        assert_eq!(
            phrase,
            "moved docs/research/projects/n.md -> docs/research/deep/n.md"
        );
        let (moved, phrase) = category_details(&vault, a, a);
        assert!(!moved);
        assert_eq!(phrase, "category unchanged: docs/research/projects/n.md");
    }

    // -----------------------------------------------------------------------
    // Block-elements family
    // -----------------------------------------------------------------------

    /// A doc whose `Data` section carries one GFM table (the section/table
    /// family's seed text).
    const TABLE_DOC: &str =
        "---\ntype: doc\ntitle: T\n---\n\n# T\n\n## Data\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n";

    #[test]
    fn block_family_tags_are_stable_snake_case_discriminators() {
        let mk = |which: &str| -> ElementOp {
            match which {
                "section_add" => ElementOp::SectionAdd(SectionAddOp {
                    content: "# S\n\nx\n".into(),
                    position: None,
                    path: vec!["T".into()],
                }),
                "section_move" => ElementOp::SectionMove(SectionMoveOp {
                    from: vec!["T".into()],
                    to: vec!["T".into()],
                }),
                "section_delete" => ElementOp::SectionDelete(SectionDeleteOp {
                    path: vec!["T".into()],
                }),
                "table_insert_row" => ElementOp::TableInsertRow(TableInsertRowOp {
                    row: vec!["1".into(), "2".into()],
                    path: vec!["Data".into()],
                }),
                "table_insert_column" => ElementOp::TableInsertColumn(TableInsertColumnOp {
                    header: "C".into(),
                    values: vec!["9".into()],
                    path: vec!["Data".into()],
                }),
                "item_add" => ElementOp::ItemAdd(ItemAddOp {
                    item: "x".into(),
                    bullet: None,
                    path: vec!["T".into()],
                }),
                "callout_add" => ElementOp::CalloutAdd(CalloutAddOp {
                    kind: "NOTE".into(),
                    text: "t".into(),
                    path: vec!["T".into()],
                }),
                "codeblock_add" => ElementOp::CodeblockAdd(CodeblockAddOp {
                    index: None,
                    lang: Some("rust".into()),
                    content: "fn main() {}\n".into(),
                    path: Vec::new(),
                }),
                "codeblock_edit" => ElementOp::CodeblockEdit(CodeblockEditOp {
                    index: 1,
                    lang: None,
                    content: Some("fn fixed() {}\n".into()),
                }),
                "codeblock_remove" => ElementOp::CodeblockRemove(CodeblockRemoveOp { index: 1 }),
                "details_add" => ElementOp::DetailsAdd(DetailsAddOp {
                    index: None,
                    summary: "S".into(),
                    content: "c".into(),
                }),
                "details_edit" => ElementOp::DetailsEdit(DetailsEditOp {
                    index: 1,
                    summary: Some("S2".into()),
                    content: None,
                }),
                _ => ElementOp::DetailsRemove(DetailsRemoveOp { index: 1 }),
            }
        };
        for tag in [
            "section_add",
            "section_move",
            "section_delete",
            "table_insert_row",
            "table_insert_column",
            "item_add",
            "callout_add",
            "codeblock_add",
            "codeblock_edit",
            "codeblock_remove",
            "details_add",
            "details_edit",
            "details_remove",
        ] {
            assert_eq!(mk(tag).tag(), tag, "tag of {tag}");
            assert!(!mk(tag).file_move(), "{tag} is not a file move");
        }
    }

    #[test]
    fn block_ops_round_trip_through_the_tagged_wire_form() {
        let op: ElementOp = serde_json::from_value(serde_json::json!({
            "op": "section_add", "content": "# S\n", "path": ["T"]
        }))
        .expect("tagged wire form parses");
        assert_eq!(op.tag(), "section_add");
        let op: ElementOp = serde_json::from_value(serde_json::json!({
            "op": "codeblock_add", "lang": "rust", "content": "fn main() {}"
        }))
        .expect("codeblock wire form parses");
        assert_eq!(op.tag(), "codeblock_add");
        let op: ElementOp = serde_json::from_value(serde_json::json!({
            "op": "item_add", "item": "x", "path": ["T"]
        }))
        .expect("item wire form parses with the bullet default");
        assert_eq!(op.tag(), "item_add");
        // Strictness parity: unknown fields are denied per-variant.
        assert!(
            serde_json::from_value::<ElementOp>(serde_json::json!({
                "op": "section_delete", "path": ["T"], "bogus": true
            }))
            .is_err()
        );
        // Unknown op tags are rejected loudly.
        assert!(
            serde_json::from_value::<ElementOp>(serde_json::json!({
                "op": "section_rename", "path": ["T"]
            }))
            .is_err()
        );
    }

    #[test]
    fn section_add_phrases_carry_the_porcelain_lines_byte_stable() {
        let vault = vault("section_add_phrases");
        let after = ElementOp::SectionAdd(SectionAddOp {
            content: "## New\n\nx\n".to_string(),
            position: None,
            path: vec!["T".to_string()],
        });
        let prepared = after.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec![r#"added section "New" after ["T"]"#.to_string()],
            "after placement: the exact `nask doc section add` stdout line"
        );
        let end = ElementOp::SectionAdd(SectionAddOp {
            content: "# End\n\ny\n".to_string(),
            position: Some("end".to_string()),
            path: Vec::new(),
        });
        let prepared = end.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["added section \"End\" at end of document".to_string()],
            "end placement: the exact `nask doc section add --position end` stdout line"
        );
        // Unknown position spelling is a single-site rejection (the
        // params resolver's message, byte-stable).
        let bogus = ElementOp::SectionAdd(SectionAddOp {
            content: "# S\n\nx\n".to_string(),
            position: Some("top".to_string()),
            path: Vec::new(),
        });
        let ElementOpError::Failed { reason, suggestion } =
            bogus.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(
            reason.contains("unknown position") && reason.contains("top"),
            "position guard names the spelling: {reason}"
        );
        assert_ne!(suggestion, "");
        // A missing `after` section is a loud constructor failure.
        let missing = ElementOp::SectionAdd(SectionAddOp {
            content: "## S\n\nx\n".to_string(),
            position: None,
            path: vec!["Nope".to_string()],
        });
        let ElementOpError::Failed { reason, .. } = missing.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(
            reason.contains("not found") || reason.contains("Nope"),
            "missing section named: {reason}"
        );
    }

    #[test]
    fn section_move_and_delete_phrases_carry_the_porcelain_lines() {
        let vault = vault("section_move_phrases");
        // Two top-level sections with a nested child to relocate.
        let seeded =
            "---\ntype: doc\ntitle: T\n---\n\n# T\n\nbody\n\n## Moved\n\nm\n\n# Second\n\ns\n";
        // Moving a section after itself is a byte-stable no-op.
        let noop = ElementOp::SectionMove(SectionMoveOp {
            from: vec!["T".to_string(), "Moved".to_string()],
            to: vec!["T".to_string(), "Moved".to_string()],
        });
        let prepared = noop.prep(&vault, seeded).unwrap();
        assert!(!prepared.changed, "self-move touches nothing");
        assert_eq!(
            prepared.details,
            vec![
                r#"section ["T", "Moved"] already follows ["T", "Moved"] (unchanged)"#.to_string()
            ],
        );
        let moved = ElementOp::SectionMove(SectionMoveOp {
            from: vec!["T".to_string(), "Moved".to_string()],
            to: vec!["Second".to_string()],
        });
        let prepared = moved.prep(&vault, seeded).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec![r#"moved section ["T", "Moved"] after ["Second"]"#.to_string()],
        );
        let deleted = ElementOp::SectionDelete(SectionDeleteOp {
            path: vec!["Second".to_string(), "Moved".to_string()],
        });
        let prepared = deleted.prep(&vault, &prepared.text).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec![r#"deleted section ["Second", "Moved"]"#.to_string()],
        );
    }

    #[test]
    fn table_insert_phrases_and_noops_match_the_porcelain() {
        let vault = vault("table_phrases");
        let row = ElementOp::TableInsertRow(TableInsertRowOp {
            row: vec!["3".to_string(), "4".to_string()],
            path: vec!["T".to_string(), "Data".to_string()],
        });
        let prepared = row.prep(&vault, TABLE_DOC).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec![r#"inserted row into table in section ["T", "Data"]"#.to_string()],
        );
        let duplicate = ElementOp::TableInsertRow(TableInsertRowOp {
            row: vec!["1".to_string(), "2".to_string()],
            path: vec!["T".to_string(), "Data".to_string()],
        });
        let prepared = duplicate.prep(&vault, TABLE_DOC).unwrap();
        assert!(
            !prepared.changed,
            "duplicate last row is a byte-stable no-op"
        );
        assert_eq!(
            prepared.details,
            vec!["row already present (unchanged)".to_string()],
        );
        let column = ElementOp::TableInsertColumn(TableInsertColumnOp {
            header: "C".to_string(),
            values: vec!["9".to_string()],
            path: vec!["T".to_string(), "Data".to_string()],
        });
        let prepared = column.prep(&vault, TABLE_DOC).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec![r#"inserted column "C" into table in section ["T", "Data"]"#.to_string()],
        );
        let existing = ElementOp::TableInsertColumn(TableInsertColumnOp {
            header: "A".to_string(),
            values: Vec::new(),
            path: vec!["T".to_string(), "Data".to_string()],
        });
        let prepared = existing.prep(&vault, TABLE_DOC).unwrap();
        assert!(!prepared.changed, "existing column header is a no-op");
        assert_eq!(
            prepared.details,
            vec![r#"column "A" already present (unchanged)"#.to_string()],
        );
        // A row with the wrong cell count is a loud rejection.
        let bad = ElementOp::TableInsertRow(TableInsertRowOp {
            row: vec!["only-one".to_string()],
            path: vec!["T".to_string(), "Data".to_string()],
        });
        let ElementOpError::Failed { reason, .. } = bad.prep(&vault, TABLE_DOC).unwrap_err();
        assert!(
            reason.contains("cells") && reason.contains("columns"),
            "cell-count guard named: {reason}"
        );
    }

    #[test]
    fn item_and_callout_add_phrases_match_the_porcelain() {
        let vault = vault("item_callout_phrases");
        let item = ElementOp::ItemAdd(ItemAddOp {
            item: "first todo".to_string(),
            bullet: None,
            path: vec!["T".to_string()],
        });
        let prepared = item.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec![r#"added list item "first todo" to section ["T"]"#.to_string()],
            "the default bullet (`-`) applies at the single site"
        );
        assert!(prepared.text.contains("- first todo"), "{}", prepared.text);
        let numbered = ElementOp::ItemAdd(ItemAddOp {
            item: "second todo".to_string(),
            bullet: Some("1.".to_string()),
            path: vec!["T".to_string()],
        })
        .prep(&vault, &prepared.text)
        .unwrap();
        assert!(
            numbered.text.contains("1. second todo"),
            "{}",
            numbered.text
        );
        let callout = ElementOp::CalloutAdd(CalloutAddOp {
            kind: "note".to_string(),
            text: "check the gates".to_string(),
            path: vec!["T".to_string()],
        });
        let prepared = callout.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec![r#"added NOTE callout to section ["T"]"#.to_string()],
            "the kind is uppercased like `nask doc callout add`"
        );
        assert!(prepared.text.contains("> [!NOTE]"), "{}", prepared.text);
        // An unknown kind is a loud single-site rejection.
        let bogus = ElementOp::CalloutAdd(CalloutAddOp {
            kind: "HINT".to_string(),
            text: "t".to_string(),
            path: vec!["T".to_string()],
        });
        let ElementOpError::Failed { reason, .. } = bogus.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(
            reason.contains("unknown callout kind"),
            "kind guard named: {reason}"
        );
    }

    #[test]
    fn codeblock_ops_carry_the_porcelain_phrases_and_the_md040_guard() {
        let vault = vault("codeblock_phrases");
        // MD040: the add surface requires the language at the single
        // site (the CLI's runtime guard message, preserved).
        let langless = ElementOp::CodeblockAdd(CodeblockAddOp {
            index: None,
            lang: None,
            content: "fn main() {}\n".to_string(),
            path: Vec::new(),
        });
        let ElementOpError::Failed { reason, suggestion } =
            langless.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(
            reason.contains("MD040") && reason.contains("makefile"),
            "the MD040 guard names the rule and the curated list: {reason}"
        );
        assert_ne!(suggestion, "");
        let add = ElementOp::CodeblockAdd(CodeblockAddOp {
            index: None,
            lang: Some("rust".to_string()),
            content: "fn main() {}\n".to_string(),
            path: Vec::new(),
        });
        let prepared = add.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["added code block 1 (lang: rust)".to_string()],
            "the exact `nask doc codeblock add` stdout line"
        );
        assert!(prepared.text.contains("```rust"), "{}", prepared.text);
        let edit = ElementOp::CodeblockEdit(CodeblockEditOp {
            index: 1,
            lang: None,
            content: Some("fn fixed() {}\n".to_string()),
        });
        let prepared = edit.prep(&vault, &prepared.text).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["updated code block 1 (lang: rust, suggested)".to_string()],
            "the content-derived language guess carries the `, suggested` marker"
        );
        // A same-value edit is a byte-stable no-op with the unchanged
        // porcelain line.
        let noop = ElementOp::CodeblockEdit(CodeblockEditOp {
            index: 1,
            lang: None,
            content: Some("fn fixed() {}\n".to_string()),
        });
        let prepared = noop.prep(&vault, &prepared.text).unwrap();
        assert!(!prepared.changed);
        assert_eq!(prepared.details, vec!["code block 1 unchanged".to_string()],);
        let remove = ElementOp::CodeblockRemove(CodeblockRemoveOp { index: 1 });
        let prepared = remove.prep(&vault, &prepared.text).unwrap();
        assert!(prepared.changed);
        assert_eq!(prepared.details, vec!["removed code block 1".to_string()],);
        // Out-of-range indices are loud constructor failures.
        let oob = ElementOp::CodeblockRemove(CodeblockRemoveOp { index: 9 });
        let ElementOpError::Failed { reason, .. } = oob.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(
            reason.contains("out of range") || reason.contains('9'),
            "index guard named: {reason}"
        );
    }

    #[test]
    fn codeblock_add_with_path_targets_the_section_and_rejects_conflict() {
        // A codeblock_add carrying a section path lands at
        // the end of that section (not the document end).
        let vault = vault("codeblock_path");
        let doc = "---\ntype: doc\ntitle: T\n---\n\n# T\n\nIntro.\n\n## Alpha\n\nalpha\n\n## Beta\n\nbeta\n";
        let op = ElementOp::CodeblockAdd(CodeblockAddOp {
            index: None,
            lang: Some("rust".to_string()),
            content: "fn main() {}\n".to_string(),
            path: vec!["Alpha".to_string()],
        });
        let prepared = op.prep(&vault, doc).unwrap();
        assert!(prepared.changed);
        assert!(
            prepared
                .text
                .contains("## Alpha\n\nalpha\n\n```rust\nfn main() {}\n```\n\n## Beta"),
            "the block lands at the end of Alpha:\n{}",
            prepared.text
        );
        assert!(
            prepared.details[0].contains("into section [\"Alpha\"]"),
            "the porcelain line names the section: {:?}",
            prepared.details
        );
        // index + path together select different insertion points: loud.
        let both = ElementOp::CodeblockAdd(CodeblockAddOp {
            index: Some(1),
            lang: Some("rust".to_string()),
            content: "x\n".to_string(),
            path: vec!["Alpha".to_string()],
        });
        let ElementOpError::Failed { reason, .. } = both.prep(&vault, doc).unwrap_err();
        assert!(
            reason.contains("cannot combine"),
            "the conflict is named: {reason}"
        );
    }

    #[test]
    fn details_ops_carry_the_porcelain_phrases() {
        let vault = vault("details_phrases");
        let add = ElementOp::DetailsAdd(DetailsAddOp {
            index: None,
            summary: "Gate output".to_string(),
            content: "All green.".to_string(),
        });
        let prepared = add.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["added details block 1 (\"Gate output\")".to_string()],
            "the exact `nask doc details add` stdout line"
        );
        assert!(prepared.text.contains("<details>"), "{}", prepared.text);
        let edit = ElementOp::DetailsEdit(DetailsEditOp {
            index: 1,
            summary: Some("Second gate".to_string()),
            content: None,
        });
        let prepared = edit.prep(&vault, &prepared.text).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["updated details block 1 (\"Second gate\")".to_string()],
        );
        let noop = ElementOp::DetailsEdit(DetailsEditOp {
            index: 1,
            summary: Some("Second gate".to_string()),
            content: None,
        });
        let prepared = noop.prep(&vault, &prepared.text).unwrap();
        assert!(!prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["details block 1 unchanged".to_string()],
        );
        let remove = ElementOp::DetailsRemove(DetailsRemoveOp { index: 1 });
        let prepared = remove.prep(&vault, &prepared.text).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["removed details block 1".to_string()],
        );
        // An empty summary on add is a loud rejection.
        let empty = ElementOp::DetailsAdd(DetailsAddOp {
            index: None,
            summary: String::new(),
            content: "c".to_string(),
        });
        let ElementOpError::Failed { reason, .. } = empty.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(reason.contains("summary"), "summary guard named: {reason}");
    }

    // -----------------------------------------------------------------
    // The relationships family constructors (single-site rules)
    // -----------------------------------------------------------------

    /// Pin the comment author through the vault config stage of the
    /// identity chain (deterministic; no process env leakage).
    fn set_vault_author(vault: &Vault, author: &str) {
        use std::fmt::Write as _;
        let nask_yaml = vault.root.join(".nask").join("nask.yaml");
        let mut text = std::fs::read_to_string(&nask_yaml).expect("read nask.yaml");
        let _ = writeln!(text, "author: \"{author}\"");
        std::fs::write(&nask_yaml, text).expect("write nask.yaml");
    }

    fn seeded_doc_vault(name: &str) -> (Vault, String) {
        let dir = crate::test_support::scratch_path(format!(
            "nask-element-ops-rel-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let vault = Vault::init(&dir, "TEST").expect("vault init");
        let created =
            crate::doc::create_doc_with_fields(&vault, "doc", "Rel target", None, None, &[])
                .expect("seed doc");
        let id = created
            .doc
            .frontmatter
            .as_ref()
            .and_then(|fm| {
                fm.get(serde_yaml::Value::String("id".to_string()))
                    .and_then(serde_yaml::Value::as_str)
            })
            .unwrap_or_default()
            .to_string();
        (vault, id)
    }

    #[test]
    fn related_add_trio_exactly_one_of_enforced_at_the_constructor() {
        let vault = vault("trio");
        // Zero targets.
        let none = ElementOp::RelatedAdd(RelatedAddOp {
            issue: None,
            doc: None,
            uri: None,
            label: None,
        });
        let ElementOpError::Failed { reason, .. } = none.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(
            reason.contains("exactly one"),
            "the shared trio resolver names the rule: {reason}"
        );
        // Two targets.
        let both = ElementOp::RelatedAdd(RelatedAddOp {
            issue: Some("TEST-iss001".to_string()),
            doc: Some("docs/t.md".to_string()),
            uri: None,
            label: None,
        });
        let ElementOpError::Failed { reason, .. } = both.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(reason.contains("exactly one"), "{reason}");
        // The remove side shares the same single site.
        let remove_both = ElementOp::RelatedRemove(RelatedRemoveOp {
            issue: Some("TEST-iss001".to_string()),
            doc: Some("docs/t.md".to_string()),
            uri: None,
        });
        let ElementOpError::Failed { reason, .. } = remove_both.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(reason.contains("exactly one"), "{reason}");
    }

    #[test]
    fn related_add_uri_entry_carries_the_porcelain_phrase() {
        let vault = vault("rel_uri");
        let op = ElementOp::RelatedAdd(RelatedAddOp {
            issue: None,
            doc: None,
            uri: Some("https://example.com/spec".to_string()),
            label: Some("spec".to_string()),
        });
        let prepared = op.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["added uri entry: - [spec](https://example.com/spec)"]
        );
        assert!(prepared.text.contains("- [spec](https://example.com/spec)"));
        assert!(prepared.text.contains("## Related"), "section created");
        assert!(
            prepared.history_action.is_none(),
            "doc side records no issue history"
        );
    }

    #[test]
    fn related_add_doc_target_defaults_label_to_the_target_title() {
        let (vault, _id) = seeded_doc_vault("rel_doc_label");
        let op = ElementOp::RelatedAdd(RelatedAddOp {
            issue: None,
            doc: Some("docs/knowledge/rel-target.md".to_string()),
            uri: None,
            label: None,
        });
        let prepared = op.prep(&vault, DOC_TEXT).unwrap();
        assert!(
            prepared.details[0].contains("[Rel target](./rel-target.md)"),
            "label defaults to the target doc's title, and the entry is \
             emitted source-relative: {:?}",
            prepared.details
        );
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn related_remove_reports_the_porcelain_count_phrases() {
        let vault = vault("rel_remove");
        let add = ElementOp::RelatedAdd(RelatedAddOp {
            issue: None,
            doc: None,
            uri: Some("https://example.com/a".to_string()),
            label: Some("a".to_string()),
        });
        let seeded = add.prep(&vault, DOC_TEXT).unwrap().text;
        let second = ElementOp::RelatedAdd(RelatedAddOp {
            issue: None,
            doc: None,
            uri: Some("https://example.com/b".to_string()),
            label: Some("b".to_string()),
        });
        let seeded = second.prep(&vault, &seeded).unwrap().text;
        let remove = ElementOp::RelatedRemove(RelatedRemoveOp {
            issue: None,
            doc: None,
            uri: Some("https://example.com/a".to_string()),
        });
        let prepared = remove.prep(&vault, &seeded).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["removed 1 uri entry from ## Related"]
        );
        // A no-match remove is the loud no-op phrase.
        let prepared = remove.prep(&vault, &prepared.text).unwrap();
        assert!(!prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["no matching uri entry in ## Related"]
        );
    }

    #[test]
    fn comment_add_doc_appends_threaded_section_with_ids() {
        let vault = vault("comment_add");
        set_vault_author(&vault, "rel-commenter");
        let op = ElementOp::CommentAdd(CommentAddOp {
            body: "First question".to_string(),
            reply_to: None,
        });
        let prepared = op.prep(&vault, DOC_TEXT).unwrap();
        assert!(prepared.changed);
        assert_eq!(
            prepared.details,
            vec!["comment c1 added by rel-commenter"],
            "the seam prefixes the entity id; the constructor emits the rest"
        );
        assert!(prepared.text.contains("## Comments"));
        assert!(prepared.text.contains("### comment-c1"));
        let reply = ElementOp::CommentAdd(CommentAddOp {
            body: "Good answer".to_string(),
            reply_to: Some("c1".to_string()),
        });
        let prepared = reply.prep(&vault, &prepared.text).unwrap();
        assert_eq!(
            prepared.details[0],
            "comment c1-r1 (reply to c1) added by rel-commenter"
        );
    }

    #[test]
    fn comment_add_empty_body_is_rejected_with_suggestion() {
        let vault = vault("comment_empty");
        set_vault_author(&vault, "rel-commenter");
        let op = ElementOp::CommentAdd(CommentAddOp {
            body: "   ".to_string(),
            reply_to: None,
        });
        let ElementOpError::Failed { reason, suggestion } = op.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(reason.contains("empty"), "{reason}");
        assert!(suggestion.contains("non-empty"), "{suggestion}");
    }

    #[test]
    fn supersedes_ops_reject_the_text_pipeline_and_demand_solitude() {
        let vault = vault("supersedes_alone");
        let add = ElementOp::SupersedesAdd(SupersedesAddOp {
            target: "TEST-doc001".to_string(),
        });
        let ElementOpError::Failed { reason, suggestion } = add.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(reason.contains("links seam"), "{reason}");
        assert!(suggestion.contains("alone"), "{suggestion}");
        let remove = ElementOp::SupersedesRemove(SupersedesRemoveOp {
            target: "TEST-doc001".to_string(),
        });
        let ElementOpError::Failed { reason, .. } = remove.prep(&vault, DOC_TEXT).unwrap_err();
        assert!(reason.contains("links seam"), "{reason}");
    }
}
