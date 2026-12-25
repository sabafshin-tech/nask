// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Wikilink graph: `[[doc]]` links across docs and issues.
//!
//! Contract: backlinks, orphans, dangling-link detection. The graph spans the
//! whole vault — docs and issues are one graph. Both wikilinks and standard
//! markdown links (`[label](uri)`) are extracted and resolved.
//!
//! # Link syntax (wikilinks)
//!
//! - `[[target]]` — plain link.
//! - `[[target|alias]]` — aliased link (the alias is display text; resolution
//!   uses `target` only).
//! - `\[[target]]` — a link preceded by an odd number of backslashes is
//!   escaped and ignored (matching common wikilink tooling).
//!
//! Extraction itself lives in [`crate::parse`] — the single canonical
//! implementation — and is re-exported here for callers that build on the
//! graph. This module owns resolution only.
//!
//! # Resolution rules
//!
//! A link resolves when its target, after trimming suffixes, matches another
//! node. Trimming, in order: a `#section` or `^anchor` fragment (first
//! occurrence), a trailing `/`, and a trailing `.md` extension. Targets and
//! paths are compared case-sensitively.
//!
//! A trimmed target resolves if it equals:
//!
//! 1. another node's relative path without the `.md` extension (e.g. `docs/a`
//!    matches `docs/a.md`), or
//! 2. another node's file stem (e.g. `a` matches `docs/sub/a.md`).
//!
//! Stem matches are ambiguous when two files share a stem, and an ambiguous
//! stem binds no node: the link is dangling until it names one candidate by
//! path. Fenced and indented code blocks are stripped
//! before extraction — links inside code samples are not extracted — and a
//! managed `## Comments` span is masked too: a comment body is raw markdown
//! under element headings, and its links are comment content, never graph
//! edges. Span ownership mirrors the resolver — a nask doc under the
//! configured docs root, a live or archived issue, and never a path the
//! resolver refuses or calls plain (a `templates`-tree file included) — so
//! a plain Markdown file's user `## Comments` section keeps its links in
//! the graph.
//!
//! # Standard markdown links
//!
//! Standard markdown links (`[label](uri)`) are also extracted and resolved.
//! Resolution uses exact-path match first, then stem fallback (same as
//! wikilinks). External URLs (`http://`, `https://`) are not resolved
//! and are never reported as dangling.
//!
//! # Archive-aware resolution
//!
//! [`build_vault_graph`] hydrates closed-archived issues (from
//! `issues/.archive/closed.jsonl`) into graph nodes. An issue-id target
//! (`[[PREFIX-xxxx]]`) that matches no live node resolves to its archived
//! node (last-line-wins records). Deleted (trash) records are never nodes
//! — refs to them lint as dangling. Live nodes always win over archived
//! ids; exact-path and stem rules for docs are unchanged.
//!
//! # Cached builds
//!
//! [`build_vault_graph_cached`] wraps the full build in a process-global,
//! version-keyed cache. The version is a SHA-256 token over a
//! stat-only fingerprint of the graph's inputs (the `SourceSnapshot`
//! discipline: per-file size + mtime — one stat per tree file and one per
//! registered file — per-directory mtime, per-archive-log size + mtime —
//! never a bare max-mtime, which re-opens the rewound-mtime hole that
//! `git checkout` / `tar -x` restores create). An
//! unchanged vault serves the cached [`Graph`] (an `Arc`, no re-scan, no
//! re-parse); invalidation needs no mutation hooks because every read
//! re-verifies the fingerprint.
//!
//! On a changed fingerprint the cache runs the incremental ALIGNMENT pass
//! — the stat snapshot is diffed against the prior per-file
//! cells, only the files whose `(size, mtime)` identity changed (plus any
//! subtree under a directory with a bumped mtime and no directly-changed
//! file — the rewound-mtime signal) are re-read and re-parsed, and every
//! unchanged cell is carried forward. This is the small-scale port of
//! LARGER's alignment operator (`G_c = A(G_{c-1}, diff(c-1,c))`,
//! arXiv:2605.16352 §4.4/Eq.15): cost `T_align = O(|Δ|)` in re-parsed
//! files instead of a full-vault rebuild on every mutation. The public
//! contract (signature, [`StalenessInfo`], `StalePolicy`) is unchanged.
//!
//! Concurrency: refreshes are single-flight per vault — one lock
//! holder align/rebuilds, concurrent callers
//! wait and then observe the fresh entry). A mutation landing mid-scan can
//! pair a post-mutation scan with a pre-mutation version; the next call's
//! fingerprint check self-heals, so no caller ever keeps a stale graph
//! under the fresh version key. Files that vanish mid-walk are skipped,
//! never an error. Graph staleness policy comes from `graph.stale_policy`
//! (`StalePolicy` — the same tri-state shape reserved for the
//! index) and [`StalenessInfo`] is the shared staleness vocabulary both
//! surfaces render.
//!
//! Mutation-critical paths that DERIVE writes from the graph (e.g. the
//! doc rename's inbound-link rewrite) keep using [`build_vault_graph`]
//! directly: a write must never ride a possibly-stale cached graph.
//!
//! # Issue moves
//!
//! An issue's status change moves its file between `issues/<status>/`
//! directories. The fingerprint line set carries each file's relative
//! path, so a move changes the version and the next read rebuilds —
//! `doc_links`/traversal then report the LIVE path (`issues/open/...`
//! and never a stale `issues/deferred/...` entry), including the removed
//! copy (a vanished path leaves the set, never a node). In-place
//! metadata changes (labels, content edits) also change the
//! fingerprint; there is no false staleness channel the move could
//! strand (a regression test covers a deferred → open move).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use serde::Serialize;
use serde_yaml::Value;
use thiserror::Error;

use crate::issue::{Issue, IssueError};
use crate::vault::Vault;

/// The default docs-tree prefix link classification keys on when a graph
/// is built without a vault. Vault-aware builders derive the configured
/// prefix from [`scan_roots`].
const DEFAULT_DOCS_ROOT: &str = "docs";

/// The default issue-tree prefix node-kind classification keys on when a
/// graph is built without a vault. Vault-aware builders
/// derive the configured prefix from [`scan_roots`].
const DEFAULT_ISSUE_ROOT: &str = "issues";

/// The canonical wikilink scanner, re-exported from [`crate::parse`].
///
/// Yields every `[[target]]` / `[[target|alias]]` occurrence with its byte
/// offsets; escaped links and empty targets are skipped, targets and
/// aliases are trimmed. Fenced and indented code blocks are stripped
/// before scanning — links inside code samples are not extracted.
pub use crate::parse::extract_wikilinks;

/// A wikilink occurrence, as extracted by [`crate::parse::extract_wikilinks`].
pub use crate::parse::Wikilink;

/// The canonical markdown-link scanner, re-exported from [`crate::parse`].
pub use crate::parse::extract_markdown_links;

/// A markdown-link occurrence, as extracted by
/// [`crate::parse::extract_markdown_links`].
pub use crate::parse::MarkdownLink;

/// One node of the vault graph: a markdown file under `docs/`, a markdown
/// file under `issues/`, or a file the `managed_paths:` register declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNode {
    /// Vault-relative path, `/`-separated, e.g. `docs/sub/foo.md` — the
    /// register key for a registered file.
    pub path: String,
    /// Frontmatter `id` (`PREFIX-xxxxxx`), when present. A doc id
    /// resolves to its node for both link forms, mirroring issue-ID
    /// resolution.
    pub id: Option<String>,
    /// `title` from the frontmatter, when present.
    pub title: Option<String>,
    /// The doc type the node carries: the register entry's declared type
    /// for a registered file, else the frontmatter `type` of a file under
    /// the docs root. `None` for an issue node — its frontmatter `type` is
    /// the issue type, not a doc type — and for a file naming neither.
    pub doc_type: Option<String>,
    /// All wikilinks found in the file.
    pub links: Vec<Wikilink>,
    /// All standard markdown links (`[label](uri)`) found in the file.
    pub markdown_links: Vec<MarkdownLink>,
    /// The wikilinks a managed `## Comments` span masks out of the graph's
    /// edges. A comment body is verbatim content, never a link edge and
    /// never a rewrite target, so these are not `links` — but the move
    /// planner's protected-reference account must see them, and reading
    /// every node again to find them is the cost this retention removes.
    /// Byte offsets map to the file's original text. Empty when the file
    /// owns no masked span.
    pub masked_links: Vec<Wikilink>,
    /// The standard markdown links a managed `## Comments` span masks out
    /// of the graph's edges — [`Self::masked_links`] for the markdown
    /// form.
    pub masked_markdown_links: Vec<MarkdownLink>,
    /// `related_issues` ids from the frontmatter — the RELATED traversal
    /// edges.
    pub related_issues: Vec<String>,
    /// `supersedes` ids from the frontmatter — the DEPENDS-adjacent
    /// traversal edges.
    pub supersedes: Vec<String>,
    /// `blocked_by` ids from the frontmatter — the dependency traversal
    /// edges (issue-to-issue by the tool-managed contract).
    pub blocked_by: Vec<String>,
    /// `blocks` ids from the frontmatter — the inverse dependency
    /// traversal edges.
    pub blocks: Vec<String>,
    /// The frontmatter `status` string (`open`, `in_progress`, ...), when
    /// present: what an issue NODE declares, layout-independent
    /// — the overview's `by_status` counts the SAME token `list_issues`
    /// reports (frontmatter truth), NOT the containing directory, so the
    /// project layout (`issues/<project>/<status>/...`) and doctor-
    /// repairable frontmatter-vs-dir drift cannot diverge. `None` for docs
    /// and for files with no frontmatter status.
    pub status: Option<String>,
}

/// An archived issue node: a closed issue hydrated from `closed.jsonl`
/// (deleted records are never nodes — refs to them lint as dangling).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedNode {
    /// Issue id (`PREFIX-xxxx`), the resolution key.
    pub id: String,
    /// Display path for graph reports, matching the index convention:
    /// `<configured-issues-root>/.archive/closed.jsonl#<id>` (the
    /// default `issues/.archive/closed.jsonl#<id>`).
    pub path: String,
    /// Title from the archive record with the `(archived)` marker.
    pub title: String,
    /// All wikilinks found in the archived issue body.
    pub links: Vec<Wikilink>,
    /// All standard markdown links found in the archived issue body.
    pub markdown_links: Vec<MarkdownLink>,
    /// `related_issues` ids of the archived record (traversal edges).
    pub related_issues: Vec<String>,
    /// `supersedes` ids of the archived record (traversal edges).
    pub supersedes: Vec<String>,
    /// `blocked_by` ids of the archived record (traversal edges).
    pub blocked_by: Vec<String>,
    /// `blocks` ids of the archived record (traversal edges).
    pub blocks: Vec<String>,
}

impl ArchivedNode {
    /// Build a node from a closed-archived issue record. The display path
    /// is config-derived ([`archived_node_path`]), so a
    /// custom `paths.issues` layout shows its archive under the
    /// configured tree.
    ///
    /// The record is an issue by definition, so a `## Comments` span in
    /// its body is managed comment content: the span is masked before
    /// extraction and its links stay out of the graph.
    #[must_use]
    pub fn from_issue(vault: &Vault, issue: &Issue) -> Self {
        let masked = crate::comment::comments_span(&issue.body)
            .map(|(start, end)| mask_span_content(&issue.body, start, end));
        let body = masked.as_deref().unwrap_or(&issue.body);
        Self {
            id: issue.id.clone(),
            path: archived_node_path(vault, &issue.id),
            title: format!("{} (archived)", issue.title),
            links: extract_wikilinks(body),
            markdown_links: extract_markdown_links(body),
            related_issues: issue.related_issues.clone(),
            supersedes: issue.supersedes.clone(),
            blocked_by: issue.blocked_by.clone(),
            blocks: issue.blocks.clone(),
        }
    }
}

/// The display path of a compacted issue:
/// `<configured-issues-root>/.archive/closed.jsonl#<id>` — the SAME
/// construction the index records (the vault-relative primary closed
/// archive + `#<id>`), so the graph and the index agree on archived
/// paths under custom `paths.issues` layouts too.
#[must_use]
pub fn archived_node_path(vault: &Vault, id: &str) -> String {
    let archive = crate::archive::closed_archive_path(vault);
    format!("{}#{id}", vault_relative_path(vault, &archive))
}

/// The whole vault as a graph. Nodes are sorted by path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Graph {
    /// All vault nodes (one per markdown file under `docs/` or `issues/`,
    /// plus one per registered file), sorted by path. PRIVATE: construction is
    /// the single derivation point [`assemble`]; read-only access goes
    /// through [`Self::nodes`]. In-place field mutation would silently
    /// desync the derived `backlinks`/`index` mirrors.
    nodes: Vec<GraphNode>,
    /// Closed-archived issue nodes (hydrated from `closed.jsonl`, in
    /// record order — last line per id wins). Deleted (trash) records
    /// are not nodes. PRIVATE: read-only access through
    /// [`Self::archived`]; construction only via `assemble`.
    archived: Vec<ArchivedNode>,
    /// The precomputed backlink index: resolved target node
    /// path → sorted, deduplicated source node paths (live + archived)
    /// whose wikilinks or internal markdown links resolve to it,
    /// INCLUDING self-edges (the public [`Graph::backlinks`] filters
    /// them, matching the pre-index contract). Built once at
    /// construction ([`Graph::assemble`]) and rebuilt when
    /// [`Graph::with_archived`] attaches archived nodes — derived state
    /// of `nodes` + `archived`, invalidated and rebuilt in the same
    /// pass the cache's version-fingerprint invalidates the whole
    /// [`Graph`], so incremental alignment keeps the index consistent
    /// with the graph it serves. This is what turns the former
    /// O(N²·L) `orphans()`/`backlinks()` re-resolution (`backlinks`
    /// re-ran the per-call 5-pass `resolve()` over every other node per
    /// orphan candidate) into O(N+E) index lookups.
    backlinks: HashMap<String, Vec<String>>,
    /// The precomputed forward-resolution index: owned, built
    /// once in [`assemble`] alongside the backlink index and rebuilt on
    /// EVERY construction path (`with_archived`, `align_vault_graph`,
    /// `build_graph` — all funnel through [`assemble`]) — derived state of
    /// `nodes` + `archived`, never lazy, so it cannot desync (the same
    /// in-construction lifecycle rule applied to the forward direction).
    /// Every resolution entry point the loop calls per-file at scale
    /// (`resolve_target`, `resolves`, `dangling_links`, `forward_links`,
    /// `link_integrity_with`, `graph_clusters`) resolves through it in
    /// O(1) for the common id/path/stem cases — removing the former
    /// per-call 5-pass linear `resolve` that made `nask lint` O(N²+NE)
    /// aggregate (per-file whole-vault `dangling()` + per-link linear
    /// `resolve_target`, measured 348ms in-repo / 32.6s at 8k files).
    index: GraphIndex,
    /// The configured docs-tree prefix (`/`-normalized, vault-relative —
    /// or the absolute path for a docs tree outside the vault root) the
    /// link-form classification keys on. `docs` for the default layout
    /// and for graphs built directly from `(path, text)` pairs;
    /// vault-aware builders set it from [`scan_roots`], so a custom
    /// `paths.docs` layout classifies its markdown links against the
    /// tree the lint classifies them against.
    docs_root: String,
    /// The configured issue-tree prefix (`/`-normalized, vault-relative —
    /// or the absolute path for an external issue store) node-kind
    /// classification keys on. `issues` for the default
    /// layout and for graphs built directly from `(path, text)` pairs;
    /// vault-aware builders set it from [`scan_roots`], so a custom
    /// `paths.issues` layout classifies its issue nodes as `issue`, never
    /// `doc`.
    issue_root: String,
    /// The `managed_paths:` register's resolvable keys, vault-relative and
    /// `/`-separated, in register order — the third scan source's identity
    /// set. Link classification reads it with the content roots
    /// ([`crate::link_form::ContentRoots`]), so a markdown destination to a
    /// registered file is a vault link rather than a non-vault one.
    registered: Vec<String>,
}

impl Graph {
    /// The vault's live nodes (one per markdown file under `docs/` or
    /// `issues/`, plus one per file the register declares), path-sorted —
    /// read-only access to the graph's nodes.
    /// The fields are private so construction stays at the
    /// single derivation point `assemble`: a consumer mutating
    /// `nodes` in place would silently desync the derived `backlinks`/
    /// `index` mirrors. Returning `&[GraphNode]` (not `&mut`) type-enforces
    /// read-only.
    #[must_use]
    pub fn nodes(&self) -> &[GraphNode] {
        &self.nodes
    }

    /// Whether `path` — vault-relative, `/`-separated, the graph's own
    /// address form — is one of the live nodes this graph holds.
    #[must_use]
    pub fn has_node(&self, path: &str) -> bool {
        self.nodes.iter().any(|node| node.path == path)
    }

