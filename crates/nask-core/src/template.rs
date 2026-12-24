// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doc templates: built-ins + user overrides.
//!
//! Contract: user templates shadow built-ins by name from the
//! side-split layout: doc-side shadows live at
//! `.nask/templates/docs/<name>/<name>.md` (mirroring the built-in
//! per-type subdirs), issue-side templates at
//! `.nask/templates/issues/<name>.md` (mirroring the flat built-in
//! issue set). `resolve_template` returns the winning source and
//! `render` applies a minijinja context (placeholders, loops,
//! conditionals). Missing variables render as the empty string
//! (minijinja's default lenient behavior). Built-ins ship with the
//! tool; custom doc types declare their own template in
//! `.nask/templates/docs/`.
//!
//! # Bundled template sets
//!
//! Two libraries ship with the tool, stored under
//! `resources/templates/` in the subdirectories `docs/` (doc formats)
//! and `issues/` (issue bodies):
//!
//! - [`BUILTIN_TEMPLATES`] (doc types): the nask core types (`doc`,
//!   `decision`, `meeting`, `journal`) plus the bundled doc formats —
//!   each under `resources/templates/docs/<type>/<type>.md` (variants as
//!   `<type>-<variant>.md` inside the type's directory; consolidated
//!   families — `research/` for research-brief/research-note/
//!   experiment-report, `decision/` for decision/decision-brief/
//!   decision-log — keep the dash-named files in one family subdir),
//!   adapted to nask's format — `title: "{{ title }}"` and, where the
//!   template declares one, a `date: "{{ created_date }}"` placeholder,
//!   `status:` reduced to its first (default) value on templates that
//!   declare a `status` field, and title headings rendered from
//!   `{{ title }}`. The shape-free `raw` template carries only `title` and
//!   `type`. `meeting` is a registry alias of `session-note` (its
//!   canonical source).
//! - [`BUILTIN_ISSUE_TEMPLATES`] (issue bodies, consumed via
//!   `nask issue create --template <name>`): the per-default-type set
//!   (`resources/templates/issues/*.md`), body-only (nask generates its
//!   own frontmatter; the content fills the issue `## Description`
//!   section). Each template renders `# {{ title }}` and
//!   `**Created**: {{ created_date }}` at create time and carries the
//!   per-level sections (epic: goal/scope/DoD/child links/milestones;
//!   task: acceptance criteria/effort/parent; bug: repro/expected/
//!   actual/environment/parent; feature: user story +
//!   acceptance criteria/parent; sub-issue: single outcome, `parent`
//!   required). task/feature close with a `## Subtasks` starter
//!   section (subtask checklists). Type-adjacent names the default map
//!   never declared (`story`, `subtask`) carry NO bundled body — no
//!   compat shims (see
//!   [`TYPE_ADJACENT_ISSUE_TEMPLATE_NAMES`]).
//!
//! Name collisions across the two sets are resolved by registry: the doc
//! and issue registries are resolved independently, so a name present in
//! both is two separate templates served at `nask://template/docs/{name}`
//! and `nask://template/issues/{name}`.
//!
//! # Hierarchy mapping
//!
//! The registry covers every built-in default type-map type
//! (`task`/`bug`/`feature`/`sub-issue`/`epic`) plus the kept templates
//! `chore`, `qa-review`, `security-review`. The generic `issue` skeleton
//! is superseded by the per-type set — `issue create --type <t>
//! --template <t>` covers it. Type-adjacent names the default map never
//! declared (`story`, `subtask`) are dropped, and old alias names
//! (`feature-request`, `backend-story`, `frontend-story`) are stripped: an
//! unknown template name is a loud [`TemplateError::NotFound`]. A vault
//! that declares a custom type supplies its body through a user template
//! at `.nask/templates/issues/<name>.md`.

use std::fs;
use std::path::{Path, PathBuf};

use minijinja::Environment;
use minijinja::value::Serde;
use serde_yaml::{Mapping, Value};
use thiserror::Error;

use crate::vault::Vault;

