// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Single-source op-parameter structs: one definition per
//! operation, shared by both frontends.
//!
//! Every struct here derives `Serialize + Deserialize + JsonSchema +
//! clap::Args`:
//!
//! - the CLI flattens the struct into its clap subcommand variant
//!   (`#[command(flatten)]`),
//! - the MCP server feeds it straight into rmcp's `Parameters<T>`.
//!
//! Wire contract: field names, serde attributes, and doc comments are
//! LOAD-BEARING — they are byte-for-byte what schemars emits into the
//! golden-snapshot-gated MCP input schemas. Presentation-only flags
//! (`--json`, color, help formatting) stay CLI-side by design and never
//! appear here. Cross-field rules are validated ONCE in constructors /
//! resolvers on these structs, so the two frontends never carry paired
//! duplicate validators.

use crate::element_ops::{LineInsertOp, LineRemoveOp, LineReplaceOp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where a `[label](uri)` markdown link written by `doc link add`
/// lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkPlacement {
    /// Into the auto-managed `## Related` section (`--related`).
    Related,
    /// Into the heading-path-named section (the default).
    Section,
}

/// Cross-field op-parameter validation failures.
///
/// One error per rejected combination, shared by the CLI (rendered via
/// anyhow) and the MCP boundary (stringified into the protocol error
/// channel).
#[derive(Debug, thiserror::Error)]
pub enum ParamError {
    /// `--related` writes into `## Related`; a heading path cannot also
    /// name a target section.
    #[error("--related adds to the ## Related section: no heading path allowed")]
    RelatedWithPath,
    /// Unknown `doc section add --position` spelling (MCP-side guard;
    /// clap rejects the same set at parse time).
    #[error("unknown position {0:?}; expected \"after\" or \"end\"")]
    InvalidPosition(String),
    /// The `## Related` add/remove target must be exactly one of
    /// issue / doc / uri.
    #[error("exactly one of --issue, --doc, --uri is required")]
    RelatedTargetRequired,
}

/// CLI parameters of `nask doc link add` (the MCP face is the `link_add` element op of the unified
/// `edit` tool).
///
/// clap attrs (`long` markers) shape only the CLI surface; they never
/// affect the serialized schema.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocLinkAddParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// Link label (single line, no brackets).
    #[arg(long)]
    pub label: String,
    /// Link destination: an `http(s)://` URL or a path that resolves to
    /// an existing doc or issue — a vault-root-relative path like
    /// `docs/foo.md`, or the canonical source-relative form (`./foo.md`,
    /// `../family/foo.md`). The written link uses the canonical
    /// source-relative form; self-links are rejected.
    #[arg(long)]
    pub uri: String,
    /// Add to the ## Related section instead (created at the end of the doc when missing); mutually exclusive with path.
    //
    // `Option<bool>` keeps the MCP wire shape (`boolean | null`,
    // defaulted); the explicit `SetTrue` action keeps the CLI's bare
    // `--related` flag form — without it, clap would parse
    // `Option<bool>` as a value-taking option and swallow the trailing
    // positional. Doc comments on wire-bearing fields are load-bearing
    // (they become the schema description), so this note is a plain
    // comment.
    #[serde(default)]
    #[arg(long, action = clap::ArgAction::SetTrue)]
    pub related: Option<bool>,
    /// Heading path segments of the target section (required unless
    /// `--related` is set).
    #[serde(default)]
    #[arg(required_unless_present = "related")]
    pub path: Vec<String>,
}

/// Resolve where a `doc link add` markdown link lands, enforcing the
/// `related ∧ ¬path.empty` mutual-exclusion rule (THE single
/// validation site — the CLI params resolver and the folded
/// `link_add` element op both call this).
///
/// # Errors
///
/// [`ParamError::RelatedWithPath`] when `related` is combined with a
/// non-empty heading path.
pub const fn resolve_link_placement(
    related: bool,
    path: &[String],
) -> Result<LinkPlacement, ParamError> {
    if related {
        if path.is_empty() {
            Ok(LinkPlacement::Related)
        } else {
            Err(ParamError::RelatedWithPath)
        }
    } else {
        Ok(LinkPlacement::Section)
    }
}

impl DocLinkAddParams {
    /// Resolve where the new link lands, enforcing the
    /// `related ∧ ¬path.empty` mutual-exclusion rule once for both
    /// frontends (delegates to [`resolve_link_placement`] — the shared
    /// single site).
    ///
    /// # Errors
    ///
    /// [`ParamError::RelatedWithPath`] when `--related` is combined
    /// with a non-empty heading path.
    pub fn placement(&self) -> Result<LinkPlacement, ParamError> {
        resolve_link_placement(self.related.unwrap_or(false), &self.path)
    }
}

