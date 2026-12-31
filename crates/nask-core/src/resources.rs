// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Bundled content resources — everything content-like ships under
//! `resources/` on disk and is embedded at build time via `include_str!`.
//!
//! Layout (under `crates/nask-core/resources/`):
//!
//! ```text
//! templates/docs/    doc-type templates (core types + doc formats, one
//!                     per-type subdirectory: docs/<type>/<type>.md)
//! templates/issues/  issue-body templates
//! schemas/           the default doc-type schema written by `nask init`
//! guides/            the embedded guide pages, generated from the `wiki/`
//!                     source tree — see [`crate::guide`] for the page
//!                     registry (the single source for the read dispatch,
//!                     the listing, and the guide gates)
//! prompts/           MCP prompt templates (create_issue, file_finding,
//!                     import_docs, link_records, new_adr, plan_work,
//!                     repair_vault, review_issue, search_vault,
//!                     triage_issue, vault_guide)
//! instructions.md    the system-instruction payload wired onto
//!                     InitializeResult.instructions via
//!                     `ServerConfig::with_instructions` (both protocol
//!                     eras); task-oriented front door, budget 1,200 chars,
//!                     zero tool-inventory enumeration
//! instructions-codex.md  the Codex-safe variant, budget 512 chars (fits
//!                     under the harness's 512-char truncation wholesale)
//! misc/              small fragments written into vaults (the
//!                     .gitignore sections, the `nask init` config
//!                     templates `init-config-{full,minimal}.tmpl`,
//!                     and the built-in default `types:`/`archive:`
//!                     fragment `default-config.yaml`)
//! ```
//!
//! Rule: no crate holds content-like strings inline. Templates load via
//! [`crate::template`], the default `types:`/`archive:` fragment via
//! [`crate::workflow`], and the cross-cutting items (guide, prompts,
//! default schema, gitignore fragments) through the accessors here. The
//! MCP server and CLI consume these accessors — nask-mcp renders the
//! prompt templates with [`render_prompt`].
//!
//! Serving: [`read_resource_uri`] is THE single-source read dispatch for
//! every `nask://` URI. All three read channels compose it —
//! the MCP `resources/read` handler, the MCP `resource_get` tool, and the
//! CLI `nask resource get` command — so one URI serves byte-identical
//! content through every channel and there is no parallel implementation
//! to drift.

use std::fs;

use serde_yaml::{Mapping, Value};
use thiserror::Error;

use crate::doc;
use crate::guide;
use crate::template::{
    TemplateError, TemplateSide, ctx_for, render, resolve_issue_template, resolve_template,
    validate_template_name,
};
use crate::vault::Vault;

// The guide page bodies moved to the page registry ([`crate::guide`]),
// which owns the page table and the wiki-source generation; re-exported
// here so the bundled-content accessors keep one import path.
pub use crate::guide::{
    CONFIG_CONFORMANCE, CONFIG_DOC_TYPES, CONFIG_ENVIRONMENT, CONFIG_GATING, CONFIG_ISSUE_TYPES,
    CONFIG_OVERVIEW, CONFIG_PATHS, CONFIG_TEMPLATES, CONFIG_WORKFLOWS, DOC_TYPES, OP_REFERENCE,
    QUERY_DSL, VAULT_GUIDE,
};

/// The system-instruction payload wired
/// onto `InitializeResult.instructions` via `ServerConfig::with_instructions`
/// — which reaches BOTH protocol eras (`initialize` and `server/discover`,
/// whose `from_server_info` copies the field). Task-oriented front door:
/// workflow order, the prompt-versus-tool rule, close and validation
/// steps, failure recovery, and token-economy rules; zero tool-inventory
/// enumeration (the harness already lists the tools).
/// Serve `.trim()`ed: the content is 1,192 chars (budget 1,200).
pub const INSTRUCTIONS: &str = include_str!("../resources/instructions.md");