    /// The content roots this graph classifies links and nodes against:
    /// the configured docs and issues trees plus the register's resolvable
    /// keys. The lint and the graph both read this ONE value, so the two
    /// integrity surfaces cannot disagree about whether a destination is a
    /// vault link.
    #[must_use]
    pub fn content_roots(&self) -> crate::link_form::ContentRoots<'_> {
        crate::link_form::ContentRoots::with_registered(
            &self.docs_root,
            &self.issue_root,
            &self.registered,
        )
    }

    /// The configured issues-tree prefix this graph classifies issue nodes
    /// against.
    #[must_use]
    pub fn issue_root(&self) -> &str {
        &self.issue_root
    }

    /// The vault's closed-archived issue nodes (hydrated from
    /// `closed.jsonl`, in record order — last line per id wins), read-only
    /// access. Same single-derivation-point rationale as [`Self::nodes`].
    #[must_use]
    pub fn archived(&self) -> &[ArchivedNode] {
        &self.archived
    }

    /// Paths of nodes (other than `path` itself) that link to `path`,
    /// sorted and deduplicated. Archived nodes' links count: a closed
    /// issue whose body links `path` backlinks it. Both wikilinks and
    /// standard markdown links (`[label](uri)`) are considered.
    ///
    /// O(k) — the precomputed backlink index (`Graph.backlinks`, built
    /// once at construction) serves the set directly instead
    /// of the former per-call O(N) re-resolution of every other node's
    /// links. Result byte-identical to the pre-index contract for the
    /// same graph: the self-exclusion applies ONLY when the queried path
    /// is a live node (the pre-index filter was `node.path != path` over
    /// live nodes; archived sources were never filtered, so an archived
    /// node that links its own id reports itself in its own backlinks).
    #[must_use]
    pub fn backlinks(&self, path: &str) -> Vec<String> {
        let is_live = self.nodes.iter().any(|node| node.path == path);
        self.backlinks
            .get(path)
            .into_iter()
            .flat_map(|sources| sources.iter())
            // A live self-edge is recorded in the map (the raw adjacency)
            // but never reported as a backlink of its own node; archived
            // sources are never filtered (the pre-index contract).
            .filter(|source| !is_live || source.as_str() != path)
            .cloned()
            .collect()
    }

    /// The resolved targets of every link from `path` (including links to
    /// `path` itself), as node paths, sorted and deduplicated. Both
    /// wikilinks and standard markdown links are considered — markdown
    /// links resolve strictly relative to their containing file
    /// ([`Self::resolve_md_uri`]). Unresolved
    /// targets are reported by [`dangling_links`](Self::dangling_links)
    /// instead. External URLs (http/https) in markdown links are included
    /// as-is (they resolve to themselves).
    #[must_use]
    pub fn forward_links(&self, path: &str) -> Vec<String> {
        let wikilinks = self.links_from(path).iter().filter_map(|link| {
            self.index
                .resolve(&self.nodes, &self.archived, &link.target)
                .map(str::to_string)
        });
        let md_links = self.md_links_from(path).iter().map(|link| {
            let uri = &link.uri;
            if is_external_url(uri) {
                uri.clone()
            } else {
                self.index
                    .resolve_md_uri(&self.nodes, path, uri)
                    .map_or_else(|| uri.clone(), str::to_string)
            }
        });
        let mut result: Vec<String> = wikilinks.chain(md_links).collect();
        result.sort();
        result.dedup();
        result
    }

    /// The targets of `path`'s links that resolve to no node, as written
    /// in the source, sorted and deduplicated. Both wikilinks and
    /// standard markdown links are considered; a markdown destination is
    /// classified exactly as the lint classifies it
    /// ([`crate::link_form::classify_with_roots`] under
    /// [`Self::content_roots`]), so a destination naming a registered file
    /// resolves, an in-tree dead or wrong-form destination is reported, and
    /// a destination outside the content roots and the register is
    /// non-vault — never dangling. External URLs (http/https) are never
    /// dangling.
    ///
    /// O(N + L): the stored indexed resolver (built once in the graph's
    /// `assemble` construction pass) resolves the node's own
    /// links in O(1) for the common id/path/stem cases instead of a
    /// per-link linear re-scan. Result
    /// byte-identical to the pre-index contract for well-formed node paths
    /// (real `.md` files); a degenerate stem-less node path (reachable only
    /// through the public `build_graph` API, never `scan_vault`)
    /// intentionally adopts the indexed resolver's sound behavior instead of
    /// the pre-index linear `resolve`'s mid-pass abort.
    #[must_use]
    pub fn dangling_links(&self, path: &str) -> Vec<String> {
        #[cfg(test)]
        dangling_probe::bump(); // the lint per-file discriminator counts these calls
        let wikilinks = self
            .links_from(path)
            .iter()
            .filter(|link| {
                self.index
                    .resolve(&self.nodes, &self.archived, &link.target)
                    .is_none()
            })
            .map(|link| link.target.clone());
        let md_links = self.md_links_from(path).iter().filter_map(|link| {
            let uri = &link.uri;
            // External URLs and in-document anchors are not vault refs.
            if is_external_url(uri) || uri.starts_with('#') {
                return None;
            }
            self.md_link_is_reportable(path, uri).then(|| uri.clone())
        });
        let mut result: Vec<String> = wikilinks.chain(md_links).collect();
        result.sort();
        result.dedup();
        result
    }

    /// The links of the node at `path` (live or archived), if any. The
    /// live-node lookup is O(1) through the stored index (`position_of`),
    /// so per-file callers (`dangling_links` from the lint path) never pay
    /// an O(N) scan per file; the archived fallback stays
    /// linear (rare — archived pseudo-paths).
    fn links_from(&self, path: &str) -> &[Wikilink] {
        if let Some(position) = self.index.position_of(path) {
            &self.nodes[position].links
        } else if let Some(node) = self.archived.iter().find(|node| node.path == path) {
            &node.links
        } else {
            &[]
        }
    }

    /// The markdown links of the node at `path` (live or archived), if
    /// any. Same O(1) live lookup as [`Self::links_from`].
    fn md_links_from(&self, path: &str) -> &[MarkdownLink] {
        if let Some(position) = self.index.position_of(path) {
            &self.nodes[position].markdown_links
        } else if let Some(node) = self.archived.iter().find(|node| node.path == path) {
            &node.markdown_links
        } else {
            &[]
        }
    }

    /// Whether `path` has no links at all — no outbound links (not even
    /// dangling ones) and no inbound links. Both wikilinks and standard
    /// markdown links are considered. A node that links only to itself is
    /// not an orphan. Live nodes and closed-archived nodes are both
    /// searched (the archived pseudo-path is a node too), so an archived
    /// target reports its real status rather than a blanket `false`.
    #[must_use]
    pub fn is_orphan(&self, path: &str) -> bool {
        // The node has no outbound links, so it cannot be the source of
        // a self-edge; the index entry for `path` (if any) comes from
        // OTHER nodes — no self-filter needed.
        let bare = |path: &str, outbound_empty: bool| {
            outbound_empty && self.backlinks.get(path).is_none_or(std::vec::Vec::is_empty)
        };
        if let Some(node) = self.nodes.iter().find(|node| node.path == path) {
            return bare(
                &node.path,
                node.links.is_empty() && node.markdown_links.is_empty(),
            );
        }
        let Some(node) = self.archived.iter().find(|node| node.path == path) else {
            return false;
        };
        bare(
            &node.path,
            node.links.is_empty() && node.markdown_links.is_empty(),
        )
    }

    /// Paths of nodes with no outbound links and no inbound links, in
    /// path-sorted order. Both wikilinks and standard markdown links are
    /// considered. A node that links only to itself is not an orphan.
    ///
    /// O(N + E): each node's orphan status is one index lookup instead of
    /// the former per-candidate O(N·L) `backlinks` re-resolution that
    /// turned the whole pass into O(N²·L) — vault-overview
    /// spent ~545/672 ms here on a 197-node vault).
    #[must_use]
    pub fn orphans(&self) -> Vec<String> {
        self.nodes
            .iter()
            .filter(|node| {
                node.links.is_empty()
                    && node.markdown_links.is_empty()
                    && self
                        .backlinks
                        .get(&node.path)
                        .is_none_or(std::vec::Vec::is_empty)
            })
            .map(|node| node.path.clone())
            .collect()
    }

    /// `(source path, unresolved target)` pairs for every link that
    /// resolves to no node. The target is reported as written in the
    /// source. Both wikilinks and standard markdown links are considered,
    /// and a markdown destination is classified exactly as the lint
    /// classifies it — a registered destination resolves and a non-vault
    /// destination is never dangling (see [`Self::dangling_links`]).
    /// External URLs (http/https) and fragment-only destinations
    /// (`#section` — in-document anchors, MD051's surface) are never
    /// dangling. Entries are sorted by (source, target) and
    /// deduplicated.
    ///
    /// O(N + E): the stored indexed resolver (built once in the graph's
    /// `assemble` construction pass) resolves every link in
    /// O(1) for the common id/path/stem cases instead of the
    /// per-link 5-pass linear `resolve` (the O(E·N) pass — measured
    /// 1.2ms@250 → 2.1s@10k nodes). Result
    /// byte-identical to the pre-index contract for well-formed node paths
    /// (real `.md` files); a degenerate stem-less node path (reachable only
    /// through the public `build_graph` API, never `scan_vault`)
    /// intentionally adopts the indexed resolver's sound behavior instead of
    /// the pre-index linear `resolve`'s mid-pass abort.
    #[must_use]
    pub fn dangling(&self) -> Vec<(String, String)> {
        let mut result: Vec<(String, String)> = self
            .nodes
            .iter()
            .flat_map(|node| {
                node.links
                    .iter()
                    .filter(|link| {
                        self.index
                            .resolve(&self.nodes, &self.archived, &link.target)
                            .is_none()
                    })
                    .map(move |link| (node.path.clone(), link.target.clone()))
                    .chain(
                        node.markdown_links
                            .iter()
                            .filter(|link| {
                                !is_external_url(&link.uri)
                                    && !link.uri.starts_with('#')
                                    && self.md_link_is_reportable(&node.path, &link.uri)
                            })
                            .map(move |link| (node.path.clone(), link.uri.clone())),
                    )
            })
            .collect();
        result.extend(self.archived.iter().flat_map(|node| {
            node.links
                .iter()
                .filter(|link| {
                    self.index
                        .resolve(&self.nodes, &self.archived, &link.target)
                        .is_none()
                })
                .map(move |link| (node.path.clone(), link.target.clone()))
                .chain(
                    node.markdown_links
                        .iter()
                        .filter(|link| {
                            !is_external_url(&link.uri)
                                && !link.uri.starts_with('#')
                                && self.md_link_is_reportable(&node.path, &link.uri)
                        })
                        .map(move |link| (node.path.clone(), link.uri.clone())),
                )
        }));
        result.sort();
        result.dedup();
        result
    }

    /// Resolve a standard markdown link destination relative to the file
    /// that contains it: strip the fragment, normalise `.` and `..`
    /// lexically against `source`'s directory, and match the resulting
    /// path EXACTLY (byte-equal, case-sensitive) against the live node
    /// paths. `None` for an unresolved, external, or non-vault target:
    /// there is no stem, slug prefix/suffix, or archived-id fallback for
    /// markdown links, and a destination that escapes the vault root or
    /// leaves the content roots never resolves. Wikilink resolution
    /// ([`Self::resolve_target`]) keeps its id/stem/prefix/suffix
    /// semantics, unchanged.
    ///
    /// `source` is the vault-relative path of the file carrying the link
    /// (for an archived issue, its display path). This linear pass is
    /// kept as the reference/probe surface (the cfg(test)
    /// `resolve_probe` bumps here); the O(1) entry points
    /// (`forward_links`, `dangling_links`, `link_integrity`) resolve
    /// through the stored indexed `GraphIndex` instead, and this method's
    /// result is byte-identical to the indexed markdown resolution by
    /// construction (the same strict path comparison).
    #[must_use]
    pub fn resolve_md_uri(&self, source: &str, uri: &str) -> Option<&str> {
        #[cfg(test)]
        resolve_probe::bump();
        let normalized = crate::link_form::normalized_md_path(source, uri)?;
        self.nodes
            .iter()
            .find(|node| node.path == normalized)
            .map(|node| node.path.as_str())
    }

    /// Resolve a bare file stem to its single live node path, or `None`
    /// when no node — or several nodes — share the stem. The lint
    /// classifier's legacy-stem probe: it explains why an exact
    /// source-relative resolution failed and what the corrected form is;
    /// it never makes a link resolve, and ambiguous stems report through
    /// the AMBIGUOUS-WIKILINK rule.
    #[must_use]
    pub fn resolve_unique_stem(&self, stem: &str) -> Option<&str> {
        let position = (*self.index.by_unique_stem.get(stem)?)?;
        Some(self.nodes[position].path.as_str())
    }

    /// The live node path exactly equal to `candidate` — a vault-relative,
    /// `/`-separated path — or `None`. The link-form classifier's exact
    /// resolution seam: the candidate is already normalised against the
    /// source directory (fragment stripped, `.` and `..` resolved), so
    /// this is a byte-equal lookup, never a second normalisation, and
    /// never a stem, slug, or archived-id fallback.
    #[must_use]
    pub fn resolve_exact_path(&self, candidate: &str) -> Option<&str> {
        self.index
            .position_of(candidate)
            .map(|position| self.nodes[position].path.as_str())
    }

    /// Whether the markdown destination `uri`, written in the file at
    /// `source`, names the vault-relative `target` path under one of the
    /// three accepted forms: the canonical source-relative form, the
    /// vault-root form, or the unambiguous file-stem form.
    ///
    /// The classification is [`crate::link_form::classify_with_roots`]'s
    /// under the vault's CONFIGURED content roots — the same reading the
    /// lint reports — so a rewrite decision and a lint finding never
    /// disagree about which link names the target. A dead, non-vault, or
    /// ambiguously-stemmed destination names nothing.
    #[must_use]
    pub fn md_link_names_path(&self, uri: &str, source: &str, target: &str) -> bool {
        match crate::link_form::classify_with_roots(
            uri,
            source,
            self.content_roots(),
            |_source, candidate| self.resolve_exact_path(candidate).map(str::to_string),
            |stem| self.resolve_unique_stem(stem).map(str::to_string),
        ) {
            crate::link_form::LinkClassification::Canonical => {
                crate::link_form::normalized_md_path(source, uri).as_deref() == Some(target)
            }
            crate::link_form::LinkClassification::LegacyRoot { target: named }
            | crate::link_form::LinkClassification::LegacyStem { target: named } => named == target,
            crate::link_form::LinkClassification::Dead
            | crate::link_form::LinkClassification::NonVault => false,
        }
    }

    /// Whether the markdown destination `uri`, written in the file at
    /// `source`, is an unresolved vault link — the graph's dangling
    /// relation for the markdown half.
    ///
    /// The classification is [`crate::link_form::classify_with_roots`]'s
    /// under [`Self::content_roots`] — the SAME reading the lint reports, so
    /// the two integrity surfaces agree on every destination: a link naming
    /// a registered file resolves, an in-tree dead or wrong-form link is
    /// reported, and a destination outside both content roots and the
    /// register is non-vault (neither resolved nor dangling) on both. The
    /// former strict-only reading called a correct repository link dangling
    /// while lint stayed silent.
    fn md_link_is_reportable(&self, source: &str, uri: &str) -> bool {
        !matches!(
            self.classify_md_link(source, uri),
            crate::link_form::LinkClassification::Canonical
                | crate::link_form::LinkClassification::NonVault
        )
    }

    /// Whether the markdown destination `uri`, written in the file at
    /// `source`, is a vault link at all — inside the content roots or
    /// naming a register key. A destination that is not one is skipped by
    /// every integrity surface (the lint stays silent, the dangling
    /// relation omits it, and the integrity report does not classify it).
    fn md_link_is_vault_link(&self, source: &str, uri: &str) -> bool {
        !matches!(
            self.classify_md_link(source, uri),
            crate::link_form::LinkClassification::NonVault
        )
    }

    /// One markdown destination's classification under [`Self::content_roots`]
    /// — the reading the graph and the lint share.
    fn classify_md_link(&self, source: &str, uri: &str) -> crate::link_form::LinkClassification {
        crate::link_form::classify_with_roots(
            uri,
            source,
            self.content_roots(),
            |_source, candidate| self.resolve_exact_path(candidate).map(str::to_string),
            |stem| self.resolve_unique_stem(stem).map(str::to_string),
        )
    }

    /// The vault-relative paths of the files whose links name `path` — the
    /// move seams' inbound set.
    ///
    /// A source counts when a wikilink resolves to `path` (the graph's
    /// unchanged id/stem/prefix/suffix semantics) or a markdown link names
    /// it under one of the three accepted forms
    /// ([`Self::md_link_names_path`]). [`Self::backlinks`] reports only the
    /// forms the strict resolver accepts, so a vault-root or bare-stem
    /// markdown link is absent from it — and a move that rewrote only the
    /// backlink set would leave exactly those links stale.
    ///
    /// A live self-edge IS included: a document that names itself is an
    /// inbound file of its own move, because the move changes the address
    /// its reference spells. [`Self::backlinks`] stays self-exclusive —
    /// the two answer different questions (what points at the document
    /// from elsewhere, versus what bytes a move must rewrite).
    ///
    /// Archived records are included, matching [`Self::backlinks`]: a
    /// move's planner classifies a path it cannot rewrite by identity
    /// rather than dropping it silently.
    #[must_use]
    pub fn inbound_files(&self, path: &str) -> Vec<String> {
        let mut sources: Vec<String> = Vec::new();
        for (source, links, markdown_links) in self
            .nodes
            .iter()
            .map(|node| (node.path.as_str(), &node.links, &node.markdown_links))
            .chain(
                self.archived
                    .iter()
                    .map(|node| (node.path.as_str(), &node.links, &node.markdown_links)),
            )
        {
            let wikilink_hit = links.iter().any(|link| {
                self.index
                    .resolve(&self.nodes, &self.archived, &link.target)
                    .is_some_and(|resolved| resolved == path)
            });
            let markdown_hit = markdown_links
                .iter()
                .any(|link| self.md_link_names_path(&link.uri, source, path));
            if wikilink_hit || markdown_hit {
                sources.push(source.to_string());
            }
        }
        sources.sort();
        sources.dedup();
        sources
    }

    /// The nodes whose managed `## Comments` span carries a reference that
    /// names `path` — the protected-reference account's candidate set.
    ///
    /// A managed span is masked out of the graph's edges, so a reference
    /// inside one never reaches [`Self::inbound_files`]. These nodes are
    /// the ones a move of `path` must re-check at report emission; each is
    /// recorded because it carried, when the scan ran, at least one span
    /// reference that resolved to `path` (the graph's unchanged
    /// id/stem/path semantics) or named its path in markdown form.
    /// Path-sorted and deduplicated. A reference added after the scan is
    /// not here — the account's contract is "discovered at scan, confirmed
    /// at emission".
    #[must_use]
    pub fn protected_candidates(&self, path: &str) -> Vec<String> {
        let mut candidates: Vec<String> = self
            .nodes
            .iter()
            .filter(|node| {
                let wikilink_hit = node.masked_links.iter().any(|link| {
                    self.index
                        .resolve(&self.nodes, &self.archived, &link.target)
                        .is_some_and(|resolved| resolved == path)
                });
                let markdown_hit = node
                    .masked_markdown_links
                    .iter()
                    .any(|link| self.md_link_names_path(&link.uri, &node.path, path));
                wikilink_hit || markdown_hit
            })
            .map(|node| node.path.clone())
            .collect();
        candidates.sort();
        candidates.dedup();
        candidates
    }

    /// Whether `path` is an issue-tree scan key under this graph's
    /// configured issues root — the same `/`-separated prefix rule the node
    /// builder uses. A path outside the tree is not an issue, whatever its
    /// bytes say.
    #[must_use]
    pub fn is_issue_path(&self, path: &str) -> bool {
        under_root(path, &self.issue_root)
    }

    /// Whether a link target resolves to a node in this graph — the same
    /// exact-then-stem-then-archived-id semantics the graph uses for
    /// resolution, as a predicate for callers that only need the yes/no.
    /// Delegates to [`Self::resolve_target`] (the stored indexed
    /// resolver) so per-link checks in the lint path pay O(1)
    /// — the predicate result is unchanged for well-formed vaults (the
    /// former `target_resolves(lines…) || id || archived` scan encoded the
    /// same resolution set).
    #[must_use]
    pub fn resolves(&self, target: &str) -> bool {
        self.resolve_target(target).is_some()
    }

    /// Resolve a link target to its node path, or `None` when unresolved
    /// — the integrity surfaces' entry point into the graph's resolution:
    /// a frontmatter doc id, the exact relative path, the stem, the
    /// slug-aware prefix/suffix match, then the closed-archived
    /// issue id. Shared by the document-level integrity report and the
    /// lint's link rules.
    ///
    /// O(1) for the common id/path/stem cases through the stored indexed
    /// resolver — a per-call 5-pass linear scan would make
    /// the lint's per-link checks O(N) each. For well-formed vaults the
    /// result is byte-identical to the linear [`Self::resolve_md_uri`]
    /// (the retained linear reference surface); the
    /// degenerate stem-less node path class (unreachable from
    /// [`scan_vault`], only through the public `build_graph` API)
    /// intentionally follows the indexed resolver's sound behavior.
    #[must_use]
    pub fn resolve_target(&self, target: &str) -> Option<&str> {
        self.index.resolve(&self.nodes, &self.archived, target)
    }

    /// Resolve a link target and report WHICH tier named the node — the
    /// address the caller wrote, not a shape guess about the text. A move
    /// that rewrites a reference must keep its identity class: an id
    /// survives the move untouched, a path is re-qualified, and a stem
    /// takes the new stem.
    #[must_use]
    pub fn resolve_target_class(&self, target: &str) -> Option<(&str, TargetClass)> {
        self.index
            .resolve_with_class(&self.nodes, &self.archived, target)
    }

    /// Whether `path` names a closed-archived record rather than a file on
    /// disk. A move's planner takes this as the identity of an inbound
    /// path it cannot rewrite — the alternative, testing the filesystem,
    /// cannot tell an archived record from a file a concurrent move
    /// relocated.
    #[must_use]
    pub fn is_archived_path(&self, path: &str) -> bool {
        self.archived.iter().any(|node| node.path == path)
    }

    /// A prospective view of this graph after a move: the node at
    /// `from_rel` sits at `to_rel` and everything else is unchanged.
    ///
    /// Resolution is derived from node paths and frontmatter ids, so this
    /// is the resolver view the move will produce. A move's plan proves
    /// its rewritten spellings against it — a destination that would not
    /// resolve uniquely after the move is refused before the first write.
    /// A `from_rel` no node carries leaves the graph unchanged.
    #[must_use]
    pub fn relocated(&self, from_rel: &str, to_rel: &str) -> Self {
        let mut nodes = self.nodes.clone();
        for node in &mut nodes {
            if node.path == from_rel {
                node.path = to_rel.to_string();
            }
        }
        nodes.sort_by(|left, right| left.path.cmp(&right.path));
        let mut registered = self.registered.clone();
        if let Some(position) = registered.iter().position(|key| key == from_rel) {
            registered[position] = to_rel.to_string();
            registered.sort();
            registered.dedup();
        }
        assemble(
            nodes,
            self.archived.clone(),
            self.docs_root.clone(),
            self.issue_root.clone(),
            registered,
        )
    }

    /// A synthetic pre-move view for repairing links after a user move: a
    /// ghost node sits at `old_rel` carrying the moved file's id when its
    /// frontmatter parses, and `old_rel` joins the content roots so dead
    /// links naming it classify under the shared grammar.
    ///
    /// The ghost carries no outgoing edges: the moved file is read from its
    /// current location by the repair planner, never from the ghost's old
    /// coordinates. A live node that currently sits at `new_rel` is removed
    /// (the pre-move view did not have it there) and its path is replaced by
    /// the ghost.
    #[must_use]
    pub(crate) fn pre_move_view(
        &self,
        old_rel: &str,
        new_rel: &str,
        ghost_id: Option<String>,
    ) -> Self {
        let mut nodes = self.nodes.clone();
        nodes.retain(|node| node.path != old_rel);
        let moved = nodes
            .iter()
            .position(|node| node.path == new_rel)
            .map(|position| nodes.remove(position));
        let mut ghost = moved.unwrap_or(GraphNode {
            path: old_rel.to_string(),
            id: None,
            title: None,
            doc_type: None,
            links: Vec::new(),
            markdown_links: Vec::new(),
            masked_links: Vec::new(),
            masked_markdown_links: Vec::new(),
            related_issues: Vec::new(),
            supersedes: Vec::new(),
            blocked_by: Vec::new(),
            blocks: Vec::new(),
            status: None,
        });
        ghost.path = old_rel.to_string();
        if ghost_id.is_some() {
            ghost.id = ghost_id;
        }
        ghost.links.clear();
        ghost.markdown_links.clear();
        ghost.masked_links.clear();
        ghost.masked_markdown_links.clear();
        nodes.push(ghost);
        nodes.sort_by(|left, right| left.path.cmp(&right.path));
        let mut registered = self.registered.clone();
        registered.retain(|key| key != new_rel);
        if !registered.iter().any(|key| key == old_rel) {
            registered.push(old_rel.to_string());
            registered.sort();
            registered.dedup();
        }
        assemble(
            nodes,
            self.archived.clone(),
            self.docs_root.clone(),
            self.issue_root.clone(),
            registered,
        )
    }
}

/// Which resolution tier bound a link target — the identity class the
/// caller wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetClass {
    /// The target spells a frontmatter id (a live document's, or a
    /// closed-archived issue's). The id survives a move.
    Id,
    /// The target spells a vault-relative path, with or without its
    /// `.md` suffix.
    Path,
    /// The target spells a file stem, or a slug prefix/suffix of one.
    Stem,
}

/// Whether `target` resolves against the given node paths — the same
/// resolution semantics the graph uses internally: the target is
/// normalized (fragments, anchors, trailing slashes and a `.md`
/// extension stripped), then matched as a path-shaped exact
/// vault-relative path, then by a UNIQUE file stem, then by ID prefix.
/// A bare name several nodes share resolves to nothing, exactly as the
/// graph's stem tier binds nothing. Shared by the graph itself and the
/// link edit ops, which receive the node paths from the vault boundary.
#[must_use]
pub fn target_resolves<'a>(nodes: impl IntoIterator<Item = &'a str>, target: &str) -> bool {
    let nodes: Vec<&str> = nodes.into_iter().collect();
    let normalized = normalize_target(target);
    // A bare name belongs to the stem tier: only a path-shaped target
    // matches a node's stripped path.
    if normalized.contains('/')
        && nodes
            .iter()
            .any(|node| node.strip_suffix(".md") == Some(normalized.as_str()))
    {
        return true;
    }
    let Some(normalized_stem) = Path::new(&normalized).file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    // Exact stem match — exactly one candidate, or no binding at all.
    let stem_matches = nodes
        .iter()
        .filter(|node| {
            Path::new(node).file_stem().and_then(|s| s.to_str()) == Some(normalized_stem)
        })
        .count();
    match stem_matches {
        1 => return true,
        0 => {}
        _ => return false,
    }
    // Prefix match (ID prefix of slug-based filename)
    let prefix = format!("{normalized_stem}-");
    if nodes.iter().any(|node| {
        Path::new(node)
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem.starts_with(&prefix))
    }) {
        return true;
    }
    // Suffix match (slug portion)
    let suffix = format!("-{normalized_stem}");
    nodes.iter().any(|node| {
        Path::new(node)
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem.ends_with(&suffix) && stem != normalized_stem)
    })
}

/// Whether a URI is an external URL (http or https).
#[must_use]
pub fn is_external_url(uri: &str) -> bool {
    uri.starts_with("http://") || uri.starts_with("https://")
}

// ---------------------------------------------------------------------------
// Vault-wide link integrity
// ---------------------------------------------------------------------------

/// The [`LinkIntegrityReport`] entry cap; longer scans truncate.
pub const LINK_REPORT_MAX_ENTRIES: usize = 200;

/// The classification of one link occurrence in the integrity report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkIntegrityStatus {
    /// The target resolves to a live node.
    Resolved,
    /// The target is the link's own source node.
    #[serde(rename = "self")]
    SelfLink,
    /// The target is a closed-archived node only.
    Archived,
    /// The target resolves to nothing.
    Unresolved,
    /// The target names a trashed (deleted) issue id.
    Trash,
}

impl LinkIntegrityStatus {
    /// The wire name (`resolved` | `self` | `archived` | `unresolved` |
    /// `trash`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::SelfLink => "self",
            Self::Archived => "archived",
            Self::Unresolved => "unresolved",
            Self::Trash => "trash",
        }
    }
}

/// One link occurrence of the link-integrity report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct LinkIntegrityEntry {
    /// Vault-relative path of the file carrying the link.
    pub source: String,
    /// 1-based line of the link.
    pub line: usize,
    /// 1-based column of the link.
    pub column: usize,
    /// The link target as written.
    pub target: String,
    /// The link kind: `wikilink` or `markdown_link`.
    pub kind: &'static str,
    /// How the graph resolves the target.
    pub status: LinkIntegrityStatus,
    /// The resolving node path, when the target resolves.
    pub resolved_to: Option<String>,
}

/// The aggregate counts of a link-integrity report (deterministic).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct LinkIntegritySummary {
    /// Every classified link occurrence (before the entry cap).
    pub total: usize,
    /// Live-resolved targets.
    pub resolved: usize,
    /// Self-referencing targets.
    pub self_links: usize,
    /// Closed-archived-only resolutions.
    pub archived: usize,
    /// Resolutions to nothing (excluding trash ids).
    pub unresolved: usize,
    /// Refs to trashed (deleted) issue ids.
    pub trash: usize,
}

/// A link-integrity report: every wikilink and internal
/// markdown link classified, bounded, with deterministic counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct LinkIntegrityReport {
    /// Classified occurrences, ordered by (source, line, column, target,
    /// kind), capped at [`LINK_REPORT_MAX_ENTRIES`].
    pub entries: Vec<LinkIntegrityEntry>,
    /// Whether the entry cap cut the report.
    pub truncated: bool,
    /// Aggregate counts over the untruncated entry set.
    pub summary: LinkIntegritySummary,
}