/// CLI parameters of `nask doc link edit` (the MCP face is the `link_edit` element op of the unified
/// `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocLinkEditParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// 1-based link index within the section.
    #[arg(long)]
    pub index: usize,
    /// New label.
    #[serde(default)]
    #[arg(long)]
    pub label: Option<String>,
    /// New uri (validated like `nask doc link add`; written in the
    /// canonical source-relative form).
    #[serde(default)]
    #[arg(long)]
    pub uri: Option<String>,
    /// Heading path segments of the target section.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

/// CLI parameters of `nask doc link remove` (the MCP face is the `link_remove` element op of the
/// unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocLinkRemoveParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// 1-based link index within the section.
    #[arg(long)]
    pub index: usize,
    /// Heading path segments of the target section.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

/// Parameters for `doc_link_list` (mirrors `nask doc link list`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocLinkListParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Heading path segments of the target section.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

// Unit tests live in the sibling file `src/params/tests.rs` (the
// test-placement policy: source bodies carry no test code beyond a
// ≤100-LOC micro-block; sibling modules get the same privacy via
// `use super::*`).
#[cfg(test)]
mod tests;

// ---------------------------------------------------------------------------
// Shared single-id references
// ---------------------------------------------------------------------------

/// Reference to one doc: the id-only parameter block shared by the
/// doc-facing read/list operations.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocRefParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
}

/// Reference to one issue: the id-only parameter block shared by the
/// issue-facing read/list operations.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct IssueRefParams {
    /// Issue id.
    //
    // `target` alias — read/edit/elements name the
    // subject `target`; `id` stays canonical on the wire.
    #[serde(alias = "target")]
    pub id: String,
}

/// Filter/sort/limit parameters of the CLI `nask issue list` and
/// `nask issue ready` commands — ONE definition consumed via
/// `#[command(flatten)]`. The MCP `list` tool's issue and ready arms
/// share the same core filter/sort seam with its own wire args; the wire
/// window differs by design (`limit` defaults to 20 and `offset` is
/// wire-only, while `--limit` here defaults to all).
/// Shared semantics: `status` filters after an exact `IssueStatus`
/// parse, `sort` defaults to `severity` (highest impact first,
/// tie-breaking on priority), and the ready listing additionally retains
/// the issues with no open blockers — the ordering runs through
/// [`crate::issue::sort_issues`], the frontmatter filtering through
/// [`crate::issue::filter_issues`], and the readiness filtering through
/// [`crate::readiness`].
///
/// The CLI-side `--label` / `--reverse` flags and the `--json` output
/// flag stay CLI-local: they are presentation/filter extras outside the
/// shared block (the doc-comment text below is LOAD-BEARING — it is the
/// rendered `--help` text).
///
/// The `issue_type` filter is part of the shared block — the CLI
/// `--type` and the wire `issue_type` mirror the doc-side
/// `--type`/`doc_type` pair. Unknown types are LOUD errors naming the
/// valid types; the filter runs through
/// [`crate::issue::filter_issues`]).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct IssueListParams {
    /// Only list issues with this status (open, `in_progress`, review,
    /// `needs_changes`, fix, `re_review`, integrate, blocked, deferred,
    /// closed)
    #[arg(long)]
    #[serde(default)]
    pub status: Option<String>,
    /// Only list issues of this type (one of the vault's configured
    /// `types:`, e.g. task, bug). Unknown types error loudly listing
    /// the valid types
    #[arg(long = "type", value_name = "TYPE")]
    #[serde(default)]
    pub issue_type: Option<String>,
    /// Only list the live children of this issue id. An id that names
    /// no issue, or one with no children, yields an empty list rather
    /// than an error
    #[arg(long, value_name = "ID")]
    #[serde(default)]
    pub parent: Option<String>,
    /// Sort column: id, severity, priority, status, created, updated
    /// (default: severity, highest impact first)
    #[arg(long, default_value = "severity")]
    #[serde(default = "default_issue_list_sort")]
    pub sort: String,
    /// Maximum number of results returned (the vault may contain more;
    /// default: all; 0 is rejected loudly)
    #[arg(long)]
    #[serde(default)]
    pub limit: Option<usize>,
}

/// The shared `issue list` sort default (CLI `--sort` default value).
fn default_issue_list_sort() -> String {
    "severity".to_string()
}

// ---------------------------------------------------------------------------
// Wikilinks
// ---------------------------------------------------------------------------

/// CLI parameters of `nask doc wikilink add` (the MCP face is the `wikilink_add` element op of the
/// unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocWikilinkAddParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// Link target (must resolve to a doc or issue in the vault, exact
    /// path or stem match; self-links are rejected).
    #[arg(long)]
    pub target: String,
    /// Optional alias shown in place of the target.
    #[serde(default)]
    #[arg(long)]
    pub alias: Option<String>,
    /// Heading path segments of the target section.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

