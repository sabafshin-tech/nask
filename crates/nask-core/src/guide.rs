// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The guide-system page registry: one table for every served guide page.
//!
//! The registry is the single source for the read dispatch, the
//! `resources/list` entries, the CLI listing, the wiki index and link
//! map, and the guide gates. Each entry declares its served `nask://`
//! URI, its wiki stem and wiki-tree path, its title, its listing
//! description, its family, how its bytes come to exist (authored in
//! the wiki tree versus rendered at read time from code), its audience,
//! its listing order, its caching class, and its owning area.
//!
//! The wiki tree (`wiki/` at the repository root) is the single authored
//! source. The generator (`cargo xtask guides`) renders each authored
//! page to its embedded resource file, rewriting file-relative page
//! links to the registry URIs; the freshness test regenerates in memory
//! and byte-compares every checked-in resource file, and the same
//! comparison pins the runtime-rendered page's wiki mirror against the
//! renderer. Hand edits to generated files therefore fail loudly.
//!
//! Link rules (both directions): the wiki source carries file-relative
//! links (`./page.md`, `../family/page.md`) and keeps resource-only
//! state reads (`nask://schema`, `nask://template/docs/{name}`,
//! `nask://template/issues/{name}`) as inline
//! code; the resource output carries `nask://` links for every page
//! reference. A `nask://` markdown link in the wiki source is rejected
//! by the renderer — the URI form is generated, never authored.
//!
//! Skeleton (A3, pinned by `tests/guide_skeleton_test.rs`): every page
//! opens with `# <title>` equal to the registry title, then a prose
//! lead, then `##` sections from the canonical menu; no page carries
//! frontmatter or a footer. Rule 1's stem relation is registry-declared
//! and corpus-wide, not literal: the wiki path and the embedded resource
//! path are both registry data, so `wiki/guide/README.md` serves as
//! `resources/guides/vault-guide.md`, the rewritten guide index; the
//! file-level 1:1 pairing is registry data and stands. Rule 4's tail:
//! every page closes with `## See also` and two to five
//! cross-references (the index page is exempt from the count but keeps
//! the section last). A runtime-rendered page's navigation declaration
//! is bound inside its [`RuntimeBytes`] variant; [`RuntimeBytes::render`]
//! composes the mirror form with relative Markdown links, and
//! [`render_resource_page`] rewrites those links to `nask://` URIs for
//! the served form.

use std::fmt::Write as _;

use thiserror::Error;

use crate::resources::ResourceCaching;

/// The served page family — the RES-10 URI taxonomy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageFamily {
    /// `nask://guide/...` — the how-to handbook.
    Guide,
    /// `nask://reference/...` — the static grammars and catalogues.
    Reference,
    /// `nask://config/...` — the configuration and customisation pages.
    Config,
}

impl PageFamily {
    /// The family's URI segment.
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Guide => "guide",
            Self::Reference => "reference",
            Self::Config => "config",
        }
    }
}

/// How a page's served bytes come to exist.
#[derive(Debug)]
pub enum PageSource {
    /// Authored in the wiki tree; the embedded resource file is
    /// generated from the wiki source.
    Authored {
        /// The embedded body (the generated resource file's bytes).
        body: &'static str,
        /// The resource file path, relative to the `nask-core` crate
        /// root — where the generator writes the rendered bytes.
        resource_path: &'static str,
    },
    /// Rendered at read time from code; no checked-in resource file
    /// exists. The wiki mirror is generated from the same renderer, and
    /// the served bytes are its `nask://`-link form produced by
    /// [`render_resource_page`].
    Runtime {
        /// How the served bytes are produced.
        bytes: RuntimeBytes,
    },
}

/// One entry of a runtime page's `## See also` navigation declaration.
///
/// The declaration is a mandatory field of each [`RuntimeBytes`] variant,
/// so a runtime page cannot be constructed without its tail. `target` is
/// a file-relative wiki path resolved against the page's `wiki_path`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeeAlsoEntry {
    /// The link label — the target page's title.
    pub label: &'static str,
    /// The file-relative wiki path of the target page.
    pub target: &'static str,
    /// The short description after the em dash, ending in a period.
    pub description: &'static str,
}

/// How a runtime-rendered page's served bytes are produced.
///
/// A fully generated page renders one code-owned catalogue
/// ([`Self::Generated`]); a hybrid page composes an authored half — the
/// policy prose — with a generated half ([`Self::Hybrid`]), so the
/// registry states the page's real source class instead of hiding the
/// authored part inside the renderer. Both classes carry their mandatory
/// [`SeeAlsoEntry`] declaration and render the same `## See also` tail;
/// neither has a checked-in resource file.
#[derive(Debug)]
pub enum RuntimeBytes {
    /// Every byte comes from one code-owned renderer (a registry- or
    /// metadata-driven catalogue).
    Generated {
        /// The catalogue renderer.
        render: fn() -> String,
        /// The page's mandatory See-also navigation declaration.
        see_also: &'static [SeeAlsoEntry],
    },
    /// An authored half composed with a generated catalogue half: the
    /// authored prose, one blank line, then the catalogue, then the
    /// See-also tail. The authored half ships as a bundled fragment; the
    /// catalogue is a pure renderer over code-owned data.
    Hybrid {
        /// The authored half — fixed policy prose.
        authored: &'static str,
        /// The generated catalogue half.
        catalogue: fn() -> String,
        /// The page's mandatory See-also navigation declaration.
        see_also: &'static [SeeAlsoEntry],
    },
}