/// Build the link-integrity report. Every wikilink and
/// internal markdown link of every LIVE file under `docs/` + `issues/`
/// is classified: wikilinks through the graph's exact-then-stem-then-id
/// resolution with a closed-archived fallback; markdown links through the
/// strict source-relative exact-path resolution. One scan feeds both the
/// node inventory and the link offsets, so entries and their line/column
/// positions are one coherent snapshot (never a re-read paired against a
/// racing cache). Archived issue bodies produce no entries — the archive
/// is append-only history; a link of theirs cannot be repaired and
/// reflects the state the record froze. External URLs (http/https) are
/// not vault links and are never classified; fragment-only destinations
/// (`#section`) are in-document anchors (MD051 validates them against
/// the document headings) and are not vault links either.
///
/// `scope` filters the report to one source file (vault-relative path):
/// the document-level report. The summary and `truncated` flag reflect
/// the FILTERED entries.
///
/// # Errors
///
/// [`GraphError::Io`] when the vault scan fails; [`GraphError::NotUtf8`]
/// naming the offending file; [`GraphError::Archive`] when the archive
/// records cannot be read.
pub fn link_integrity(
    vault: &Vault,
    scope: Option<&str>,
) -> Result<LinkIntegrityReport, GraphError> {
    let (files, registered) = scan_vault_with_register(vault)?;
    let (docs_root, issue_root) = content_roots(vault)?;
    let graph = build_graph_with_roots(&files, docs_root, issue_root, &registered).with_archived(
        crate::archive::closed_effective_records(vault)?
            .iter()
            .map(|record| ArchivedNode::from_issue(vault, record))
            .collect(),
    );
    let trashed: std::collections::BTreeSet<String> =
        crate::archive::trash_effective_records(vault)?
            .into_iter()
            .map(|record| record.id)
            .collect();
    Ok(link_integrity_with(&graph, &files, &trashed, scope))
}

/// The per-file link-integrity classification, shared by the standalone
/// [`link_integrity`] (which builds its own fresh coherent snapshot) and
/// `vault_overview` (which reuses the cached graph + ONE text scan so the
/// overview never pays a second scan+parse+build).
/// `files` is the `(relative path, full text)` scan feeding
/// the line/column positions; the node inventory rides `graph`, so the
/// caller controls snapshot coherence. Per-link resolution goes through
/// [`NodeIndex`] (exact id/path/stem O(1) — the same indexed resolver
/// `graph_clusters` trusts) instead of the former `Graph::resolve_target`
/// per-link linear re-scan, and the node lookup is a binary search over the
/// path-sorted nodes (both O(F·log N) class); entries are byte-identical
/// to the pre-index contract for well-formed node paths (a degenerate
/// stem-less path — only reachable through the public `build_graph` API,
/// never `scan_vault` — intentionally follows the indexed resolver's sound
/// behavior).
fn link_integrity_with(
    graph: &Graph,
    files: &[(String, String)],
    trashed: &std::collections::BTreeSet<String>,
    scope: Option<&str>,
) -> LinkIntegrityReport {
    let index = &graph.index;
    // Archived-node paths are config-derived, so the
    // archived classification is an exact membership test against the
    // graph's archived set — never a literal `issues/.archive/` prefix.
    let archived_paths: std::collections::HashSet<&str> = graph
        .archived
        .iter()
        .map(|node| node.path.as_str())
        .collect();
    let mut entries: Vec<LinkIntegrityEntry> = Vec::new();
    for (path, text) in files
        .iter()
        .filter(|(path, _)| scope.is_none_or(|source| source == path))
    {
        // `graph.nodes` is path-sorted (the build_graph/align contract) —
        // the former per-file linear `find` was O(F·N); this is O(log N)
        // per file.
        let Some(node) = graph
            .nodes
            .binary_search_by(|node| node.path.as_str().cmp(path.as_str()))
            .ok()
            .map(|position| &graph.nodes[position])
        else {
            continue;
        };
        let mut occurrences: Vec<(usize, &str, &'static str)> = node
            .links
            .iter()
            .map(|link| (link.start, link.target.as_str(), "wikilink"))
            .chain(
                node.markdown_links
                    .iter()
                    // External URLs and in-document anchors are not vault
                    // refs; anchors are MD051's surface. A destination
                    // outside the content roots and the register is not a
                    // vault link either, so the report skips it — the same
                    // reading the lint and the dangling relation apply.
                    .filter(|link| {
                        !is_external_url(&link.uri)
                            && !link.uri.starts_with('#')
                            && graph.md_link_is_vault_link(path, &link.uri)
                    })
                    .map(|link| (link.start, link.uri.as_str(), "markdown_link")),
            )
            .collect();
        occurrences.sort_by_key(|(start, target, kind)| (*start, *target, *kind));
        entries.extend(occurrences.iter().map(|(start, target, kind)| {
            let (line, column) = line_col_at(text, *start);
            // Wikilinks keep the exact-then-stem-then-id resolution;
            // markdown links resolve strictly relative to the containing
            // file (no stem/root/archived fallbacks).
            let resolved = if *kind == "markdown_link" {
                index.resolve_md_uri(&graph.nodes, path, target)
            } else {
                index.resolve(&graph.nodes, &graph.archived, target)
            };
            let status = match resolved {
                Some(dest) if dest == path.as_str() => LinkIntegrityStatus::SelfLink,
                Some(dest) if archived_paths.contains(dest) => LinkIntegrityStatus::Archived,
                Some(_) => LinkIntegrityStatus::Resolved,
                None if trashed.contains(&normalize_target(target)) => LinkIntegrityStatus::Trash,
                None => LinkIntegrityStatus::Unresolved,
            };
            LinkIntegrityEntry {
                source: path.clone(),
                line,
                column,
                target: (*target).to_string(),
                kind,
                status,
                resolved_to: resolved.map(str::to_string),
            }
        }));
    }
    let count = |wanted: LinkIntegrityStatus| {
        entries
            .iter()
            .filter(|entry| {
                std::mem::discriminant(&entry.status) == std::mem::discriminant(&wanted)
            })
            .count()
    };
    let summary = LinkIntegritySummary {
        total: entries.len(),
        resolved: count(LinkIntegrityStatus::Resolved),
        self_links: count(LinkIntegrityStatus::SelfLink),
        archived: count(LinkIntegrityStatus::Archived),
        unresolved: count(LinkIntegrityStatus::Unresolved),
        trash: count(LinkIntegrityStatus::Trash),
    };
    let truncated = entries.len() > LINK_REPORT_MAX_ENTRIES;
    entries.truncate(LINK_REPORT_MAX_ENTRIES);
    LinkIntegrityReport {
        entries,
        truncated,
        summary,
    }
}

/// 1-based (line, column) of a byte offset — the lint's `line_col`
/// contract (lines are `\n`-counted columns char-counted).
fn line_col_at(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = before
        .rsplit('\n')
        .next()
        .map_or(1, |suffix| suffix.chars().count() + 1);
    (line, column)
}

// ---------------------------------------------------------------------------
// Deterministic vault overview
// ---------------------------------------------------------------------------

/// The orphan/dangling preview cap of the overview (bounded payload).
pub const OVERVIEW_PREVIEW_CAP: usize = 10;

/// The cluster summary cap of the overview (bounded payload).
pub const OVERVIEW_CLUSTER_CAP: usize = 10;

/// The member-preview cap of a single cluster.
pub const OVERVIEW_CLUSTER_MEMBER_CAP: usize = 10;

/// Doc counts split by where each document's metadata lives.
///
/// Both keys are always emitted, including at zero: `frontmatter` counts
/// conformant docs-tree documents, and `register` counts resolvable
/// entries declared in the `managed_paths:` register — the managed
/// documents, meaning declared in `managed_paths:` rather than every
/// document the vault knows about. A stale register entry counts in
/// neither.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct OverviewDocSources {
    /// Conformant docs-tree documents whose metadata is frontmatter.
    pub frontmatter: usize,
    /// Resolvable `managed_paths:` register entries whose metadata is the
    /// register entry.
    pub register: usize,
}

/// The doc-side counts of the overview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct OverviewDocs {
    /// Document count: conformant docs-tree documents plus resolvable
    /// `managed_paths:` register entries.
    pub total: usize,
    /// Counts per doc type — frontmatter `type` for docs-tree documents
    /// and the register-declared type for registered documents — sorted by
    /// count (desc) then name.
    pub by_type: Vec<(String, usize)>,
    /// Counts by metadata source: `frontmatter` for docs-tree documents
    /// and `register` for resolvable `managed_paths:` entries; both keys
    /// are always present.
    pub by_source: OverviewDocSources,
    /// Plain Markdown files under `docs/` that are not nask docs — the
    /// docs-tree unimported count, separate from [`Self::total`].
    pub unimported: usize,
}

/// The issue-side counts of the overview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct OverviewIssues {
    /// Live issue count (across status dirs).
    pub total: usize,
    /// Counts per lifecycle status, sorted by status token.
    pub by_status: Vec<(String, usize)>,
}

/// One top connected component of the vault graph: the
/// deterministic "community summary" — members linked transitively by
/// wikilinks and internal markdown links.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ClusterSummary {
    /// Member count.
    pub size: usize,
    /// Member vault-relative paths, sorted, capped at
    /// [`OVERVIEW_CLUSTER_MEMBER_CAP`].
    pub members: Vec<String>,
    /// Whether the member preview was capped.
    pub members_truncated: bool,
}

/// The deterministic global-sensemaking read of the whole vault
/// — bounded doc-type and issue-status counts, archive,
/// orphan and dangling totals with capped previews, top linked
/// clusters, and the link-integrity summary. No LLM, no embeddings —
/// the counts ARE the summary, derived from the versioned graph/index
/// state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct VaultOverview {
    /// The graph fingerprint version token — stable for the same vault
    /// state; any add/modify/delete/rename/archive-append changes it.
    pub version: String,
    /// Doc-side counts.
    pub docs: OverviewDocs,
    /// Issue-side counts.
    pub issues: OverviewIssues,
    /// Closed-archived issue count.
    pub archived: usize,
    /// Paths of nodes with no outbound and no inbound links.
    pub orphans: usize,
    /// Orphan paths preview (capped at [`OVERVIEW_PREVIEW_CAP`]).
    pub orphan_preview: Vec<String>,
    /// `(source, unresolved target)` pairs, vault-wide.
    pub dangling: usize,
    /// Dangling pairs preview (capped at [`OVERVIEW_PREVIEW_CAP`]).
    pub dangling_preview: Vec<(String, String)>,
    /// The vault-wide link-integrity summary.
    pub link_integrity: LinkIntegritySummary,
    /// Top connected clusters by member count, capped at
    /// [`OVERVIEW_CLUSTER_CAP`].
    pub clusters: Vec<ClusterSummary>,
    /// Whether any preview or the cluster list was capped and the full
    /// set exceeds the payload bounds (explicit, never a silent drop).
    pub preview_truncated: bool,
}

/// Build the deterministic vault overview. The graph
/// portion rides the policy-governed versioned cache
/// ([`build_vault_graph_cached`]); the doc/issue counts come from the
/// canonical listing readers; the version is the graph fingerprint, so
/// an unchanged vault serves an identical overview.
///
/// # Errors
///
/// [`GraphError::Io`] on a listing/scan failure; [`GraphError::Archive`]
/// when the closed archive cannot be read; [`GraphError::Config`] for a
/// malformed `graph.stale_policy`.
pub fn vault_overview(vault: &Vault) -> Result<VaultOverview, GraphError> {
    let cached = build_vault_graph_cached(vault)?;
    let graph = &*cached.graph;
    // The version rides the served artifact: it always matches
    // the graph actually served (including under the `notify` stale-serving
    // policy) and removes the former separate `vault_graph_version` stat
    // scan — one stat walk for the whole overview instead of two.
    let version = cached.staleness.version.clone();

    // Doc counts: the conformant docs-tree listing plus the resolvable
    // `managed_paths:` register entries the listing and graph share. A
    // stale entry counts nowhere; the whole-vault validation reports it.
    let doc_report = crate::doc::list_docs_tree(vault, None)
        .map_err(|error| GraphError::Io(std::io::Error::other(error.to_string())))?;
    let registered = crate::target::resolvable_register_keys(vault);
    let mut type_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for doc in &doc_report.docs {
        let key = doc
            .field_str("type")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        *type_counts.entry(key).or_default() += 1;
    }
    for (_, declared_type) in &registered {
        *type_counts.entry(declared_type.clone()).or_default() += 1;
    }
    let mut by_type: Vec<(String, usize)> = type_counts.into_iter().collect();
    by_type.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let frontmatter = doc_report.docs.len();
    let register = registered.len();
    let docs = OverviewDocs {
        total: frontmatter + register,
        by_type,
        by_source: OverviewDocSources {
            frontmatter,
            register,
        },
        unimported: doc_report.unimported.len(),
    };

    // Issue counts derived from the cached graph's nodes, NOT `list_issues`
    // Each issue node carries its frontmatter
    // `status` (extracted in the same construction pass as the node), the
    // SAME token `list_issues` reports — layout-independent. This kills a
    // 15-20ms separate scan+parse AND stays byte-identical with `list_issues`
    // across the project layout (`issues/<project>/<status>/...` — a
    // path-derived status would report the PROJECT token) and doctor-
    // repairable frontmatter-vs-dir drift (status dir + frontmatter agree)
    // Issue-ness keys on the graph's configured issue-tree
    // prefix, never a literal `issues/` — a custom `paths.issues` layout
    // counts its issues. A node under the issues tree with NO
    // frontmatter status (a stray flat file, or a malformed issue) is
    // skipped: `list_issues` would fail the whole listing on it; the
    // overview tolerates instead.
    let mut status_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut issues_total = 0usize;
    for node in &graph.nodes {
        if graph.node_kind_of(&node.path) != "issue" {
            continue;
        }
        let Some(status) = node.status.as_deref() else {
            continue;
        };
        issues_total += 1;
        *status_counts.entry(status.to_string()).or_default() += 1;
    }
    let issues_summary = OverviewIssues {
        total: issues_total,
        by_status: status_counts.into_iter().collect(),
    };

    // Orphans and dangling (graph-derived, deterministic order).
    let orphans = graph.orphans();
    let orphan_preview: Vec<String> = orphans.iter().take(OVERVIEW_PREVIEW_CAP).cloned().collect();
    let dangling = graph.dangling();
    let dangling_preview: Vec<(String, String)> = dangling
        .iter()
        .take(OVERVIEW_PREVIEW_CAP)
        .cloned()
        .collect();

    // Vault-wide link-integrity summary, co-located onto ONE text scan +
    // the cached graph — the overview avoids link_integrity's second
    // scan+parse+build and per-link
    // linear resolution.
    let files = scan_vault_with_register(vault)?.0;
    let trashed: std::collections::BTreeSet<String> =
        crate::archive::trash_effective_records(vault)?
            .into_iter()
            .map(|record| record.id)
            .collect();
    let integrity = link_integrity_with(graph, &files, &trashed, None);
    let link_integrity = integrity.summary;

    // Top connected clusters.
    let clusters_all = graph_clusters(graph);
    let clusters: Vec<ClusterSummary> = clusters_all
        .iter()
        .take(OVERVIEW_CLUSTER_CAP)
        .cloned()
        .collect();
    let clusters_truncated = clusters_all.len() > clusters.len();

    let preview_truncated = orphans.len() > orphan_preview.len()
        || dangling.len() > dangling_preview.len()
        || clusters_truncated;

    Ok(VaultOverview {
        version,
        docs,
        issues: issues_summary,
        archived: graph.archived.len(),
        orphans: orphans.len(),
        orphan_preview,
        dangling: dangling.len(),
        dangling_preview,
        link_integrity,
        clusters,
        preview_truncated,
    })
}

/// The connected components of a graph, treating every resolved
/// wikilink/markdown-link edge as undirected. Deterministic: each
/// cluster's members are path-sorted and the list is sorted by member
/// count (desc), then by first member path (asc). Public so the scale
/// regression tests can time the hot path directly.
///
/// Cost: nodes are sorted by path with unique
/// paths (`build_graph` contract), so the loop index IS the current
/// node's position — no linear self-locate — and each live target
/// resolves through the internal `NodeIndex` built once per call: exact
/// frontmatter-id / relative-path / file-stem matches are O(1) hash
/// lookups. Exact and id chains therefore cost O(n + E); the rare
/// prefix/suffix slug fallbacks and the archived-id fallback
/// stay linear (they only run on exact misses).
#[must_use]
pub fn graph_clusters(graph: &Graph) -> Vec<ClusterSummary> {
    let n = graph.nodes.len();
    let index = &graph.index;
    let mut parent: Vec<usize> = (0..n).collect();
    for (i, node) in graph.nodes.iter().enumerate() {
        // Work directly on the node in hand (never re-locate it) and
        // resolve each link through the index instead of the linear
        // multi-pass family (`forward_links` → `resolve`).
        for link in &node.links {
            if let Some(target) = index.resolve(&graph.nodes, &graph.archived, &link.target)
                && let Some(j) = index.position_of(target)
            {
                component_union(&mut parent, i, j);
            }
        }
        for link in &node.markdown_links {
            // External URLs never resolve to a live node (their "target"
            // is the URI itself) — skip; the union only joins live nodes.
            if is_external_url(&link.uri) {
                continue;
            }
            if let Some(target) = index.resolve_md_uri(&graph.nodes, &node.path, &link.uri)
                && let Some(j) = index.position_of(target)
            {
                component_union(&mut parent, i, j);
            }
        }
    }
    let mut members: std::collections::BTreeMap<usize, Vec<String>> =
        std::collections::BTreeMap::new();
    for (index, node) in graph.nodes.iter().enumerate() {
        let root = component_root(&parent, index);
        members.entry(root).or_default().push(node.path.clone());
    }
    let mut clusters: Vec<ClusterSummary> = members
        .into_values()
        .map(|mut paths| {
            paths.sort();
            let size = paths.len();
            let members_truncated = paths.len() > OVERVIEW_CLUSTER_MEMBER_CAP;
            paths.truncate(OVERVIEW_CLUSTER_MEMBER_CAP);
            ClusterSummary {
                size,
                members: paths,
                members_truncated,
            }
        })
        .collect();
    clusters.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| a.members.first().cmp(&b.members.first()))
    });
    clusters
}

/// The owned forward-resolution index: precomputed in
/// [`assemble`] alongside the backlink index (same construction lifecycle,
/// rebuilt on EVERY construction path, never lazy).
/// The indexed resolver the graph's O(1) resolution entry points use
/// (`resolve_target`, `resolves`, `dangling_links`, `forward_links`,
/// `link_integrity_with`, `graph_clusters`) so each link pays O(1) hash
/// lookups for the common exact matches instead of the former per-call
/// linear multi-pass family. Owned keys + node POSITIONS (not borrowed
/// paths), so resolution borrows from the caller's node/archived slices
/// per call — what makes it storable on [`Graph`] (a borrowed index cannot
/// borrow its own graph). [`Self::resolve`] mirrors [`Graph::resolve`]
/// (wikilinks) exactly — same pass order (exact frontmatter id, exact
/// relative path, unique exact stem, the slug prefix/suffix guesses only
/// when no node carries the exact stem, then the archived issue id) and
/// first-match-in-path-order precedence, held by `entry.or_insert` during
/// an in-order walk of the path-sorted nodes. An ambiguous exact stem
/// binds nothing and stops the guesses.
/// [`Self::resolve_md_uri`] mirrors [`Graph::resolve_md_uri`] (markdown
/// links) exactly: strict source-relative normalisation then a byte-equal
/// path lookup, with no fallbacks.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GraphIndex {
    /// Live node path → position (the former in-loop binary search).
    by_path: HashMap<String, usize>,
    /// Frontmatter id → position (exact id matches).
    by_id: HashMap<String, usize>,
    /// Relative path without its `.md` suffix → position (exact path
    /// matches, `resolve`'s second pass).
    by_stripped_path: HashMap<String, usize>,
    /// File stem → its single node position, or `None` when several nodes
    /// share the stem. This is the ONLY stem binding: a wikilink's bare
    /// stem resolves through it, the lint legacy-stem classifier reads it
    /// (`Graph::resolve_unique_stem`), and an ambiguous stem binds nothing
    /// so no surface silently picks a candidate.
    by_unique_stem: HashMap<String, Option<usize>>,
    /// `(stem, position)` in path order — the linear slug
    /// prefix/suffix fallback (rare; only runs on exact misses).
    stems: Vec<(String, usize)>,
    /// Archived node id → position in the archived slice (exact id
    /// fallback; resolution returns the archived display path).
    archived: HashMap<String, usize>,
    /// Lowercased file stem → every node path sharing that (case-
    /// insensitive) stem — the map the AMBIGUOUS-WIKILINK lint rule
    /// reads per file in O(targets) instead of rebuilding over all nodes
    /// per file. Derived in the same construction pass.
    stems_ci: HashMap<String, Vec<String>>,
}

