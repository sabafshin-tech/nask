// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Typed-doc schema: the built-in doc types (compiled from
//! `resources/schemas/default.yaml`) plus the per-vault nask.yaml
//! `doc_types:` overrides.
//!
//! Doc types declare frontmatter fields (mandatory / optional / auto /
//! custom) plus a body skeleton. Auto fields (`id`, `created`, `updated`,
//! `updated`) are maintained by the tool, never by hand.
//! `nask vault validate` enforces the schema; `nask vault doctor` repairs.

use std::collections::BTreeMap;
use std::str::FromStr;

use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};
use thiserror::Error;

use crate::issue::{IssueStatus, Priority};

/// How a frontmatter field is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    /// Must be present and non-null; an explicit empty string counts as present.
    Mandatory,
    /// May be absent.
    Optional,
    /// Maintained by the tool; reserved — users cannot set these.
    Auto,
    /// Any user-defined YAML value; unconstrained by the schema.
    Custom,
}

/// The expected YAML type of a frontmatter field, enforced by the
/// FRONTMATTER conformance rule. `None` (unset) means unconstrained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    /// A YAML string.
    String,
    /// An integer.
    Int,
    /// A boolean.
    Bool,
    /// A sequence.
    List,
    /// A mapping.
    Map,
}

impl std::fmt::Display for FieldType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::String => "string",
            Self::Int => "int",
            Self::Bool => "bool",
            Self::List => "list",
            Self::Map => "map",
        })
    }
}

/// One declared frontmatter field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldSpec {
    /// The field kind: mandatory, optional, auto-maintained, or custom.
    pub kind: FieldKind,
    /// The expected YAML type, when constrained (FRONTMATTER rule).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_type: Option<FieldType>,
    /// The closed value set, when constrained: the field must hold one of
    /// these strings (FRONTMATTER rule). `None` means unconstrained.
    /// Declaring a set implies a string field, so a non-string
    /// `field_type` alongside it is rejected at parse time; an empty set
    /// is rejected as well — it can never admit a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<String>>,
}

/// One declared enum field: its ordered value set and the rank lookup
/// the index and the list sort share.
///
/// The declaration order is the rank order — the first declared value is
/// the highest. The rank is `len - 1 - position`, so a five-value set
/// ranks `4..=0` and a four-value set `3..=0`: a higher rank is a more
/// important value, which is what a descending sort reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumField {
    values: Vec<String>,
}

impl EnumField {
    /// The declared values in declaration order (first = highest).
    #[must_use]
    pub fn values(&self) -> &[String] {
        &self.values
    }

    /// The rank of `value`, or `None` when it is not a member of the
    /// declared set.
    #[must_use]
    pub fn rank(&self, value: &str) -> Option<u64> {
        enum_rank(&self.values, value)
    }
}

/// The rank of `value` in a declared value set: `len - 1 - position`, so
/// the first declared value ranks highest and the last ranks 0. `None`
/// when `value` is not a member.
#[must_use]
pub fn enum_rank(values: &[String], value: &str) -> Option<u64> {
    let position = values.iter().position(|member| member == value)?;
    Some((values.len() - 1 - position) as u64)
}

/// The declared enum fields of a vault: every `issue_fields:` entry that
/// carries a non-empty closed value set, keyed by field name.
///
/// A field without a value set has no ordinal, so it is not an enum
/// field and is not indexed or sortable by rank. An empty set is
/// likewise skipped — it declares no member, so it can rank nothing.
#[must_use]
pub fn declared_enum_fields(
    issue_fields: &BTreeMap<String, FieldSpec>,
) -> BTreeMap<String, EnumField> {
    issue_fields
        .iter()
        .filter_map(|(name, spec)| {
            let values = spec.enum_values.as_ref()?;
            if values.is_empty() {
                return None;
            }
            Some((
                name.clone(),
                EnumField {
                    values: values.clone(),
                },
            ))
        })
        .collect()
}

/// How a body section is treated by the SECTIONS conformance rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionKind {
    /// Missing = finding (severity configurable); empty = warning.
    Required,
    /// Absent is fine; present-but-empty is not checked.
    Optional,
    /// A repeatable block matched by `pattern` (e.g. `Option N:`), with
    /// min/max occurrence bounds.
    Repeatable,
}