/// Errors from template resolution and rendering.
#[derive(Debug, Error)]
#[allow(clippy::module_name_repetitions)]
pub enum TemplateError {
    /// No user template and no built-in template with this name.
    #[error("template not found: {name} (valid: {valid})")]
    NotFound {
        /// The rejected template name.
        name: String,
        /// The comma-joined sorted valid template names for the side, or
        /// `(none)` when the side has none.
        valid: String,
    },
    /// The template name is not a single normal path segment: empty,
    /// `.`, `..`, or containing `/`, `\`, `:`, or NUL.
    #[error(
        "invalid template name {name:?}: template names must be a single path segment \
         without '/', '\\', ':', or NUL"
    )]
    InvalidName {
        /// The rejected template name.
        name: String,
    },
    /// The template source is invalid or the context cannot be rendered.
    #[error("template render error: {0}")]
    Render(#[from] minijinja::Error),
    /// The user template file could not be read.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// A template frontmatter block opens but never closes.
    #[error("template frontmatter block is missing a closing `---` or `...` delimiter")]
    MissingFrontmatterDelimiter,
    /// A template frontmatter block is not a valid YAML mapping.
    #[error("template frontmatter is not a valid YAML mapping: {0}")]
    InvalidFrontmatter(#[from] serde_yaml::Error),
    /// The `disabled_templates:` block in nask.yaml is malformed or
    /// names an unknown template.
    #[error("config error: {0}")]
    Config(String),
    /// A custom-registered doc type has no matching template —
    /// template-driven create is blocked; the user must create
    /// `.nask/templates/docs/<name>/<name>.md` or pass a body
    /// (`--body-file` on the CLI, `body` on the MCP `doc_create` tool; the
    /// escape hatch).
    #[error(
        "doc type {name} has no template — create .nask/templates/docs/{name}/{name}.md \
         or pass a body (--body-file on the CLI, body on the MCP doc_create tool)"
    )]
    MissingTemplateForCustomType {
        /// The custom doc type name lacking its paired template.
        name: String,
    },
}

/// The side-scoped template family: doc-side or issue-side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateSide {
    /// Doc-side templates under `.nask/templates/docs/<name>/<name>.md`.
    Docs,
    /// Issue-side templates under `.nask/templates/issues/<name>.md`.
    Issues,
}

impl TemplateSide {
    /// Every side in the fixed listing order: docs, then issues.
    pub const ALL: [Self; 2] = [Self::Docs, Self::Issues];

    /// The wire segment naming this side in side-scoped resource URIs:
    /// `"docs"` or `"issues"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Docs => "docs",
            Self::Issues => "issues",
        }
    }

    /// The built-in template table for this side.
    pub(crate) const fn builtin_templates(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Docs => BUILTIN_TEMPLATES,
            Self::Issues => BUILTIN_ISSUE_TEMPLATES,
        }
    }

    /// True when `name` is a built-in template of this side.
    ///
    /// Liveness checks consult the built-in tables only: disabled state
    /// and user shadows are vault-local, while shipped pointers must
    /// name templates that exist for every vault.
    pub(crate) fn is_builtin(self, name: &str) -> bool {
        self.builtin_templates()
            .iter()
            .any(|(builtin, _)| *builtin == name)
    }

    /// The side label used by template resource titles and descriptors
    /// (`Doc template` or `Issue template`).
    #[must_use]
    pub const fn resource_label(self) -> &'static str {
        match self {
            Self::Docs => "Doc template",
            Self::Issues => "Issue template",
        }
    }

    /// The listing description for this side's template resources.
    #[must_use]
    pub const fn resource_description(self) -> &'static str {
        match self {
            Self::Docs => "A built-in or user doc-side template, rendered with an empty context.",
            Self::Issues => {
                "A built-in or user issue-side template, rendered with an empty context."
            }
        }
    }
}