/// CLI parameters of `nask doc wikilink edit` (the MCP face is the `wikilink_edit` element op of the
/// unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocWikilinkEditParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// 1-based wikilink index within the section.
    #[arg(long)]
    pub index: usize,
    /// New target (validated like `nask doc wikilink add`).
    #[serde(default)]
    #[arg(long)]
    pub target: Option<String>,
    /// New alias; an empty value clears the alias.
    #[serde(default)]
    #[arg(long)]
    pub alias: Option<String>,
    /// Heading path segments of the target section.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

/// CLI parameters of `nask doc wikilink remove` (the MCP face is the `wikilink_remove` element op of
/// the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocWikilinkRemoveParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// 1-based wikilink index within the section.
    #[arg(long)]
    pub index: usize,
    /// Heading path segments of the target section.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

/// Parameters for `doc_wikilink_list` (mirrors `nask doc wikilink list`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocWikilinkListParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Heading path segments of the target section.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

// ---------------------------------------------------------------------------
// Comments
// ---------------------------------------------------------------------------

/// CLI parameters of `nask doc comment add` (the MCP face is
/// `comments` with `op: add`; replies nest via `reply_to`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocCommentAddParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// Comment body (free text; may span lines).
    #[arg(long)]
    pub body: String,
    /// Reply to an existing top-level comment id (e.g. `c1`); replies
    /// nest one level deep.
    #[serde(default)]
    #[arg(long)]
    pub reply_to: Option<String>,
}

/// CLI parameters of `nask issue comment add` (the MCP face is
/// `comments` with `op: add`; replies nest via `reply_to`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct IssueCommentAddParams {
    /// Issue id.
    pub id: String,
    /// Expect-version token for the issue's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// Comment body (free text; may span lines).
    #[arg(long)]
    pub body: String,
    /// Reply to an existing top-level comment id (e.g. `c1`); replies
    /// nest one level deep.
    #[serde(default)]
    #[arg(long)]
    pub reply_to: Option<String>,
}

/// CLI parameters of `nask doc comment list` (read-only; the MCP face is
/// `comments` with `op: list`). The listing is index-only — identity and
/// attribution per entry, the body reads back through `comment show`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocCommentListParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Maximum index entries returned, replies included (default: all;
    /// 0 is rejected loudly). The wire face's default is the shared
    /// page cap.
    #[arg(long)]
    #[serde(default)]
    pub limit: Option<usize>,
    /// Skip this many index entries (replies included) before applying
    /// `--limit` (default 0).
    #[arg(long, default_value_t = 0)]
    #[serde(default)]
    pub offset: usize,
}

/// CLI parameters of `nask issue comment list` (read-only; the MCP face
/// is `comments` with `op: list`). The listing is index-only — identity
/// and attribution per entry, the body reads back through `comment
/// show`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct IssueCommentListParams {
    /// Issue id.
    pub id: String,
    /// Maximum index entries returned, replies included (default: all;
    /// 0 is rejected loudly). The wire face's default is the shared
    /// page cap.
    #[arg(long)]
    #[serde(default)]
    pub limit: Option<usize>,
    /// Skip this many index entries (replies included) before applying
    /// `--limit` (default 0).
    #[arg(long, default_value_t = 0)]
    #[serde(default)]
    pub offset: usize,
}

/// CLI parameters of `nask doc comment show` (read-only; the MCP face is
/// `comments` with `op: show` and `comment_id`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocCommentShowParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Comment id (`c1`, `c2`, ...; a reply is `c1-r1`, `c1-r2`, ...).
    /// A top-level comment prints with its reply subtree; a reply prints
    /// on its own.
    pub comment_id: String,
}

/// CLI parameters of `nask issue comment show` (read-only; the MCP face
/// is `comments` with `op: show` and `comment_id`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct IssueCommentShowParams {
    /// Issue id.
    pub id: String,
    /// Comment id (`c1`, `c2`, ...; a reply is `c1-r1`, `c1-r2`, ...).
    /// A top-level comment prints with its reply subtree; a reply prints
    /// on its own.
    pub comment_id: String,
}

// ---------------------------------------------------------------------------
// Supersedes
// ---------------------------------------------------------------------------

/// CLI parameters of `nask doc supersedes add` (the MCP face is the `supersedes_add` element op of
/// the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocSupersedesAddParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any
    /// surface that serves it works; a stale token rejects the add
    /// loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// The superseded doc id / issue id (PREFIX-xxxx).
    pub target: String,
}