/// The Codex-safe instructions variant:
/// 510 chars (budget 512), fitting under the ChatGPT/Codex 512-char
/// truncation wholesale. Embedded so harnesses with hard cutoffs can be
/// wired to it without re-deriving the text; the wire ships
/// [`INSTRUCTIONS`].
pub const INSTRUCTIONS_CODEX_SAFE: &str = include_str!("../resources/instructions-codex.md");

/// The `vault_guide` MCP prompt template (`{{ vault_root }}`).
pub const PROMPT_VAULT_GUIDE: &str = include_str!("../resources/prompts/vault-guide.md");

/// The `new_adr` MCP prompt template (`{{ title }}`, `{{ status }}`).
pub const PROMPT_NEW_ADR: &str = include_str!("../resources/prompts/new_adr.md");

/// The `triage_issue` MCP prompt template (`{{ id }}`, `{{ title }}`,
/// `{{ status }}`).
pub const PROMPT_TRIAGE_ISSUE: &str = include_str!("../resources/prompts/triage_issue.md");

/// The `create_issue` MCP prompt template (`{{ title }}`, `{{ type }}`,
/// `{{ issue_types }}`, `{{ default_type }}`, `{{ project_note }}`).
pub const PROMPT_CREATE_ISSUE: &str = include_str!("../resources/prompts/create_issue.md");

/// The `file_finding` MCP prompt template (`{{ title }}`,
/// `{{ issue_types }}`, `{{ default_type }}`, `{{ project_note }}`,
/// `{{ severity_clause }}`).
pub const PROMPT_FILE_FINDING: &str = include_str!("../resources/prompts/file_finding.md");

/// The `plan_work` MCP prompt template (`{{ id }}`, `{{ title }}`,
/// `{{ type }}`, `{{ status }}`, `{{ parent_clause }}`,
/// `{{ project_note }}`).
pub const PROMPT_PLAN_WORK: &str = include_str!("../resources/prompts/plan_work.md");

/// The `review_issue` MCP prompt template (`{{ id }}`, `{{ title }}`,
/// `{{ type }}`, `{{ status }}`).
pub const PROMPT_REVIEW_ISSUE: &str = include_str!("../resources/prompts/review_issue.md");

/// The `link_records` MCP prompt template (`{{ source }}`,
/// `{{ source_kind }}`, `{{ target }}`, `{{ target_kind }}`,
/// `{{ relation }}`, `{{ op_clause }}`).
pub const PROMPT_LINK_RECORDS: &str = include_str!("../resources/prompts/link_records.md");

/// The `repair_vault` MCP prompt template (`{{ scope_clause }}`).
pub const PROMPT_REPAIR_VAULT: &str = include_str!("../resources/prompts/repair_vault.md");

/// The `search_vault` MCP prompt template (`{{ query }}`, `{{ scope }}`).
pub const PROMPT_SEARCH_VAULT: &str = include_str!("../resources/prompts/search_vault.md");

/// The `import_docs` MCP prompt template (`{{ path }}`, `{{ route }}`,
/// `{{ type_clause }}`).
pub const PROMPT_IMPORT_DOCS: &str = include_str!("../resources/prompts/import_docs.md");

/// The built-in default doc-type schema (compiled into the binary, never
/// written to disk by `nask init`). Per-vault customization lives in the
/// nask.yaml `doc_types:` block (see [`crate::schema::SchemaConfig`]).
pub const DEFAULT_SCHEMA_YAML: &str = include_str!("../resources/schemas/default.yaml");

/// The JSON Schema (Draft 7) describing the `nask.yaml` config surface,
/// served by `nask config schema --print` / `--install`: the file
/// under `resources/schemas/nask-yaml.json` is the single source of
/// truth, embedded at build time and loaded by
/// [`crate::editor::nask_yaml_json_schema`]. The editor crate keeps the
/// parse-site cross-reference comments near that loader (JSON cannot
/// hold comments).
pub const NASK_YAML_SCHEMA: &str = include_str!("../resources/schemas/nask-yaml.json");