/// One declared body section (the manifest-first conformance spec).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionSpec {
    /// The heading text (case-insensitive match), or the display name
    /// for pattern-matched blocks. A minijinja template interpolated per
    /// document with the single legal variable `title`; a name with no
    /// template syntax renders to itself byte for byte. Declaring a
    /// `pattern` beside a templated name is refused at load.
    pub name: String,
    /// The heading level (default 2).
    #[serde(default = "SectionSpec::default_level")]
    pub level: u8,
    /// Required, optional, or repeatable.
    pub kind: SectionKind,
    /// Regex matching the heading title (case-insensitive), authoritative
    /// over `name` when set, for any section kind: `^Option \d+: .*` for
    /// repeatable option blocks, `^\[?Unreleased\]?$` for the
    /// changelog's release heading (whose parsed title depends on
    /// reference-link definitions elsewhere in the document). `pattern` is
    /// never interpolated and cannot be declared beside a templated
    /// `name`; a section has one matching mechanism.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Minimum occurrences (repeatable; default 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<usize>,
    /// Maximum occurrences (repeatable; default unbounded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<usize>,
}

impl SectionSpec {
    const fn default_level() -> u8 {
        2
    }

    /// Whether the declared `name` contains minijinja template syntax.
    #[must_use]
    pub fn is_templated(&self) -> bool {
        section_name_has_template_syntax(&self.name)
    }
}

/// The variables a section-name template may reference. The allow-list is
/// exactly `title`; adding a variable is a recorded decision.
pub const SECTION_TEMPLATE_VARIABLES: &[&str] = &["title"];

/// Whether a section name contains minijinja template syntax (`{{`, `{%`,
/// or `{#`). A name without template syntax renders to itself byte for
/// byte.
#[must_use]
pub fn section_name_has_template_syntax(name: &str) -> bool {
    name.contains("{{") || name.contains("{%") || name.contains("{#")
}

/// The document-title context a section-name template resolves against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleContext<'a> {
    /// The document has no title (absent or non-string frontmatter field).
    Missing,
    /// The document carries a title, but it is empty or whitespace-only.
    Empty,
    /// The document title, trimmed of surrounding whitespace.
    Present(&'a str),
}

impl<'a> TitleContext<'a> {
    /// Build the context from a document's frontmatter `title` field.
    #[must_use]
    pub fn from_frontmatter(frontmatter: &'a Mapping) -> Self {
        let value = frontmatter
            .get(Value::String("title".to_string()))
            .and_then(Value::as_str);
        Self::from_title(value)
    }

    /// Build the context from an optional explicit title.
    #[must_use]
    pub fn from_title(title: Option<&'a str>) -> Self {
        match title {
            None => Self::Missing,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    Self::Empty
                } else {
                    Self::Present(trimmed)
                }
            }
        }
    }
}

/// Why a templated section declaration could not be resolved against its
/// document title context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SectionResolutionError {
    /// The document has no title (absent or non-string frontmatter field).
    MissingTitle,
    /// The document's title is present but empty or whitespace-only.
    EmptyTitle,
    /// The declaration rendered empty or whitespace-only.
    EmptyRender,
    /// The section-name template failed to render.
    Template(String),
}

impl SectionResolutionError {
    /// The reason phrase used in findings and doctor reports.
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::MissingTitle => "the document has no title".to_string(),
            Self::EmptyTitle => "the document title is empty".to_string(),
            Self::EmptyRender => "the rendered heading is empty".to_string(),
            Self::Template(message) => format!("the section-name template failed: {message}"),
        }
    }
}

impl std::fmt::Display for SectionResolutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason())
    }
}

/// Resolve a section declaration against a title context: a static name
/// renders to itself byte-for-byte; a templated name renders through the
/// same minijinja environment as template bodies, with the title trimmed
/// before interpolation, and is collapsed to a single line. Returns the
/// named failure when the title source is missing or the render is empty.
///
/// # Errors
///
/// [`SectionResolutionError`] when a templated declaration cannot be
/// resolved.
pub fn resolve_section_name(
    section: &SectionSpec,
    title: TitleContext<'_>,
) -> Result<String, SectionResolutionError> {
    if !section.is_templated() {
        return Ok(section.name.clone());
    }
    let title = match title {
        TitleContext::Missing => return Err(SectionResolutionError::MissingTitle),
        TitleContext::Empty => return Err(SectionResolutionError::EmptyTitle),
        TitleContext::Present(title) => title,
    };
    let mut ctx = Mapping::new();
    ctx.insert(
        Value::String("title".to_string()),
        Value::String(title.to_string()),
    );
    let rendered = crate::template::render(&section.name, &ctx)
        .map_err(|error| SectionResolutionError::Template(error.to_string()))?;
    let rendered = crate::parse::collapse_whitespace(&rendered);
    if rendered.is_empty() {
        return Err(SectionResolutionError::EmptyRender);
    }
    Ok(rendered)
}