/// CLI parameters of `nask doc supersedes remove` (the MCP face is the `supersedes_remove` element op
/// of the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocSupersedesRemoveParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects the remove loudly; a
    /// no-op remove still validates the token).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// The superseded doc id / issue id (PREFIX-xxxx).
    pub target: String,
}

/// CLI parameters of `nask issue supersedes add` (the MCP face is the `supersedes_add` element op of
/// the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct IssueSupersedesAddParams {
    /// Issue id.
    pub id: String,
    /// Expect-version token for the issue's current bytes (mandatory —
    /// any surface that serves it works; a stale token rejects the add
    /// loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// The superseded doc id / issue id (PREFIX-xxxx).
    pub target: String,
}

/// CLI parameters of `nask issue supersedes remove` (the MCP face is the `supersedes_remove` element
/// op of the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct IssueSupersedesRemoveParams {
    /// Issue id.
    pub id: String,
    /// Expect-version token for the issue's current bytes (mandatory — any
    /// surface that serves it works; a stale token rejects the remove
    /// loudly; a no-op remove still validates the token).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// The superseded doc id / issue id (PREFIX-xxxx).
    pub target: String,
}

/// CLI parameters of `nask issue deps add` (the MCP face is the `deps_add` element op of
/// the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct IssueDepsAddParams {
    /// Issue id.
    pub id: String,
    /// Expect-version token for the issue's current bytes (mandatory —
    /// any surface that serves it works; a stale token rejects the add
    /// loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// The blocking issue id (PREFIX-xxxx; live or closed-archived —
    /// dependency edges are issue-to-issue).
    pub target: String,
}

/// CLI parameters of `nask issue deps remove` (the MCP face is the `deps_remove` element
/// op of the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct IssueDepsRemoveParams {
    /// Issue id.
    pub id: String,
    /// Expect-version token for the issue's current bytes (mandatory — any
    /// surface that serves it works; a stale token rejects the remove
    /// loudly; a no-op remove still validates the token).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// The blocking issue id (PREFIX-xxxx).
    pub target: String,
}

// ---------------------------------------------------------------------------
// Frontmatter
// ---------------------------------------------------------------------------

/// CLI parameters of `nask doc frontmatter get` (the MCP face is the `read` tool's `meta`
/// view — the frontmatter get/list/category fold).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocFrontmatterGetParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Frontmatter field name.
    pub field: String,
}

/// CLI parameters of `nask doc frontmatter set` (the MCP face is the `frontmatter_set` element op of
/// the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocFrontmatterSetParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// Frontmatter field name.
    pub field: String,
    /// The value, parsed as YAML — flow scalars, lists, and maps (`[a, b]`
    /// stores a list, `3` stores a number). Values that parse to null
    /// only because they are comments (`# hash`) are stored as strings.
    pub value: String,
    /// Store the value verbatim as a scalar string (no YAML parsing).
    #[serde(default)]
    #[arg(long)]
    pub string: bool,
}

/// CLI parameters of `nask doc frontmatter set-json` (the MCP face is the `frontmatter_set_json`
/// element op of the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocFrontmatterSetJsonParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// A JSON object merged into the frontmatter (converted to YAML via serde — no hand-rolled conversion; nested objects become nested mappings).
    pub json: String,
}

/// CLI parameters of `nask doc frontmatter remove` (the MCP face is the `frontmatter_remove` element
/// op of the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocFrontmatterRemoveParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// Frontmatter field name.
    pub field: String,
}

// ---------------------------------------------------------------------------
// Research-note categories
// ---------------------------------------------------------------------------

/// CLI parameters of `nask doc category set` (the MCP face is the `category_set` element op of the
/// unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocCategorySetParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// The category subdir under docs/research/ — one safe path segment
    /// (no whitespace, separators, `..`, or leading dot); any safe name
    /// is allowed (`projects` is the default when unset at create).
    pub category: String,
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

/// CLI parameters of `nask doc section read` (the MCP face is the `read` tool's `section`
/// view).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocSectionReadParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Heading path segments (each segment is a heading title; a
    /// section's range includes its children). Empty returns the whole
    /// document (root).
    #[serde(default)]
    pub path: Vec<String>,
}

/// CLI parameters of `nask doc section add` (the MCP face is the `section_add` element op of the
/// unified `edit` tool).
///
/// The insert position stays a plain `String` on the wire (the golden
/// schema pins `"type": "string"`); the accepted values are validated
/// once by [`DocSectionAddParams::resolved_position`] on the MCP side
/// and by the same set at clap parse time on the CLI side.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocSectionAddParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// Section content: must contain a heading; the level of its first heading is normalized to the derived level.
    #[arg(long)]
    pub content: String,
    /// Where to insert: `after` the section named by `path` (default;
    /// errors when the path resolves to nothing) or `end` of the
    /// document.
    #[serde(default)]
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(["after", "end"]))]
    pub position: Option<String>,
    /// Heading path segments of the section to insert after. Required
    /// with `after` (the default) and when `--position` is absent;
    /// `--position end` is the only path-free form; a missing path
    /// outside `end` is rejected with exit 2; errors when the path
    /// resolves to nothing.
    #[serde(default)]
    pub path: Vec<String>,
}