/// The legacy archive gitignore section older writers appended
/// to the vault root's `.gitignore`: `closed.jsonl` stays
/// git-tracked, `trash.jsonl` ignored. Retained ONLY as the byte-identity
/// reference for the `doctor fix` migration ([`crate::hygiene`]) — no
/// writer emits it anymore; the shipped archive rules live in
/// [`SCOPED_ISSUES_GITIGNORE`].
pub const ARCHIVE_GITIGNORE_SECTION: &str = include_str!("../resources/misc/archive-gitignore.txt");

/// The legacy vault-config gitignore section older writers
/// appended to the vault root's `.gitignore`: `.nask/*`
/// masks derived state while the child negations keep `.nask/nask.yaml`
/// and `.nask/templates/` tracked. Retained ONLY as the byte-identity
/// reference for the `doctor fix` migration ([`crate::hygiene`]) — the
/// negation form is fragile and no writer emits it
/// anymore; the shipped rules live in [`SCOPED_NASK_GITIGNORE`]. The
/// first line is the section's marker (its idempotency key).
pub const VAULT_GITIGNORE_SECTION: &str = include_str!("../resources/misc/vault-gitignore.txt");

/// The `.nask/.gitignore` scoped section: positive-only
/// patterns that keep the derived index cache (including parked rebuild
/// siblings), operation locks, and stale schema copies untracked while
/// `nask.yaml` and `templates/**` stay trackable. The first line is the
/// section's marker (its idempotency key).
pub const SCOPED_NASK_GITIGNORE: &str = include_str!("../resources/misc/scoped-nask-gitignore.txt");

/// The docs-tree `.gitignore` scoped section: `.trash/`
/// (unanchored, so it matches at any depth — mirroring the scanner's
/// any-depth `.trash` skip).
pub const SCOPED_DOCS_GITIGNORE: &str = include_str!("../resources/misc/scoped-docs-gitignore.txt");

/// The issues-tree `.gitignore` scoped section: `.trash/` plus
/// `**/.archive/trash.jsonl` (covering the global and every per-project
/// archive) while `closed.jsonl` stays trackable in both. The first line
/// is the section's marker (its idempotency key).
pub const SCOPED_ISSUES_GITIGNORE: &str =
    include_str!("../resources/misc/scoped-issues-gitignore.txt");

/// The full `nask.yaml` skeleton written by `nask init --write-full`
/// (status machine, index policy, doc sections, doc-type overrides,
/// disabled templates, path overrides). A Rust `format!`-style
/// template: `{prefix_yaml}` (named), four positional `{}` (custom
/// statuses, sequence, exit rules, the machine-derived
/// `types:`/`archive:` fragment — [`crate::workflow::default_config_fragment`]),
/// literal braces escaped as `{{}}`. Rendered by
/// [`Vault::init_with_workflow`](crate::vault::Vault::init_with_workflow);
/// the generated file is byte-pinned by
/// `init_write_full_renders_the_resource_template` in
/// `crates/nask-core/tests/vault_test.rs`.
pub const INIT_CONFIG_FULL: &str = include_str!("../resources/misc/init-config-full.tmpl");

/// The minimal `nask.yaml` skeleton written by `nask init`: version and
/// prefix, plus the explicit `status_*` block via the `{status_block}`
/// placeholder when `--workflow fsm` opts into the full FSM (empty for
/// the compiled-in simple default). Rendered by
/// [`Vault::init`](crate::vault::Vault::init); the generated file is
/// byte-pinned by `init_minimal_renders_the_resource_template` in
/// `crates/nask-core/tests/vault_test.rs`.
pub const INIT_CONFIG_MINIMAL: &str = include_str!("../resources/misc/init-config-minimal.tmpl");

/// Render a bundled prompt template with a string context.
///
/// Values are inserted as strings; missing variables render as the empty
/// string (minijinja's default lenient behavior).
///
/// # Errors
///
/// [`TemplateError::Render`] when the template source is invalid.
pub fn render_prompt(source: &str, values: &[(&str, &str)]) -> Result<String, TemplateError> {
    let mut ctx = Mapping::new();
    for (key, value) in values {
        ctx.insert(
            Value::String((*key).to_string()),
            Value::String((*value).to_string()),
        );
    }
    render(source, &ctx)
}