impl std::fmt::Display for TemplateSide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Built-in doc templates: `(name, source)` pairs.
///
/// The nask core types (`doc`, `decision`, `meeting`, `journal`) plus the
/// bundled doc formats, one per-type subdirectory under
/// `resources/templates/docs/` (see the module docs for the layout).
/// `meeting` is a registry alias of `session-note` — the same source,
/// so the two names can never drift. User templates in
/// `.nask/templates/docs/<name>/<name>.md` override these by name.
pub const BUILTIN_TEMPLATES: &[(&str, &str)] = &[
    // Nask core doc types: docs/<type>/<type>.md.
    (
        "doc",
        include_str!("../resources/templates/docs/doc/doc.md"),
    ),
    (
        "decision",
        include_str!("../resources/templates/docs/decision/decision.md"),
    ),
    // meeting aliases session-note (its canonical source).
    (
        "meeting",
        include_str!("../resources/templates/docs/session-note/session-note.md"),
    ),
    (
        "journal",
        include_str!("../resources/templates/docs/journal/journal.md"),
    ),
    // Bundled doc formats: docs/<type>/<type>.md.
    (
        "adr",
        include_str!("../resources/templates/docs/adr/adr.md"),
    ),
    (
        "api-reference",
        include_str!("../resources/templates/docs/api-reference/api-reference.md"),
    ),
    (
        "decision-brief",
        include_str!("../resources/templates/docs/decision/decision-brief.md"),
    ),
    (
        "design-doc",
        include_str!("../resources/templates/docs/design-doc/design-doc.md"),
    ),
    (
        "experiment-report",
        include_str!("../resources/templates/docs/research/experiment-report.md"),
    ),
    (
        "glossary",
        include_str!("../resources/templates/docs/glossary/glossary.md"),
    ),
    (
        "plan",
        include_str!("../resources/templates/docs/plan/plan.md"),
    ),
    (
        "postmortem",
        include_str!("../resources/templates/docs/postmortem/postmortem.md"),
    ),
    (
        "prd",
        include_str!("../resources/templates/docs/prd/prd.md"),
    ),
    (
        "protocol",
        include_str!("../resources/templates/docs/protocol/protocol.md"),
    ),
    (
        "readme",
        include_str!("../resources/templates/docs/readme/readme.md"),
    ),
    (
        "research-brief",
        include_str!("../resources/templates/docs/research/research-brief.md"),
    ),
    (
        "research-note",
        include_str!("../resources/templates/docs/research/research-note.md"),
    ),
    (
        "runbook",
        include_str!("../resources/templates/docs/runbook/runbook.md"),
    ),
    (
        "session-note",
        include_str!("../resources/templates/docs/session-note/session-note.md"),
    ),
    // New types (researched skeletons, doc-format-templates-v2).
    (
        "changelog",
        include_str!("../resources/templates/docs/changelog/changelog.md"),
    ),
    (
        "contributing-guide",
        include_str!("../resources/templates/docs/contributing-guide/contributing-guide.md"),
    ),
    (
        "code-of-conduct",
        include_str!("../resources/templates/docs/code-of-conduct/code-of-conduct.md"),
    ),
    (
        "security-policy",
        include_str!("../resources/templates/docs/security-policy/security-policy.md"),
    ),
    (
        "architecture",
        include_str!("../resources/templates/docs/architecture/architecture.md"),
    ),
    (
        "migration-guide",
        include_str!("../resources/templates/docs/migration-guide/migration-guide.md"),
    ),
    (
        "faq",
        include_str!("../resources/templates/docs/faq/faq.md"),
    ),
    (
        "vulnerability-advisory",
        include_str!(
            "../resources/templates/docs/vulnerability-advisory/vulnerability-advisory.md"
        ),
    ),
    (
        "decision-log",
        include_str!("../resources/templates/docs/decision/decision-log.md"),
    ),
    (
        "tutorial",
        include_str!("../resources/templates/docs/tutorial/tutorial.md"),
    ),
    (
        "onboarding",
        include_str!("../resources/templates/docs/onboarding/onboarding.md"),
    ),
    (
        "incident-report",
        include_str!("../resources/templates/docs/postmortem/incident-report.md"),
    ),
    // Variants (dash naming inside the type's directory).
    (
        "readme-internal",
        include_str!("../resources/templates/docs/readme/readme-internal.md"),
    ),
    (
        "readme-library",
        include_str!("../resources/templates/docs/readme/readme-library.md"),
    ),
    (
        "readme-cli",
        include_str!("../resources/templates/docs/readme/readme-cli.md"),
    ),
    (
        "readme-service",
        include_str!("../resources/templates/docs/readme/readme-service.md"),
    ),
    (
        "readme-monorepo",
        include_str!("../resources/templates/docs/readme/readme-monorepo.md"),
    ),
    (
        "plan-sprint",
        include_str!("../resources/templates/docs/plan/plan-sprint.md"),
    ),
    (
        "plan-release",
        include_str!("../resources/templates/docs/plan/plan-release.md"),
    ),
    (
        "postmortem-lite",
        include_str!("../resources/templates/docs/postmortem/postmortem-lite.md"),
    ),
    // Design-doc platform variants: base + 4 variants,
    // each adding 3-7 platform-specific sections.
    (
        "design-doc-web-app",
        include_str!("../resources/templates/docs/design-doc/design-doc-web-app.md"),
    ),
    (
        "design-doc-mobile-app",
        include_str!("../resources/templates/docs/design-doc/design-doc-mobile-app.md"),
    ),
    (
        "design-doc-desktop-app",
        include_str!("../resources/templates/docs/design-doc/design-doc-desktop-app.md"),
    ),
    (
        "design-doc-universal-app",
        include_str!("../resources/templates/docs/design-doc/design-doc-universal-app.md"),
    ),
    // AI-era convention types: spec-driven development +
    // visual-design-system spec + agent instructions.
    // spec-spec-kit: GitHub Spec Kit format (user stories + acceptance
    // criteria per /speckit.specify). Source: github/spec-kit 125K★.
    // spec-openspec: OpenSpec delta-spec format ("system SHALL" +
    // GIVEN/WHEN/THEN). Source: Fission-AI/OpenSpec 63K★.
    // design: Google DESIGN.md visual-design-system spec (YAML token
    // frontmatter + Markdown rationale). Source: google-labs-code/design.md
    // 27K★, April 2026.
    // agents: AGENTS.md Linux Foundation standard (build commands,
    // conventions, gotchas, don'ts). Source: agents.md / agentsstandard.com.
    (
        "spec-spec-kit",
        include_str!("../resources/templates/docs/spec-spec-kit/spec-spec-kit.md"),
    ),
    (
        "spec-openspec",
        include_str!("../resources/templates/docs/spec-openspec/spec-openspec.md"),
    ),
    (
        "design",
        include_str!("../resources/templates/docs/design/design.md"),
    ),
    (
        "agents",
        include_str!("../resources/templates/docs/agents/agents.md"),
    ),
    // Shape-free caliber: the template is deliberately
    // minimal — title heading only, no section skeleton. `doc import
    // --raw` writes the type; `doc create --type raw` renders this.
    (
        "raw",
        include_str!("../resources/templates/docs/raw/raw.md"),
    ),
];