impl RuntimeBytes {
    /// Render the wiki-mirror form of the page: the page body followed by
    /// a `## See also` tail of relative Markdown links composed from the
    /// declaration bound inside this variant. The served form rewrites
    /// the relative links to `nask://` URIs through
    /// [`render_resource_page`].
    #[must_use]
    pub fn render(&self) -> String {
        let (body, see_also) = match self {
            Self::Generated { render, see_also } => (render(), *see_also),
            Self::Hybrid {
                authored,
                catalogue,
                see_also,
            } => {
                let mut body = String::with_capacity(authored.len() + 2);
                body.push_str(authored.trim_end_matches('\n'));
                body.push_str("\n\n");
                body.push_str(catalogue().trim_start_matches('\n'));
                (body, *see_also)
            }
        };
        let mut out = body;
        let trimmed_len = out.trim_end_matches('\n').len();
        out.truncate(trimmed_len);
        out.push_str("\n\n## See also\n\n");
        for entry in see_also {
            let _ = writeln!(
                out,
                "- [{}]({}) — {}",
                entry.label, entry.target, entry.description
            );
        }
        out
    }
}

/// The page's primary audience.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageAudience {
    /// Humans and agents alike.
    Both,
    /// Primarily a human-first walkthrough.
    HumanFirst,
    /// Primarily agent-side notes.
    AgentFirst,
}

/// One page-registry entry.
#[derive(Debug)]
pub struct Page {
    /// The served URI (`nask://guide`, `nask://reference/op`, ...).
    pub uri: &'static str,
    /// The registry-declared wiki stem — the corpus-wide stem relation
    /// (the registry declares it; it is not required to equal a
    /// slugified title).
    pub stem: &'static str,
    /// The wiki-tree path, relative to the `wiki/` root.
    pub wiki_path: &'static str,
    /// The page title (the H1 and the listing title).
    pub title: &'static str,
    /// The listing description.
    pub description: &'static str,
    /// The page family.
    pub family: PageFamily,
    /// How the served bytes come to exist.
    pub source: PageSource,
    /// The page's primary audience.
    pub audience: PageAudience,
    /// The listing order key (ascending; the table is kept sorted).
    pub priority: u8,
    /// The caching class of the served bytes.
    pub caching: ResourceCaching,
    /// The owning area (a grouping label, not a tracker reference).
    pub owner: &'static str,
    /// The index page: exempt from the stem/title shape rule (its wiki
    /// stem is the tree's index; the wiki sync maps it to the wiki
    /// home page).
    pub index: bool,
}

/// The guide page bodies — the embedded resource files (generated from
/// the wiki tree; see [`render_resource_page`]).
pub const VAULT_GUIDE: &str = include_str!("../resources/guides/vault-guide.md");
/// The element-op reference body.
pub const OP_REFERENCE: &str = include_str!("../resources/guides/op-reference.md");
/// The query-DSL reference body.
pub const QUERY_DSL: &str = include_str!("../resources/guides/query-dsl.md");
/// The doc-type manifest reference body.
pub const DOC_TYPES: &str = include_str!("../resources/guides/doc-types.md");
/// The `nask://config/overview` body.
pub const CONFIG_OVERVIEW: &str = include_str!("../resources/guides/config/overview.md");
/// The `nask://config/doc-types` body.
pub const CONFIG_DOC_TYPES: &str = include_str!("../resources/guides/config/doc-types.md");
/// The `nask://config/issue-types` body.
pub const CONFIG_ISSUE_TYPES: &str = include_str!("../resources/guides/config/issue-types.md");
/// The `nask://config/workflows` body.
pub const CONFIG_WORKFLOWS: &str = include_str!("../resources/guides/config/workflows.md");
/// The `nask://config/templates` body.
pub const CONFIG_TEMPLATES: &str = include_str!("../resources/guides/config/templates.md");
/// The `nask://config/conformance` body.
pub const CONFIG_CONFORMANCE: &str = include_str!("../resources/guides/config/conformance.md");
/// The `nask://config/paths` body.
pub const CONFIG_PATHS: &str = include_str!("../resources/guides/config/paths.md");
/// The `nask://config/gating` body.
pub const CONFIG_GATING: &str = include_str!("../resources/guides/config/gating.md");
/// The `nask://config/environment` body.
pub const CONFIG_ENVIRONMENT: &str = include_str!("../resources/guides/config/environment.md");

/// The authored half of the `nask://guide/issues` hybrid page: the
/// explanation of the issue workflow. The generated half is the
/// machine/type tables ([`guide_issues_catalogue`]), rendered from the
/// same effective-workflow derivation the `vault_info` resource serves.
pub const GUIDE_ISSUES_AUTHORED: &str =
    include_str!("../resources/guides/fragments/guide-issues.md");

/// The authored half of the `nask://reference/lint` hybrid page: the
/// lint policy. The generated half is the rumdl catalogue
/// ([`crate::lint::rumdl_catalogue`]).
pub const REFERENCE_LINT_AUTHORED: &str =
    include_str!("../resources/guides/fragments/reference-lint.md");