/// The caching class of a served resource — the caching decision
/// table, single-sourced here so every read channel carries identical
/// hints. Static bundled references (`guide`, `reference/op`,
/// `reference/query-dsl`, `reference/doc-types`) are identical for every recipient; the
/// vault-derived results (the effective schema, the template renders)
/// reflect this vault's config and shadows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceCaching {
    /// A static bundled reference: identical for every recipient —
    /// caches long (300,000 ms) and public.
    Static,
    /// A vault-derived result (the effective schema, a template
    /// render): reflects this vault's config — caches briefly
    /// (60,000 ms) and privately.
    VaultDerived,
}

impl ResourceCaching {
    /// The `ttlMs` caching hint (milliseconds) for this class
    /// (the caching decision values).
    #[must_use]
    pub const fn ttl_ms(self) -> u64 {
        match self {
            Self::Static => 300_000,
            Self::VaultDerived => 60_000,
        }
    }

    /// The `cacheScope` for this class: `"public"` for static bundled
    /// references, `"private"` for vault-derived results.
    #[must_use]
    pub const fn cache_scope(self) -> &'static str {
        match self {
            Self::Static => "public",
            Self::VaultDerived => "private",
        }
    }
}

/// One resource-listing entry — the single-source assembly behind the
/// protocol `resources/list` channel and the CLI `vault resources list`
/// porcelain: the registry drives the page entries, and the effective
/// schema plus this vault's concrete template resources complete the
/// set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceEntry {
    /// The served URI.
    pub uri: String,
    /// The programmatic name.
    pub name: String,
    /// The display title.
    pub title: String,
    /// The listing description.
    pub description: String,
    /// The MIME type of the served bytes.
    pub mime_type: &'static str,
    /// The registry page's audience (`None` for the schema and the
    /// template entries).
    pub audience: Option<guide::PageAudience>,
    /// The registry page's ascending order key (`None` for the schema
    /// and the template entries).
    pub order_key: Option<u8>,
}

impl ResourceEntry {
    /// The audience as protocol role strings (`"user"`/`"assistant"`),
    /// in the registry's declaration order.
    #[must_use]
    pub fn audience_roles(&self) -> Option<Vec<&'static str>> {
        self.audience.map(|audience| match audience {
            guide::PageAudience::Both => vec!["user", "assistant"],
            guide::PageAudience::HumanFirst => vec!["user"],
            guide::PageAudience::AgentFirst => vec!["assistant"],
        })
    }

    /// The registry order key scaled into the protocol's `0.0..=1.0`
    /// attention range: the first page (key 10) reads 0.9, the last
    /// page (49) 0.51. Lower order key, stronger suggestion.
    #[must_use]
    pub fn scaled_priority(&self) -> Option<f32> {
        self.order_key
            .map(|key| (1.0 - f32::from(key) / 100.0).clamp(0.0, 1.0))
    }
}