/// Resolve an optional `position` spelling into the core
/// [`crate::edit_ops::SectionPosition`], validating once for both
/// frontends (single site: the CLI params resolver and the
/// folded `section_add` element op both call this).
///
/// # Errors
///
/// [`ParamError::InvalidPosition`] for any spelling other than
/// `after` / `end`.
pub fn resolve_section_position(
    position: Option<&str>,
) -> Result<crate::edit_ops::SectionPosition, ParamError> {
    match position {
        None | Some("after") => Ok(crate::edit_ops::SectionPosition::After),
        Some("end") => Ok(crate::edit_ops::SectionPosition::End),
        Some(other) => Err(ParamError::InvalidPosition(other.to_string())),
    }
}

impl DocSectionAddParams {
    /// Normalize the optional position string into the core
    /// [`crate::edit_ops::SectionPosition`], validating once for both
    /// frontends (delegates to [`resolve_section_position`] — the
    /// shared single site).
    ///
    /// # Errors
    ///
    /// [`ParamError::InvalidPosition`] for any spelling other than
    /// `after` / `end`.
    pub fn resolved_position(&self) -> Result<crate::edit_ops::SectionPosition, ParamError> {
        resolve_section_position(self.position.as_deref())
    }
}

/// CLI parameters of `nask doc section move` (the MCP face is the `section_move` element op of the
/// unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocSectionMoveParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// Heading path segments of the section to move (with its children).
    #[serde(default)]
    #[arg(long = "from", value_name = "SEGMENT", required = true)]
    pub from: Vec<String>,
    /// Heading path segments of the section to move after.
    #[serde(default)]
    #[arg(long = "to", value_name = "SEGMENT", required = true)]
    pub to: Vec<String>,
}

/// CLI parameters of `nask doc section delete` (the MCP face is the `section_delete` element op of
/// the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocSectionDeleteParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// Heading path segments of the section to delete (with its children).
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

/// CLI parameters of `nask doc table rows` (the MCP face is the `read` tool's `table`
/// view).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocTableRowsParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Heading path segments of the section containing the table.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

/// CLI parameters of `nask doc table insert-row` (the MCP face is the `table_insert_row` element op
/// of the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocTableInsertRowParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// One cell per column (the table's column count); the row is appended after the last data row.
    #[arg(long = "row", value_name = "CELL", required = true)]
    pub row: Vec<String>,
    /// Heading path segments of the section containing the table.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

/// CLI parameters of `nask doc table insert-column` (the MCP face is the `table_insert_column`
/// element op of the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocTableInsertColumnParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// New column header (must not already exist in the table).
    #[arg(long)]
    pub header: String,
    /// Exactly one cell per existing data row.
    #[arg(long = "value", value_name = "CELL", required = true)]
    pub values: Vec<String>,
    /// Heading path segments of the section containing the table.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

// ---------------------------------------------------------------------------
// List items & callouts
// ---------------------------------------------------------------------------

/// CLI parameters of `nask doc item add` (the MCP face is the `item_add` element op of the unified
/// `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocItemAddParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// Item text (single line; must not be empty).
    #[arg(long)]
    pub item: String,
    /// List marker: -, *, +, or a numbered marker like 1. (default -).
    #[serde(default = "default_bullet")]
    #[arg(long, default_value = "-")]
    pub bullet: String,
    /// Heading path segments of the target section.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

/// Default list marker (`-`) shared by `nask doc item add`.
fn default_bullet() -> String {
    "-".to_string()
}

/// CLI parameters of `nask doc callout add` (the MCP face is the `callout_add` element op of the
/// unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocCalloutAddParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// Callout kind: NOTE, TIP, WARNING, DANGER (case-insensitive).
    #[arg(long)]
    pub kind: String,
    /// Callout text (may span lines; blank lines become a bare >).
    #[arg(long)]
    pub text: String,
    /// Heading path segments of the target section.
    #[serde(default)]
    #[arg(required = true)]
    pub path: Vec<String>,
}

// ---------------------------------------------------------------------------
// Details blocks
// ---------------------------------------------------------------------------