/// The `nask://guide/overview` body.
const GUIDE_OVERVIEW: &str = include_str!("../resources/guides/guide/overview.md");
/// The `nask://guide/getting-started` body.
const GUIDE_GETTING_STARTED: &str = include_str!("../resources/guides/guide/getting-started.md");
/// The `nask://guide/docs` body.
const GUIDE_DOCS: &str = include_str!("../resources/guides/guide/docs.md");
/// The `nask://guide/editing` body.
const GUIDE_EDITING: &str = include_str!("../resources/guides/guide/editing.md");
/// The `nask://guide/links` body.
const GUIDE_LINKS: &str = include_str!("../resources/guides/guide/links.md");
/// The `nask://guide/search` body.
const GUIDE_SEARCH: &str = include_str!("../resources/guides/guide/search.md");
/// The `nask://guide/validation` body.
const GUIDE_VALIDATION: &str = include_str!("../resources/guides/guide/validation.md");
/// The `nask://guide/troubleshooting` body.
const GUIDE_TROUBLESHOOTING: &str = include_str!("../resources/guides/guide/troubleshooting.md");
/// The `nask://guide/scenarios` body.
const GUIDE_SCENARIOS: &str = include_str!("../resources/guides/guide/scenarios.md");
/// The `nask://guide/agents` body.
const GUIDE_AGENTS: &str = include_str!("../resources/guides/guide/agents.md");
/// The `nask://guide/mcp` body.
const GUIDE_MCP: &str = include_str!("../resources/guides/guide/mcp.md");
/// The `nask://reference/read` body.
const REFERENCE_READ: &str = include_str!("../resources/guides/reference/read.md");
/// The `nask://reference/cli` body.
const REFERENCE_CLI: &str = include_str!("../resources/guides/reference/cli.md");