impl GraphIndex {
    fn new(nodes: &[GraphNode], archived: &[ArchivedNode]) -> Self {
        let mut by_path = HashMap::with_capacity(nodes.len());
        let mut by_id = HashMap::new();
        let mut by_stripped_path = HashMap::new();
        let mut by_unique_stem: HashMap<String, Option<usize>> = HashMap::new();
        let mut stems = Vec::with_capacity(nodes.len());
        let mut stems_ci: HashMap<String, Vec<String>> = HashMap::new();
        for (index, node) in nodes.iter().enumerate() {
            by_path.entry(node.path.clone()).or_insert(index);
            if let Some(id) = &node.id {
                by_id.entry(id.clone()).or_insert(index);
            }
            if let Some(stripped) = node.path.strip_suffix(".md") {
                by_stripped_path
                    .entry(stripped.to_string())
                    .or_insert(index);
            }
            if let Some(stem) = Path::new(&node.path).file_stem().and_then(|s| s.to_str()) {
                match by_unique_stem.entry(stem.to_string()) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(Some(index));
                    }
                    std::collections::hash_map::Entry::Occupied(mut entry) => {
                        entry.insert(None);
                    }
                }
                stems.push((stem.to_string(), index));
                stems_ci
                    .entry(stem.to_lowercase())
                    .or_default()
                    .push(node.path.clone());
            }
        }
        let archived = archived
            .iter()
            .enumerate()
            .map(|(index, node)| (node.id.clone(), index))
            .collect();
        Self {
            by_path,
            by_id,
            by_stripped_path,
            by_unique_stem,
            stems,
            archived,
            stems_ci,
        }
    }

    /// The live-node position of a resolved target path, or `None` when
    /// the target is not a live node (archived targets, unresolved
    /// internal URIs) — the same membership test the former
    /// `binary_search_by_key` performed.
    fn position_of(&self, path: &str) -> Option<usize> {
        self.by_path.get(path).copied()
    }

    /// Resolve a wikilink target exactly as [`Graph::resolve`] does
    /// (see the type doc for the pass order). The resolved path borrows
    /// the caller's node/archived slices, so the index itself needs no
    /// borrow of the graph it indexes.
    fn resolve<'b>(
        &self,
        nodes: &'b [GraphNode],
        archived: &'b [ArchivedNode],
        target: &str,
    ) -> Option<&'b str> {
        self.resolve_with_class(nodes, archived, target)
            .map(|(path, _class)| path)
    }

    /// [`Self::resolve`] plus the tier that bound the node — the one
    /// implementation of the pass order, so a caller reading the identity
    /// class can never disagree with the resolver about which tier won.
    fn resolve_with_class<'b>(
        &self,
        nodes: &'b [GraphNode],
        archived: &'b [ArchivedNode],
        target: &str,
    ) -> Option<(&'b str, TargetClass)> {
        let normalized = normalize_target(target);
        // Exact frontmatter doc id — the most specific key.
        if let Some(&position) = self.by_id.get(normalized.as_str()) {
            return Some((&nodes[position].path, TargetClass::Id));
        }
        // Exact relative-path match — a path-shaped target only. A bare
        // name belongs to the stem tier: a vault-root node's stripped path
        // carries no separator, and matching one here would let a
        // repository-root register key shadow the stem tier's ambiguity
        // rule for an ordinary `[[README]]`.
        if normalized.contains('/')
            && let Some(&position) = self.by_stripped_path.get(normalized.as_str())
        {
            return Some((&nodes[position].path, TargetClass::Path));
        }
        // Exact stem match (legacy `<ID>.md` or doc stems) — only an
        // UNAMBIGUOUS stem binds. A stem several nodes share names none of
        // them: binding the first in path order would let the graph
        // silently pick a document (and a move rewrite the pick), so the
        // target resolves to nothing here, AMBIGUOUS-WIKILINK reports the
        // candidates, and the slug guesses below are skipped too — a
        // prefix or suffix match past an ambiguous exact stem would be a
        // second guess at the same name. An exact archived id still
        // answers: it is a spelling, not a stem guess.
        let normalized_stem = Path::new(&normalized).file_stem()?.to_str()?;
        match self.by_unique_stem.get(normalized_stem) {
            Some(Some(position)) => return Some((&nodes[*position].path, TargetClass::Stem)),
            Some(None) => {
                return self
                    .archived
                    .get(&normalized)
                    .map(|&position| (archived[position].path.as_str(), TargetClass::Id));
            }
            None => {}
        }
        // Prefix match — the target is an ID prefix of a
        // slug-based filename stem.
        let prefix = format!("{normalized_stem}-");
        for (stem, position) in &self.stems {
            if stem.starts_with(&prefix) {
                return Some((&nodes[*position].path, TargetClass::Stem));
            }
        }
        // Suffix match — the target matches the slug portion.
        let suffix = format!("-{normalized_stem}");
        for (stem, position) in &self.stems {
            if stem.ends_with(&suffix) && *stem != normalized_stem {
                return Some((&nodes[*position].path, TargetClass::Stem));
            }
        }
        // Archive-aware fallback: an issue id resolves to its archived
        // node.
        self.archived
            .get(&normalized)
            .map(|&position| (archived[position].path.as_str(), TargetClass::Id))
    }

    /// Resolve a standard markdown link destination exactly as
    /// [`Graph::resolve_md_uri`] does: strict source-relative
    /// normalisation, then a byte-equal live-path lookup. No stem, slug,
    /// or archived-id fallback; external and non-vault destinations never
    /// resolve.
    fn resolve_md_uri<'b>(
        &self,
        nodes: &'b [GraphNode],
        source: &str,
        uri: &str,
    ) -> Option<&'b str> {
        let normalized = crate::link_form::normalized_md_path(source, uri)?;
        self.by_path
            .get(normalized.as_str())
            .map(|&position| nodes[position].path.as_str())
    }
}

/// Union two components (by root assignment).
const fn component_union(parent: &mut [usize], a: usize, b: usize) {
    let root_a = component_root_mut(parent, a);
    let root_b = component_root_mut(parent, b);
    if root_a != root_b {
        parent[root_a] = root_b;
    }
}
/// Find the component root with path compression.
const fn component_root_mut(parent: &mut [usize], mut index: usize) -> usize {
    let mut root = index;
    while parent[root] != root {
        root = parent[root];
    }
    while parent[index] != index {
        let next = parent[index];
        parent[index] = root;
        index = next;
    }
    root
}

/// Find the component root without compression (read-only; used after
/// all unions are complete).
const fn component_root(parent: &[usize], mut index: usize) -> usize {
    while parent[index] != index {
        index = parent[index];
    }
    index
}

// ---------------------------------------------------------------------------
// Post-rename verification report
// ---------------------------------------------------------------------------

/// The post-rename verification report: identifies every
/// touched file and reports the post-rename parse, lint, and
/// link-integrity verification of the graph-aware rename. The house
/// rule for writes
/// stays: the seam commits the rename only after its plan proves every
/// rewrite lands, and this report is what the operation returns to the
/// caller so the agent ALWAYS sees that the edit "compiled" — the
/// renamed doc re-parses, gains no markdown-lint findings, and every
/// rewritten inbound link resolves.
///
/// Bounded by construction: `touched` is the file inventory (paths
/// only, never bodies), the lint count is a number, and the link
/// counts are integers — no document content, no secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
// The bools are independent wire flags of the report (changed / reparse
// / links-ok / protected / history), not a state machine.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is an independent verification flag on the stable report shape"
)]
pub struct RenameReport {
    /// Whether the rename was not a no-op (`from != to`).
    pub changed: bool,
    /// Vault-relative, `/`-separated paths of every file the rename
    /// touched: the renamed doc at its new path plus every inbound
    /// file whose links were rewritten. Sorted and deduplicated.
    pub touched: Vec<String>,
    /// Whether the renamed doc re-parses as a valid nask doc after the
    /// rename.
    pub reparse_ok: bool,
    /// The lint-finding count of the renamed doc's resulting text
    /// (deterministic, bounded). A clean doc reports `0`.
    pub new_lint_findings: usize,
    /// Inbound files the report verified resolve back to the renamed
    /// document after the move. A file is counted once however many
    /// references it carries: the report's subject is the transaction's
    /// covered files, not the references inside them.
    ///
    /// The moved document's own forward references are counted in neither
    /// direction: they are the move's second subject, proven by the
    /// pre-commit gate, and a move that could not reconcile one of them
    /// names the document in [`unresolved`](Self::unresolved) instead.
    pub files_resolved: usize,
    /// The number of files in [`unresolved`](Self::unresolved): covered
    /// files that carry a reference the move could not reconcile. A
    /// non-zero count fails the operation report
    /// (`all_resolved: false`).
    pub files_unresolved: usize,
    /// The vault-relative paths counted by `files_unresolved`, sorted: the
    /// files the caller must look at. Empty when every covered file
    /// resolves.
    ///
    /// An entry is either an inbound file still naming the document's
    /// previous path through a reference the move may never rewrite (one
    /// inside a managed History or Comments span), or — at its
    /// **destination** — the moved document itself, when a forward
    /// destination the move could not rewrite would no longer name the
    /// file it named before the move. The directory is therefore not a
    /// reliable discriminator: compare against the report's own document
    /// path. Each protected entry was confirmed against the file's current
    /// bytes at emission ("discovered at scan, confirmed at emission"), so
    /// a reference that disappeared before the report was assembled is not
    /// listed.
    pub unresolved: Vec<String>,
    /// `files_unresolved == 0` and `verification_incomplete.is_none()`: a
    /// degraded verification is still false, with both lists empty. It
    /// states exactly those two facts — never that a protected reference
    /// was repaired.
    pub all_resolved: bool,
    /// The forward destinations the move wrote whose targets could not be
    /// re-confirmed after the commit: `<vault-relative target>: <reason>`
    /// entries, sorted by the plan's target order. The pre-commit
    /// revalidation runs under the holds; this is its post-commit twin, so
    /// a target an unkeyed writer relocated in the window is reported
    /// rather than claimed clean.
    ///
    /// A non-empty list means the moved document, at its destination,
    /// carries a destination that no longer resolves: the document is
    /// named in [`unresolved`](Self::unresolved) and `all_resolved` is
    /// false. Empty on every move whose targets held, and on a caller
    /// reporting a move whose transaction carried none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_forward_targets: Vec<String>,
    /// Whether a managed writer ran for at least one file the move
    /// rewrote — a nask doc or a live issue, whose auto-managed frontmatter
    /// fields and History that writer owns.
    ///
    /// The name records the field's history and is narrower than it reads:
    /// it does **not** say that protected content was touched. A reference
    /// inside a managed History or Comments span is never rewritten, so no
    /// value of this flag describes such content as edited. `true` means a
    /// rewrite went through the managed writer; `false` means every
    /// rewrite changed link bytes in plain Markdown alone. The wire name
    /// is unchanged.
    pub protected_touched: bool,
    /// Whether the renamed document's body gained a `## History` entry,
    /// counted on the file before and after the transaction: the writer's
    /// observed effect. A self-referencing document is rewritten through
    /// the managed path, and that path appends an entry only when the
    /// document's type manages the section — an ordinary inbound-only
    /// rename and a history-disabled type both report `false`.
    pub history_appended: bool,
    /// Why the report's own verification could not be completed, when it
    /// could not: the renamed document was unreadable, or the vault graph
    /// could not be built. The move itself is unaffected — it committed
    /// before this report was assembled — so the report is still returned,
    /// degraded, and `all_resolved` is `false`.
    ///
    /// When this is `Some`, `reparse_ok`, `new_lint_findings` and
    /// `history_appended` carry their neutral values (respectively `false`,
    /// `0`, `false`) rather than observations, and `files_resolved` counts
    /// nothing: a file the report could not check is never reported as
    /// verified.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_incomplete: Option<String>,
}

/// The transaction's own account of a move, as the report reads it.
///
/// The set is the move's, never a second graph snapshot: `rewritten` is
/// what the plan changed, `skipped` is what it deliberately left as written
/// (the protected class), and `managed_write` states whether any rewrite
/// went through the managed writer.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenameCoverage<'a> {
    /// The vault-relative paths the move rewrote.
    pub rewritten: &'a [String],
    /// The vault-relative protected account the transaction carried out:
    /// every path carrying a reference the move may not rewrite — one
    /// inside a managed History or Comments span, inbound or in the moved
    /// body itself. These are candidates — the report confirms each once
    /// at emission, so one whose reference disappeared is not named. The
    /// moved document is named here at its OLD path; the report emits it
    /// at its destination.
    pub skipped: &'a [String],
    /// Whether any rewrite ran through the managed writer (a nask doc or a
    /// live issue).
    pub managed_write: bool,
    /// The register view the move's transaction answered from, when the
    /// caller carried it out. The protected account confirms its candidates
    /// against this snapshot instead of reading `nask.yaml` again, so one
    /// command reads the register exactly once (a registered-file rename
    /// refreshes the snapshot once after its register rewrite and reports
    /// the post-rewrite view). `None` — a caller reporting on a move it did
    /// not run — makes the account load its own.
    pub register: Option<&'a crate::target::RegisterSnapshot>,
    /// The forward destinations the move could not re-confirm after the
    /// commit: `<vault-relative target>: <reason>` entries, from the
    /// transaction's post-commit reconciliation. A non-empty list makes the
    /// report unresolved and names the moved document at its destination —
    /// it is the file whose destination no longer resolves.
    pub stale_forward_targets: &'a [String],
}

impl<'a> RenameCoverage<'a> {
    /// A coverage of rewritten files only, with no protected class — the
    /// shape a caller that only repoints links produces.
    #[must_use]
    pub const fn rewritten_only(rewritten: &'a [String]) -> Self {
        Self {
            rewritten,
            skipped: &[],
            managed_write: false,
            register: None,
            stale_forward_targets: &[],
        }
    }
}

/// Build the post-move verification report. Both moves route through it —
/// the rename ([`crate::doc::doc_rename_checked_reporting`]) and the
/// category relocation (the element pipeline's `category_set`). Call
/// AFTER the move seam returns: `from`/`to` are the pre/post paths,
/// `coverage` is the transaction's own account of what it rewrote and
/// what it deliberately left as written (the plan's protected class),
/// taken from the transaction itself rather than from a second graph
/// snapshot, and `pre_text` is the moved document's text BEFORE the move
/// (the caller captures it when it reads the doc to resolve
/// `from`/validate the version) — the lint figure is its true-delta
/// baseline.
///
/// The moved document is never counted as its own rewritten inbound
/// file, in either spelling: a self-linking document is part of the plan's
/// covered set, and the pre-commit coverage check is where that entry is
/// proven. A skipped (protected) path IS counted among the unresolved
/// files: its reference is verbatim content the move may not rewrite, so
/// it can be left dangling — reporting it is the point.
///
/// The protected account's as-of contract is **discovered at scan,
/// confirmed at emission**: the plan names the candidates the graph scan
/// found, and this function re-reads each one exactly once — after every
/// lock the move held has been released — so a candidate whose reference
/// disappeared before emission is not named. A reference added after the
/// scan is not discovered; that bound is deliberate, and it is what keeps
/// the account's cost proportional to the candidate count instead of the
/// vault's node count.
///
/// The link check uses a FRESH graph (never the cache — post-mutation
/// state). Archived nodes' links are frozen records and are never
/// part of the rewritten set, so unresolved links of archived records
/// do not fail the report (a move cannot repair history).
///
/// The report is total: a step that cannot complete degrades it through
/// `verification_incomplete` instead of failing a move that committed.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "one linear assembly: coverage, lint delta, link account, invariant"
)]
pub fn rename_report(
    vault: &Vault,
    from: &Path,
    to: &Path,
    coverage: RenameCoverage<'_>,
    pre_text: &str,
) -> RenameReport {
    let mut incomplete: Option<String> = None;
    // Both sides are the graph's addresses, not whatever spelling the caller
    // holds: the transport reads the document by its resolved write path
    // while the move reports the walked one, so a report that took the `from`
    // side as given would compare two spellings of one document — naming a
    // path the vault no longer holds, counting the moved document as its own
    // inbound file, and looking its protected references up at a file that
    // does not exist.
    let from_rel = crate::doc::graph_address(vault, from);
    let to_rel = crate::doc::graph_address(vault, to);
    let changed = from_rel != to_rel;

    // The moved document is reported at its NEW path. Its own body may be
    // in the covered set (a self-linking document is rewritten by the
    // move), but the file the caller reads afterwards is `to_rel`, so the
    // old spelling is not a touched file.
    let mut touched: Vec<String> = coverage
        .rewritten
        .iter()
        .filter(|path| path.as_str() != from_rel)
        .cloned()
        .collect();
    touched.push(to_rel.clone());
    touched.sort();
    touched.dedup();

    // Parse + lint of the renamed doc. `new_lint_findings`
    // is the TRUE delta the rename introduced (post - pre, the same
    // shape the unified seam uses) — a rename never edits the
    // body, so a pre-dirty doc's PRE-EXISTING findings are never
    // relabeled "new". `pre_text` is the doc's text before the move.
    // The report's own enrichment is best effort: a document that landed
    // but cannot be read, or a graph that cannot be built, degrades the
    // report through `verification_incomplete` instead of failing an
    // operation that already committed.
    let text = match fs::read_to_string(to) {
        Ok(text) => Some(text),
        Err(error) => {
            incomplete = Some(format!(
                "the renamed document could not be read for verification: {error}"
            ));
            None
        }
    };
    let (reparse_ok, new_lint_findings, history_appended) = match &text {
        Some(text) => {
            // Resolve through the path the caller holds (the absolute
            // `to`), not the vault-relative key: under a custom
            // `paths.docs` the relative key is re-joined onto the docs
            // root and never resolves.
            // The reparse question is the doc question, so it resolves like
            // one — through the move's snapshot when the caller carried it.
            let reparse_ok = match coverage.register {
                Some(register) => {
                    crate::doc::read_doc_with(vault, &to.display().to_string(), register).is_ok()
                }
                None => crate::doc::read_doc(vault, &to.display().to_string()).is_ok(),
            };
            let rules = crate::lint::MarkdownRules::default();
            let baseline = crate::lint::lint_markdown(pre_text, &rules);
            let findings = crate::lint::lint_markdown(text, &rules);
            let new_lint_findings =
                crate::edit_batch::new_lint_findings(&baseline, &findings).len();
            let history_appended = crate::edit_batch::history_entry_count(text)
                > crate::edit_batch::history_entry_count(pre_text);
            (reparse_ok, new_lint_findings, history_appended)
        }
        None => (false, 0, false),
    };

    // Link verification of the RENAME: every live inbound file must
    // resolve back to the renamed doc after the rewrite. The renamed
    // doc's OWN forward links are pre-existing content (reported by
    // `new_lint_findings`/link-integrity surfaces), not a rename
    // failure — the fail condition is the AC's "unresolved INBOUND
    // references".
    // The report's own graph answers its register question from the move's
    // snapshot when the caller carried one out: the command's single read
    // covers this build too.
    let graph = match build_vault_graph_with_register(vault, coverage.register) {
        Ok(graph) => Some(graph),
        Err(error) => {
            let reason = format!(
                "the vault graph could not be built, so the inbound files were not verified: {error}"
            );
            incomplete = Some(match incomplete {
                Some(previous) => format!("{previous}; {reason}"),
                None => reason,
            });
            None
        }
    };
    let mut files_resolved = 0usize;
    let mut unresolved: Vec<String> = Vec::new();
    // Nothing could be verified when the graph is absent. Unverified is not
    // unresolved: the two fields say what was OBSERVED, so a file the report
    // could not check is neither counted as resolved nor named as stale —
    // the `verification_incomplete` reason carries that fact alone.
    if let Some(graph) = &graph {
        {
            let live_nodes: std::collections::BTreeSet<&str> =
                graph.nodes.iter().map(|node| node.path.as_str()).collect();
            let backlinks = graph.backlinks(&to_rel);
            for path in coverage.rewritten {
                if *path == to_rel || *path == from_rel {
                    // The reporting rule: the renamed document is not its
                    // own inbound file, in either spelling. Its body may
                    // carry the move's rewrite (the planner includes a live
                    // self-edge), and the pre-commit coverage check is
                    // where that entry is proven — never this backlink
                    // count, which excludes the self-edge by design.
                    continue;
                }
                if !live_nodes.contains(path.as_str()) {
                    // Archived or vanished files were not (or cannot be)
                    // rewritten; they are history, not a repair.
                    continue;
                }
                if backlinks.contains(path) {
                    files_resolved += 1;
                } else {
                    unresolved.push(path.clone());
                }
            }
        }
    }
    // The plan's protected account: a reference inside a managed History
    // or Comments span is verbatim tool-owned content the move may not
    // rewrite, so the file keeps the reference it had. The candidates are
    // revalidated ONCE here — after every lock the move held is released —
    // so a reference removed before emission is not named, and the cost is
    // bounded by the candidate count rather than the node count. A
    // candidate that is the moved document itself is reported at its
    // destination: the file travels and its protected destination does
    // not.
    let confirmed: Vec<String> = match &graph {
        Some(graph) => crate::doc::confirm_protected_candidates(
            vault,
            graph,
            &from_rel,
            &to_rel,
            coverage.skipped,
            coverage.register,
        ),
        // No graph, no confirmation: an unconfirmed candidate is not named
        // (the same unverified-is-not-unresolved rule as the rewritten set).
        None => Vec::new(),
    };
    for path in confirmed {
        if !unresolved.contains(&path) {
            unresolved.push(path);
        }
    }
    // The transaction's post-commit reconciliation: a forward destination
    // whose target an unkeyed writer relocated after the pre-commit check
    // leaves the moved document carrying a destination that no longer
    // resolves. The moved document is named at its destination — that is
    // the file the caller reads and re-plans — and the target and reason
    // travel in their own field so the notice can name them.
    if !coverage.stale_forward_targets.is_empty() && !unresolved.contains(&to_rel) {
        unresolved.push(to_rel);
    }
    unresolved.sort();
    let files_unresolved = unresolved.len();
    // The invariant: a report that could not finish its own verification
    // never claims the inbound references resolved.
    let all_resolved = files_unresolved == 0 && incomplete.is_none();

    RenameReport {
        changed,
        touched,
        reparse_ok,
        new_lint_findings,
        files_resolved,
        files_unresolved,
        unresolved,
        all_resolved,
        stale_forward_targets: coverage.stale_forward_targets.to_vec(),
        protected_touched: coverage.managed_write,
        history_appended,
        verification_incomplete: incomplete,
    }
}

/// The post-commit notice for a report that did not come back clean, or
/// `None` when every planned inbound file was verified and resolves.
///
/// A failure here is a contract violation, not a partly-applied rename:
/// the plan's coverage and destination checks ran before the move
/// committed. The notice therefore never claims the rename failed. It has
/// four shapes, and each says only what the report observed:
///
/// - a forward destination that no longer resolves: the document's new
///   path plus the target and the reason, with the re-read-and-retry
///   guidance;
/// - stale files present: the document's new path plus the files that were
///   observed still carrying a reference the move could not rewrite — the
///   list may name the moved document itself, at its destination;
/// - verification incomplete and nothing observed unresolved: the
///   document's path plus the reason verification could not finish — no
///   stale-file claim, no empty list;
/// - the move changed nothing: the no-op is named and no commit is
///   claimed.
///
/// `to` is the document's post-rename path; the notice renders it
/// vault-relative.
#[must_use]
pub fn rename_verification_notice(
    vault: &Vault,
    to: &Path,
    report: &RenameReport,
) -> Option<String> {
    verification_notice(vault, "rename", to, report)
}

/// [`rename_verification_notice`] for a category relocation: the same
/// contract and the same account, with the move named as what the caller
/// ran.
#[must_use]
pub fn move_verification_notice(vault: &Vault, to: &Path, report: &RenameReport) -> Option<String> {
    verification_notice(vault, "move", to, report)
}

/// The notice for a report that did not come back clean, or `None` when
/// every planned inbound file was verified and resolves. `verb` names the
/// move the caller ran. See [`rename_verification_notice`] for the four
/// shapes.
fn verification_notice(
    vault: &Vault,
    verb: &str,
    to: &Path,
    report: &RenameReport,
) -> Option<String> {
    if report.all_resolved {
        return None;
    }
    let to = vault_relative_path(vault, to);
    let outcome = if report.changed {
        format!("the {verb} committed: the document is at {to}")
    } else {
        format!("the {verb} made no change: the document is at {to}")
    };
    if !report.stale_forward_targets.is_empty() {
        return Some(format!(
            "{outcome}; these forward destinations no longer resolve: {} — re-read the document \
             and retry",
            report.stale_forward_targets.join(", ")
        ));
    }
    if !report.unresolved.is_empty() {
        return Some(format!(
            "{outcome}; these files still carry a reference the move could not rewrite: {}",
            report.unresolved.join(", ")
        ));
    }
    match &report.verification_incomplete {
        Some(reason) => Some(format!(
            "{outcome}; the verification could not be completed: {reason}"
        )),
        // Unreachable by the `all_resolved` invariant; stated rather than
        // asserted so a report can never claim a clean move silently.
        None => Some(format!("{outcome}; the inbound files were not verified")),
    }
}

/// The vault-relative, `/`-separated path of a file (the form
/// [`Graph`] node paths use), for a path inside the vault. The one
/// shared projection every result surface uses for target paths; a path
/// outside the vault is returned as given.
#[must_use]
pub fn vault_relative_path(vault: &Vault, path: &Path) -> String {
    vault_relative_from_root(&vault.root, path)
}

/// [`vault_relative_path`] against an already-known vault root.
///
/// A path inside the vault is stripped against `root`; when the direct
/// strip misses, the canonical root is tried as well, so a canonical
/// target path under a symlinked vault root still projects. An
/// out-of-vault path passes through as given.
#[must_use]
pub(crate) fn vault_relative_from_root(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).ok().or_else(|| {
        let canonical_root = std::fs::canonicalize(root).ok()?;
        path.strip_prefix(&canonical_root).ok()
    });
    match relative {
        Some(relative) => relative
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/"),
        None => path.to_string_lossy().into_owned(),
    }
}