/// The resource listing for one vault — THE single-source listing
/// assembly: the effective schema, one entry per page-registry row (the
/// guide, reference, and config pages — the same table the read
/// dispatch serves from), then one entry per enabled/visible doc-side
/// template name, then one entry per enabled/visible issue-side
/// template name.
///
/// # Errors
///
/// [`TemplateError`] when the `disabled_templates:` config block is
/// malformed — the listing must not advertise templates whose use
/// fails loudly.
pub fn resource_listing(vault: &Vault) -> Result<Vec<ResourceEntry>, TemplateError> {
    let mut entries = vec![ResourceEntry {
        uri: "nask://schema".to_string(),
        name: "Effective vault schema".to_string(),
        title: "Effective vault schema".to_string(),
        description: "The effective schema of this vault (the built-in doc-type manifest with \
                      nask.yaml doc_types: overrides applied and any declared issue_fields: \
                      included), as YAML text."
            .to_string(),
        mime_type: "application/yaml",
        audience: None,
        order_key: None,
    }];
    for page in guide::PAGES {
        entries.push(ResourceEntry {
            uri: page.uri.to_string(),
            name: page.title.to_string(),
            title: page.title.to_string(),
            description: page.description.to_string(),
            mime_type: "text/markdown",
            audience: Some(page.audience),
            order_key: Some(page.priority),
        });
    }
    for side in TemplateSide::ALL {
        for name in template_resource_names(vault, side)? {
            entries.push(ResourceEntry {
                uri: format!("nask://template/{}/{name}", side.as_str()),
                name: format!("{}: {name}", side.resource_label()),
                title: format!("{}: {name}", side.resource_label()),
                description: side.resource_description().to_string(),
                mime_type: "text/markdown",
                audience: None,
                order_key: None,
            });
        }
    }
    Ok(entries)
}

/// The concrete template resource names for one side (`docs` or
/// `issues`): that side's built-in templates minus the disabled set,
/// plus that side's valid user shadows, sorted ascending. The two sides
/// are enumerated independently — a name on both sides appears on both
/// sides.
///
/// User doc shadows live in per-type subdirs (`docs/<name>/<name>.md`)
/// and issue-side shadows flat (`issues/<name>.md`); a shadow name that
/// is not one normal path segment is skipped.
///
/// # Errors
///
/// [`TemplateError`] when the `disabled_templates:` config block is
/// malformed.
pub fn template_resource_names(
    vault: &Vault,
    side: TemplateSide,
) -> Result<Vec<String>, TemplateError> {
    let disabled = crate::template::vault_disabled_templates(vault)?;
    let mut names: Vec<String> = side
        .builtin_templates()
        .iter()
        .map(|(name, _)| (*name).to_string())
        .filter(|name| !disabled.iter().any(|disabled| disabled == name))
        .collect();
    match side {
        TemplateSide::Docs => {
            let user_docs_dir = vault.root.join(".nask").join("templates").join("docs");
            if let Ok(entries) = fs::read_dir(&user_docs_dir) {
                for entry in entries.flatten() {
                    let dir_path = entry.path();
                    if !dir_path.is_dir() {
                        continue;
                    }
                    let Some(name) = dir_path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_string)
                    else {
                        continue;
                    };
                    if validate_template_name(&name).is_err() {
                        continue;
                    }
                    if dir_path.join(format!("{name}.md")).is_file()
                        && !names.iter().any(|existing| existing == &name)
                    {
                        names.push(name);
                    }
                }
            }
        }
        TemplateSide::Issues => {
            let user_issues_dir = vault.root.join(".nask").join("templates").join("issues");
            if let Ok(entries) = fs::read_dir(&user_issues_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file() || path.extension().is_none_or(|ext| ext != "md") {
                        continue;
                    }
                    let Some(name) = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .map(str::to_string)
                    else {
                        continue;
                    };
                    if validate_template_name(&name).is_err() {
                        continue;
                    }
                    if !names.iter().any(|existing| existing == &name) {
                        names.push(name);
                    }
                }
            }
        }
    }
    names.sort();
    Ok(names)
}