/// Type-adjacent issue-template names: `story` and `subtask` read as
/// issue-type names (the Jira-preset extras) but the
/// built-in default type map never declares them. Their bundled bodies
/// were dropped — no compat shims. The shared type
/// resolver ([`crate::workflow::TypeMachine::resolve_issue_type`])
/// rejects these names loudly when they are not declared types, instead
/// of silently falling back to the default type. A vault
/// that declares the type gets normal inference; a user shadow at
/// `.nask/templates/issues/<name>.md` still supplies a body.
pub const TYPE_ADJACENT_ISSUE_TEMPLATE_NAMES: &[&str] = &["story", "subtask"];

/// Built-in issue templates: `(name, source)` pairs, consumed by
/// `nask issue create --template <name>`.
///
/// The per-default-type set: one template per built-in default type-map
/// level (`task`/`bug`/`feature`/`sub-issue`/`epic`), body-only (nask
/// generates its own frontmatter; the content fills the issue
/// `## Description` section). `chore`, `qa-review`, `security-review`
/// stay as-is. Type-adjacent names the default map never declared
/// (`story`, `subtask`) are dropped — no bundled bodies, no compat shims
/// ([`TYPE_ADJACENT_ISSUE_TEMPLATE_NAMES`]). Old alias names are
/// stripped — an unknown template name is a loud
/// [`TemplateError::NotFound`].
/// User templates in `.nask/templates/issues/<name>.md` override these by
/// name (and supply bodies for declared custom types).
pub const BUILTIN_ISSUE_TEMPLATES: &[(&str, &str)] = &[
    // Hierarchy set — one per default type-map type.
    (
        "task",
        include_str!("../resources/templates/issues/task.md"),
    ),
    ("bug", include_str!("../resources/templates/issues/bug.md")),
    (
        "feature",
        include_str!("../resources/templates/issues/feature.md"),
    ),
    (
        "sub-issue",
        include_str!("../resources/templates/issues/sub-issue.md"),
    ),
    (
        "epic",
        include_str!("../resources/templates/issues/epic.md"),
    ),
    // Kept well-used templates.
    (
        "chore",
        include_str!("../resources/templates/issues/chore.md"),
    ),
    (
        "qa-review",
        include_str!("../resources/templates/issues/qa-review.md"),
    ),
    (
        "security-review",
        include_str!("../resources/templates/issues/security-review.md"),
    ),
];

/// Validate a template name for filesystem and resource-URI use.
///
/// A valid name is one non-empty normal path segment: empty, `.`, `..`,
/// and names containing `/`, `\`, `:`, or NUL are rejected. Dotted names
/// such as `v1.2` are valid.
///
/// # Errors
///
/// [`TemplateError::InvalidName`] when `name` is not one normal path
/// segment.
pub fn validate_template_name(name: &str) -> Result<(), TemplateError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '\0'))
    {
        return Err(TemplateError::InvalidName {
            name: name.to_string(),
        });
    }
    Ok(())
}

/// Resolve the template source for `template_name`: a user doc template
/// under `.nask/templates/docs/<name>/<name>.md` wins; otherwise the
/// built-in with that name — unless it is disabled via
/// `disabled_templates:` in nask.yaml, in which case the template is
/// gone ([`TemplateError::NotFound`]).
///
/// # Errors
///
/// [`TemplateError::InvalidName`] when the name is not one normal path
/// segment; [`TemplateError::NotFound`] when neither a user template nor
/// an enabled built-in exists; [`TemplateError::Io`] when the user
/// template cannot be read; [`TemplateError::Config`] when the
/// `disabled_templates:` block is malformed or names an unknown template
/// (validated eagerly, shadow or not).
pub fn resolve_template(vault: &Vault, template_name: &str) -> Result<String, TemplateError> {
    resolve_from(
        vault,
        template_name,
        user_doc_template_path,
        TemplateSide::Docs,
    )
}

/// Resolve an issue-template source for `template_name` (used by
/// `nask issue create --template <name>`): a user template under
/// `.nask/templates/issues/<name>.md` wins; otherwise the
/// [`BUILTIN_ISSUE_TEMPLATES`] entry with that name — unless it is
/// disabled via `disabled_templates:` in nask.yaml.
///
/// # Errors
///
/// [`TemplateError::InvalidName`] when the name is not one normal path
/// segment; [`TemplateError::NotFound`] when neither a user template nor
/// an enabled built-in issue template exists; [`TemplateError::Io`] when
/// the user template cannot be read; [`TemplateError::Config`] when the
/// `disabled_templates:` block is malformed or names an unknown template
/// (validated eagerly, shadow or not).
pub fn resolve_issue_template(vault: &Vault, template_name: &str) -> Result<String, TemplateError> {
    resolve_from(
        vault,
        template_name,
        user_issue_template_path,
        TemplateSide::Issues,
    )
}