/// Build a graph from `(relative path, full text)` pairs, the same
/// contract [`scan_vault`] feeds [`build_vault_graph`]. Nodes are
/// path-sorted; archived nodes are attached separately
/// ([`Graph::with_archived`]). The content-root prefixes default to
/// `docs`/`issues` — vault-aware builders use `build_graph_with_roots`
/// so a custom `paths:` layout classifies its links and nodes correctly.
#[must_use]
pub fn build_graph(files: &[(String, String)]) -> Graph {
    build_graph_with_roots(
        files,
        DEFAULT_DOCS_ROOT.to_string(),
        DEFAULT_ISSUE_ROOT.to_string(),
        &[],
    )
}

/// [`build_graph`] with explicit configured content-root prefixes — the
/// vault-aware link-classification and node-kind keys — and the register's
/// resolvable `(key, declared type)` entries, which give a registered node
/// its declared type and join the content roots for link classification.
fn build_graph_with_roots(
    files: &[(String, String)],
    docs_root: String,
    issue_root: String,
    registered: &[(String, String)],
) -> Graph {
    let declared: HashMap<&str, &str> = registered
        .iter()
        .map(|(key, declared_type)| (key.as_str(), declared_type.as_str()))
        .collect();
    let mut nodes: Vec<GraphNode> = files
        .iter()
        .map(|(path, text)| {
            graph_node(
                path,
                text,
                &docs_root,
                &issue_root,
                declared.get(path.as_str()).copied(),
            )
        })
        .collect();
    nodes.sort_by(|a, b| a.path.cmp(&b.path));
    assemble(
        nodes,
        Vec::new(),
        docs_root,
        issue_root,
        registered.iter().map(|(key, _)| key.clone()).collect(),
    )
}

/// Assemble a [`Graph`] from its parts, deriving the precomputed backlink
/// index AND the forward-resolution index in the
/// same construction pass — the single construction point for the full
/// build, the incremental alignment, and post-construction archive
/// attachment, so BOTH indexes are always the derived state of
/// `nodes` + `archived` and stay consistent with the cache lifecycle that
/// rebuilds/re-aligns the graph (the in-construction lifecycle rule;
/// never lazy).
fn assemble(
    nodes: Vec<GraphNode>,
    archived: Vec<ArchivedNode>,
    docs_root: String,
    issue_root: String,
    registered: Vec<String>,
) -> Graph {
    let index = GraphIndex::new(&nodes, &archived);
    let backlinks = derive_backlinks(&index, &nodes, &archived);
    Graph {
        nodes,
        archived,
        backlinks,
        index,
        docs_root,
        issue_root,
        registered,
    }
}

/// Derive the backlink index: resolved target node path → sorted,
/// deduplicated source node paths (live + archived) whose wikilinks or
/// internal markdown links resolve to it. One O(E) resolution pass over
/// all links through the freshly-built [`GraphIndex`] (exact id/path/stem
/// matches are O(1) hash lookups; the rare slug fallbacks stay
/// linear on exact misses) — the same resolver [`graph_clusters`] trusts.
/// Self-edges are recorded in the map (they are part of the raw
/// adjacency; the public [`Graph::backlinks`] filters them, and the
/// orphan check on a linkless node never sees one). Deterministic: each
/// value list is sorted then deduplicated, so `orphans()`/`backlinks()`
/// produce byte-identical results to the pre-index re-resolution.
fn derive_backlinks(
    index: &GraphIndex,
    nodes: &[GraphNode],
    archived: &[ArchivedNode],
) -> HashMap<String, Vec<String>> {
    let mut raw: HashMap<&str, Vec<&str>> = HashMap::new();
    for node in nodes {
        for link in &node.links {
            if let Some(target) = index.resolve(nodes, archived, &link.target) {
                raw.entry(target).or_default().push(node.path.as_str());
            }
        }
        for link in &node.markdown_links {
            if let Some(target) = index.resolve_md_uri(nodes, &node.path, &link.uri) {
                raw.entry(target).or_default().push(node.path.as_str());
            }
        }
    }
    for node in archived {
        for link in &node.links {
            if let Some(target) = index.resolve(nodes, archived, &link.target) {
                raw.entry(target).or_default().push(node.path.as_str());
            }
        }
        for link in &node.markdown_links {
            if let Some(target) = index.resolve_md_uri(nodes, &node.path, &link.uri) {
                raw.entry(target).or_default().push(node.path.as_str());
            }
        }
    }
    raw.into_iter()
        .map(|(target, mut sources)| {
            sources.sort_unstable();
            sources.dedup();
            (
                target.to_string(),
                sources.into_iter().map(str::to_string).collect(),
            )
        })
        .collect()
}

/// The [`GraphNode`] for one file — the single node-builder the full
/// build and the per-file incremental cells share, so both
/// paths produce byte-identical nodes for the same `(path, text)` and
/// content roots.
///
/// A managed `## Comments` span is masked before extraction: a comment
/// body is raw markdown under element headings, and its links are comment
/// content, never graph edges. The mask preserves byte offsets, so the
/// positions the extraction reports for every other link stay valid in
/// the original text.
#[must_use]
fn graph_node(
    path: &str,
    text: &str,
    docs_root: &str,
    issue_root: &str,
    declared_type: Option<&str>,
) -> GraphNode {
    let span = managed_comments_span_range(path, text, docs_root, issue_root);
    let masked = span.map(|(start, end)| mask_span_content(text, start, end));
    let body = masked.as_deref().unwrap_or(text);
    // The mask hides the span's references from the edges, and a move's
    // protected-reference account reads them from here: the extractors run
    // once more over the original text, and the span range keeps exactly
    // the references the mask removed. Offsets stay in original-text
    // coordinates, like every other extracted link's.
    let (masked_links, masked_markdown_links) = span.map_or_else(
        || (Vec::new(), Vec::new()),
        |(start, end)| {
            let in_span = |link_start: usize, link_end: usize| link_start < end && start < link_end;
            (
                extract_wikilinks(text)
                    .into_iter()
                    .filter(|link| in_span(link.start, link.end))
                    .collect(),
                extract_markdown_links(text)
                    .into_iter()
                    .filter(|link| in_span(link.start, link.end))
                    .collect(),
            )
        },
    );
    // A registered file's identity is its register entry: the entry carries
    // the type, and the file's own frontmatter is not the identity — a
    // stale block (a loader finding) contributes no id, status or traversal
    // edge. A docs-tree file keeps its frontmatter fields; an issue node
    // names no doc type.
    let registered = declared_type.is_some();
    GraphNode {
        path: path.to_string(),
        id: if registered { None } else { extract_id(text) },
        title: extract_title(path, text),
        doc_type: declared_type.map(str::to_string).or_else(|| {
            under_root(path, docs_root)
                .then(|| extract_frontmatter_str(text, "type"))
                .flatten()
        }),
        links: extract_wikilinks(body),
        markdown_links: extract_markdown_links(body),
        masked_links,
        masked_markdown_links,
        related_issues: frontmatter_edges(registered, text, "related_issues"),
        supersedes: frontmatter_edges(registered, text, "supersedes"),
        blocked_by: frontmatter_edges(registered, text, "blocked_by"),
        blocks: frontmatter_edges(registered, text, "blocks"),
        status: if registered {
            None
        } else {
            extract_frontmatter_str(text, "status")
        },
    }
}

/// A node's frontmatter traversal-edge list: empty for a registered file,
/// whose register entry is its identity and whose frontmatter (a loader
/// finding when present) contributes no edge.
fn frontmatter_edges(registered: bool, text: &str, key: &str) -> Vec<String> {
    if registered {
        Vec::new()
    } else {
        extract_frontmatter_list(text, key)
    }
}

/// The comments-span mask of one scanned file, `None` when the file owns
/// no managed span or carries none. The ownership test answers the same
/// question as the resolver's protection context from the graph's own
/// inputs: only a managed entity (a nask doc under the docs root, a live
/// issue under the issues root) owns a tool-written thread, so a file the
/// resolver refuses or calls plain — a `templates`-tree path, plain
/// Markdown — keeps its user `## Comments` links in the graph. The native lint's link checks read this same mask,
/// so the graph and the lint scope the span through one classification.
/// Pure in
/// `(path, text, roots)`: the full build and the per-file incremental
/// cells must agree byte-for-byte, and a `paths:` change alters the
/// scanned set, so the cache version moves with it.
#[must_use]
pub(crate) fn mask_managed_comments_span(
    path: &str,
    text: &str,
    docs_root: &str,
    issue_root: &str,
) -> Option<String> {
    let (start, end) = managed_comments_span_range(path, text, docs_root, issue_root)?;
    Some(mask_span_content(text, start, end))
}

/// The byte range a managed `## Comments` span occupies in `text`, `None`
/// when the file owns no managed span or carries none — the range form the
/// node builder needs to retain the references the mask hides.
#[must_use]
fn managed_comments_span_range(
    path: &str,
    text: &str,
    docs_root: &str,
    issue_root: &str,
) -> Option<(usize, usize)> {
    if !manages_comments_span(path, text, docs_root, issue_root) {
        return None;
    }
    crate::comment::comments_span(text)
}

/// Whether a file owns a managed `## Comments` span: it parses as a
/// managed entity — a live issue under the issues root (the resolver's
/// own test) or a nask doc under the docs root (frontmatter carrying the
/// doc marker fields) — and its path is one the resolver serves at all:
/// a path inside one of the storage trees ([`crate::storage`]) is refused
/// by the resolver's storage-path guard, so no tool-written thread can
/// exist there and its user `## Comments` content stays ordinary. The
/// storage question is the shared predicate in the scan-key spelling, so
/// the issues tree's own `templates/` directory is not storage and a
/// thread that moved there stays masked.
///
/// The doc side reads the doc classification rule's field half
/// ([`crate::doc::nask_doc_problem`]) against the compiled built-in
/// manifest; the vault's `doc_types:` overrides are outside this pure
/// seam (`.nask/nask.yaml` is not in the cache fingerprint), so a
/// marker-complete file that only fails schema validation is masked —
/// the deliberate approximation boundary.
#[must_use]
fn manages_comments_span(path: &str, text: &str, docs_root: &str, issue_root: &str) -> bool {
    if crate::storage::StorageRoots::for_scan_keys(docs_root, issue_root)
        .is_storage(Path::new(path))
    {
        return false;
    }
    (under_root(path, issue_root) && crate::issue::parse_issue(path, text).is_ok())
        || (under_root(path, docs_root) && frontmatter_has_doc_markers(text))
}

/// Whether a node path lies under a content root — the `/`-separated key
/// convention [`scan_vault`] builds (a root configured outside the vault
/// is an absolute path there too), with the separator guard so a sibling
/// directory sharing a prefix (`issues-old/`) never matches.
#[must_use]
fn under_root(path: &str, root: &str) -> bool {
    path.strip_prefix(root)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether a file's frontmatter carries the nask-doc marker fields: the
/// mandatory `type` plus the tool-maintained auto fields (`id`,
/// `created`, `updated`) and `title` where the declared type requires
/// it, each a non-empty string. A file without them is not nask-shaped —
/// it is a plain file, and its user sections stay content.
///
/// The `title` requirement mirrors the doc classification rule
/// ([`crate::doc::nask_doc_problem`]'s field half) against the compiled
/// built-in manifest: the built-in `raw` caliber declares `title`
/// optional, so a title-less raw doc classifies as nask-shaped exactly
/// as the resolver serves it; an unknown declared type stays
/// title-required. The vault's `doc_types:` overrides are unreachable
/// from this seam (`.nask/nask.yaml` is not in the cache fingerprint):
/// an override that flips a built-in type's `title` kind classifies by
/// the built-in answer here — the recorded residual a future
/// schema-aware seam changes deliberately.
#[must_use]
fn frontmatter_has_doc_markers(text: &str) -> bool {
    let (frontmatter, _) = split_frontmatter(text).unwrap_or(("", text));
    let Ok(yaml) = serde_yaml::from_str::<serde_yaml::Mapping>(frontmatter) else {
        return false;
    };
    let present = |key: &str| {
        yaml.get(Value::String(key.to_string()))
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    };
    if !["type", "id", "created", "updated"]
        .iter()
        .all(|key| present(key))
    {
        return false;
    }
    if present("title") {
        return true;
    }
    let declared = yaml
        .get(Value::String("type".to_string()))
        .and_then(Value::as_str)
        .unwrap_or("");
    !builtin_title_required(declared)
}

/// Whether the compiled built-in manifest requires `title` for
/// `declared` — the doc classification rule's expression
/// ([`crate::doc::nask_doc_problem`]'s field half) applied to the
/// built-in manifest alone: an unknown declared type stays
/// title-required.
#[must_use]
fn builtin_title_required(declared: &str) -> bool {
    cached_builtin_schema()
        .doc_types
        .get(declared)
        .is_none_or(|doc_type| {
            doc_type
                .fields
                .get("title")
                .is_none_or(|spec| spec.kind == crate::schema::FieldKind::Mandatory)
        })
}

/// The compiled built-in manifest, parsed once for this process: the
/// marker test's schema authority (the vault's `doc_types:` overrides
/// are not reachable from this seam).
fn cached_builtin_schema() -> &'static crate::schema::DocSchema {
    static SCHEMA: LazyLock<crate::schema::DocSchema> =
        LazyLock::new(crate::schema::builtin_schema);
    &SCHEMA
}

/// The text with a span's bytes space-masked: every byte inside
/// `start..end` except newlines becomes a space, so byte offsets and line
/// numbers outside the span are unchanged (the mask shape
/// [`crate::parse::strip_code`] and [`crate::parse::strip_html_comments`]
/// use). Extraction over the masked text sees no link inside the span,
/// while every offset it does report still maps to the original text.
#[must_use]
fn mask_span_content(text: &str, start: usize, end: usize) -> String {
    let mut masked = String::with_capacity(text.len());
    masked.push_str(&text[..start]);
    for character in text[start..end].chars() {
        if matches!(character, '\n' | '\r') {
            masked.push(character);
        } else {
            masked.extend(std::iter::repeat_n(' ', character.len_utf8()));
        }
    }
    masked.push_str(&text[end..]);
    masked
}