/// A doc type: a named set of fields plus the body-skeleton manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocType {
    /// The declared frontmatter fields by name.
    pub fields: BTreeMap<String, FieldSpec>,
    /// The body-skeleton manifest: ordered section specs checked by the
    /// SECTIONS conformance rule. Absent = no section checks for the type.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<SectionSpec>,
}

/// The full parsed schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct DocSchema {
    /// All declared doc types by name.
    pub doc_types: BTreeMap<String, DocType>,
    /// Declared user issue fields from the nask.yaml `issue_fields:`
    /// block — additive over the fixed issue core. Validate and lint
    /// synthesize the issue spec from the core plus
    /// these. Never merged into `doc_types` (the tracker owns issue
    /// shape; `doc_types: issue` is not overridable). Empty when the
    /// vault declares no issue fields.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub issue_fields: BTreeMap<String, FieldSpec>,
}

/// Errors from schema parsing and validation.
#[derive(Debug, Error)]
pub enum SchemaError {
    /// The YAML could not be parsed or did not match the schema shape.
    #[error("schema parse error: {0}")]
    Parse(#[from] serde_yaml::Error),
    /// A required field is missing from a doc's frontmatter.
    #[error("missing mandatory field: {0}")]
    MissingMandatory(String),
    /// A doc references a doc type that is not declared. The declared
    /// types are listed so the caller can recover without a discovery
    /// command.
    #[error("unknown doc type: {requested} (valid types: {})", valid.join(", "))]
    UnknownDocType {
        /// The requested doc type.
        requested: String,
        /// The declared doc types, sorted.
        valid: Vec<String>,
    },
    /// A field value violates a declared constraint (e.g. an issue `status`
    /// outside the status enum or a `priority` outside the named set).
    #[error("invalid value for field {field}: {value}")]
    InvalidValue {
        /// The offending frontmatter field.
        field: String,
        /// The offending value, as found in the file.
        value: String,
    },
    /// The nask.yaml `doc_types:` block is malformed or names the
    /// tracker-owned `issue` type. The message names the problem; the
    /// `config error:` prefix is supplied by the wrapping layer
    /// ([`crate::doc::DocError::Config`]).
    #[error("{0}")]
    Config(String),
}

/// The auto-maintained fields every doc type carries.
pub const AUTO_FIELDS: &[&str] = &["id", "created", "updated"];

/// The fixed issue core plus declared user fields — the synthesized
/// issue spec. This is the single manifest-aware
/// validation hook: `validate_doc` for issue files, the lint
/// FRONTMATTER rule, and the create/update enforcement all run against
/// it. The fixed core (see `issue_spec`) is never overridable — the
/// `issue_fields:` parser rejects frozen-core names before they reach
/// this merge.
#[must_use]
pub fn issue_spec_with(issue_fields: &BTreeMap<String, FieldSpec>) -> DocType {
    issue_spec_effective(&issue_spec(), issue_fields)
}

/// Merge declared user issue fields onto a base issue spec.
fn issue_spec_effective(base: &DocType, issue_fields: &BTreeMap<String, FieldSpec>) -> DocType {
    let mut spec = base.clone();
    for (name, field) in issue_fields {
        spec.fields.insert(name.clone(), field.clone());
    }
    spec
}

/// The built-in `issue` spec, used when the vault schema does not declare
/// an `issue` doc type. The docs-side `issue` type is dropped from the
/// default schema (the tracker owns issues), but issue *files* still
/// validate — `validate_doc` falls back to this spec so a fresh vault
/// keeps schema-checking its issue files without advertising an issue doc
/// type. A schema that declares `issue` wins over the built-in.
fn issue_spec() -> DocType {
    let mut fields = BTreeMap::new();
    for name in ["title", "status", "type"] {
        fields.insert(
            name.to_string(),
            FieldSpec {
                kind: FieldKind::Mandatory,
                field_type: None,
                enum_values: None,
            },
        );
    }
    fields.insert(
        "priority".to_string(),
        FieldSpec {
            kind: FieldKind::Optional,
            field_type: None,
            enum_values: None,
        },
    );
    fields.insert(
        "labels".to_string(),
        FieldSpec {
            kind: FieldKind::Custom,
            field_type: None,
            enum_values: None,
        },
    );
    DocType {
        fields,
        sections: Vec::new(),
    }
}

/// Parse a schema from YAML text.
///
/// # Errors
///
/// [`SchemaError`] when the YAML is malformed or violates the manifest
/// shape.
pub fn parse_schema(yaml: &str) -> Result<DocSchema, SchemaError> {
    let mut schema: DocSchema = serde_yaml::from_str(yaml)?;
    // The same manifest validation as the override loader: an embedded
    // manifest cannot carry an illegal templated name silently either.
    for (name, doc_type) in &schema.doc_types {
        validate_manifest(name, doc_type)?;
    }
    // Auto fields are implicit and reserved on every doc type.
    for doc_type in schema.doc_types.values_mut() {
        inject_auto_fields(doc_type);
    }
    Ok(schema)
}

/// Auto fields are implicit and reserved on every doc type: `id`,
/// `created`, `updated`. Applied to built-in and override manifests alike.
fn inject_auto_fields(doc_type: &mut DocType) {
    for name in AUTO_FIELDS {
        doc_type
            .fields
            .entry((*name).to_string())
            .or_insert(FieldSpec {
                kind: FieldKind::Auto,
                field_type: None,
                enum_values: None,
            });
    }
}

/// The per-vault doc-type overrides from the `doc_types:` block of
/// nask.yaml: SHALLOW-REPLACE-BY-NAME per doc type — Spectral/ESLint-
/// style rule overrides, never deep-merged.
///
/// A declared type replaces the built-in manifest (fields AND sections)
/// wholesale; there is no section-list merge. The type name must exist
/// in the base schema — an unknown name errors listing the valid types
/// (checked when the overrides are applied, so the base can be the
/// built-in or a legacy schema.yaml).
///
/// ```yaml
/// doc_types:
///   doc:
///     fields:
///       title:
///         kind: mandatory
///     sections:
///       - name: "Summary"
///         kind: required
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchemaConfig {
    /// Override manifests keyed by doc type name.
    pub doc_types: BTreeMap<String, DocType>,
    /// Declared user issue fields from the `issue_fields:` block —
    /// additive over the fixed issue core, except
    /// `priority`, the one core field the vault restates (its value set
    /// is core-fixed; the declaration drives the conformance check, the
    /// sort and the index). Every other frozen-core name and the
    /// built-in query-DSL token names are rejected loudly at parse time.
    pub issue_fields: BTreeMap<String, FieldSpec>,
}

/// Built-in query-DSL token names the `issue_fields:` block may not
/// declare: `compile_field` resolves a declared enum field before every
/// built-in field family, so a declared name colliding with a built-in
/// operator — canonical spelling or alias — would silently repurpose it
/// (`links:` would rank-match the declared set instead of matching
/// wikilink targets; `link:` likewise). The list mirrors every
/// `map_field` family in `query.rs`, alias spellings included, plus the
/// six derived state predicates (`oslc.rs`); a name the frozen core owns
/// keeps its frozen-core rejection, which fires first.
const RESERVED_DSL_FIELD_NAMES: &[&str] = &[
    "tags",
    "tag",
    "label",
    "labels",
    "path",
    "file",
    "content",
    "heading",
    "section",
    "links",
    "link",
    "code",
    "codeblock",
    "lang",
    "language",
    "doc_type",
    "closed",
    "inProgress",
    "fixed",
    "reviewed",
    "verified",
    "approved",
];

impl SchemaConfig {
    /// Parse the `doc_types:` and `issue_fields:` blocks of a nask.yaml
    /// document. A missing block yields no overrides; a malformed block
    /// errors loudly, naming the offending type/key (the config
    /// strictness convention, same as `doc_sections:`). Auto fields are
    /// injected into every override manifest like any schema manifest.
    ///
    /// # Errors
    ///
    /// [`SchemaError::Config`] when a block is not a mapping, a name is
    /// not a string, the YAML does not parse, or a manifest is
    /// malformed (unknown variant or field, out-of-range heading level,
    /// `min` exceeding `max`, an uncompilable pattern). The
    /// `issue_fields:` block additionally rejects every frozen-core
    /// name (the tool-reserved issue keys — "not overridable"), every
    /// built-in query-DSL token name (`RESERVED_DSL_FIELD_NAMES` —
    /// likewise "not overridable"), and `kind: auto` (user fields are
    /// never tool-maintained).
    pub fn load_from_config(yaml: &str) -> Result<Self, SchemaError> {
        let mapping: Mapping = serde_yaml::from_str(yaml)
            .map_err(|error| SchemaError::Config(format!("invalid nask.yaml: {error}")))?;
        let mut config = Self::default();
        if let Some(value) = mapping.get(Value::String("doc_types".to_string())) {
            let block = value.as_mapping().ok_or_else(|| {
                SchemaError::Config(
                    "doc_types must be a mapping of doc type -> manifest".to_string(),
                )
            })?;
            for (key_value, value) in block {
                let name = key_value.as_str().ok_or_else(|| {
                    SchemaError::Config("doc_types keys must be strings".to_string())
                })?;
                // Re-serialize the fragment and parse it as a manifest so
                // serde errors carry the `doc_types.<name>` path context
                // (serde_yaml errors have no path of their own).
                let fragment = serde_yaml::to_string(value)
                    .map_err(|error| SchemaError::Config(format!("doc_types.{name}: {error}")))?;
                let mut doc_type: DocType = serde_yaml::from_str(&fragment)
                    .map_err(|error| SchemaError::Config(format!("doc_types.{name}: {error}")))?;
                validate_manifest(name, &doc_type)?;
                inject_auto_fields(&mut doc_type);
                config.doc_types.insert(name.to_string(), doc_type);
            }
        }
        if let Some(value) = mapping.get(Value::String("issue_fields".to_string())) {
            let block = value.as_mapping().ok_or_else(|| {
                SchemaError::Config(
                    "issue_fields must be a mapping of field name -> FieldSpec".to_string(),
                )
            })?;
            for (key_value, value) in block {
                let name = key_value.as_str().ok_or_else(|| {
                    SchemaError::Config("issue_fields keys must be strings".to_string())
                })?;
                // Frozen-core rejection: the tracker owns the fixed issue
                // core and the tool-reserved names — a user declaring one
                // gets a loud "not overridable" error naming the field
                // (the same dedicated-message pattern as
                // `doc_types: issue`). `priority` is the one exception:
                // its value set is fixed by the core, so the vault
                // declares it (the declaration is checked against the
                // core set below) and the declaration drives the
                // conformance check, the sort and the index.
                if crate::issue::RESERVED_ISSUE_KEYS.contains(&name) && name != "priority" {
                    return Err(SchemaError::Config(format!(
                        "issue_fields: {name} is not overridable \
                         (the tracker owns the fixed issue core)"
                    )));
                }
                // Built-in DSL token rejection: declaring such a name
                // would shadow the operator in the query DSL, so it is
                // likewise not overridable.
                if RESERVED_DSL_FIELD_NAMES.contains(&name) {
                    return Err(SchemaError::Config(format!(
                        "issue_fields: {name} is not overridable \
                         (the built-in query DSL owns this field name)"
                    )));
                }
                let fragment = serde_yaml::to_string(value).map_err(|error| {
                    SchemaError::Config(format!("issue_fields.{name}: {error}"))
                })?;
                let spec: FieldSpec = serde_yaml::from_str(&fragment).map_err(|error| {
                    SchemaError::Config(format!("issue_fields.{name}: {error}"))
                })?;
                // `kind: auto` is rejected:
                // nothing maintains user-declared auto fields — accepting
                // them would be a silent no-op trap.
                if spec.kind == FieldKind::Auto {
                    return Err(SchemaError::Config(format!(
                        "issue_fields.{name}: kind auto is not allowed on user-declared fields \
                         (auto fields are tool-maintained)"
                    )));
                }
                validate_field_spec(&format!("issue_fields.{name}"), &spec)?;
                if name == "priority" {
                    validate_priority_declaration(&spec)?;
                }
                config.issue_fields.insert(name.to_string(), spec);
            }
        }
        Ok(config)
    }
}

/// Semantic validation of one declared field spec beyond the shape serde
/// enforces. A closed value set constrains the field to one of its
/// (string) members: an empty set is unsatisfiable (no value is a member)
/// and a non-string `field_type` alongside the set could never be
/// satisfied — both are rejected loudly rather than letting the set be
/// silently ignored. `context` names the field's path in the config.
fn validate_field_spec(context: &str, spec: &FieldSpec) -> Result<(), SchemaError> {
    if let Some(values) = &spec.enum_values
        && values.is_empty()
    {
        return Err(SchemaError::Config(format!(
            "{context}: enum_values requires at least one member (found an empty set)"
        )));
    }
    let Some(field_type) = spec.field_type else {
        return Ok(());
    };
    if spec.enum_values.is_some() && field_type != FieldType::String {
        return Err(SchemaError::Config(format!(
            "{context}: enum_values requires a string field (field_type: {field_type})"
        )));
    }
    Ok(())
}

/// The `priority` declaration is the one core field the vault restates:
/// its value set is fixed by the core ([`Priority`]), so the declaration
/// may only mirror the standard set, in order, as `kind: optional`.
/// Divergence would declare values the tracker can never store (or a
/// mandatory field creation cannot seed), so it is refused loudly.
fn validate_priority_declaration(spec: &FieldSpec) -> Result<(), SchemaError> {
    let standard: Vec<String> = Priority::ALL
        .iter()
        .map(|value| value.as_str().to_string())
        .collect();
    if spec.kind != FieldKind::Optional {
        return Err(SchemaError::Config(format!(
            "issue_fields.priority: the field is optional (unassigned is the default state), \
             found kind {}",
            match spec.kind {
                FieldKind::Mandatory => "mandatory",
                FieldKind::Optional => "optional",
                FieldKind::Auto => "auto",
                FieldKind::Custom => "custom",
            }
        )));
    }
    if spec.enum_values.as_deref() != Some(standard.as_slice()) {
        return Err(SchemaError::Config(
            "issue_fields.priority: the value set is fixed by the core — declare \
             kind: optional with enum_values: [High, Medium, Low, PriorityUnassigned]"
                .to_string(),
        ));
    }
    Ok(())
}

/// Semantic validation of a manifest beyond the shape serde enforces:
/// heading levels must be 1-6 (a heading level outside the markdown
/// range can never match), `min` must not exceed `max`, a templated
/// section name must parse and reference only the `{title}` allow-list,
/// a `pattern` beside a templated name is refused, a static name must
/// not be empty, and a `pattern` must compile as the case-insensitive
/// regex the SECTIONS rule builds (a pattern that silently never matches
/// would be a useless manifest). Every error names the offending type,
/// section, and value.
fn validate_manifest(name: &str, doc_type: &DocType) -> Result<(), SchemaError> {
    // `kind: auto` on a user-declared doc field is the same silent
    // no-op trap `issue_fields:` closed:
    // nothing maintains user-declared auto fields — accept them and the
    // field is never injected, never enforced. The reserved auto names
    // (`id`/`created`/`updated`) ARE tool-maintained, so declaring them
    // as auto stays allowed (it matches the injection).
    for (field_name, spec) in &doc_type.fields {
        if spec.kind == FieldKind::Auto && !AUTO_FIELDS.contains(&field_name.as_str()) {
            return Err(SchemaError::Config(format!(
                "doc_types.{name}.fields.{field_name}: kind auto is not allowed on \
                 user-declared fields (auto fields are tool-maintained)"
            )));
        }
        validate_field_spec(&format!("doc_types.{name}.fields.{field_name}"), spec)?;
    }
    for (index, section) in doc_type.sections.iter().enumerate() {
        if !(1..=6).contains(&section.level) {
            return Err(SchemaError::Config(format!(
                "doc_types.{name}: section {index} (`{}`) level must be 1-6, found {}",
                section.name, section.level
            )));
        }
        if let (Some(min), Some(max)) = (section.min, section.max)
            && min > max
        {
            return Err(SchemaError::Config(format!(
                "doc_types.{name}: section {index} (`{}`) min ({min}) exceeds max ({max})",
                section.name
            )));
        }
        validate_section_name(name, index, section)?;
        if let Some(pattern) = &section.pattern {
            RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .map_err(|error| {
                    SchemaError::Config(format!(
                        "doc_types.{name}: section {index} (`{}`) pattern {pattern:?} \
                         does not compile: {error}",
                        section.name
                    ))
                })?;
        }
    }
    Ok(())
}

/// Validate one section's declared `name`: a templated name must parse
/// as a minijinja template, reference only [`SECTION_TEMPLATE_VARIABLES`],
/// and not be paired with a `pattern`; a static name must not be empty or
/// whitespace-only.
fn validate_section_name(
    name: &str,
    index: usize,
    section: &SectionSpec,
) -> Result<(), SchemaError> {
    if section.is_templated() {
        if section.pattern.is_some() {
            return Err(SchemaError::Config(format!(
                "doc_types.{name}: section {index} (`{}`) declares both a templated name and a \
                 pattern — a section has one matching mechanism",
                section.name
            )));
        }
        let environment = crate::template::environment();
        let template = environment.template_from_str(&section.name).map_err(|error| {
            SchemaError::Config(format!(
                "doc_types.{name}: section {index} (`{}`) name template does not parse: {error}",
                section.name
            ))
        })?;
        let mut variables: Vec<String> = template.undeclared_variables(false).into_iter().collect();
        variables.sort();
        let illegal: Vec<String> = variables
            .into_iter()
            .filter(|variable| !SECTION_TEMPLATE_VARIABLES.contains(&variable.as_str()))
            .collect();
        if !illegal.is_empty() {
            let listed = illegal
                .iter()
                .map(|variable| format!("`{variable}`"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(SchemaError::Config(format!(
                "doc_types.{name}: section {index} (`{}`) uses disallowed template variable(s) \
                 {listed} — legal variables: {{title}}",
                section.name
            )));
        }
    } else if section.name.trim().is_empty() {
        return Err(SchemaError::Config(format!(
            "doc_types.{name}: section {index} name is empty or whitespace-only"
        )));
    }
    Ok(())
}

/// Apply the `doc_types:` overrides to a schema, shallow-replacing the
/// manifest of each declared type. A name the base schema does not
/// declare REGISTERS A NEW DOC TYPE: the unknown-name
/// gate is gone. The typo-guard loss is mitigated, not replaced: a new
/// type without a matching template cannot template-create (loud
/// error), doctor runs `[TEMPLATE]` pairing checks, and the editor
/// schema still rejects manifest-shape typos. The tracker-owned `issue`
/// type gets a dedicated "not overridable" message and the retired
/// `bug-report` name a dedicated retirement remedy instead. The apply
/// is all-or-nothing: every declared name is validated BEFORE any
/// insertion, so an error leaves the schema unmodified — a valid
/// sibling never partially applies.
///
/// # Errors
///
/// [`SchemaError::Config`] when an override names the tracker-owned
/// `issue` type or the retired `bug-report` name.
pub fn apply_doc_type_overrides(
    schema: &mut DocSchema,
    config: &SchemaConfig,
) -> Result<(), SchemaError> {
    // Two-phase, all-or-nothing: validate every declared name first, then
    // insert. The interleaved check+insert would apply a valid sibling
    // before the `issue` rejection errors, contradicting the all-or-nothing
    // contract (latent while load_schema discards the schema on error,
    // but a pub-API violation that tests now pin down).
    for name in config.doc_types.keys() {
        if name == "issue" {
            return Err(SchemaError::Config(
                "doc_types: issue is not overridable (the tracker owns issue shape; \
                 doc_types only overrides doc types)"
                    .to_string(),
            ));
        }
        if name == "bug-report" {
            return Err(SchemaError::Config(
                "doc_types.bug-report: \"bug-report\" is a retired doc type name — bug reports \
                 are tracker issues; remove it from .nask/nask.yaml"
                    .to_string(),
            ));
        }
    }
    for (name, doc_type) in &config.doc_types {
        schema.doc_types.insert(name.clone(), doc_type.clone());
    }
    Ok(())
}

/// The built-in [`DocSchema`] parsed from the embedded default YAML
/// (`resources/schemas/default.yaml`). This is the schema used when
/// `.nask/schema.yaml` does not exist — the built-in always wins;
/// schema.yaml on disk is ignored (schema stays
/// built-in-only, never user-written).
///
/// # Panics
///
/// Panics when the embedded default YAML is invalid. The resource is
/// validated by CI (schema tests parse and exercise it), so a panic
/// here is a build-time bug, not a runtime error.
#[must_use]
pub fn builtin_schema() -> DocSchema {
    // Checked by construction: the embedded default YAML is validated by
    // schema tests at build time.
    #[expect(
        clippy::expect_used,
        reason = "the embedded default schema is CI-validated; Default must stay infallible"
    )]
    let schema = parse_schema(crate::resources::DEFAULT_SCHEMA_YAML)
        .expect("built-in default schema must parse");
    schema
}

/// Validate a doc's frontmatter against a doc type.
///
/// # Errors
///
/// [`SchemaError::UnknownDocType`] when `doc_type` is not declared and
/// no built-in fallback applies; [`SchemaError`] on field-kind
/// violations (missing mandatory, bad `field_type` value).
pub fn validate_doc(
    schema: &DocSchema,
    doc_type: &str,
    frontmatter: &serde_yaml::Mapping,
) -> Result<(), SchemaError> {
    validate_doc_errors(schema, doc_type, frontmatter)
        .into_iter()
        .next()
        .map_or(Ok(()), Err)
}

/// Every frontmatter violation of a doc's type, in the same check order
/// [`validate_doc`] uses — the first entry is exactly what `validate_doc`
/// returns. The list form exists for the DELTA edit gate:
/// matching pre-existing violations one-for-one lets a tolerated one
/// coexist with a newly introduced one instead of masking it.
#[must_use]
pub fn validate_doc_errors(
    schema: &DocSchema,
    doc_type: &str,
    frontmatter: &serde_yaml::Mapping,
) -> Vec<SchemaError> {
    let is_issue = doc_type == "issue";
    let Some(doc_type) = effective_doc_type(schema, doc_type) else {
        let mut valid: Vec<String> = schema.doc_types.keys().cloned().collect();
        valid.sort();
        return vec![SchemaError::UnknownDocType {
            requested: doc_type.to_string(),
            valid,
        }];
    };

    let mut errors = Vec::new();
    for (name, spec) in &doc_type.fields {
        if spec.kind == FieldKind::Mandatory {
            let present = frontmatter
                .get(serde_yaml::Value::String(name.clone()))
                .is_some_and(|v| !matches!(v, serde_yaml::Value::Null));
            if !present {
                errors.push(SchemaError::MissingMandatory(name.clone()));
            }
        }
    }
    // Value-level constraints for the built-in issue type: `status` must
    // be a known status and `priority` a member of the named set. Field
    // *kinds* are checked above; this catches bogus *values* that
    // hand-edited issue files commonly carry.
    if is_issue && let Err(error) = validate_issue_values(frontmatter) {
        errors.push(error);
    }
    errors
}

/// The doc type a frontmatter block validates against: the declared
/// type, an additive issue-spec merge, or the built-in issue fallback.
/// `None` reports an unknown type (the caller renders the valid set).
fn effective_doc_type<'a>(
    schema: &'a DocSchema,
    doc_type: &str,
) -> Option<std::borrow::Cow<'a, DocType>> {
    let is_issue = doc_type == "issue";
    match schema.doc_types.get(doc_type) {
        // A legacy schema.yaml that still declares an issue doc type:
        // the declared `issue_fields:` merge additively on top (A2).
        Some(declared) if is_issue && !schema.issue_fields.is_empty() => Some(
            std::borrow::Cow::Owned(issue_spec_effective(declared, &schema.issue_fields)),
        ),
        Some(declared) => Some(std::borrow::Cow::Borrowed(declared)),
        // Issue files validate against the built-in spec when the vault
        // schema does not declare an issue doc type — with the declared
        // `issue_fields:` merged in.
        None if is_issue => Some(std::borrow::Cow::Owned(issue_spec_with(
            &schema.issue_fields,
        ))),
        None => None,
    }
}