/// CLI parameters of `nask doc details add` (the MCP face is the `details_add` element op of the
/// unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocDetailsAddParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// Insert before block index (1-based); omitted appends at the end.
    #[serde(default)]
    #[arg(long)]
    pub index: Option<usize>,
    /// Summary text (single line; must not be empty).
    #[arg(long)]
    pub summary: String,
    /// Block content (free text; may be empty).
    #[arg(long)]
    pub content: String,
}

/// CLI parameters of `nask doc details edit` (the MCP face is the `details_edit` element op of the
/// unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocDetailsEditParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// 1-based block index.
    #[arg(long)]
    pub index: usize,
    /// New summary (an empty string removes the summary; when omitted, the current summary is kept).
    #[serde(default)]
    #[arg(long)]
    pub summary: Option<String>,
    /// New content (when omitted, the current content is kept).
    #[serde(default)]
    #[arg(long)]
    pub content: Option<String>,
}

/// CLI parameters of `nask doc details remove` (the MCP face is the `details_remove` element op of
/// the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocDetailsRemoveParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// 1-based block index.
    #[arg(long)]
    pub index: usize,
}

// ---------------------------------------------------------------------------
// Code blocks
// ---------------------------------------------------------------------------

// `DocCodeBlockAddArgs` stays dual-defined: the MCP
// tool requires `lang` at the schema level while the CLI surface must
// keep accepting `--lang` omission past clap (runtime guard names MD040
// and the curated list — cli_test `doc_codeblock_add_requires_language_
// on_the_surface`); unifying on either shape would drift the wire
// contract or break the CLI UX gate.

/// CLI parameters of `nask doc codeblock edit` (the MCP face is the `codeblock_edit` element op of
/// the unified `edit` tool). The 1-based block index stays a positional on the CLI
/// (the established CLI shape) and a named property on the
/// wire.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocCodeBlockEditParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// 1-based block index.
    pub index: usize,
    /// New language from the curated list (when omitted, guessed from the
    /// new content).
    #[serde(default)]
    #[arg(long)]
    pub lang: Option<String>,
    /// New block content (when omitted, the current content is kept).
    #[serde(default)]
    #[arg(long)]
    pub content: Option<String>,
}

/// CLI parameters of `nask doc codeblock remove` (the MCP face is the `codeblock_remove` element op
/// of the unified `edit` tool). The 1-based block index stays a positional on the CLI.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocCodeBlockRemoveParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// 1-based block index.
    pub index: usize,
}

// ---------------------------------------------------------------------------
// Unified line edits (doc-scoped)
// ---------------------------------------------------------------------------

/// CLI parameters of `nask doc line insert` (the MCP face is the
/// `line_insert` element op of the unified `edit` tool). The target
/// reference and version token stay CLI-level
/// args; the edit payload desugars through the SAME struct the wire op
/// carries.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocLineInsertParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// The line-edit payload (anchor, line, content, before) — the same
    /// struct the unified `edit` tool's `line_insert` op carries.
    #[command(flatten)]
    pub op: LineInsertOp,
}

/// CLI parameters of `nask doc line replace` (the MCP face is the
/// `line_replace` element op of the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocLineReplaceParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// The line-edit payload (anchor, line, content) — the same struct
    /// the unified `edit` tool's `line_replace` op carries.
    #[command(flatten)]
    pub op: LineReplaceOp,
}

/// CLI parameters of `nask doc line remove` (the MCP face is the
/// `line_remove` element op of the unified `edit` tool).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct DocLineRemoveParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects loudly).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// The line-edit payload (anchor, line) — the same struct the
    /// unified `edit` tool's `line_remove` op carries.
    #[command(flatten)]
    pub op: LineRemoveOp,
}

// ---------------------------------------------------------------------------
// Rename
// ---------------------------------------------------------------------------