/// A frontmatter string-list field of one file's content (absent or
/// non-list → empty) — the extraction the traversal edges ride on.
#[must_use]
fn extract_frontmatter_list(text: &str, key: &str) -> Vec<String> {
    let (frontmatter, _) = split_frontmatter(text).unwrap_or(("", text));
    serde_yaml::from_str::<serde_yaml::Mapping>(frontmatter)
        .ok()
        .and_then(|yaml| match yaml.get(Value::String(key.to_string())) {
            Some(Value::Sequence(items)) => Some(
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

/// A frontmatter string field of one file's content (absent, empty, or
/// non-string → `None`) — the scalar twin of
/// [`extract_frontmatter_list`]. `GraphNode.status` rides it.
#[must_use]
fn extract_frontmatter_str(text: &str, key: &str) -> Option<String> {
    let (frontmatter, _) = split_frontmatter(text).unwrap_or(("", text));
    serde_yaml::from_str::<serde_yaml::Mapping>(frontmatter)
        .ok()
        .and_then(|yaml| match yaml.get(Value::String(key.to_string())) {
            Some(Value::String(value)) if !value.trim().is_empty() => Some(value.clone()),
            _ => None,
        })
}

/// Build the full vault graph: live markdown nodes — the docs and issues
/// trees plus the register's resolved file list — and closed-archived
/// issue nodes hydrated from `closed.jsonl` (deleted records are not
/// nodes — refs to them lint as dangling). Use everywhere the graph
/// backs a vault-level report (lint, `doc links`, MCP) so issue refs
/// keep resolving after compaction.
///
/// # Errors
///
/// [`GraphError::Io`] when the vault scan fails; [`GraphError::Archive`]
/// when the closed archive cannot be read.
pub fn build_vault_graph(vault: &Vault) -> Result<Graph, GraphError> {
    build_vault_graph_with_register(vault, None)
}

/// [`build_vault_graph`] with the caller's register snapshot: the scan's
/// register enumeration is answered from it, so a command that already read
/// `nask.yaml` once does not read it again here. `None` reads the register
/// once for this build (the [`build_vault_graph`] behaviour).
///
/// # Errors
///
/// The errors of [`build_vault_graph`].
pub fn build_vault_graph_with_register(
    vault: &Vault,
    register: Option<&crate::target::RegisterSnapshot>,
) -> Result<Graph, GraphError> {
    let (files, registered) = scan_vault_with_register_and(vault, register)?;
    let archived = crate::archive::closed_effective_records(vault)?
        .into_iter()
        .map(|record| ArchivedNode::from_issue(vault, &record))
        .collect();
    let (docs_root, issue_root) = content_roots(vault)?;
    Ok(build_graph_with_roots(&files, docs_root, issue_root, &registered).with_archived(archived))
}

impl Graph {
    /// Replace the archived nodes of this graph, rebuilding the backlink
    /// index in the same pass: archived nodes' links are
    /// backlinks too, so the derived index must match the new
    /// `nodes` + `archived` state exactly. The configured content-root
    /// prefixes ride through unchanged.
    #[must_use]
    pub fn with_archived(self, archived: Vec<ArchivedNode>) -> Self {
        let Graph {
            nodes,
            docs_root,
            issue_root,
            registered,
            ..
        } = self;
        assemble(nodes, archived, docs_root, issue_root, registered)
    }

    /// Lowercased file stem → every node path sharing that (case-
    /// insensitive) stem — the precomputed map the AMBIGUOUS-WIKILINK
    /// lint rule reads per file in O(targets) instead of rebuilding over
    /// every node per file. `pub(crate)`: crate-internal
    /// lint rule support, not a public graph surface.
    pub(crate) const fn index_stems_ci(&self) -> &std::collections::HashMap<String, Vec<String>> {
        &self.index.stems_ci
    }
}

/// Errors produced while scanning a vault for markdown files.
#[derive(Debug, Error)]
pub enum GraphError {
    /// An I/O error occurred while walking or reading files.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// A `.md` file under the vault is not valid UTF-8 (binary or
    /// foreign-encoding content): the graph surface errors loudly
    /// naming the file — the raw bytes are never leaked. Symmetric with
    /// the read surface's `SnapshotError::NotUtf8`.
    #[error("source is not valid UTF-8 (binary or non-UTF-8 content): {path}")]
    NotUtf8 {
        /// The offending file's vault-relative path.
        path: PathBuf,
    },
    /// The closed archive could not be read while hydrating archived
    /// nodes.
    #[error("archive: {0}")]
    Archive(#[from] IssueError),
    /// The vault's graph or content-path configuration is unusable:
    /// a malformed `graph.stale_policy` value, or content roots the scan
    /// cannot key soundly (root-as-docs/issues, overlapping roots —
    /// The config strictness convention: never a silent
    /// fallback).
    #[error("graph config: {0}")]
    Config(String),
}

// ---------------------------------------------------------------------------
// Cached builds: versioned, single-flight, policy-governed
// ---------------------------------------------------------------------------

/// The graph cache's staleness policy (`graph.stale_policy` in
/// `nask.yaml`) — the same tri-state shape used for the index
/// (`index.stale_policy`), so index and graph share one policy
/// vocabulary instead of forking into a boolean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StalePolicy {
    /// Verify the fingerprint on every call and rebuild before serving
    /// when it changed (the default — always-fresh, the pre-cache
    /// contract).
    Rebuild,
    /// Serve the cached graph even when the fingerprint changed, and
    /// report the staleness through [`CachedGraph::staleness`]; the
    /// caller refreshes explicitly via [`refresh_vault_graph`] (the
    /// `doctor --fix` analog).
    Notify,
    /// Bypass the cache entirely: every call rebuilds (the pre-cache
    /// behavior; a tiny vault needs no cache bookkeeping).
    Off,
}

impl StalePolicy {
    /// Parse the `stale_policy` config value (lowercase enum names).
    ///
    /// # Errors
    ///
    /// A descriptive [`GraphError::Config`] for any other value.
    pub fn parse(value: &str) -> Result<Self, GraphError> {
        match value {
            "rebuild" => Ok(Self::Rebuild),
            "notify" => Ok(Self::Notify),
            "off" => Ok(Self::Off),
            other => Err(GraphError::Config(format!(
                "graph.stale_policy must be rebuild|notify|off, found: {other}"
            ))),
        }
    }
}

/// One shared staleness record for a cached artifact: when it was
/// built, when the sources last changed, whether
/// the served artifact is stale, and the graph fingerprint version the
/// artifact was built from (`vault_overview` reads the
/// version from the served artifact instead of re-running a separate
/// `vault_graph_version` stat scan, so the reported version ALWAYS
/// matches the graph actually served, including under the `notify`
/// stale-serving policy). The index snapshot adopts the same type and
/// notice vocabulary — one language for both surfaces, never two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalenessInfo {
    /// RFC3339 UTC — when the cached artifact was built (the "last
    /// refreshed" timestamp).
    pub built_at: String,
    /// RFC3339 UTC — the freshest source mtime the fingerprint saw
    /// (the "sources modified" timestamp). Falls back to `built_at`
    /// for a vault with no dated sources.
    pub source_modified_at: String,
    /// Whether the served artifact predates the current source state.
    pub stale: bool,
    /// The SHA-256 version token of the fingerprint this artifact was
    /// built from (identical bytes to `vault_graph_version`'s token for
    /// the same vault state — it is exposed so the overview
    /// avoids a second stat-only scan).
    pub version: String,
}

/// A graph plus its staleness metadata. Dereferences to [`Graph`], so
/// callers use it exactly like the uncached build's return value.
#[derive(Debug, Clone)]
pub struct CachedGraph {
    /// The graph (shared — a cache hit clones the `Arc`, not the graph).
    pub graph: Arc<Graph>,
    /// The staleness metadata of `graph`.
    pub staleness: StalenessInfo,
}

impl std::ops::Deref for CachedGraph {
    type Target = Graph;

    fn deref(&self) -> &Self::Target {
        &self.graph
    }
}

/// One file's cached graph data (the per-file cell): its
/// stat identity (`size` + `mtime_ns`) and the parsed [`GraphNode`]. An
/// unchanged cell is carried forward without re-parsing on the next
/// alignment pass.
#[derive(Clone)]
struct FileCell {
    size: u64,
    mtime_ns: u128,
    node: GraphNode,
}

/// One cached graph per vault root: the fingerprint version
/// it was built from, its wall-clock build time, the shared graph, and
/// the per-file cells + directory/log stats that make the next
/// alignment pass re-parse ONLY the changed set (`T_align = O(|Δ|)`,
/// LARGER arXiv:2605.16352 §4.4/Eq.15) instead of rebuilding the whole
/// vault. `cells` keys are vault-relative paths; `dir_mtimes` keys are
/// vault-relative directory paths; `logs` are the archive-log stats.
struct CacheEntry {
    version: String,
    built_at: String,
    graph: Arc<Graph>,
    cells: HashMap<PathBuf, FileCell>,
    dir_mtimes: HashMap<String, u128>,
    logs: Vec<LogStat>,
}

/// The process-global graph cache, keyed by vault root. A single mutex
/// guards check-and-rebuild as one critical section — the in-process
/// single-flight: concurrent callers on the same
/// vault wait for the rebuild instead of racing duplicate builds.
///
/// Poison recovery via `into_inner`: the cache is derived state (any
/// entry rebuilds from disk), so a panicked holder must never brick the
/// server — the map content stays valid.
static GRAPH_CACHE: LazyLock<Mutex<std::collections::HashMap<PathBuf, CacheEntry>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

fn lock_cache() -> std::sync::MutexGuard<'static, std::collections::HashMap<PathBuf, CacheEntry>> {
    GRAPH_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Completed graph rebuilds, keyed by vault root (test
/// observability, mirroring the index's `INDEX_BUILD_COUNTS`).
/// `#[doc(hidden)]` and not a public contract — the cache tests assert
/// "exactly one rebuild per unchanged fan-out" by reading the per-vault
/// delta. Relaxed semantics: test observability, never a synchronization
/// point.
#[doc(hidden)]
pub static GRAPH_BUILD_COUNTS: std::sync::LazyLock<Mutex<std::collections::HashMap<PathBuf, u64>>> =
    std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

fn count_graph_build(root: &Path) {
    let mut counts = GRAPH_BUILD_COUNTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *counts.entry(root.to_path_buf()).or_default() += 1;
}

/// The per-vault completed-rebuild count (test observability for
/// `GRAPH_BUILD_COUNTS`).
#[must_use]
pub fn graph_cache_builds(root: &Path) -> u64 {
    GRAPH_BUILD_COUNTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(root)
        .copied()
        .unwrap_or_default()
}

/// One stat-only fingerprint line: `kind path size mtime_ns`. Directories
/// carry no size; archive logs carry their byte size (one entry per log,
/// never a per-line walk — the `SourceSnapshot` discipline).
fn fingerprint_line(kind: &str, path: &str, size: u64, mtime_ns: u128) -> String {
    format!("{kind} {path} {size} {mtime_ns}")
}

/// Nanoseconds since the Unix epoch for a path's mtime, or `None` when
/// the file vanished mid-walk (a concurrent delete — skip, never an
/// error).
fn mtime_ns_of(path: &Path) -> Option<u128> {
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .ok()
}

/// RFC3339 UTC seconds-precision timestamp (the `issue.rs` convention).
fn rfc3339_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// RFC3339 UTC rendering of a nanosecond Unix timestamp.
fn rfc3339_from_nanos(nanos: u128) -> String {
    chrono::DateTime::<chrono::Utc>::from(
        SystemTime::UNIX_EPOCH + std::time::Duration::from_nanos(u64::try_from(nanos).unwrap_or(0)),
    )
    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// The stat record of one markdown file under the vault — the per-file
/// cell identity: vault-relative path + the `SourceSnapshot`
/// identity pair (`size`, `mtime_ns`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStat {
    /// Vault-relative, `/`-separated path (e.g. `docs/sub/a.md`).
    rel: String,
    /// Byte size.
    size: u64,
    /// Nanoseconds since the Unix epoch.
    mtime_ns: u128,
}

/// The stat record of one scanned directory (the rewound-mtime signal).
#[derive(Debug, Clone, PartialEq, Eq)]
struct DirStat {
    /// Vault-relative path of the directory (e.g. `docs/sub`).
    rel: String,
    /// Nanoseconds since the Unix epoch.
    mtime_ns: u128,
}

/// The stat record of one closed-archive log (size + mtime).
#[derive(Debug, Clone, PartialEq, Eq)]
struct LogStat {
    /// Vault-relative path of the log.
    rel: String,
    /// Byte size.
    size: u64,
    /// Nanoseconds since the Unix epoch.
    mtime_ns: u128,
}

/// The stat-only snapshot of the graph's inputs: the
/// per-file/dir/log records that drive both the SHA-256 version token
/// and the per-file cell diff of the incremental alignment pass.
#[derive(Debug, Clone)]
struct VaultState {
    /// SHA-256 over the canonical fingerprint lines (the existing
    /// `version_for` token — same bytes as before the refactor).
    version: String,
    /// The freshest source mtime seen (drives `source_modified_at`).
    max_mtime_ns: u128,
    /// Markdown files under the configured docs + issues trees, in walk
    /// order.
    files: Vec<FileStat>,
    /// Directories under the scanned trees, in walk order.
    dirs: Vec<DirStat>,
    /// Closed-archive logs, in path order.
    logs: Vec<LogStat>,
}

/// Stat the graph's inputs with stat calls only (no content reads):
/// every markdown file's size + mtime, every directory mtime, and one
/// size + mtime pair per closed-archive log — the `SourceSnapshot`
/// discipline, returning structured records so the
/// cached graph can (a) derive its SHA-256 version token and (b) diff
/// per-file cells for the alignment pass without re-reading content.
/// The per-directory mtime lines close the rewound-mtime hole (a `git
/// checkout` restore rewinds file mtimes but bumps the parent directory
/// mtimes).
///
/// The derived fingerprint lines are byte-identical to the pre-refactor
/// [`vault_fingerprint`] output, so version tokens (and the cache's
/// fast-path) are unchanged.
///
/// Cost: one stat per file, one per directory, and a constant handful of
/// path resolutions per scan root — the storage comparison forms are built
/// once ([`crate::storage::StorageRoots`]) and each entry is compared
/// lexically, so the fingerprint never pays a canonicalisation probe per
/// file.
///
/// # Errors
///
/// [`GraphError::Io`] when a directory cannot be read; [`GraphError::Archive`]
/// when the closed-archive log paths cannot be resolved.
fn scan_vault_state(vault: &Vault) -> Result<VaultState, GraphError> {
    let mut files = Vec::new();
    // The fingerprint covers exactly the three scan sources: the two tree
    // walks below and the register's resolved file list (added after the
    // tree stats, one stat per registered file).
    let mut dirs = Vec::new();
    let mut absent_dirs: Vec<String> = Vec::new();
    let mut max_mtime_ns: u128 = 0;
    // The storage comparison forms are built once for the whole walk, so
    // each entry's exclusion question is lexical.
    let storage_roots = crate::storage::StorageRoots::for_vault(vault);
    for (dir, rel) in scan_roots(vault)? {
        if dir.is_dir() {
            let canonical = crate::vault::comparison_form(&dir);
            stat_tree(
                &storage_roots,
                &canonical,
                &rel,
                &mut files,
                &mut dirs,
                &mut max_mtime_ns,
            )?;
        } else {
            // A missing tree is part of the version: creating it later
            // must invalidate.
            absent_dirs.push(rel);
        }
    }
    // The third scan source: one stat per registered file. Its key is its
    // vault-relative path, so a changed, added or removed registered file
    // moves the version exactly as a tree change does — and an entry that
    // joins or leaves the register moves the line set even when no file
    // changed, because the set of stat'ed files is the resolved register.
    for (key, _) in crate::target::resolvable_register_keys(vault) {
        let path = vault.root.join(&key);
        // A key that vanished between the resolvability check and the
        // stat contributes nothing; the next version check re-resolves the
        // register.
        if let Ok(meta) = fs::metadata(&path) {
            let mtime = mtime_ns_of(&path).unwrap_or(0);
            max_mtime_ns = max_mtime_ns.max(mtime);
            files.push(FileStat {
                rel: key,
                size: meta.len(),
                mtime_ns: mtime,
            });
        }
    }
    let mut logs = Vec::new();
    let mut absent_logs: Vec<String> = Vec::new();
    for log in crate::archive::all_closed_archive_paths(vault) {
        let relative = log
            .strip_prefix(&vault.root)
            .unwrap_or(&log)
            .to_string_lossy()
            .into_owned();
        if log.is_file() {
            let size = fs::metadata(&log).map_or(0, |meta| meta.len());
            let mtime = mtime_ns_of(&log).unwrap_or(0);
            max_mtime_ns = max_mtime_ns.max(mtime);
            logs.push(LogStat {
                rel: relative,
                size,
                mtime_ns: mtime,
            });
        } else {
            absent_logs.push(relative);
        }
    }

    let mut lines = Vec::new();
    for sub in absent_dirs {
        lines.push(fingerprint_line("dir-absent", &sub, 0, 0));
    }
    for dir in &dirs {
        lines.push(fingerprint_line("dir", &dir.rel, 0, dir.mtime_ns));
    }
    for file in &files {
        lines.push(fingerprint_line(
            "file",
            &file.rel,
            file.size,
            file.mtime_ns,
        ));
    }
    for log in &logs {
        lines.push(fingerprint_line("log", &log.rel, log.size, log.mtime_ns));
    }
    for rel in absent_logs {
        lines.push(fingerprint_line("log-absent", &rel, 0, 0));
    }
    lines.sort();
    let version = crate::edit_batch::version_for(&lines.join("\n"));
    Ok(VaultState {
        version,
        max_mtime_ns,
        files,
        dirs,
        logs,
    })
}

/// Recursively stat `dir` (relative path `rel`) into `files` + `dirs`.
/// Hidden entries and the resolver's storage trees are skipped — the same
/// rule [`scan_vault`] applies — so the stat set covers exactly what a
/// rebuild would read. Entries that vanish mid-walk are skipped.
///
/// `dir` is the walk's canonical root and `storage_roots` carries the
/// storage comparison forms, so an entry's exclusion costs no
/// canonicalisation probe — one stat per file, as the fingerprint
/// documents.
fn stat_tree(
    storage_roots: &crate::storage::StorageRoots,
    dir: &Path,
    rel: &str,
    files: &mut Vec<FileStat>,
    dirs: &mut Vec<DirStat>,
    max_mtime_ns: &mut u128,
) -> Result<(), GraphError> {
    let dir_mtime = mtime_ns_of(dir).unwrap_or(0);
    *max_mtime_ns = (*max_mtime_ns).max(dir_mtime);
    dirs.push(DirStat {
        rel: rel.to_string(),
        mtime_ns: dir_mtime,
    });
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        // The ONE canonical exclusion rule: the stat set
        // covers exactly what the content walk reads.
        if crate::walk::excludes_entry(storage_roots, &entry) {
            continue;
        }
        let rel_path = format!("{rel}/{name}");
        if path.is_dir() {
            stat_tree(storage_roots, &path, &rel_path, files, dirs, max_mtime_ns)?;
        } else if path.extension().is_some_and(|ext| ext == "md") {
            let (size, mtime) = match fs::metadata(&path) {
                Ok(meta) => (meta.len(), mtime_ns_of(&path).unwrap_or(0)),
                // Deleted between readdir and stat — a concurrent writer
                // won the race; the file contributes nothing.
                Err(_) => continue,
            };
            *max_mtime_ns = (*max_mtime_ns).max(mtime);
            files.push(FileStat {
                rel: rel_path,
                size,
                mtime_ns: mtime,
            });
        }
    }
    Ok(())
}

/// Build (or fetch from the cache) the full vault graph with its
/// [`StalenessInfo`]. The cached path re-verifies a stat-only
/// fingerprint (no content reads); a changed fingerprint triggers the
/// incremental ALIGNMENT pass: only the files whose stat
/// identity changed — plus any subtree under a mtime-bumped directory
/// with no directly-changed file, the rewound-mtime signal — are
/// re-read and re-parsed, and every other file's cell is carried
/// forward. This is the small-scale port of LARGER's alignment
/// operator (`G_c = A(G_c-1, diff(c-1,c))`, arXiv:2605.16352
/// §4.4/Eq.15): `T_align = O(|Δ|)` in re-parsed files instead of the
/// former full-vault rebuild on every mutation. Rebuilds/alignments
/// are single-flight per vault: concurrent callers wait for the one
/// refresh and then share the fresh `Arc`.
///
/// The `graph.stale_policy` config governs serving:
///
/// - `rebuild` (default): verify, align on change, always serve fresh.
/// - `notify`: on a changed fingerprint, serve the cached graph with
///   `staleness.stale = true` (callers refresh via
///   [`refresh_vault_graph`]).
/// - `off`: bypass the cache — every call rebuilds.
///
/// The public contract is unchanged (same signature,
/// same [`StalenessInfo`], same `StalePolicy` vocabulary) — only the
/// recovery granularity moved from all-or-nothing to per-file.
///
/// # Errors
///
/// [`GraphError::Config`] for a malformed policy; the errors of
/// [`build_vault_graph`].
pub fn build_vault_graph_cached(vault: &Vault) -> Result<CachedGraph, GraphError> {
    let policy = vault
        .graph_stale_policy()
        .map_err(|error| GraphError::Config(error.to_string()))?;
    match policy {
        StalePolicy::Off => {
            let graph = build_vault_graph(vault)?;
            count_graph_build(&vault.root);
            let state = scan_vault_state(vault)?;
            Ok(CachedGraph {
                graph: Arc::new(graph),
                staleness: StalenessInfo {
                    built_at: rfc3339_now(),
                    source_modified_at: state.max_mtime_rfc3339(),
                    stale: false,
                    version: state.version,
                },
            })
        }
        policy => {
            let state = scan_vault_state(vault)?;
            let version = state.version.clone();
            let source_modified_at = state.max_mtime_rfc3339();
            let mut cache = lock_cache();
            if let Some(entry) = cache.get(&vault.root)
                && entry.version == version
            {
                return Ok(CachedGraph {
                    graph: Arc::clone(&entry.graph),
                    staleness: StalenessInfo {
                        built_at: entry.built_at.clone(),
                        source_modified_at,
                        stale: false,
                        version,
                    },
                });
            }
            // Notify serves the stale cached graph instead of aligning;
            // with nothing cached there is no choice but to build.
            if policy == StalePolicy::Notify
                && let Some(entry) = cache.get(&vault.root)
            {
                return Ok(CachedGraph {
                    graph: Arc::clone(&entry.graph),
                    staleness: StalenessInfo {
                        built_at: entry.built_at.clone(),
                        source_modified_at,
                        stale: true,
                        // The field contracts to 'the fingerprint
                        // THIS ARTIFACT WAS BUILT FROM' — the served graph is
                        // the CACHED V1 artifact, so version MUST be the
                        // artifact's version (entry.version), NOT the current
                        // scan's V2. `stale: true` already communicates the
                        // drift to current state; stamping V2 here would make
                        // the overview report a version whose graph it is not
                        // serving.
                        version: entry.version.clone(),
                    },
                });
            }
            // Refresh under the cache lock (the single-flight critical
            // section): waiters re-check the version after acquiring, so
            // exactly one refresh serves the whole fan-out. With no
            // cached entry every file is new and the alignment degrades
            // to a full build (the first-build path).
            let built = match cache.get(&vault.root) {
                Some(entry) => align_vault_graph(&state, vault, entry)?,
                None => build_vault_graph_full(&state, vault)?,
            };
            let built_at = rfc3339_now();
            count_graph_build(&vault.root);
            cache.insert(
                vault.root.clone(),
                CacheEntry {
                    version: version.clone(),
                    built_at: built_at.clone(),
                    graph: Arc::clone(&built.graph),
                    cells: built.cells,
                    dir_mtimes: built.dir_mtimes,
                    logs: built.logs,
                },
            );
            Ok(CachedGraph {
                graph: built.graph,
                staleness: StalenessInfo {
                    built_at,
                    source_modified_at,
                    stale: false,
                    version,
                },
            })
        }
    }
}

/// The assembled output of a full or alignment build: the graph plus
/// the per-file cells and directory/log stats that seed the next
/// alignment pass.
struct BuiltGraph {
    graph: Arc<Graph>,
    cells: HashMap<PathBuf, FileCell>,
    dir_mtimes: HashMap<String, u128>,
    logs: Vec<LogStat>,
}

impl VaultState {
    /// The freshest source mtime as RFC3339 (the `source_modified_at`
    /// contract).
    fn max_mtime_rfc3339(&self) -> String {
        rfc3339_from_nanos(self.max_mtime_ns)
    }
}

/// The full build (first call / no prior cells): read every markdown
/// file, build every node, and derive the per-file cells from the
/// stat state so the entry is path-consistent with its graph nodes.
fn build_vault_graph_full(state: &VaultState, vault: &Vault) -> Result<BuiltGraph, GraphError> {
    let (files, registered) = scan_vault_with_register(vault)?;
    let archived = crate::archive::closed_effective_records(vault)?
        .into_iter()
        .map(|record| ArchivedNode::from_issue(vault, &record))
        .collect();
    let (docs_root, issue_root) = content_roots(vault)?;
    let graph =
        build_graph_with_roots(&files, docs_root, issue_root, &registered).with_archived(archived);
    let file_stats: HashMap<&str, &FileStat> = state
        .files
        .iter()
        .map(|file| (file.rel.as_str(), file))
        .collect();
    let cells = graph
        .nodes
        .iter()
        .filter_map(|node| {
            // A node whose stat is missing is a concurrent-creator race;
            // omitting its cell makes the next alignment treat it as new
            // (the version gate self-heals).
            file_stats.get(node.path.as_str()).map(|file_stat| {
                (
                    PathBuf::from(&node.path),
                    FileCell {
                        size: file_stat.size,
                        mtime_ns: file_stat.mtime_ns,
                        node: node.clone(),
                    },
                )
            })
        })
        .collect();
    let dir_mtimes = state
        .dirs
        .iter()
        .map(|dir| (dir.rel.clone(), dir.mtime_ns))
        .collect();
    Ok(BuiltGraph {
        graph: Arc::new(graph),
        cells,
        dir_mtimes,
        logs: state.logs.clone(),
    })
}

/// The alignment pass: diff the current stat state against
/// the prior per-file cells, re-parse ONLY the changed set (plus any
/// subtree under a mtime-bumped directory with no directly-changed
/// file — the rewound-mtime signal `git checkout`/`tar -x` restores
/// create), and carry every unchanged cell forward. Archived nodes are
/// re-hydrated only when an archive log changed.
///
/// Per-file resumability: a re-parse failure aborts loudly naming the
/// file and the prior entry's cells are
/// retained unchanged, so the next call re-attempts only the still
/// changed set — never a whole-vault redo.
fn align_vault_graph(
    state: &VaultState,
    vault: &Vault,
    prior: &CacheEntry,
) -> Result<BuiltGraph, GraphError> {
    let current: HashMap<PathBuf, &FileStat> = state
        .files
        .iter()
        .map(|file| (PathBuf::from(&file.rel), file))
        .collect();

    // Files whose stat identity changed (or that are new): re-parse.
    let mut changed: Vec<(&PathBuf, &FileStat)> = Vec::new();
    for (path, stat) in &current {
        match prior.cells.get(path) {
            Some(cell) if cell.size == stat.size && cell.mtime_ns == stat.mtime_ns => {}
            _ => changed.push((path, stat)),
        }
    }
    // Dirs whose mtime changed with no directly-changed/lost file under
    // them signal a rewound mtime: re-verify the whole subtree. The
    // filter completes before `changed` is moved below.
    let rewound_dirs: Vec<&DirStat> = state
        .dirs
        .iter()
        .filter(|dir| {
            let Some(&prior_mtime) = prior.dir_mtimes.get(&dir.rel) else {
                return false;
            };
            if prior_mtime == dir.mtime_ns {
                return false;
            }
            let prefix = format!("{}/", dir.rel);
            let under = |path: &PathBuf| path.to_string_lossy().starts_with(&prefix);
            let changed_under = changed.iter().any(|(path, _)| under(path))
                || prior
                    .cells
                    .keys()
                    .any(|path| !current.contains_key(path) && under(path));
            !changed_under
        })
        .collect();
    let mut reparse: Vec<(&PathBuf, &FileStat)> = changed;
    for dir in rewound_dirs {
        let prefix = format!("{}/", dir.rel);
        reparse.extend(
            current
                .iter()
                .filter(|(path, _)| path.to_string_lossy().starts_with(&prefix))
                .map(|(path, stat)| (path, *stat)),
        );
    }

    // The content roots and the register are re-validated and read ONCE
    // per alignment: the re-parsed cells' span ownership, their declared
    // types and the assembled graph all key on them.
    let (docs_root, issue_root) = content_roots(vault)?;
    let registered = crate::target::resolvable_register_keys(vault);
    let declared_types: HashMap<&str, &str> = registered
        .iter()
        .map(|(key, declared_type)| (key.as_str(), declared_type.as_str()))
        .collect();
    // Re-parse the set (deduplicated by path).
    let mut cells = prior.cells.clone();
    reparse_cells(
        vault,
        &reparse,
        &docs_root,
        &issue_root,
        &declared_types,
        &mut cells,
    )?;
    // Drop cells whose files are gone.
    cells.retain(|path, _| current.contains_key(path));

    // Assemble the graph from the (kept + refreshed) cells.
    let mut nodes: Vec<GraphNode> = cells.values().map(|cell| cell.node.clone()).collect();
    nodes.sort_by(|a, b| a.path.cmp(&b.path));
    let archived = if state.logs == prior.logs {
        prior.graph.archived.clone()
    } else {
        crate::archive::closed_effective_records(vault)?
            .into_iter()
            .map(|record| ArchivedNode::from_issue(vault, &record))
            .collect()
    };
    let graph = Arc::new(assemble(
        nodes,
        archived,
        docs_root,
        issue_root,
        registered.into_iter().map(|(key, _)| key).collect(),
    ));

    let dir_mtimes = state
        .dirs
        .iter()
        .map(|dir| (dir.rel.clone(), dir.mtime_ns))
        .collect();
    Ok(BuiltGraph {
        graph,
        cells,
        dir_mtimes,
        logs: state.logs.clone(),
    })
}

/// Re-parse one alignment's changed cells into `cells`: each file is read
/// once, its node built with the roots and the register's declared type, and
/// its stat identity recorded. A file deleted between the stat and the read
/// counts as a removal — the next version check re-versions the vault.
///
/// # Errors
///
/// [`GraphError::Io`] on a read failure and [`GraphError::NotUtf8`],
/// naming the file, when a `.md` file is not valid UTF-8.
fn reparse_cells(
    vault: &Vault,
    reparse: &[(&PathBuf, &FileStat)],
    docs_root: &str,
    issue_root: &str,
    declared_types: &HashMap<&str, &str>,
    cells: &mut HashMap<PathBuf, FileCell>,
) -> Result<(), GraphError> {
    for (path, stat) in reparse {
        // Cell keys are vault-relative for in-vault trees; for a tree
        // configured outside the root the key IS the absolute path and
        // `join` yields it unchanged (external stores).
        let text = match fs::read_to_string(vault.root.join(path)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return Err(GraphError::NotUtf8 {
                    path: (*path).clone(),
                });
            }
            Err(error) => return Err(error.into()),
        };
        graph_read_probe_bump();
        let path_key = path.to_string_lossy();
        let node = graph_node(
            &path_key,
            &text,
            docs_root,
            issue_root,
            declared_types.get(path_key.as_ref()).copied(),
        );
        cells.insert(
            (*path).clone(),
            FileCell {
                size: stat.size,
                mtime_ns: stat.mtime_ns,
                node,
            },
        );
    }
    Ok(())
}

/// Rebuild the vault graph unconditionally and refresh the cache (the
/// `doctor --fix` analog for [`StalePolicy::Notify`]: after the
/// explicit refresh, cached calls serve the fresh graph again).
///
/// # Errors
///
/// The errors of [`build_vault_graph`].
pub fn refresh_vault_graph(vault: &Vault) -> Result<CachedGraph, GraphError> {
    let state = scan_vault_state(vault)?;
    let built = build_vault_graph_full(&state, vault)?;
    let built_at = rfc3339_now();
    count_graph_build(&vault.root);
    lock_cache().insert(
        vault.root.clone(),
        CacheEntry {
            version: state.version.clone(),
            built_at: built_at.clone(),
            graph: Arc::clone(&built.graph),
            cells: built.cells,
            dir_mtimes: built.dir_mtimes,
            logs: built.logs,
        },
    );
    Ok(CachedGraph {
        graph: built.graph,
        staleness: StalenessInfo {
            built_at,
            source_modified_at: state.max_mtime_rfc3339(),
            stale: false,
            version: state.version,
        },
    })
}

/// The graph scan roots: `(absolute directory, vault-relative key)` for
/// docs then issues, resolved through [`Vault`]'s config-aware accessors
/// (`NASK_DOCS_DIR`/`NASK_ISSUES_DIR` env > `nask.yaml` `paths:` >
/// default) — the ONE seam the directory walks ([`scan_vault`]), the stat
/// fingerprint ([`scan_vault_state`]), and the link/node classification
/// ([`content_roots`]) all resolve paths through, so a custom-layout
/// vault can never be scanned by one and missed by the other. The third
/// source, the register's explicit file list, resolves through
/// [`crate::target::resolvable_register_keys`].
///
/// The key is `strip_prefix(vault.root)` with the index's absolute-path
/// fallback for dirs configured outside the vault root (the external
/// issue-store case), `/`-normalized — the graph path
/// contract.
fn scan_roots(vault: &Vault) -> Result<[(PathBuf, String); 2], GraphError> {
    let roots = [vault.docs_dir(), vault.issues_dir()];
    // The content roots are re-validated at the scan seam:
    // a root-resolving or overlapping configuration must reject loudly
    // rather than produce leading-slash keys or duplicate rows — the
    // same check discovery runs, for vaults constructed directly or
    // whose env changed after discovery.
    if let Some(message) = crate::vault::content_roots_error(&vault.root, &roots[0], &roots[1]) {
        return Err(GraphError::Config(message));
    }
    Ok(roots.map(|dir| {
        let rel = dir
            .strip_prefix(&vault.root)
            .unwrap_or(dir.as_path())
            .to_string_lossy()
            .replace('\\', "/");
        (dir, rel)
    }))
}

/// The configured content-root prefixes link classification and
/// node-kind classification key on: `(docs, issues)`, each the root's
/// vault-relative key from [`scan_roots`] (the absolute path for a tree
/// outside the vault root), `/`-normalized — so a custom `paths:` layout
/// classifies its markdown links and its nodes exactly as the lint does.
///
/// # Errors
///
/// [`GraphError::Config`] when the content roots are unsound
/// ([`crate::vault::content_roots_error`]).
fn content_roots(vault: &Vault) -> Result<(String, String), GraphError> {
    let roots = scan_roots(vault)?;
    Ok((roots[0].1.clone(), roots[1].1.clone()))
}

/// Walk the vault's three scan sources — the configured docs and issues
/// trees, plus the explicit file list the `managed_paths:` register
/// resolves — and return `(relative path, full text)` for every `.md` file,
/// sorted by path.
///
/// The trees come from [`Vault::docs_dir`] / [`Vault::issues_dir`], so a
/// vault configured with custom `paths:` (or env overrides) scans its
/// real content — never a hardcoded `docs/` + `issues/` pair.
/// Missing trees, hidden entries (dotfiles and dot-directories) and the
/// resolver's storage trees are skipped. A register key is its file's
/// path, the same vault-relative form the trees produce (`strip_prefix`
/// with the absolute-path fallback for a tree configured outside the
/// root), `/`-separated regardless of platform.
///
/// # Errors
///
/// Returns [`GraphError::Io`] if a directory cannot be read and
/// [`GraphError::NotUtf8`] — naming the offending file — when a `.md`
/// file cannot be read as UTF-8.
pub fn scan_vault(vault: &Vault) -> Result<Vec<(String, String)>, GraphError> {
    Ok(scan_vault_with_register(vault)?.0)
}

/// The graph scan and the register answer that produced its third source:
/// the scanned `(path, text)` files, and the register's resolvable
/// `(key, declared type)` entries in register order.
type VaultScan = (Vec<(String, String)>, Vec<(String, String)>);

/// [`scan_vault`] with the register answer that produced its third source.
/// One register read serves both, so the scan and the declared types can
/// never come from two different configurations.
///
/// # Errors
///
/// The errors of [`scan_vault`].
fn scan_vault_with_register(vault: &Vault) -> Result<VaultScan, GraphError> {
    scan_vault_with_register_and(vault, None)
}

/// [`scan_vault_with_register`] with an optional command register snapshot:
/// the register enumeration is answered from it when one is supplied.
fn scan_vault_with_register_and(
    vault: &Vault,
    register: Option<&crate::target::RegisterSnapshot>,
) -> Result<VaultScan, GraphError> {
    let mut files = Vec::new();
    for (dir, rel) in scan_roots(vault)? {
        // The ONE shared recursive walk, carrying the
        // canonical exclusion rule: hidden entries and the resolver's
        // storage trees are skipped. `suffix` is the `/`-normalized
        // key below the root — the same child-key convention the stat
        // walker uses, so the content walk and the fingerprint always
        // agree on a file's identity.
        let paths = crate::walk::collect_markdown(vault, &dir)
            .map_err(|error| GraphError::Io(error.into_io()))?;
        for path in paths {
            let suffix = path
                .strip_prefix(&dir)
                .unwrap_or(path.as_path())
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            let rel_path = format!("{rel}/{suffix}");
            // A file deleted between readdir and read (a concurrent
            // writer won the race) is skipped, never an error — the
            // next fingerprint check re-versions the vault.
            // Undecodable content (binary or foreign-encoding
            // imports) errors loudly naming the file — never a byte dump
            // and never the bare stream error, symmetric with the read
            // surface (SnapshotError::NotUtf8).
            match fs::read_to_string(&path) {
                Ok(text) => {
                    graph_read_probe_bump();
                    files.push((rel_path, text));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                    return Err(GraphError::NotUtf8 {
                        path: rel_path.into(),
                    });
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
    let registered = match register {
        Some(register) => crate::target::resolvable_register_keys_with(vault, register),
        None => crate::target::resolvable_register_keys(vault),
    };
    for (key, _) in &registered {
        // The register key IS the path, so a registered file reads and
        // sorts exactly as a tree file does. A key that vanished between
        // the resolvability check and the read is skipped for the same
        // reason a tree file is.
        match fs::read_to_string(vault.root.join(key)) {
            Ok(text) => {
                graph_read_probe_bump();
                files.push((key.clone(), text));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return Err(GraphError::NotUtf8 { path: key.into() });
            }
            Err(error) => return Err(error.into()),
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok((files, registered))
}

/// Normalize a link target for resolution: strip `#section` / `^anchor`
/// fragments, a trailing `/`, and a `.md` extension.
#[must_use]
pub fn normalize_target(target: &str) -> String {
    let mut t = target.trim();
    if let Some(idx) = t.find('#') {
        t = &t[..idx];
    }
    if let Some(idx) = t.find('^') {
        t = &t[..idx];
    }
    let t = t.trim_end_matches('/');
    t.strip_suffix(".md").unwrap_or(t).to_string()
}

/// The vault's link-target lists for the edit ops: live markdown node
/// paths, closed-archived issue ids (resolvable as `[[PREFIX-xxxx]]`),
/// and trashed issue ids (never resolvable; the edit ops report them
/// with a distinct error naming the trash archive). Deleted records are
/// included here — unlike the graph, which excludes them — precisely so
/// the edit ops can reject them loudly.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LinkTargetLists {
    /// Live markdown node paths, vault-relative (`docs/...`,
    /// `issues/...`), in scan order.
    pub paths: Vec<String>,
    /// `(frontmatter id, vault-relative path)` pairs for every live node
    /// carrying an id — doc IDs resolve for both link forms.
    pub doc_ids: Vec<(String, String)>,
    /// Closed-archived issue ids, resolvable as `[[PREFIX-xxxx]]`.
    pub archived: Vec<String>,
    /// Trashed issue ids — never resolvable.
    pub trashed: Vec<String>,
}

/// Collect the vault's link-target lists for the edit ops.
///
/// # Errors
///
/// [`GraphError::Io`] when the vault scan fails; [`GraphError::Archive`]
/// when an archive file cannot be read.
pub fn vault_link_targets(vault: &Vault) -> Result<LinkTargetLists, GraphError> {
    #[cfg(test)]
    scan_probe::bump();
    let (files, registered) = scan_vault_with_register(vault)?;
    // A registered file's identity is its register entry, so a stray
    // frontmatter id is not an address a link target list may offer.
    let registered_keys: std::collections::HashSet<&str> =
        registered.iter().map(|(key, _)| key.as_str()).collect();
    let paths = files.iter().map(|(path, _)| path.clone()).collect();
    let doc_ids = files
        .iter()
        .filter(|(path, _)| !registered_keys.contains(path.as_str()))
        .filter_map(|(path, text)| extract_id(text).map(|id| (id, path.clone())))
        .collect();
    let archived = crate::archive::closed_effective_records(vault)?
        .into_iter()
        .map(|record| record.id)
        .collect();
    let trashed = crate::archive::trash_effective_records(vault)?
        .into_iter()
        .map(|record| record.id)
        .collect();
    Ok(LinkTargetLists {
        paths,
        doc_ids,
        archived,
        trashed,
    })
}

/// Split a document into its leading YAML frontmatter block, if present.
/// Delegates to the canonical BOM/CRLF-aware raw splitter
/// ([`crate::parse::split_frontmatter_raw`]): the naive
/// `---\n` copy silently saw no frontmatter in a BOM or CRLF file (and
/// treated `...` as opaque content), so graph labels/ids diverged from
/// the parser's view of the same bytes. `None` when there is no
/// frontmatter or the opener has no closing delimiter — the callers'
/// `("", text)` fallback stays mapped onto that shape.
fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let (frontmatter, end) = crate::parse::split_frontmatter_raw(text).ok()?;
    Some((frontmatter?, &text[end..]))
}

/// Extract the title of a markdown file for the graph label: the
/// frontmatter `title`, falling back to the first body heading, then
/// the file stem (the same fallback order `list_docs`/the index use,
/// so a manifest-title-optional doc never
/// renders an empty graph label or a spurious orphan). The fallback
/// applies whether the file has no frontmatter, unparseable
/// frontmatter, or a title-less frontmatter.
/// The frontmatter `id` of a file (`PREFIX-xxxxxx`), when present —
/// the doc-ID resolution key.
fn extract_id(text: &str) -> Option<String> {
    let (frontmatter, _) = split_frontmatter(text).unwrap_or(("", text));
    serde_yaml::from_str::<serde_yaml::Mapping>(frontmatter)
        .ok()
        .and_then(|yaml| match yaml.get(Value::String("id".to_string())) {
            Some(Value::String(id)) if !id.trim().is_empty() => Some(id.clone()),
            _ => None,
        })
}

fn extract_title(path: &str, text: &str) -> Option<String> {
    let (frontmatter, rest) = split_frontmatter(text).unwrap_or(("", text));
    let frontmatter_title = serde_yaml::from_str::<serde_yaml::Mapping>(frontmatter)
        .ok()
        .and_then(|yaml| match yaml.get(Value::String("title".to_string())) {
            Some(Value::String(title)) => Some(title.clone()),
            _ => None,
        });
    frontmatter_title.or_else(|| {
        crate::parse::headings(rest)
            .into_iter()
            .next()
            .map(|heading| heading.title)
            .or_else(|| {
                std::path::Path::new(path)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .map(str::to_string)
            })
    })
}

/// The display title of one file's content: the frontmatter `title`,
/// falling back to the first body heading, then the file stem — the same
/// fallback order the graph node labels, the index, and `list_docs` use
/// (a title-less doc never renders an empty label). The integrity read
/// view reuses it so every surface shares one title contract.
#[must_use]
pub fn node_title(path: &str, text: &str) -> String {
    extract_title(path, text).unwrap_or_else(|| {
        std::path::Path::new(path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default()
            .to_string()
    })
}

/// The frontmatter `id` of one file's content when present — the
/// doc-ID resolution key, shared with the integrity read
/// view's identity fields.
#[must_use]
pub fn node_id(text: &str) -> Option<String> {
    extract_id(text)
}

/// Test instrumentation for the batch hoist: how many
/// vault-wide link-target scans the CALLING thread has run. The batch
/// seam resolves the context ONCE per batch, so a multi-op link batch
/// must observe exactly one increment. Thread-local (not a process
/// global) because libtest runs `#[test]` fns on parallel threads: a
/// shared counter would let a concurrent test's scans leak into
/// another test's delta and flake the assertion.
#[cfg(test)]
pub(crate) mod scan_probe {
    use std::cell::Cell;

    thread_local! {
        static SCANS: Cell<usize> = const { Cell::new(0) };
    }

    /// Count one scan on the calling thread.
    pub fn bump() {
        SCANS.with(|count| count.set(count.get() + 1));
    }

    /// The calling thread's scan count so far.
    #[must_use]
    pub fn count() -> usize {
        SCANS.with(Cell::get)
    }
}

/// Test instrumentation for the orphan-pass index: how many
/// link resolutions the calling thread has run since the last reset.
/// The discriminator the orphan RED test rides on — the pre-index
/// `orphans()`/`backlinks()` re-resolve every other node's links per
/// orphan candidate (the O(N²·L) pass), while the index-backed versions
/// perform ZERO resolutions (pure hash lookups over the precomputed
/// backlink map). A deterministic, complexity-independent signal rather
/// than a wall-clock assertion, so the RED is not scheduler noise.
/// Thread-local (not a process global) because libtest runs `#[test]`
/// fns on parallel threads: a shared counter would let a concurrent
/// test's resolutions leak into another test's delta and flake the
/// assertion. Test-only — release builds carry no instrumentation.
#[cfg(test)]
pub(crate) mod resolve_probe {
    use std::cell::Cell;

    thread_local! {
        static RESOLVES: Cell<usize> = const { Cell::new(0) };
    }

    /// Count one link resolution on the calling thread.
    pub fn bump() {
        RESOLVES.with(|count| count.set(count.get() + 1));
    }

    /// Zero the calling thread's resolution counter.
    pub fn reset() {
        RESOLVES.with(|count| count.set(0));
    }

    /// The calling thread's resolution count since the last reset.
    #[must_use]
    pub fn count() -> usize {
        RESOLVES.with(Cell::get)
    }
}

/// Count one per-file `dangling_links` call on the calling thread — test
/// observability for the deterministic lint red-guard. The lint
/// per-file path must call `dangling_links(display)` exactly once per
/// file (O(1) through the stored index); if lint is reverted to the
/// whole-vault `dangling()` pass, the probe stays at zero and the
/// discriminator trips. Thread-local for the same reason as
/// `resolve_probe` (libtest runs fns concurrently). Test-only — release
/// builds carry no instrumentation.
#[cfg(test)]
pub(crate) mod dangling_probe {
    use std::cell::Cell;

    thread_local! {
        static CALLS: Cell<usize> = const { Cell::new(0) };
    }

    /// Count one per-file `dangling_links` call on the calling thread.
    pub fn bump() {
        CALLS.with(|count| count.set(count.get() + 1));
    }

    /// Zero the calling thread's counter.
    pub fn reset() {
        CALLS.with(|count| count.set(0));
    }

    /// The calling thread's `dangling_links` call count since the last reset.
    #[must_use]
    pub fn count() -> usize {
        CALLS.with(Cell::get)
    }
}

/// Count one per-file read of the precomputed ambiguous-stem map on the
/// calling thread — test observability for the deterministic lint
/// red-guard. The lint AMBIGUOUS-WIKILINK rule must read the map built in
/// the graph's construction pass (`index_stems_ci`) exactly once per file;
/// a per-file local rebuild (a linear pass over every node per file)
/// would never reach the read and would stay at zero. The bump lives at the
/// lint read site (the accessor is `const`), not inside the accessor.
/// Thread-local isolation as above. Test-only — release builds carry no
/// instrumentation.
#[cfg(test)]
pub(crate) mod stems_probe {
    use std::cell::Cell;

    thread_local! {
        static READS: Cell<usize> = const { Cell::new(0) };
    }

    /// Count one per-file `index_stems_ci` read on the calling thread.
    pub fn bump() {
        READS.with(|count| count.set(count.get() + 1));
    }

    /// Zero the calling thread's counter.
    pub fn reset() {
        READS.with(|count| count.set(0));
    }

    /// The calling thread's stem-map read count since the last reset.
    #[must_use]
    pub fn count() -> usize {
        READS.with(Cell::get)
    }
}

/// Count one per-file content read on the graph build path — test
/// observability for the "re-parse ONLY changed files" assertion
/// (a mutation must read exactly one file, not the whole
/// vault). Always compiled (the module is `#[doc(hidden)] pub` so the
/// external `graph_test` can read it); the cost is one increment on a
/// zero-initialized per-thread cell.
fn graph_read_probe_bump() {
    graph_read_probe::bump();
}

/// The test-only per-thread counter of graph-path file reads (the full
/// build's scan plus the incremental alignment's re-parse set).
/// `#[doc(hidden)] pub` test observability (mirroring
/// [`GRAPH_BUILD_COUNTS`]), not a public contract. Thread-local for the
/// same reason as `scan_probe`: libtest runs `#[test]` fns
/// concurrently, and a process-global counter would leak another test's
/// reads into this test's delta.
#[doc(hidden)]
pub mod graph_read_probe {
    use std::cell::Cell;

    thread_local! {
        static READS: Cell<usize> = const { Cell::new(0) };
    }

    /// Count one per-file read on the calling thread.
    pub fn bump() {
        READS.with(|count| count.set(count.get() + 1));
    }

    /// The calling thread's read count so far.
    #[must_use]
    pub fn count() -> usize {
        READS.with(Cell::get)
    }
}

// ---------------------------------------------------------------------------
// Typed N-hop traversal
// ---------------------------------------------------------------------------

/// The `neighbors`/`path` depth cap: every depth argument must land in
/// `1..=3` (the traversal's bounded-N-hop contract).
pub const TRAVERSAL_MAX_DEPTH: usize = 3;

/// The neighbor result cap: hits beyond the cap truncate (`truncated`).
pub const TRAVERSAL_MAX_NEIGHBORS: usize = 128;

/// The edge classes of the typed traversal. `wikilink` covers BOTH body
/// link forms (wikilinks and internal markdown links are one REFERENCE
/// class in the graph); `related`, `supersedes`, `blocked_by`, and
/// `blocks` are the frontmatter id edges; `all` unions the five.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraversalEdge {
    /// Any edge.
    All,
    /// Body links: wikilinks plus internal markdown links.
    Wikilink,
    /// `related_issues` frontmatter edges.
    Related,
    /// `supersedes` frontmatter edges.
    Supersedes,
    /// `blocked_by` frontmatter edges (the issue dependency direction:
    /// outbound = the nodes this one is blocked by).
    BlockedBy,
    /// `blocks` frontmatter edges (the inverse dependency direction:
    /// outbound = the nodes this one blocks).
    Blocks,
}

impl TraversalEdge {
    /// The edge name (`all` | `wikilink` | `related` | `supersedes` |
    /// `blocked_by` | `blocks`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Wikilink => "wikilink",
            Self::Related => "related",
            Self::Supersedes => "supersedes",
            Self::BlockedBy => "blocked_by",
            Self::Blocks => "blocks",
        }
    }

    /// Parse the wire value (lowercase); `None` for unknown names.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "all" => Some(Self::All),
            "wikilink" => Some(Self::Wikilink),
            "related" => Some(Self::Related),
            "supersedes" => Some(Self::Supersedes),
            "blocked_by" => Some(Self::BlockedBy),
            "blocks" => Some(Self::Blocks),
            _ => None,
        }
    }
}

/// The traversal direction of the typed edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraversalDirection {
    /// Follow edges out of and into the root.
    Both,
    /// Follow edges out of the root only.
    Out,
    /// Follow edges into the root only (the reversed edge set).
    In,
}

impl TraversalDirection {
    /// The wire name (`both` | `in` | `out`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::In => "in",
            Self::Out => "out",
        }
    }

    /// Parse the wire value (lowercase); `None` for unknown names.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "both" => Some(Self::Both),
            "in" => Some(Self::In),
            "out" => Some(Self::Out),
            _ => None,
        }
    }
}