/// Shared lookup: user override first, then the side's built-in table.
/// The `disabled_templates:` list is validated EAGERLY, before the user
/// shadow is consulted: an unknown name in the list is a
/// loud config error whether or not a shadow exists — a lazy check would
/// short-circuit on the shadow and let typos pass silently. A
/// built-in disabled via `disabled_templates:` is filtered
/// from the registry — but the user override is checked first, so a
/// user shadow of a disabled built-in still wins (the shadow is a
/// separate, user-owned template).
fn resolve_from(
    vault: &Vault,
    template_name: &str,
    user_path: fn(&Vault, &str) -> Result<PathBuf, TemplateError>,
    side: TemplateSide,
) -> Result<String, TemplateError> {
    validate_template_name(template_name)?;
    // Eager config validation: parsed and checked before the shadow —
    // the shadow must never mask a malformed or unknown-name list.
    let disabled = vault_disabled_templates(vault)?;
    let user_path = user_path(vault, template_name)?;
    if user_path.is_file() {
        return fs::read_to_string(user_path).map_err(TemplateError::Io);
    }
    if disabled.iter().any(|name| name == template_name) {
        return Err(not_found(vault, side, template_name)?);
    }
    match side
        .builtin_templates()
        .iter()
        .find(|(name, _)| *name == template_name)
    {
        Some((_, source)) => Ok((*source).to_string()),
        None => Err(not_found(vault, side, template_name)?),
    }
}

/// Build a [`TemplateError::NotFound`] for `name` on `side`, listing the
/// side's currently valid template names.
fn not_found(
    vault: &Vault,
    side: TemplateSide,
    name: &str,
) -> Result<TemplateError, TemplateError> {
    let valid = crate::resources::template_resource_names(vault, side)?;
    let valid = if valid.is_empty() {
        "(none)".to_string()
    } else {
        valid.join(", ")
    };
    Ok(TemplateError::NotFound {
        name: name.to_string(),
        valid,
    })
}

/// The user doc-template path for `template_name`
/// (`.nask/templates/docs/<name>/<name>.md`, mirroring the built-in
/// per-type subdir layout).
///
/// # Errors
///
/// [`TemplateError::InvalidName`] when `template_name` is not one normal
/// path segment.
pub fn user_doc_template_path(
    vault: &Vault,
    template_name: &str,
) -> Result<PathBuf, TemplateError> {
    validate_template_name(template_name)?;
    Ok(vault
        .root
        .join(".nask")
        .join("templates")
        .join("docs")
        .join(template_name)
        .join(format!("{template_name}.md")))
}

/// The user issue-template path for `template_name`
/// (`.nask/templates/issues/<name>.md`, mirroring the flat built-in
/// issue layout).
///
/// # Errors
///
/// [`TemplateError::InvalidName`] when `template_name` is not one normal
/// path segment.
pub fn user_issue_template_path(
    vault: &Vault,
    template_name: &str,
) -> Result<PathBuf, TemplateError> {
    validate_template_name(template_name)?;
    Ok(vault
        .root
        .join(".nask")
        .join("templates")
        .join("issues")
        .join(format!("{template_name}.md")))
}

/// The names of every built-in doc template — the doc-side half of the
/// valid `disabled_templates:` names and the doctor legacy-flat mapping.
#[must_use]
pub fn builtin_doc_template_names() -> Vec<&'static str> {
    BUILTIN_TEMPLATES.iter().map(|(name, _)| *name).collect()
}

/// The names of every built-in issue template — the issue-side half of
/// the valid `disabled_templates:` names and the doctor legacy-flat
/// mapping.
#[must_use]
pub fn builtin_issue_template_names() -> Vec<&'static str> {
    BUILTIN_ISSUE_TEMPLATES
        .iter()
        .map(|(name, _)| *name)
        .collect()
}

/// The names of every built-in template (doc + issue registries), the
/// valid names for `disabled_templates:`.
#[must_use]
fn builtin_template_names() -> Vec<&'static str> {
    let mut names = builtin_doc_template_names();
    names.extend(builtin_issue_template_names());
    names
}