/// Every served guide page, in listing order.
///
/// The index page (`nask://guide`) is the wiki tree's `guide/README.md`;
/// the runtime-rendered pages (`nask://config/reference`, and the hybrid
/// reference pages that share its class) have no checked-in resource
/// file — their wiki mirrors come from a code-owned renderer and their
/// served bytes are the registry-link form of the same render.
pub const PAGES: &[Page] = &[
    Page {
        uri: "nask://guide",
        stem: "guide",
        wiki_path: "guide/README.md",
        title: "Nask vault guide",
        description: "Orientation for the Nask vault: layout, schema, and tool usage.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: VAULT_GUIDE,
            resource_path: "resources/guides/vault-guide.md",
        },
        audience: PageAudience::Both,
        priority: 10,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: true,
    },
    Page {
        uri: "nask://guide/overview",
        stem: "guide/overview",
        wiki_path: "guide/overview.md",
        title: "Overview: the vault, docs, and issues",
        description: "What the vault holds — docs, issues, and the link graph — how it is \
                      discovered, and how to choose between an issue and a doc.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: GUIDE_OVERVIEW,
            resource_path: "resources/guides/guide/overview.md",
        },
        audience: PageAudience::Both,
        priority: 11,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://guide/getting-started",
        stem: "guide/getting-started",
        wiki_path: "guide/getting-started.md",
        title: "Getting started",
        description: "The first run end to end: initialise a vault, file an issue, create a \
                      doc, validate, and search.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: GUIDE_GETTING_STARTED,
            resource_path: "resources/guides/guide/getting-started.md",
        },
        audience: PageAudience::HumanFirst,
        priority: 12,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://guide/issues",
        stem: "guide/issues",
        wiki_path: "guide/issues.md",
        title: "Issues: statuses, transitions, and types",
        description: "How an issue moves: the status machine and its allowed transitions, \
                      the close wall, the issue type map, and parent/child constraints — \
                      with the live machine reported by vault_info.",
        family: PageFamily::Guide,
        source: PageSource::Runtime {
            bytes: RuntimeBytes::Hybrid {
                authored: GUIDE_ISSUES_AUTHORED,
                catalogue: guide_issues_catalogue,
                see_also: &[
                    SeeAlsoEntry {
                        label: "Configuring workflows",
                        target: "../config/workflows.md",
                        description: "the `status_*` machine keys.",
                    },
                    SeeAlsoEntry {
                        label: "Configuring issue types and fields",
                        target: "../config/issue-types.md",
                        description: "the `types:` and `issue_fields:` maps.",
                    },
                    SeeAlsoEntry {
                        label: "Configuring templates",
                        target: "../config/templates.md",
                        description: "template layout, user shadows, and the \
                                      `disabled_templates:` filter.",
                    },
                    SeeAlsoEntry {
                        label: "Scenarios: end-to-end walks",
                        target: "./scenarios.md",
                        description: "runnable walks, starting with the issue lifecycle.",
                    },
                ],
            },
        },
        audience: PageAudience::Both,
        priority: 13,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://guide/docs",
        stem: "guide/docs",
        wiki_path: "guide/docs.md",
        title: "Docs: types, templates, and conformance",
        description: "Doc types and templates, the conformance loop, the auto-managed \
                      sections, research categories, and import.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: GUIDE_DOCS,
            resource_path: "resources/guides/guide/docs.md",
        },
        audience: PageAudience::Both,
        priority: 14,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://guide/editing",
        stem: "guide/editing",
        wiki_path: "guide/editing.md",
        title: "Editing: batches, line surgery, and tokens",
        description: "Version tokens, edit batches, anchor-first line surgery, and the op \
                      token rules.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: GUIDE_EDITING,
            resource_path: "resources/guides/guide/editing.md",
        },
        audience: PageAudience::Both,
        priority: 15,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://guide/links",
        stem: "guide/links",
        wiki_path: "guide/links.md",
        title: "Links and references",
        description: "Wikilinks and doc links, Related sections and supersede edges, graph \
                      reads, and commit-message issue links.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: GUIDE_LINKS,
            resource_path: "resources/guides/guide/links.md",
        },
        audience: PageAudience::Both,
        priority: 16,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://guide/search",
        stem: "guide/search",
        wiki_path: "guide/search.md",
        title: "Search and listing",
        description: "The ranked query DSL, search scopes, listing, and the derived search \
                      index.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: GUIDE_SEARCH,
            resource_path: "resources/guides/guide/search.md",
        },
        audience: PageAudience::Both,
        priority: 17,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://guide/validation",
        stem: "guide/validation",
        wiki_path: "guide/validation.md",
        title: "Validation, lint, and doctor",
        description: "The validate loop, finding classes, embedded-block validation, and \
                      doctor repair.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: GUIDE_VALIDATION,
            resource_path: "resources/guides/guide/validation.md",
        },
        audience: PageAudience::Both,
        priority: 18,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://guide/troubleshooting",
        stem: "guide/troubleshooting",
        wiki_path: "guide/troubleshooting.md",
        title: "Troubleshooting and recovery",
        description: "Common failure symptoms, what they mean, and the recovery that clears \
                      them.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: GUIDE_TROUBLESHOOTING,
            resource_path: "resources/guides/guide/troubleshooting.md",
        },
        audience: PageAudience::Both,
        priority: 19,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://guide/scenarios",
        stem: "guide/scenarios",
        wiki_path: "guide/scenarios.md",
        title: "Scenarios: end-to-end walks",
        description: "Three runnable end-to-end walks: the issue lifecycle, a research note \
                      through conformance, and anchor-first editing.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: GUIDE_SCENARIOS,
            resource_path: "resources/guides/guide/scenarios.md",
        },
        audience: PageAudience::Both,
        priority: 20,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://guide/agents",
        stem: "guide/agents",
        wiki_path: "guide/agents.md",
        title: "Notes for agents",
        description: "Agent-side notes: the instruction text, tool vs resource vs prompt \
                      channels, result shapes, and gating.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: GUIDE_AGENTS,
            resource_path: "resources/guides/guide/agents.md",
        },
        audience: PageAudience::AgentFirst,
        priority: 21,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://guide/mcp",
        stem: "guide/mcp",
        wiki_path: "guide/mcp.md",
        title: "Using nask as an MCP server",
        description: "Connecting an MCP client: the server entry, vault selection, the stdio \
                      and HTTP transports, and startup troubleshooting.",
        family: PageFamily::Guide,
        source: PageSource::Authored {
            body: GUIDE_MCP,
            resource_path: "resources/guides/guide/mcp.md",
        },
        audience: PageAudience::Both,
        priority: 22,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://reference/op",
        stem: "reference/op",
        wiki_path: "reference/op.md",
        title: "Unified edit — element-op reference",
        description: "Full reference for the unified edit tool's typed element ops: every \
                      op's wire shape, validation rules, and effective defaults.",
        family: PageFamily::Reference,
        source: PageSource::Authored {
            body: OP_REFERENCE,
            resource_path: "resources/guides/op-reference.md",
        },
        audience: PageAudience::Both,
        priority: 30,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://reference/read",
        stem: "reference/read",
        wiki_path: "reference/read.md",
        title: "The read surface: views and parameters",
        description: "The read surface's views, the full parameter contract, and the \
                      version-token rules.",
        family: PageFamily::Reference,
        source: PageSource::Authored {
            body: REFERENCE_READ,
            resource_path: "resources/guides/reference/read.md",
        },
        audience: PageAudience::Both,
        priority: 31,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://reference/query-dsl",
        stem: "reference/query-dsl",
        wiki_path: "reference/query-dsl.md",
        title: "Query DSL reference",
        description: "Full reference for the search query DSL: grammar, fields, operators, \
                      and the search tool's scope semantics.",
        family: PageFamily::Reference,
        source: PageSource::Authored {
            body: QUERY_DSL,
            resource_path: "resources/guides/query-dsl.md",
        },
        audience: PageAudience::Both,
        priority: 32,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://reference/doc-types",
        stem: "reference/doc-types",
        wiki_path: "reference/doc-types.md",
        title: "Nask doc types",
        description: "The built-in doc-type catalog and the override model: every type's \
                      role, the auto and reserved fields, and the nask.yaml doc_types: \
                      semantics. The per-vault effective manifest is nask://schema.",
        family: PageFamily::Reference,
        source: PageSource::Authored {
            body: DOC_TYPES,
            resource_path: "resources/guides/doc-types.md",
        },
        audience: PageAudience::Both,
        priority: 33,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://reference/cli",
        stem: "reference/cli",
        wiki_path: "reference/cli.md",
        title: "CLI command index",
        description: "The CLI command tree, the vault family, and the exit-code contract.",
        family: PageFamily::Reference,
        source: PageSource::Authored {
            body: REFERENCE_CLI,
            resource_path: "resources/guides/reference/cli.md",
        },
        audience: PageAudience::HumanFirst,
        priority: 34,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://reference/lint",
        stem: "reference/lint",
        wiki_path: "reference/lint.md",
        title: "Lint rules: nask policy and the rumdl catalogue",
        description: "Nask's lint policy — default-disabled rules, curated opt-ins, \
                      overrides, and the native rule ids — plus the generated rumdl \
                      catalogue.",
        family: PageFamily::Reference,
        source: PageSource::Runtime {
            bytes: RuntimeBytes::Hybrid {
                authored: REFERENCE_LINT_AUTHORED,
                catalogue: crate::lint::rumdl_catalogue,
                see_also: &[
                    SeeAlsoEntry {
                        label: "Validation, lint, and doctor",
                        target: "../guide/validation.md",
                        description: "the validate loop, finding classes, and repairs.",
                    },
                    SeeAlsoEntry {
                        label: "Configuring conformance, sections, and lint",
                        target: "../config/conformance.md",
                        description: "conformance severities, section toggles, and lint modes.",
                    },
                ],
            },
        },
        audience: PageAudience::Both,
        priority: 35,
        caching: ResourceCaching::Static,
        owner: "resources",
        index: false,
    },
    Page {
        uri: "nask://config/reference",
        stem: "config/reference",
        wiki_path: "config/reference.md",
        title: "Configuration reference",
        description: "Every nask.yaml key with its type, default, strictness, set-ability \
                      verdict, and effect — generated from the config registry that also \
                      drives `nask config list`.",
        family: PageFamily::Config,
        source: PageSource::Runtime {
            bytes: RuntimeBytes::Generated {
                render: crate::config::reference_page,
                see_also: &[
                    SeeAlsoEntry {
                        label: "Configuration overview",
                        target: "./overview.md",
                        description: "where each configuration area lives and how the \
                                      config pages fit together.",
                    },
                    SeeAlsoEntry {
                        label: "Environment overrides",
                        target: "./environment.md",
                        description: "the environment variables that shadow the file, and \
                                      their precedence.",
                    },
                ],
            },
        },
        audience: PageAudience::Both,
        priority: 40,
        caching: ResourceCaching::Static,
        owner: "config",
        index: false,
    },
    Page {
        uri: "nask://config/overview",
        stem: "config/overview",
        wiki_path: "config/overview.md",
        title: "Configuration overview",
        description: "Where each configuration area lives and how the config pages fit \
                      together.",
        family: PageFamily::Config,
        source: PageSource::Authored {
            body: CONFIG_OVERVIEW,
            resource_path: "resources/guides/config/overview.md",
        },
        audience: PageAudience::Both,
        priority: 41,
        caching: ResourceCaching::Static,
        owner: "config",
        index: false,
    },
    Page {
        uri: "nask://config/doc-types",
        stem: "config/doc-types",
        wiki_path: "config/doc-types.md",
        title: "Configuring doc types",
        description: "The doc_types: override model: shallow replacement by name, \
                      new-type registration, and template resolution.",
        family: PageFamily::Config,
        source: PageSource::Authored {
            body: CONFIG_DOC_TYPES,
            resource_path: "resources/guides/config/doc-types.md",
        },
        audience: PageAudience::Both,
        priority: 42,
        caching: ResourceCaching::Static,
        owner: "config",
        index: false,
    },
    Page {
        uri: "nask://config/issue-types",
        stem: "config/issue-types",
        wiki_path: "config/issue-types.md",
        title: "Configuring issue types and fields",
        description: "The types: and issue_fields: configuration: issue type machines, \
                      leaf rules, and additive fields.",
        family: PageFamily::Config,
        source: PageSource::Authored {
            body: CONFIG_ISSUE_TYPES,
            resource_path: "resources/guides/config/issue-types.md",
        },
        audience: PageAudience::Both,
        priority: 43,
        caching: ResourceCaching::Static,
        owner: "config",
        index: false,
    },
    Page {
        uri: "nask://config/workflows",
        stem: "config/workflows",
        wiki_path: "config/workflows.md",
        title: "Configuring workflows",
        description: "The status_* machine keys: statuses, sequences, exit rules, and the \
                      close wall.",
        family: PageFamily::Config,
        source: PageSource::Authored {
            body: CONFIG_WORKFLOWS,
            resource_path: "resources/guides/config/workflows.md",
        },
        audience: PageAudience::Both,
        priority: 44,
        caching: ResourceCaching::Static,
        owner: "config",
        index: false,
    },
    Page {
        uri: "nask://config/templates",
        stem: "config/templates",
        wiki_path: "config/templates.md",
        title: "Configuring templates",
        description: "Template layout, user shadows, and the disabled_templates: filter.",
        family: PageFamily::Config,
        source: PageSource::Authored {
            body: CONFIG_TEMPLATES,
            resource_path: "resources/guides/config/templates.md",
        },
        audience: PageAudience::Both,
        priority: 45,
        caching: ResourceCaching::Static,
        owner: "config",
        index: false,
    },
    Page {
        uri: "nask://config/conformance",
        stem: "config/conformance",
        wiki_path: "config/conformance.md",
        title: "Configuring conformance, sections, and lint",
        description: "Conformance severities, section toggles, and the lint block-parser \
                      mode.",
        family: PageFamily::Config,
        source: PageSource::Authored {
            body: CONFIG_CONFORMANCE,
            resource_path: "resources/guides/config/conformance.md",
        },
        audience: PageAudience::Both,
        priority: 46,
        caching: ResourceCaching::Static,
        owner: "config",
        index: false,
    },
    Page {
        uri: "nask://config/paths",
        stem: "config/paths",
        wiki_path: "config/paths.md",
        title: "Configuring paths and multi-board layout",
        description: "Content roots and multi-board layouts: `paths.docs`, `paths.issues`, and \
                      project scoping.",
        family: PageFamily::Config,
        source: PageSource::Authored {
            body: CONFIG_PATHS,
            resource_path: "resources/guides/config/paths.md",
        },
        audience: PageAudience::Both,
        priority: 47,
        caching: ResourceCaching::Static,
        owner: "config",
        index: false,
    },
    Page {
        uri: "nask://config/gating",
        stem: "config/gating",
        wiki_path: "config/gating.md",
        title: "Configuring tool gating",
        description: "The tools: block: enabling, disabling, and gating tool surfaces per \
                      client.",
        family: PageFamily::Config,
        source: PageSource::Authored {
            body: CONFIG_GATING,
            resource_path: "resources/guides/config/gating.md",
        },
        audience: PageAudience::Both,
        priority: 48,
        caching: ResourceCaching::Static,
        owner: "config",
        index: false,
    },
    Page {
        uri: "nask://config/environment",
        stem: "config/environment",
        wiki_path: "config/environment.md",
        title: "Environment overrides",
        description: "The environment variables nask reads: vault discovery, content roots, \
                      author identity, precedence over the config file, and shell examples.",
        family: PageFamily::Config,
        source: PageSource::Authored {
            body: CONFIG_ENVIRONMENT,
            resource_path: "resources/guides/config/environment.md",
        },
        audience: PageAudience::Both,
        priority: 49,
        caching: ResourceCaching::Static,
        owner: "config",
        index: false,
    },
];