/// Value-level constraints of the built-in `issue` type. Only the two
/// value-enforced fields are checked; absent fields are fine (kind checks
/// live in [`validate_doc`]).
///
/// # Errors
///
/// [`SchemaError::InvalidValue`] when `status` is not a known status or
/// `priority` is not a member of the named set.
pub fn validate_issue_values(frontmatter: &serde_yaml::Mapping) -> Result<(), SchemaError> {
    if let Some(value) = frontmatter.get(serde_yaml::Value::String("status".to_string())) {
        let valid = value
            .as_str()
            .is_some_and(|status| IssueStatus::from_str(status).is_ok());
        if !valid {
            return Err(SchemaError::InvalidValue {
                field: "status".to_string(),
                value: scalar_text(value),
            });
        }
    }
    if let Some(value) = frontmatter.get(serde_yaml::Value::String("priority".to_string())) {
        let valid = value
            .as_str()
            .is_some_and(|priority| priority.parse::<Priority>().is_ok());
        if !valid {
            return Err(SchemaError::InvalidValue {
                field: "priority".to_string(),
                value: scalar_text(value),
            });
        }
    }
    Ok(())
}

/// The value as a plain string for error messages (strings unquoted,
/// other scalars rendered via their YAML representation).
fn scalar_text(value: &serde_yaml::Value) -> String {
    value.as_str().map_or_else(
        || {
            serde_yaml::to_string(value)
                .unwrap_or_default()
                .trim()
                .to_string()
        },
        str::to_string,
    )
}