/// Parse the `disabled_templates:` list of a nask.yaml document: the
/// built-in template names to filter from the registry (doc and issue
/// templates; missing = all enabled). Unknown names error loudly — a
/// typo'd template name must never silently no-op (the `tools:`
/// convention).
///
/// # Errors
///
/// [`TemplateError::Config`] when the YAML does not parse, the block is
/// not a list, an entry is not a string, or a name is not a built-in
/// template.
pub fn disabled_templates_from_config(yaml: &str) -> Result<Vec<String>, TemplateError> {
    let mapping: Mapping = serde_yaml::from_str(yaml)
        .map_err(|error| TemplateError::Config(format!("invalid nask.yaml: {error}")))?;
    let Some(value) = mapping.get(Value::String("disabled_templates".to_string())) else {
        return Ok(Vec::new());
    };
    let list = value.as_sequence().ok_or_else(|| {
        TemplateError::Config("disabled_templates must be a list of template names".to_string())
    })?;
    let mut disabled = Vec::new();
    for value in list {
        let name = value.as_str().ok_or_else(|| {
            TemplateError::Config("disabled_templates entries must be strings".to_string())
        })?;
        if name == "bug-report" {
            return Err(TemplateError::Config(
                "disabled_templates: \"bug-report\" is a retired doc type name — bug reports \
                 are tracker issues; remove it from .nask/nask.yaml"
                    .to_string(),
            ));
        }
        let mut valid = builtin_template_names();
        if !valid.contains(&name) {
            valid.sort_unstable();
            return Err(TemplateError::Config(format!(
                "disabled_templates: unknown template {name:?} (valid: {})",
                valid.join(", ")
            )));
        }
        disabled.push(name.to_string());
    }
    Ok(disabled)
}

/// The disabled templates of a vault: the parsed `disabled_templates:`
/// list of its nask.yaml (empty when the key is absent or the file
/// missing). Loading is per-call — the vault carries no cached config
/// state (the convention of every config accessor).
///
/// # Errors
///
/// [`TemplateError::Config`] when the block is malformed or names an
/// unknown template.
pub fn vault_disabled_templates(vault: &Vault) -> Result<Vec<String>, TemplateError> {
    let nask_yaml = vault.root.join(".nask").join("nask.yaml");
    let text = fs::read_to_string(&nask_yaml).unwrap_or_default();
    disabled_templates_from_config(&text)
}

/// Split a template source into its frontmatter block and body when it
/// begins with a `---` block; `Ok(None)` when it has none.
///
/// Delegates to the canonical raw splitter
/// (`crate::parse::split_frontmatter_raw`): a leading BOM
/// is tolerated and CRLF openers/closers are recognized exactly as the
/// parser sees them. The frontmatter source is returned raw (delimiters
/// excluded) so callers can render it with the context and parse it into
/// the generated doc frontmatter — it must never be rendered into the
/// body.
///
/// # Errors
///
/// [`TemplateError::MissingFrontmatterDelimiter`] when a leading `---`
/// block has no closing `---` or `...` line.
pub fn split_frontmatter(source: &str) -> Result<Option<(&str, &str)>, TemplateError> {
    match crate::parse::split_frontmatter_raw(source) {
        Ok((Some(frontmatter), end)) => Ok(Some((frontmatter, &source[end..]))),
        Ok((None, _)) => Ok(None),
        Err(_) => Err(TemplateError::MissingFrontmatterDelimiter),
    }
}

/// Render a template with a context mapping.
///
/// Missing variables render as the empty string (minijinja's default
/// lenient behavior); loops and conditionals work as in minijinja.
///
/// # Errors
///
/// [`TemplateError::Render`] when the template source is invalid or the
/// context cannot be serialized.
pub fn render(source: &str, ctx: &Mapping) -> Result<String, TemplateError> {
    let environment = environment();
    Ok(environment.render_str(source, Serde(ctx))?)
}

/// The minijinja environment shared by template-body rendering and
/// section-name template parsing.
pub(crate) fn environment() -> Environment<'static> {
    Environment::new()
}

/// Render an issue-template source for an issue body: a leading
/// frontmatter block is split off and IGNORED — never rendered into the
/// body. Issue frontmatter is tracker-owned; a
/// template carrying one is a user error, surfaced as a doctor
/// `[TEMPLATE]` warning. Body-only sources render whole.
///
/// # Errors
///
/// [`TemplateError::MissingFrontmatterDelimiter`] when a leading `---`
/// block has no closing delimiter; [`TemplateError::Render`] when the
/// body is invalid or the context cannot be serialized.
pub fn render_issue_template(source: &str, ctx: &Mapping) -> Result<String, TemplateError> {
    let body = match split_frontmatter(source)? {
        Some((_, body)) => body,
        None => source,
    };
    render(body, ctx)
}

/// Build a render context from the shared auto fields.
///
/// `created_date` is the `YYYY-MM-DD` prefix of `created` — templates with
/// a `date:` frontmatter field render it from here instead of a literal
/// placeholder.
#[must_use]
pub fn ctx_for(title: &str, id: &str, created: &str) -> Mapping {
    let mut ctx = Mapping::new();
    ctx.insert(string("title"), string(title));
    ctx.insert(string("id"), string(id));
    ctx.insert(string("created"), string(created));
    ctx.insert(
        string("created_date"),
        string(created.get(..10).unwrap_or("")),
    );
    ctx
}

fn string(value: &str) -> Value {
    Value::String(value.to_string())
}

// ---------------------------------------------------------------------------
// Doctor legacy-flat normalization
// ---------------------------------------------------------------------------