/// The registry entry for `uri`, if it is a served page.
#[must_use]
pub fn page_by_uri(uri: &str) -> Option<&'static Page> {
    PAGES.iter().find(|page| page.uri == uri)
}

/// The registry entry whose wiki-tree path is `wiki_path`.
#[must_use]
pub fn page_by_wiki_path(wiki_path: &str) -> Option<&'static Page> {
    PAGES.iter().find(|page| page.wiki_path == wiki_path)
}

/// Every config-family page, in listing order.
pub fn config_pages() -> impl Iterator<Item = &'static Page> {
    PAGES
        .iter()
        .filter(|page| page.family == PageFamily::Config)
}

/// The `valid URIs` tail of the unknown-resource message, built from the
/// registry so the diagnostic cannot drift from the served surface.
#[must_use]
pub fn valid_uris_message() -> String {
    let mut message = String::from("valid URIs: ");
    for (index, page) in PAGES.iter().enumerate() {
        if index > 0 {
            message.push_str(", ");
        }
        message.push_str(page.uri);
    }
    message.push_str(", nask://schema, nask://template/docs/{name}, nask://template/issues/{name}");
    message
}

/// True when a `nask://` token names a served target: a registry page,
/// the effective schema, or a side-scoped template placeholder or
/// built-in name.
#[must_use]
pub fn resolves_nask_token(token: &str) -> bool {
    if token == "nask://schema" || page_by_uri(token).is_some() {
        return true;
    }
    [
        ("nask://template/docs/", crate::template::TemplateSide::Docs),
        (
            "nask://template/issues/",
            crate::template::TemplateSide::Issues,
        ),
    ]
    .into_iter()
    .find_map(|(prefix, side)| token.strip_prefix(prefix).map(|name| (side, name)))
    .is_some_and(|(side, name)| name == "{name}" || side.is_builtin(name))
}