/// Failures of [`read_resource_uri`]. The `Display` of every variant is
/// the caller-facing message — both frontends surface it verbatim (the
/// MCP boundary wraps it into the protocol's error channel; the CLI
/// prints it), so the messages are loud and name the valid URI families.
#[derive(Debug, Error)]
pub enum ResourceReadError {
    /// The URI matches no served resource family. The message names
    /// every valid URI (registry-derived) so the caller can correct
    /// course without a second lookup.
    #[error("unknown resource: {uri}; {valid}")]
    Unknown {
        /// The rejected URI.
        uri: String,
        /// The registry-derived list of valid URIs.
        valid: String,
    },
    /// A side-scoped template URI without a template name.
    #[error("empty template name")]
    EmptyTemplateName,
    /// A valid side has no template with that name (absent, disabled
    /// without a shadow, or known only on the other side).
    #[error("unknown {side} template: {name}; valid {side} templates: {valid}")]
    UnknownTemplate {
        /// The side-scoped family.
        side: TemplateSide,
        /// The requested template name.
        name: String,
        /// The comma-joined sorted valid template names for that side, or
        /// `(none)`.
        valid: String,
    },
    /// The template could not be resolved (invalid, disabled, or io
    /// error) or its source failed to render.
    #[error("template {side}/{name}: {source}")]
    Template {
        /// The side-scoped family.
        side: TemplateSide,
        /// The requested template name (the URI's trailing segment).
        name: String,
        /// The underlying resolution or render failure.
        #[source]
        source: TemplateError,
    },
    /// A runtime-rendered guide page failed to render to its served
    /// form: one of its relative page links could not be rewritten
    /// through the registry.
    #[error(transparent)]
    GuideRender {
        /// The underlying wiki-to-resource render failure.
        source: guide::GuideError,
    },
    /// The effective schema could not be loaded (malformed built-in
    /// schema or loud nask.yaml `doc_types:`/`issue_fields:` config
    /// error).
    #[error("schema: {source}")]
    Schema {
        /// The underlying schema-load failure.
        #[source]
        source: doc::DocError,
    },
    /// The loaded schema failed to serialize back to YAML.
    #[error("schema: {source}")]
    SchemaYaml {
        /// The underlying YAML serialization failure.
        #[source]
        source: serde_yaml::Error,
    },
}

/// Read one `nask://` resource URI — THE single-source read dispatch:
/// the MCP `resources/read` handler, the MCP `resource_get`
/// tool, and the CLI `nask resource get` command all compose this
/// function, so a URI serves byte-identical content through every
/// channel. Authored bundled references serve their embedded bytes
/// verbatim; runtime-rendered guide pages serve their mirror render
/// transformed to registry links; the effective schema is the built-in
/// manifest with the nask.yaml `doc_types:` overrides applied, as YAML;
/// a side-scoped template URI renders that side's template with an empty
/// context.
///
/// Returns the body plus the resource's [`ResourceCaching`] class so
/// callers can attach the caching hints without re-deriving
/// the classification.
///
/// # Errors
///
/// [`ResourceReadError::Unknown`] when the URI matches no served
/// family (including the retired unqualified template form and
/// traversal-shaped names); [`ResourceReadError::EmptyTemplateName`] for
/// a side-scoped template URI with no trailing name;
/// [`ResourceReadError::UnknownTemplate`] when a valid side has no
/// template of that name; [`ResourceReadError::Template`] when a
/// template cannot be resolved or rendered; [`ResourceReadError::GuideRender`]
/// when a runtime-rendered guide page's relative links fail to resolve
/// through the registry; [`ResourceReadError::Schema`] /
/// [`ResourceReadError::SchemaYaml`] when the effective schema cannot
/// be loaded or serialized.
pub fn read_resource_uri(
    vault: &Vault,
    uri: &str,
) -> Result<(String, ResourceCaching), ResourceReadError> {
    // The guide pages come from the page registry — one entry per page,
    // so the dispatch, the listing, and the gates cannot disagree about
    // what is served. Authored pages serve their embedded resource
    // bytes; runtime-rendered pages render at read time in the
    // registry-link form.
    if let Some(page) = crate::guide::page_by_uri(uri) {
        let body = match &page.source {
            crate::guide::PageSource::Authored { body, .. } => (*body).to_string(),
            crate::guide::PageSource::Runtime { bytes } => {
                render_runtime_resource(page.wiki_path, bytes)?
            }
        };
        return Ok((body, page.caching));
    }
    if uri == "nask://schema" {
        // The EFFECTIVE schema: the built-in manifest with the
        // nask.yaml doc_types: overrides applied —
        // what the tools actually enforce, not the raw built-in.
        let schema =
            doc::load_schema(vault).map_err(|source| ResourceReadError::Schema { source })?;
        let text = serde_yaml::to_string(&schema)
            .map_err(|source| ResourceReadError::SchemaYaml { source })?;
        return Ok((text, ResourceCaching::VaultDerived));
    }
    for (prefix, side) in [
        ("nask://template/docs/", TemplateSide::Docs),
        ("nask://template/issues/", TemplateSide::Issues),
    ] {
        if let Some(name) = uri.strip_prefix(prefix) {
            return read_side_template(vault, uri, side, name);
        }
    }
    Err(ResourceReadError::Unknown {
        uri: uri.to_string(),
        valid: crate::guide::valid_uris_message(),
    })
}