/// The side a legacy flat `.nask/templates/<name>.md` file maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyFlatTemplateKind {
    /// The name matches a built-in DOC template — move to
    /// `.nask/templates/docs/<name>/<name>.md`.
    DocShadow,
    /// The name matches a built-in ISSUE template — move to
    /// `.nask/templates/issues/<name>.md`.
    IssueTemplate,
    /// The name matches BOTH registries. The two registries are
    /// disjoint (verified by tests), but if a name ever matches
    /// both, `--fix` refuses: guessing a side could move a doc
    /// template into the issue namespace — the exact collision this
    /// split exists to kill.
    Ambiguous,
    /// The name matches neither registry — leave the file in place and
    /// warn; nask cannot know which side it belongs to (the mapping
    /// decision: a name matching neither stays put).
    Unknown,
}

/// A legacy flat `.nask/templates/<name>.md` file (the pre-split
/// layout) found by doctor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyFlatTemplateFinding {
    /// The flat template file.
    pub path: PathBuf,
    /// The file stem (the template name).
    pub stem: String,
    /// The side classification.
    pub kind: LegacyFlatTemplateKind,
}

/// Find legacy flat `.nask/templates/<name>.md` files — the pre-split
/// layout that stopped resolving when the per-side namespace split
/// Each file is classified by its stem against
/// the built-in registries; doctor reports every file and `--fix`
/// moves the classifiable ones. Sorted by stem for deterministic
/// output.
///
/// # Errors
///
/// [`TemplateError::Io`] when the templates directory cannot be read.
pub fn legacy_flat_template_findings(
    vault: &Vault,
) -> Result<Vec<LegacyFlatTemplateFinding>, TemplateError> {
    let flat_dir = vault.root.join(".nask").join("templates");
    let doc_names = builtin_doc_template_names();
    let issue_names = builtin_issue_template_names();
    let mut findings = Vec::new();
    for entry in fs::read_dir(&flat_dir)?.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().is_none_or(|ext| ext != "md") {
            continue;
        }
        let Some(stem) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        let in_docs = doc_names.contains(&stem.as_str());
        let in_issues = issue_names.contains(&stem.as_str());
        let kind = match (in_docs, in_issues) {
            (true, false) => LegacyFlatTemplateKind::DocShadow,
            (false, true) => LegacyFlatTemplateKind::IssueTemplate,
            (true, true) => LegacyFlatTemplateKind::Ambiguous,
            (false, false) => LegacyFlatTemplateKind::Unknown,
        };
        findings.push(LegacyFlatTemplateFinding { path, stem, kind });
    }
    findings.sort_by(|a, b| a.stem.cmp(&b.stem));
    Ok(findings)
}

/// Move every classifiable legacy flat template into the split layout
/// (the `doctor --fix` normalization): built-in doc
/// names go to `.nask/templates/docs/<name>/<name>.md`, built-in
/// issue names to `.nask/templates/issues/<name>.md`. Files whose
/// name matches neither registry stay in place (doctor warns); a name
/// matching both registries is a loud error — no side guessing. A move
/// whose destination already exists (both layouts present) is refused:
/// the flat file stays put and keeps warning — a split-layout
/// template is never silently overwritten. Returns the `(from, to)`
/// pairs of the moves performed.
///
/// # Errors
///
/// [`TemplateError::Config`] when a flat file's name matches both
/// registries; [`TemplateError::Io`] on rename or mkdir failures.
pub fn fix_legacy_flat_templates(vault: &Vault) -> Result<Vec<(PathBuf, PathBuf)>, TemplateError> {
    let mut moved = Vec::new();
    for finding in legacy_flat_template_findings(vault)? {
        match finding.kind {
            LegacyFlatTemplateKind::DocShadow => {
                let to = user_doc_template_path(vault, &finding.stem)?;
                move_template(&finding.path, &to, &mut moved)?;
            }
            LegacyFlatTemplateKind::IssueTemplate => {
                let to = user_issue_template_path(vault, &finding.stem)?;
                move_template(&finding.path, &to, &mut moved)?;
            }
            LegacyFlatTemplateKind::Ambiguous => {
                return Err(TemplateError::Config(format!(
                    "legacy flat template {} matches both the doc and issue registries — \
                     refusing to guess a side; move it to \
                     `.nask/templates/docs/{}/{}.md` or `.nask/templates/issues/{}.md` manually",
                    finding.path.display(),
                    finding.stem,
                    finding.stem,
                    finding.stem
                )));
            }
            LegacyFlatTemplateKind::Unknown => {
                // Leave in place: nask cannot know the side (warned by
                // doctor; the mapping decision).
            }
        }
    }
    Ok(moved)
}

/// Move one legacy flat template, creating the target's parent dir.
///
/// When the destination already exists (both the flat and the split
/// layout present), the move is REFUSED: the flat file stays in place
/// and keeps reporting, so doctor keeps warning — a rename would
/// silently overwrite the split-layout template.
fn move_template(
    from: &Path,
    to: &Path,
    moved: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), TemplateError> {
    if to.exists() {
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(from, to)?;
    moved.push((from.to_path_buf(), to.to_path_buf()));
    Ok(())
}

// ---------------------------------------------------------------------------
// Doctor pairing checks
// ---------------------------------------------------------------------------

/// A doctor pairing finding between a custom doc type's manifest and
/// its template. Message-only — doctor prints it with the `[TEMPLATE]`
/// prefix; every pairing finding is warn severity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingFinding {
    /// The finding text.
    pub message: String,
}