/// Parameters for `doc_rename` (mirrors `nask doc rename`).
///
/// Exactly one of `new_stem` / `path` is required; the explicit `path`
/// carries the stem, so both together are refused as mutually exclusive.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
#[command(group(
    clap::ArgGroup::new("rename_destination")
        .required(true)
        .multiple(false)
))]
pub struct DocRenameParams {
    /// Doc id, file stem, or path under docs/ (the source).
    //
    // `target` alias — the 14-tool surface's majority spelling
    // for the subject parameter; `id` stays canonical on the wire.
    #[serde(alias = "target")]
    pub id: String,
    /// The new file stem (sans .md), mutually exclusive with path. A docs-tree document keeps its place: it lands in its type's directory, preserving the sub-path it already occupies beneath that directory, and a document outside its type's directory moves into it. An ADR's name is ADR-NNNN-<stem>: the stem supplies the slug and the number is the document's own, or the next free one when it claims none. A registered file keeps its current parent directory and its register key is rewritten to the new stem. Must be a safe slug (lowercase alnum + hyphens, no leading dot, no path separators, no ADR number prefix).
    #[serde(default)]
    #[arg(long, group = "rename_destination")]
    #[expect(
        rustdoc::invalid_html_tags,
        reason = "model-facing schema text is plain prose; angle-bracket examples are literal text"
    )]
    pub new_stem: Option<String>,
    /// Vault-root-relative .md path naming the destination file exactly, mutually exclusive with new_stem. A docs-tree destination is used verbatim (no type directory is imposed); a registered destination becomes the new register key. A rename may not cross the content-root boundary between the register and the docs tree.
    #[serde(default)]
    #[arg(long = "path", group = "rename_destination")]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub path: Option<String>,
    /// Expect-version token for the doc's current bytes (the rename class is MANDATORY — the seam validates a supplied token against the current doc before any rename or inbound-link rewrite, and a stale inbound-link file blocks the rename). The field is OPTIONAL on both transports so an omitted token reaches the typed precondition_required outcome, never a deserialize or clap transport error (absence rides the empty-token convention).
    #[serde(default)]
    #[arg(long = "expect-version")]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub expect_version: Option<String>,
}

// ---------------------------------------------------------------------------
// `## Related` add / remove (doc & issue)
// ---------------------------------------------------------------------------

/// CLI parameters of `nask doc related add` (the MCP face is the `related_add` element op of the
/// unified `edit` tool).
/// Exactly one of `issue` / `doc` / `uri` is required (enforced by the
/// clap arg group on the CLI and by
/// [`DocRelatedAddParams::resolved_target`] on the MCP side — one rule,
/// one implementation).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
#[command(group(clap::ArgGroup::new("target").required(true).multiple(false)))]
pub struct DocRelatedAddParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// Issue id (PREFIX-xxxx): written as [[PREFIX-xxxx]] — live or closed-archived issues resolve; deleted issues are rejected.
    #[serde(default)]
    #[arg(long, group = "target")]
    pub issue: Option<String>,
    /// Vault-root-relative docs/... path (the source-relative form is accepted too): written as [label](path) in the canonical source-relative form (must resolve; no self-links).
    #[serde(default)]
    #[arg(long, group = "target")]
    #[expect(
        rustdoc::broken_intra_doc_links,
        reason = "model-facing schema text is plain prose; bracket examples are literal text"
    )]
    pub doc: Option<String>,
    /// External http(s):// url: written as [label](url).
    #[serde(default)]
    #[arg(long, group = "target")]
    #[expect(
        rustdoc::broken_intra_doc_links,
        reason = "model-facing schema text is plain prose; bracket examples are literal text"
    )]
    pub uri: Option<String>,
    /// Entry label (the wikilink alias for issue); defaults to the target doc's title (doc) or the uri (uri).
    #[serde(default)]
    #[arg(long)]
    pub label: Option<String>,
}

impl DocRelatedAddParams {
    /// Resolve the exactly-one-of target into the core
    /// [`crate::links::RelatedKind`] once for both frontends.
    ///
    /// # Errors
    ///
    /// [`ParamError::RelatedTargetRequired`] when the target selection
    /// is not exactly one of issue / doc / uri.
    pub fn resolved_target(&self) -> Result<(crate::links::RelatedKind, String), ParamError> {
        resolve_related_target(self.issue.as_ref(), self.doc.as_ref(), self.uri.as_ref())
    }
}

/// CLI parameters of `nask doc related remove` (the MCP face is the `related_remove` element op of
/// the unified `edit` tool). Exactly one of `issue` / `doc` / `uri` is required.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
#[command(group(clap::ArgGroup::new("target").required(true).multiple(false)))]
pub struct DocRelatedRemoveParams {
    /// Doc id, file stem, or path under docs/.
    pub id: String,
    /// Expect-version token for the doc's current bytes (mandatory — any surface
    /// that serves it works; a stale token rejects the remove loudly; a
    /// no-op remove still validates the token).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// Issue id (matches [[PREFIX-xxxx]] wikilink entries).
    #[serde(default)]
    #[arg(long, group = "target")]
    pub issue: Option<String>,
    /// Vault-root-relative docs/... path (matches link entries written in either the vault-root or the source-relative form).
    #[serde(default)]
    #[arg(long, group = "target")]
    pub doc: Option<String>,
    /// External http(s):// url (matches link entries).
    #[serde(default)]
    #[arg(long, group = "target")]
    pub uri: Option<String>,
}

impl DocRelatedRemoveParams {
    /// See [`DocRelatedAddParams::resolved_target`].
    ///
    /// # Errors
    ///
    /// [`ParamError::RelatedTargetRequired`] when the target selection
    /// is not exactly one of issue / doc / uri.
    pub fn resolved_target(&self) -> Result<(crate::links::RelatedKind, String), ParamError> {
        resolve_related_target(self.issue.as_ref(), self.doc.as_ref(), self.uri.as_ref())
    }
}