/// The traversal options: depth in `1..=3`, the edge filter, and the
/// direction. An invalid depth errors loudly before any work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraversalOptions {
    /// N-hop depth, `1..=` [`TRAVERSAL_MAX_DEPTH`].
    pub depth: usize,
    /// The edge filter.
    pub edge: TraversalEdge,
    /// The traversal direction.
    pub direction: TraversalDirection,
}

/// One node of a traversal result: identity + the derived vault kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct TraversalNode {
    /// Vault-relative path (`<issues-root>/.archive/closed.jsonl#<id>`
    /// for
    /// archived nodes).
    pub path: String,
    /// Frontmatter or issue id, when the node carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Display title (frontmatter `title`, first body H1, stem; the
    /// archived marker is part of the archived title).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The node kind: `doc` | `issue` | `archived`.
    pub kind: &'static str,
}

/// One neighbor hit: the reached node, the edge traversed into it, and
/// the hop depth where it was first reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct TraversalHit {
    /// The reached node.
    pub node: TraversalNode,
    /// The edge type traversed into the node (`wikilink`, `related`,
    /// `supersedes`, `blocked_by`, or `blocks`).
    pub edge: &'static str,
    /// The hop depth (1-based) at first reach.
    pub depth: usize,
}

/// Result of the typed N-hop `neighbors` query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct NeighborsResult {
    /// The queried root node.
    pub node: TraversalNode,
    /// The reached nodes in `(depth, path)` order, capped at
    /// [`TRAVERSAL_MAX_NEIGHBORS`].
    pub neighbors: Vec<TraversalHit>,
    /// Whether the hit cap truncated the result.
    pub truncated: bool,
}

/// Result of the shortest-typed-path `path` query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct PathResult {
    /// The endpoint identities as given.
    pub from: String,
    /// The endpoint identities as given.
    pub to: String,
    /// Whether a path exists.
    pub found: bool,
    /// The node chain (`from` first, `to` last); empty when no path.
    pub nodes: Vec<TraversalNode>,
    /// The edge types along the chain (`edges.len() == nodes.len() - 1`);
    /// empty when no path.
    pub edges: Vec<&'static str>,
    /// The hop count (`edges.len()`).
    pub length: usize,
    /// The loud no-path note naming the unreachable endpoint. Absent on a
    /// found path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Errors of the traversal surface: everything LOUD, never a silent
/// fallback.
#[derive(Debug, Error)]
pub enum TraversalError {
    /// The depth argument is outside `1..=` [`TRAVERSAL_MAX_DEPTH`].
    #[error("traversal depth {value} is outside 1..={max}")]
    DepthOutOfRange {
        /// The rejected depth.
        value: usize,
        /// The accepted maximum.
        max: usize,
    },
    /// The traversal root (or a path endpoint) matches no node.
    #[error("unknown traversal node: {0}")]
    UnknownNode(String),
}