impl std::fmt::Display for PairingFinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The doctor pairing checks between the effective doc schema and the
/// user templates in `.nask/templates/`. Four warn findings can fire:
///
/// - a custom doc type (declared in `doc_types:`, not a built-in) with
///   no template at `.nask/templates/docs/<name>/<name>.md` — the type
///   cannot template-create (the mandatory-template rule);
/// - a user template dir whose name is neither a built-in doc type nor
///   declared in `doc_types:` — an orphan (a typo'd or abandoned
///   type);
/// - an issue-side user template carrying a frontmatter block — the
///   block is split off and never rendered on the issue path (issue
///   frontmatter is tracker-owned), so carrying one is a user error
///   (the legacy-flat shape);
/// - a user doc-template directory or issue-template file whose name is
///   not one normal path segment — the resource listing skips it and the
///   URI router rejects it, so the template cannot be addressed as a
///   resource until it is renamed.
///
/// Shadows of built-in doc types and fully-paired custom types produce
/// no findings. Issue-side templates are never pair-checked by NAME:
/// `issue create --template` selects a body skeleton explicitly and is
/// orthogonal to the issue `type` (the frontmatter-carrying check above
/// is not a name pairing). Sorted by message for deterministic output.
///
/// # Errors
///
/// [`TemplateError::Io`] when a templates directory cannot be read.
pub fn template_pairing_findings(
    vault: &Vault,
    schema: &crate::schema::DocSchema,
) -> Result<Vec<PairingFinding>, TemplateError> {
    let builtin = crate::schema::builtin_schema();
    let mut findings = Vec::new();
    // Manifest without template: every custom doc type must have a
    // matching user template dir (the mandatory-template rule); the
    // create-time error and the escape hatch are documented in the
    // vault guide.
    for name in schema.doc_types.keys() {
        if builtin.doc_types.contains_key(name) || name == "issue" {
            continue;
        }
        if !user_doc_template_path(vault, name)?.is_file() {
            findings.push(PairingFinding {
                message: format!(
                    "doc type {name:?} has no template — create \
                     .nask/templates/docs/{name}/{name}.md or pass a body \
                     (--body-file on the CLI, body on the MCP doc_create tool)"
                ),
            });
        }
    }
    // Orphan template: a user doc template dir for a name that is
    // neither a built-in doc type nor declared in doc_types.
    let docs_dir = vault.root.join(".nask").join("templates").join("docs");
    for entry in fs::read_dir(&docs_dir)?.flatten() {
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
        if !dir_path.join(format!("{name}.md")).is_file() {
            continue;
        }
        if validate_template_name(&name).is_err() {
            findings.push(PairingFinding {
                message: format!(
                    "user doc template directory `.nask/templates/docs/{name}` has an invalid \
                     name {name:?} — it cannot be addressed as a resource; rename the directory \
                     and its `{name}.md` file to a single path segment without '/', '\\', ':', \
                     or NUL"
                ),
            });
            continue;
        }
        if builtin.doc_types.contains_key(&name) || schema.doc_types.contains_key(&name) {
            continue;
        }
        let message = if name == "bug-report" {
            "orphan template `bug-report` — `bug-report` is a retired doc type name (bug \
             reports are tracker issues); remove or rename the template — do not register the \
             type"
                .to_string()
        } else {
            format!(
                "orphan template `{name}` — no doc_types entry and no built-in type of \
                 that name (a typo? register the type or remove the template)"
            )
        };
        findings.push(PairingFinding { message });
    }
    // Issue-side user templates carrying a frontmatter block: the block
    // is split off and never rendered on the issue path — issue
    // frontmatter is tracker-owned, so a template
    // carrying one is a user error, surfaced as a [TEMPLATE] warning.
    let issues_dir = vault.root.join(".nask").join("templates").join("issues");
    for entry in fs::read_dir(&issues_dir)?.flatten() {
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
            findings.push(PairingFinding {
                message: format!(
                    "user issue template `.nask/templates/issues/{name}.md` has an invalid name \
                     {name:?} — it cannot be addressed as a resource; rename the file to a single \
                     path segment without '/', '\\', ':', or NUL"
                ),
            });
            continue;
        }
        let text = fs::read_to_string(&path)?;
        if split_frontmatter(&text)?.is_some() {
            findings.push(PairingFinding {
                message: format!(
                    "issue template {name:?} carries a frontmatter block — it is never \
                     rendered (issue frontmatter is tracker-owned); remove the `---` block"
                ),
            });
        }
    }
    findings.sort_by(|a, b| a.message.cmp(&b.message));
    Ok(findings)
}