/// CLI parameters of `nask issue related add` (the MCP face is the `related_add` element op of the
/// unified `edit` tool).
/// Exactly one of `issue` / `doc` / `uri` is required.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
#[command(group(clap::ArgGroup::new("target").required(true).multiple(false)))]
pub struct IssueRelatedAddParams {
    /// Issue id.
    pub id: String,
    /// Expect-version token for the issue's current bytes. Optional for this
    /// operation: without a token the write proceeds safely on its own; if
    /// you supply one it is still enforced, so a stale token is rejected
    /// loudly.
    #[serde(default)]
    #[arg(long = "expect-version")]
    pub expect_version: Option<String>,
    /// Issue id (PREFIX-xxxx): written as `[[PREFIX-xxxx]]`.
    #[serde(default)]
    #[arg(long, group = "target")]
    pub issue: Option<String>,
    /// Vault-root-relative `docs/...` path (the source-relative form is
    /// accepted too): written as `[label](path)` in the canonical
    /// source-relative form.
    #[serde(default)]
    #[arg(long, group = "target")]
    pub doc: Option<String>,
    /// External http(s):// url: written as [label](url).
    #[serde(default)]
    #[arg(long, group = "target")]
    #[expect(
        rustdoc::broken_intra_doc_links,
        reason = "model-facing schema text is plain prose; bracket examples are literal text"
    )]
    pub uri: Option<String>,
    /// Entry label (the wikilink alias for `issue`).
    #[serde(default)]
    #[arg(long)]
    pub label: Option<String>,
}

impl IssueRelatedAddParams {
    /// See [`DocRelatedAddParams::resolved_target`].
    ///
    /// # Errors
    ///
    /// [`ParamError::RelatedTargetRequired`] when the target selection
    /// is not exactly one of issue / doc / uri.
    pub fn resolved_target(&self) -> Result<(crate::links::RelatedKind, String), ParamError> {
        resolve_related_target(self.issue.as_ref(), self.doc.as_ref(), self.uri.as_ref())
    }
}

/// CLI parameters of `nask issue related remove` (the MCP face is the `related_remove` element op of
/// the unified `edit` tool). Exactly one of `issue` / `doc` / `uri` is required.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
#[command(group(clap::ArgGroup::new("target").required(true).multiple(false)))]
pub struct IssueRelatedRemoveParams {
    /// Issue id.
    pub id: String,
    /// Expect-version token for the issue's current bytes (mandatory — any
    /// surface that serves it works; a stale token rejects the remove
    /// loudly; a no-op remove still validates the token).
    #[arg(long = "expect-version")]
    pub expect_version: String,
    /// Issue id (matches [[PREFIX-xxxx]] wikilink entries).
    #[serde(default)]
    #[arg(long, group = "target")]
    pub issue: Option<String>,
    /// Vault-root-relative docs/... path (matches link entries written in either the vault-root or the source-relative form).
    #[serde(default)]
    #[arg(long, group = "target")]
    pub doc: Option<String>,
    /// External http(s):// url (matches link entries).
    #[serde(default)]
    #[arg(long, group = "target")]
    pub uri: Option<String>,
}

impl IssueRelatedRemoveParams {
    /// See [`DocRelatedAddParams::resolved_target`].
    ///
    /// # Errors
    ///
    /// [`ParamError::RelatedTargetRequired`] when the target selection
    /// is not exactly one of issue / doc / uri.
    pub fn resolved_target(&self) -> Result<(crate::links::RelatedKind, String), ParamError> {
        resolve_related_target(self.issue.as_ref(), self.doc.as_ref(), self.uri.as_ref())
    }
}

/// Shared exactly-one-of resolution for the related add/remove ops
/// (THE trio single site: the CLI params resolvers and the folded
/// `related_add` / `related_remove` element-op constructors all call
/// this).
///
/// # Errors
///
/// [`ParamError::RelatedTargetRequired`] when the target selection is
/// not exactly one of issue / doc / uri.
pub fn resolve_related_target(
    issue: Option<&String>,
    doc: Option<&String>,
    uri: Option<&String>,
) -> Result<(crate::links::RelatedKind, String), ParamError> {
    use crate::links::RelatedKind;
    match (issue, doc, uri) {
        (Some(issue), None, None) => Ok((RelatedKind::Issue, issue.clone())),
        (None, Some(doc), None) => Ok((RelatedKind::Doc, doc.clone())),
        (None, None, Some(uri)) => Ok((RelatedKind::Uri, uri.clone())),
        _ => Err(ParamError::RelatedTargetRequired),
    }
}