/// Every `nask://` token in `text`, in order of appearance. Tokens run
/// over URI characters (alphanumerics plus `/ _ - . { }`); a trailing
/// `.` or `,` is punctuation and is trimmed.
#[must_use]
pub fn nask_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("nask://") {
        let tail = &rest[start..];
        let after = &tail["nask://".len()..];
        let end = "nask://".len()
            + after
                .char_indices()
                .find(|(_, c)| {
                    !(c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '.' | '{' | '}'))
                })
                .map_or(after.len(), |(index, _)| index);
        let token = tail[..end].trim_end_matches(['.', ',', ':']);
        // A bare scheme mention ("any nask:// resource", "with or without
        // the nask:// scheme") names no target — only tokens carrying a
        // path are references the gates resolve.
        if token.len() > "nask://".len() {
            tokens.push(token.to_string());
        }
        rest = &tail[end..];
    }
    tokens
}

/// Every markdown link destination in `text` — fenced blocks and inline
/// code spans excluded — in order of appearance.
#[must_use]
pub fn link_targets(text: &str) -> Vec<String> {
    let mask = mask_code(text);
    let mut targets = Vec::new();
    let mut cursor = 0usize;
    while let Some(hit) = find_close_bracket(&mask[cursor..]) {
        let dest_start = cursor + hit + 2;
        let Some(close) = mask[dest_start..].iter().position(|&byte| byte == b')') else {
            break;
        };
        let dest_end = dest_start + close;
        let raw = &text[dest_start..dest_end];
        if let Some(target) = raw.split_whitespace().next() {
            targets.push(target.to_string());
        }
        cursor = dest_end;
    }
    targets
}