/// One directed typed edge: the target node path and the edge's wire name.
type TypedEdge = (String, &'static str);

impl Graph {
    /// One node's outward typed edges: body-link edges through the graph
    /// resolution (unresolved targets and self-edges never join a chain)
    /// and the frontmatter id edges resolved through the node inventory.
    #[must_use]
    pub fn typed_out_edges(&self, node: &GraphNode, edge: TraversalEdge) -> Vec<TypedEdge> {
        let mut edges: Vec<TypedEdge> = Vec::new();
        if matches!(edge, TraversalEdge::All | TraversalEdge::Wikilink) {
            edges.extend(
                node.links
                    .iter()
                    .cloned()
                    .chain(
                        // A markdown link scans as its uri; resolve like
                        // a wikilink target.
                        node.markdown_links.iter().map(|link| Wikilink {
                            target: link.uri.clone(),
                            alias: None,
                            start: link.start,
                            end: link.end,
                        }),
                    )
                    .filter_map(|link| {
                        self.resolve_target(&link.target)
                            .filter(|dest| dest != &node.path)
                            .map(|dest| (dest.to_string(), "wikilink"))
                    }),
            );
        }
        if matches!(edge, TraversalEdge::All | TraversalEdge::Related) {
            edges.extend(node.related_issues.iter().filter_map(|id| {
                self.resolve_target(id)
                    .filter(|dest| dest != &node.path)
                    .map(|dest| (dest.to_string(), "related"))
            }));
        }
        if matches!(edge, TraversalEdge::All | TraversalEdge::Supersedes) {
            edges.extend(node.supersedes.iter().filter_map(|id| {
                self.resolve_target(id)
                    .filter(|dest| dest != &node.path)
                    .map(|dest| (dest.to_string(), "supersedes"))
            }));
        }
        if matches!(edge, TraversalEdge::All | TraversalEdge::BlockedBy) {
            edges.extend(node.blocked_by.iter().filter_map(|id| {
                self.resolve_target(id)
                    .filter(|dest| dest != &node.path)
                    .map(|dest| (dest.to_string(), "blocked_by"))
            }));
        }
        if matches!(edge, TraversalEdge::All | TraversalEdge::Blocks) {
            edges.extend(node.blocks.iter().filter_map(|id| {
                self.resolve_target(id)
                    .filter(|dest| dest != &node.path)
                    .map(|dest| (dest.to_string(), "blocks"))
            }));
        }
        edges
    }

    /// The outward typed edges of an archived node.
    #[must_use]
    pub fn typed_out_edges_from_archived(
        &self,
        node: &ArchivedNode,
        edge: TraversalEdge,
    ) -> Vec<TypedEdge> {
        let mut edges: Vec<TypedEdge> = Vec::new();
        if matches!(edge, TraversalEdge::All | TraversalEdge::Wikilink) {
            edges.extend(
                node.links
                    .iter()
                    .cloned()
                    .chain(node.markdown_links.iter().map(|link| Wikilink {
                        target: link.uri.clone(),
                        alias: None,
                        start: link.start,
                        end: link.end,
                    }))
                    .filter_map(|link| {
                        self.resolve_target(&link.target)
                            .filter(|dest| dest != &node.path)
                            .map(|dest| (dest.to_string(), "wikilink"))
                    }),
            );
        }
        if matches!(edge, TraversalEdge::All | TraversalEdge::Related) {
            edges.extend(node.related_issues.iter().filter_map(|id| {
                self.resolve_target(id)
                    .filter(|dest| dest != &node.path)
                    .map(|dest| (dest.to_string(), "related"))
            }));
        }
        if matches!(edge, TraversalEdge::All | TraversalEdge::Supersedes) {
            edges.extend(node.supersedes.iter().filter_map(|id| {
                self.resolve_target(id)
                    .filter(|dest| dest != &node.path)
                    .map(|dest| (dest.to_string(), "supersedes"))
            }));
        }
        if matches!(edge, TraversalEdge::All | TraversalEdge::BlockedBy) {
            edges.extend(node.blocked_by.iter().filter_map(|id| {
                self.resolve_target(id)
                    .filter(|dest| dest != &node.path)
                    .map(|dest| (dest.to_string(), "blocked_by"))
            }));
        }
        if matches!(edge, TraversalEdge::All | TraversalEdge::Blocks) {
            edges.extend(node.blocks.iter().filter_map(|id| {
                self.resolve_target(id)
                    .filter(|dest| dest != &node.path)
                    .map(|dest| (dest.to_string(), "blocks"))
            }));
        }
        edges
    }

    /// The traversal identity of a vault-relative path, or `None` when
    /// the path matches no node (live or archived).
    #[must_use]
    pub fn node_for(&self, path: &str) -> Option<TraversalNode> {
        if let Some(node) = self.nodes.iter().find(|node| node.path == path) {
            return Some(TraversalNode {
                path: node.path.clone(),
                id: node.id.clone(),
                title: node.title.clone(),
                kind: self.node_kind_of(path),
            });
        }
        self.archived
            .iter()
            .find(|node| node.path == path)
            .map(|node| TraversalNode {
                path: node.path.clone(),
                id: Some(node.id.clone()),
                title: Some(node.title.clone()),
                kind: "archived",
            })
    }

    /// The derived node kind of a vault-relative path, keyed on the
    /// graph's configured issue-tree prefix: a custom
    /// `paths.issues` layout classifies its nodes as `issue`, never
    /// `doc`.
    #[must_use]
    pub fn node_kind_of(&self, path: &str) -> &'static str {
        let Some(rest) = path.strip_prefix(&self.issue_root) else {
            return "doc";
        };
        if rest.starts_with("/.archive/") {
            "archived"
        } else if rest.starts_with('/') {
            "issue"
        } else {
            "doc"
        }
    }

    /// The typed N-hop neighborhood of one node (`graph neighbors`): a
    /// breadth-first walk over the edge filter up to the depth cap,
    /// serving each reached node ONCE with the edge traversed INTO it, in
    /// `(depth, path)` order, capped at [`TRAVERSAL_MAX_NEIGHBORS`].
    /// Self-edges never produce hits; cycles terminate.
    ///
    /// # Errors
    ///
    /// [`TraversalError::DepthOutOfRange`] for a depth outside
    /// `1..=3`; [`TraversalError::UnknownNode`] when the root matches no
    /// node.
    pub fn neighbors(
        &self,
        root: &str,
        options: &TraversalOptions,
    ) -> Result<NeighborsResult, TraversalError> {
        if options.depth < 1 || options.depth > TRAVERSAL_MAX_DEPTH {
            return Err(TraversalError::DepthOutOfRange {
                value: options.depth,
                max: TRAVERSAL_MAX_DEPTH,
            });
        }
        let Some(root_node) = self.node_for(root) else {
            return Err(TraversalError::UnknownNode(root.to_string()));
        };
        // Adjacency in both directions, owned (Strings) — the walk keys
        // expand into it.
        let mut forward: std::collections::HashMap<String, Vec<TypedEdge>> =
            std::collections::HashMap::new();
        let mut reverse: std::collections::HashMap<String, Vec<TypedEdge>> =
            std::collections::HashMap::new();
        let mut collect = |source: &str, edges: Vec<TypedEdge>| {
            for typed_edge in edges {
                forward
                    .entry(source.to_string())
                    .or_default()
                    .push(typed_edge.clone());
                reverse
                    .entry(typed_edge.0.clone())
                    .or_default()
                    .push((source.to_string(), typed_edge.1));
            }
        };
        for node in &self.nodes {
            collect(&node.path, self.typed_out_edges(node, options.edge));
        }
        for node in &self.archived {
            collect(
                &node.path,
                self.typed_out_edges_from_archived(node, options.edge),
            );
        }
        let expansion = |current: &str| match options.direction {
            TraversalDirection::Out => forward.get(current).cloned().unwrap_or_default(),
            TraversalDirection::In => reverse.get(current).cloned().unwrap_or_default(),
            TraversalDirection::Both => {
                let mut combined: Vec<TypedEdge> =
                    forward.get(current).cloned().unwrap_or_default();
                combined.extend(reverse.get(current).cloned().unwrap_or_default());
                combined
            }
        };
        // Deterministic layered BFS: each reached node is served once.
        let mut visited: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::from([root.to_string()]);
        let mut neighbors: Vec<TraversalHit> = Vec::new();
        let mut frontier: Vec<String> = vec![root.to_string()];
        let mut truncated = false;
        for depth in 1..=options.depth {
            if truncated {
                break;
            }
            if neighbors.len() >= TRAVERSAL_MAX_NEIGHBORS {
                // Inclusive-cap break: a completed layer landed hits exactly
                // at the cap. Pending `frontier` nodes are still unexpanded,
                // so unvisited reachable hits may exist at a deeper hop — the
                // bounded view is incomplete and must be flagged (mirrors the
                // post-layer `>` truncate flag for the over-cap path).
                if !frontier.is_empty() {
                    truncated = true;
                }
                break;
            }
            let mut layer: Vec<TypedEdge> = Vec::new();
            for current in &frontier {
                layer.extend(expansion(current));
            }
            layer.sort();
            layer.dedup();
            let mut next_frontier: Vec<String> = Vec::new();
            for (target, edge_name) in layer {
                if visited.contains(&target) {
                    continue;
                }
                visited.insert(target.clone());
                if let Some(node) = self.node_for(&target) {
                    neighbors.push(TraversalHit {
                        node,
                        edge: edge_name,
                        depth,
                    });
                    next_frontier.push(target);
                }
            }
            frontier = next_frontier;
            if neighbors.len() > TRAVERSAL_MAX_NEIGHBORS {
                neighbors.truncate(TRAVERSAL_MAX_NEIGHBORS);
                truncated = true;
            }
        }
        // The final (depth, path) order serves the report deterministically.
        neighbors.sort_unstable_by(|a, b| (a.depth, &a.node.path).cmp(&(b.depth, &b.node.path)));
        Ok(NeighborsResult {
            node: root_node,
            neighbors,
            truncated,
        })
    }

    /// The deterministic shortest typed path between two nodes
    /// (`graph path <from> <to>`): a breadth-first walk with the edge
    /// filter over BOTH directions (connectivity, not directionality).
    /// A self-edge never shortens a chain; ties resolve to the
    /// lexicographically smaller node order. No path is a LOUD typed
    /// result: `found: false` with a note naming the unreachable
    /// endpoint — never a silent empty.
    ///
    /// # Errors
    ///
    /// [`TraversalError::UnknownNode`] when either endpoint matches no
    /// node.
    pub fn path(
        &self,
        from: &str,
        to: &str,
        edge: TraversalEdge,
    ) -> Result<PathResult, TraversalError> {
        if self.node_for(from).is_none() {
            return Err(TraversalError::UnknownNode(from.to_string()));
        }
        if self.node_for(to).is_none() {
            return Err(TraversalError::UnknownNode(to.to_string()));
        }
        // Undirected adjacency over both directions.
        let mut adjacency: std::collections::HashMap<String, Vec<TypedEdge>> =
            std::collections::HashMap::new();
        for node in &self.nodes {
            for typed_edge in self.typed_out_edges(node, edge) {
                adjacency
                    .entry(node.path.clone())
                    .or_default()
                    .push(typed_edge.clone());
                adjacency
                    .entry(typed_edge.0.clone())
                    .or_default()
                    .push((node.path.clone(), typed_edge.1));
            }
        }
        for node in &self.archived {
            for typed_edge in self.typed_out_edges_from_archived(node, edge) {
                adjacency
                    .entry(node.path.clone())
                    .or_default()
                    .push(typed_edge.clone());
                adjacency
                    .entry(typed_edge.0.clone())
                    .or_default()
                    .push((node.path.clone(), typed_edge.1));
            }
        }
        let mut visited: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::from([from.to_string()]);
        // Each queue entry: (current node, node chain, edge chain).
        let mut queue: std::collections::VecDeque<(String, Vec<String>, Vec<&'static str>)> =
            std::collections::VecDeque::from([(from.to_string(), vec![from.to_string()], vec![])]);
        while let Some((current, chain, edge_chain)) = queue.pop_front() {
            if current == to {
                let nodes = chain
                    .iter()
                    .filter_map(|path| self.node_for(path))
                    .collect();
                let length = edge_chain.len();
                return Ok(PathResult {
                    from: from.to_string(),
                    to: to.to_string(),
                    found: true,
                    nodes,
                    edges: edge_chain,
                    length,
                    note: None,
                });
            }
            let mut next = adjacency.get(&current).cloned().unwrap_or_default();
            next.sort();
            next.dedup();
            for (target, edge_name) in next {
                if visited.contains(&target) {
                    continue;
                }
                visited.insert(target.clone());
                let mut next_chain = chain.clone();
                next_chain.push(target.clone());
                let mut next_edges = edge_chain.clone();
                next_edges.push(edge_name);
                queue.push_back((target, next_chain, next_edges));
            }
        }
        Ok(PathResult {
            from: from.to_string(),
            to: to.to_string(),
            found: false,
            nodes: Vec::new(),
            edges: Vec::new(),
            length: 0,
            note: Some(format!(
                "no path exists between {from} and {to} through the selected edges"
            )),
        })
    }
}

#[cfg(test)]
mod index_tests {
    use super::*;

    /// RED: the orphan pass must not re-resolve every other
    /// node's links per orphan candidate (the former O(N^2*L) hot path).
    /// With the precomputed backlink index (`Graph::assemble` builds it
    /// once), `orphans()` is a pure index-lookup pass — ZERO
    /// `Graph::resolve` calls on the calling thread over the 60-linkful +
    /// 40-isolated fixture. Pre-index this test FAILS: `orphans()` walks
    /// every node that has no outbound links (40) and, for each, re-runs
    /// `backlinks()` over all 100 nodes, resolving the 60 ring nodes' links
    /// (2400 resolutions). The probe is thread-local + cfg(test) — release
    /// builds carry no instrumentation.
    #[test]
    fn orphans_use_precomputed_index_without_re_resolving_links() {
        let mut ring: Vec<(String, String)> = (0..60)
            .map(|i| {
                let a = format!("n-{i:02}");
                let b = format!("n-{:02}", (i + 1) % 60);
                (format!("issues/{a}.md"), format!("see [[{b}]]\n"))
            })
            .collect();
        ring.extend((0..40).map(|i| {
            let stem = format!("iso-{i:02}");
            (format!("issues/{stem}.md"), "plain body\n".to_string())
        }));
        let graph = build_graph(&ring);
        resolve_probe::reset();
        let orphans = graph.orphans();
        let resolutions = resolve_probe::count();
        assert_eq!(orphans.len(), 40, "the isolated nodes are the orphans");
        assert_eq!(
            resolutions, 0,
            "orphans() must resolve no links through the precomputed index \
             (post-fix); pre-fix it re-resolves every ring link per orphan \
             candidate (measured {resolutions} resolutions)"
        );
    }

    /// The index must survive `with_archived` (the archived nodes' links
    /// are backlinks too): attaching archived nodes after construction
    /// invalidates and rebuilds the map, so a linkless live node that an
    /// archived issue links to is never reported as an orphan.
    #[test]
    fn orphans_index_reflects_archived_backlinks_after_with_archived() {
        let graph = build_graph(&[
            ("docs/iso.md".to_string(), "plain\n".to_string()),
            ("docs/main.md".to_string(), "[[other]]\n".to_string()),
        ])
        .with_archived(vec![ArchivedNode {
            id: "NASK-ab12cd".to_string(),
            path: "issues/.archive/closed.jsonl#NASK-ab12cd".to_string(),
            title: "Archived (archived)".to_string(),
            links: vec![Wikilink {
                target: "iso".to_string(),
                alias: None,
                start: 0,
                end: 4,
            }],
            markdown_links: vec![],
            related_issues: vec![],
            supersedes: vec![],
            blocked_by: vec![],
            blocks: vec![],
        }]);
        // `docs/iso.md` is linkless but the archived issue backlinks it ->
        // not an orphan. `docs/main.md` has an outbound link -> not orphan.
        assert_eq!(graph.orphans(), Vec::<String>::new());
        assert_eq!(
            graph.backlinks("docs/iso.md"),
            vec!["issues/.archive/closed.jsonl#NASK-ab12cd".to_string()]
        );
    }

    /// Legacy-identical edge: an ARCHIVED node that links its
    /// own id resolves to itself and is reported in its OWN backlinks —
    /// the pre-index filter excluded self only among LIVE nodes, never
    /// archived sources (`issues/.archive/closed.jsonl#<id>` paths).
    /// Pinned so the index keeps the pre-index contract byte-identical.
    #[test]
    fn backlinks_keep_archived_self_edges_like_the_pre_index_code() {
        let graph = build_graph(&[]).with_archived(vec![ArchivedNode {
            id: "NASK-ab12cd".to_string(),
            path: "issues/.archive/closed.jsonl#NASK-ab12cd".to_string(),
            title: "Archived (archived)".to_string(),
            links: vec![Wikilink {
                target: "NASK-ab12cd".to_string(),
                alias: None,
                start: 0,
                end: 14,
            }],
            markdown_links: vec![],
            related_issues: vec![],
            supersedes: vec![],
            blocked_by: vec![],
            blocks: vec![],
        }]);
        // Archived self-link stays in its own backlinks (no live self-filter
        // for archived sources); an unlinked archived path yields nothing.
        assert_eq!(
            graph.backlinks("issues/.archive/closed.jsonl#NASK-ab12cd"),
            vec!["issues/.archive/closed.jsonl#NASK-ab12cd".to_string()]
        );
        assert_eq!(
            graph.backlinks("issues/.archive/closed.jsonl#NASK-zzzz"),
            Vec::<String>::new()
        );
    }
}

/// RED: `dangling()` must not re-resolve every link through
/// the linear 5-pass `Graph::resolve` (the O(E·N) pass — measured
/// 1.2ms@250 → 2.1s@10k nodes). The indexed resolver built once per
/// call makes it O(N+E): ZERO `Graph::resolve` calls on the calling
/// thread over the ring+isolated fixture. Pre-index this fails (each
/// link of every node resolves linearly).
#[test]
fn dangling_uses_index_without_re_resolving_links() {
    let mut ring: Vec<(String, String)> = (0..80)
        .map(|i| {
            let a = format!("n-{i:02}");
            let b = format!("n-{:02}", (i + 1) % 80);
            let c = format!("n-{:02}", (i + 2) % 80);
            (
                format!("issues/{a}.md"),
                format!("see [[{b}]] or [[{c}]]\n"),
            )
        })
        .collect();
    ring.push(("issues/iso.md".to_string(), "plain\n".to_string()));
    let graph = build_graph(&ring);
    resolve_probe::reset();
    let dangling = graph.dangling();
    let resolutions = resolve_probe::count();
    assert_eq!(dangling.len(), 0, "ring links all resolve");
    assert_eq!(
        resolutions, 0,
        "dangling() must resolve no links through the indexed pass \
             (post-fix; pre-fix it resolves every ring link linearly, \
             measured {resolutions} resolutions)"
    );
}

/// RED: `resolve_target` — the lint/integrity surfaces'
/// per-link resolution entry point — must resolve through the STORED
/// indexed resolver (O(1) for the common id/path/stem cases), NOT the
/// 5-pass linear scan (`Graph::resolve`), which cost O(N) per link
/// (the lint O(N^2) aggregate). Pre-fix every `resolve_target` runs the
/// linear scan → probe > 0; post-fix → 0.
#[test]
fn resolve_target_uses_indexed_resolver_without_linear_scan() {
    let graph = build_graph(&[
        ("docs/a.md".to_string(), "[[b]] [m](b.md)\n".to_string()),
        ("docs/b.md".to_string(), "body\n".to_string()),
    ]);
    resolve_probe::reset();
    let _ = graph.resolve_target("b");
    let _ = graph.resolve_target("docs/a.md");
    let _ = graph.resolve_target("docs/a");
    let _ = graph.resolve_target("missing");
    let resolutions = resolve_probe::count();
    assert_eq!(
        resolutions, 0,
        "resolve_target must use the stored indexed resolver (post-fix), \
             not the 5-pass linear scan (pre-fix: >0 resolutions, measured {resolutions})"
    );
}

/// RED: the lint per-file path must stay O(1) per file on
/// BOTH graph-dependent reads — `dangling_links(display)` (the per-file
/// dangling projection through the stored index) and the precomputed
/// ambiguous-stem map read (`index_stems_ci`). This is the deterministic
/// discriminator the wall-clock pin
/// `lint_vault_stays_within_perf_budget_at_scale` lacks: cheap probes
/// count each per-file call, so the reverted shapes RED deterministically
/// at ANY fixture scale (a reverted lint.rs calling the whole-vault
/// `dangling()` per file → 0 `dangling_links` calls → 0 ≠ n files, and
/// rebuilt the stem map locally per file → 0 stem reads), regardless of
/// debug speed. Runs the real lint path (`lint_context` + `lint_file`
/// over the vault's markdown files).
#[test]
#[expect(
    clippy::unwrap_used,
    reason = "a temp-vault lint run: fs setup + lint_context errors are test-fixture noise"
)]
fn lint_per_file_graph_lookups_are_o1_not_whole_vault() {
    let dir = crate::test_support::scratch_path(format!("nask-lint-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let vault = crate::vault::Vault::init(&dir, "TEST").unwrap();
    std::fs::create_dir_all(vault.docs_dir()).unwrap();
    // Ring + isolated fixture (the shapes the reverted whole-vault
    // `dangling()`/rebuild paths stubbed on): a ring of linked docs plus
    // two stems sharing "amb" so the AMBIGUOUS-WIKILINK rule genuinely
    // reads its candidates.
    for i in 0..8 {
        let a = format!("n-{i:02}");
        let b = format!("n-{:02}", (i + 1) % 8);
        std::fs::write(
            vault.docs_dir().join(format!("{a}.md")),
            format!("---\nid: TEST-{i:04}\ntitle: {a}\ntype: doc\n---\n# {a}\n\nsee [[{b}]]\n"),
        )
        .unwrap();
    }
    for (tag, dir_name) in ["one", "two"].iter().enumerate() {
        std::fs::create_dir_all(vault.docs_dir().join(dir_name)).unwrap();
        std::fs::write(
            vault.docs_dir().join(dir_name).join("amb.md"),
            format!(
                "---\nid: TEST-a{tag:04}\ntitle: amb-{dir_name}\ntype: doc\n---\n# {dir_name}\n\nbody\n"
            ),
        )
        .unwrap();
    }
    let schema = crate::schema::builtin_schema();
    let rules = crate::lint::vault_markdown_rules(&vault);
    let (graph, machine, layout, issues, trashed, links) =
        crate::lint::lint_context(&vault).unwrap();
    let input = crate::lint::LintInput {
        vault: &vault,
        placement: crate::config::PlacementTable::load(&vault),
        register: crate::target::RegisterSnapshot::load(&vault),
        schema: &schema,
        conformance: &vault.conformance_config(),
        doc_sections: &vault.doc_sections_config().unwrap(),
        rules: &rules,
        graph: &graph,
        machine: machine.as_ref(),
        layout: &layout,
        issues: &issues,
        trashed: &trashed,
        links: &links,
        blocks_mode: crate::lint::BlockParserMode::Heuristic,
    };
    let files: Vec<std::path::PathBuf> = crate::index::markdown_files(&vault, &vault.docs_dir())
        .unwrap()
        .into_iter()
        .chain(crate::index::markdown_files(&vault, &vault.issues_dir()).unwrap())
        .collect();
    let n = files.len();
    assert!(n >= 10, "the fixture has the seeded docs (got {n})");
    dangling_probe::reset();
    stems_probe::reset();
    for path in &files {
        crate::lint::lint_file(&input, path).unwrap();
    }
    let dangling_calls = dangling_probe::count();
    let stem_reads = stems_probe::count();
    assert_eq!(
        dangling_calls, n,
        "the lint per-file path must call dangling_links exactly once per file (O(1) through the \
         stored index) and never the whole-vault dangling() pass: measured {dangling_calls} calls \
         for {n} files (a reverted whole-vault dangling() pass measures 0)"
    );
    assert_eq!(
        stem_reads, n,
        "the AMBIGUOUS-WIKILINK rule must read the precomputed stem map exactly once per file, \
         never rebuild it over every node per file: measured {stem_reads} reads for {n} files (a \
         reverted per-file rebuild measures 0)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