fn read_side_template(
    vault: &Vault,
    uri: &str,
    side: TemplateSide,
    name: &str,
) -> Result<(String, ResourceCaching), ResourceReadError> {
    if name.is_empty() {
        return Err(ResourceReadError::EmptyTemplateName);
    }
    if validate_template_name(name).is_err() {
        return Err(ResourceReadError::Unknown {
            uri: uri.to_string(),
            valid: crate::guide::valid_uris_message(),
        });
    }
    let resolved = match side {
        TemplateSide::Docs => resolve_template(vault, name),
        TemplateSide::Issues => resolve_issue_template(vault, name),
    };
    let source = match resolved {
        Ok(source) => source,
        Err(TemplateError::NotFound { .. }) => {
            let valid = template_resource_names(vault, side).map_err(|source| {
                ResourceReadError::Template {
                    side,
                    name: name.to_string(),
                    source,
                }
            })?;
            let valid = if valid.is_empty() {
                "(none)".to_string()
            } else {
                valid.join(", ")
            };
            return Err(ResourceReadError::UnknownTemplate {
                side,
                name: name.to_string(),
                valid,
            });
        }
        Err(TemplateError::InvalidName { .. }) => {
            return Err(ResourceReadError::Unknown {
                uri: uri.to_string(),
                valid: crate::guide::valid_uris_message(),
            });
        }
        Err(source) => {
            return Err(ResourceReadError::Template {
                side,
                name: name.to_string(),
                source,
            });
        }
    };
    let ctx = ctx_for("", "", "");
    let rendered = render(&source, &ctx).map_err(|source| ResourceReadError::Template {
        side,
        name: name.to_string(),
        source,
    })?;
    Ok((rendered, ResourceCaching::VaultDerived))
}

fn render_runtime_resource(
    wiki_path: &str,
    bytes: &guide::RuntimeBytes,
) -> Result<String, ResourceReadError> {
    guide::render_resource_page(wiki_path, &bytes.render())
        .map_err(|source| ResourceReadError::GuideRender { source })
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths and expect freely"
    )]

    use super::{ResourceReadError, render_runtime_resource};
    use crate::guide::{RuntimeBytes, SeeAlsoEntry};

    #[test]
    fn runtime_render_failure_maps_to_the_caller_facing_guide_render_error() {
        const SEE_ALSO: &[SeeAlsoEntry] = &[
            SeeAlsoEntry {
                label: "One",
                target: "./one.md",
                description: "the first page.",
            },
            SeeAlsoEntry {
                label: "Two",
                target: "./two.md",
                description: "the second page.",
            },
        ];
        let bytes = RuntimeBytes::Generated {
            render: || "# Broken\n\nSee [missing](./missing.md).\n".to_string(),
            see_also: SEE_ALSO,
        };
        let error = render_runtime_resource("guide/broken.md", &bytes)
            .expect_err("the unresolved relative link fails the render");
        assert!(
            matches!(error, ResourceReadError::GuideRender { .. }),
            "the failure must map to the GuideRender variant: {error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("wiki page guide/broken.md"),
            "the caller-facing message names the page: {message}"
        );
        assert!(
            message.contains("does not resolve to a served page"),
            "the caller-facing message carries the render failure: {message}"
        );
    }
}