/// Render one wiki page to its resource output: every file-relative page
/// link becomes its registry `nask://` URI; every other byte is
/// preserved.
///
/// # Errors
///
/// [`GuideError::UnresolvedLink`] when a file-relative target does not
/// name a served page; [`GuideError::BannedLink`] when the source
/// carries a `nask://` markdown link or an absolute path (the wiki
/// source uses file-relative links; URIs are generated);
/// [`GuideError::MalformedLink`] when a link has no closing `)`.
pub fn render_resource_page(wiki_path: &str, source: &str) -> Result<String, GuideError> {
    let mask = mask_code(source);
    let mut out = String::with_capacity(source.len());
    let mut copy = 0usize;
    let mut scan = 0usize;
    while let Some(hit) = find_close_bracket(&mask[scan..]) {
        let dest_start = scan + hit + 2;
        let Some(close) = mask[dest_start..].iter().position(|&byte| byte == b')') else {
            return Err(GuideError::MalformedLink {
                page: wiki_path.to_string(),
                offset: scan + hit,
            });
        };
        let dest_end = dest_start + close;
        let raw = &source[dest_start..dest_end];
        let target = raw.split_whitespace().next().unwrap_or("");
        if let Some(uri) = resolve_link(wiki_path, target)? {
            out.push_str(&source[copy..dest_start]);
            out.push_str(&uri);
            out.push_str(&raw[target.len()..]);
            copy = dest_end;
        }
        scan = dest_end;
    }
    out.push_str(&source[copy..]);
    Ok(out)
}

/// Resolve a markdown link target found in the wiki page at `wiki_path`.
///
/// Returns `Ok(None)` for targets that are not page references
/// (same-page anchors, external URLs); `Ok(Some(uri))` for a
/// file-relative target that names a served page (any `#fragment` is
/// carried onto the URI); an error for a `nask://` link, an absolute
/// path, or a relative target that names no served page.
///
/// # Errors
///
/// [`GuideError::BannedLink`] / [`GuideError::UnresolvedLink`] as
/// described above.
pub fn resolve_link(wiki_path: &str, target: &str) -> Result<Option<String>, GuideError> {
    if target.is_empty() || target.starts_with('#') {
        return Ok(None);
    }
    for prefix in ["http://", "https://", "mailto:"] {
        if target.starts_with(prefix) {
            return Ok(None);
        }
    }
    if target.starts_with("nask://") || target.starts_with('/') {
        return Err(GuideError::BannedLink {
            page: wiki_path.to_string(),
            target: target.to_string(),
        });
    }
    let (path_part, fragment) = match target.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (target, None),
    };
    let resolved =
        resolve_relative(wiki_path, path_part).ok_or_else(|| GuideError::UnresolvedLink {
            page: wiki_path.to_string(),
            target: target.to_string(),
        })?;
    let Some(page) = page_by_wiki_path(&resolved) else {
        return Err(GuideError::UnresolvedLink {
            page: wiki_path.to_string(),
            target: target.to_string(),
        });
    };
    Ok(Some(match fragment {
        Some(fragment) => format!("{}#{fragment}", page.uri),
        None => page.uri.to_string(),
    }))
}

/// Resolve `target` (a relative path) against the directory of
/// `wiki_path` within the wiki tree. Returns `None` when the path
/// escapes the tree root.
fn resolve_relative(wiki_path: &str, target: &str) -> Option<String> {
    let base = wiki_path.rsplit_once('/').map_or("", |(dir, _)| dir);
    let mut segments: Vec<&str> = if base.is_empty() {
        Vec::new()
    } else {
        base.split('/').collect()
    };
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            other => segments.push(other),
        }
    }
    Some(segments.join("/"))
}

/// The byte offset of the next `](` pair in `mask`, if any.
fn find_close_bracket(mask: &[u8]) -> Option<usize> {
    mask.windows(2).position(|pair| pair == b"](")
}

/// `source` with fenced code blocks and inline code spans blanked out
/// (spaces), byte offsets and line structure preserved — the form the
/// scanners use so examples never fire (link liveness, token liveness, and
/// the editorial-hygiene gate).
#[must_use]
pub fn masked_code(source: &str) -> String {
    String::from_utf8(mask_code(source)).unwrap_or_else(|_| source.to_string())
}

/// Mask fenced code blocks and inline code spans with spaces, preserving
/// byte offsets and the trailing newline of every line, so masked lines
/// align with the source lines by index. The mask is only used to locate
/// link syntax — code spans carry example syntax, never live links.
fn mask_code(source: &str) -> Vec<u8> {
    let mut mask = source.as_bytes().to_vec();
    let mut offset = 0usize;
    let mut in_fence = false;
    for line in source.split_inclusive('\n') {
        // The newline byte survives: callers map a masked line back to
        // the source by index, so masking must not merge lines.
        let content = line.strip_suffix('\n').unwrap_or(line);
        let range = offset..offset + content.len();
        let trimmed = line.trim_start();
        let fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if fence {
            mask[range].fill(b' ');
            in_fence = !in_fence;
        } else if in_fence {
            mask[range].fill(b' ');
        } else {
            mask_inline_spans(&mut mask[range]);
        }
        offset += line.len();
    }
    mask
}

/// Mask backtick code spans within one line (byte range into `line`).
fn mask_inline_spans(line: &mut [u8]) {
    let mut index = 0usize;
    while index < line.len() {
        if line[index] != b'`' {
            index += 1;
            continue;
        }
        let open = index;
        while index < line.len() && line[index] == b'`' {
            index += 1;
        }
        let run = index - open;
        let mut close = None;
        let mut probe = index;
        while probe < line.len() {
            if line[probe] != b'`' {
                probe += 1;
                continue;
            }
            let start = probe;
            while probe < line.len() && line[probe] == b'`' {
                probe += 1;
            }
            if probe - start == run {
                close = Some(probe);
                break;
            }
        }
        let end = close.unwrap_or(line.len());
        line[open..end].fill(b' ');
        index = end;
    }
}

/// Failures of the wiki-to-resource render.
#[derive(Debug, Error)]
pub enum GuideError {
    /// A file-relative link names no served page.
    #[error(
        "wiki page {page}: link target {target:?} does not resolve to a served page — \
         fix the path or add the page to the registry"
    )]
    UnresolvedLink {
        /// The wiki-tree path of the page carrying the link.
        page: String,
        /// The offending link target.
        target: String,
    },
    /// A banned link form: the wiki source uses file-relative links.
    #[error(
        "wiki page {page}: banned link target {target:?} — the wiki source uses \
         file-relative links; nask:// URIs are generated, never authored"
    )]
    BannedLink {
        /// The wiki-tree path of the page carrying the link.
        page: String,
        /// The offending link target.
        target: String,
    },
    /// A link with no closing `)`.
    #[error("wiki page {page}: malformed link at byte {offset}")]
    MalformedLink {
        /// The wiki-tree path of the page carrying the link.
        page: String,
        /// The byte offset of the `](`.
        offset: usize,
    },
}

/// A one-line report of every link in `source` that fails to resolve —
/// used by the liveness gate to name all offenders, not the first.
#[must_use]
pub fn link_liveness_findings(wiki_path: &str, source: &str) -> Vec<String> {
    link_targets(source)
        .iter()
        .filter_map(|target| match resolve_link(wiki_path, target) {
            Ok(_) => None,
            Err(error) => Some(error.to_string()),
        })
        .collect()
}

/// The `nask://` tokens in `source` that resolve to no served target.
#[must_use]
pub fn nask_liveness_findings(source: &str) -> Vec<String> {
    nask_tokens(source)
        .into_iter()
        .filter(|token| !resolves_nask_token(token))
        .collect()
}

/// The generated half of the `nask://guide/issues` page: the built-in
/// simple and full-FSM status machines plus the default issue type map,
/// rendered from the same [`crate::workflow::EffectiveWorkflow`]
/// derivation the `vault_info` resource serializes — a machine/type
/// change moves both surfaces in one commit.
#[must_use]
pub fn guide_issues_catalogue() -> String {
    let mut out = String::new();
    let simple = crate::workflow::EffectiveWorkflow::built_in_simple();
    let fsm = crate::workflow::EffectiveWorkflow::built_in_fsm();

    out.push_str("## Status machine\n\n");
    out.push_str("A vault with no `status_*` keys runs the built-in simple machine.\n\n");
    render_machine(&mut out, &simple);
    out.push_str(
        "\n`nask init --workflow fsm` writes the full review-as-state machine instead.\n\n",
    );
    render_machine(&mut out, &fsm);

    out.push_str("\n## Issue types\n\n");
    out.push_str(
        "The built-in default issue type map; every type inherits the machine above \
         unless the vault configures its own.\n\n",
    );
    render_type_table(&mut out, &simple);
    out
}

/// Render one machine block: the sequence, the close sources, the
/// escape hatches, and the per-status transition table.
fn render_machine(out: &mut String, workflow: &crate::workflow::EffectiveWorkflow) {
    let machine = &workflow.status_machine;
    let _ = writeln!(out, "- Sequence: `{}`", join_backticked(&machine.sequence));
    let close = if machine.close_sources.is_empty() {
        "no configured status".to_string()
    } else {
        join_backticked(&machine.close_sources)
    };
    let _ = writeln!(out, "- May close: {close}");
    if !machine.escape_hatches.is_empty() {
        let _ = writeln!(
            out,
            "- Escape hatch: `{}`",
            machine.escape_hatches.join("`, `")
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "| Status | Allowed targets |");
    let _ = writeln!(out, "| --- | --- |");
    for rule in &machine.exit_rules {
        let _ = writeln!(out, "| `{}` | {} |", rule.from, join_backticked(&rule.to));
    }
}

/// Render the issue type table: initial status, the leaf rule, and the
/// child roll-up flag.
fn render_type_table(out: &mut String, workflow: &crate::workflow::EffectiveWorkflow) {
    let _ = writeln!(out, "| Type | Starts in | Leaf | Roll-up |");
    let _ = writeln!(out, "| --- | --- | --- | --- |");
    for issue_type in &workflow.issue_types {
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {} | {} |",
            issue_type.name,
            issue_type.initial,
            yes_no(issue_type.leaf),
            yes_no(issue_type.done_when_children_done)
        );
    }
}

/// A comma-separated list with every item backticked.
fn join_backticked(items: &[String]) -> String {
    items
        .iter()
        .map(|item| format!("`{item}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `yes`/`no` for the table cells.
const fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}
