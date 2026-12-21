// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Built-in doc section configuration: the `doc_sections:` block of
//! nask.yaml enables or disables the auto-managed doc sections
//! (`## History`, `## Comments`, `## Related`) and the doc-format
//! toggles (auto `## Table of Contents`, heading numbering) per doc
//! type.
//!
//! This replaces the template-detection skip heuristic for `## History`:
//! a type carries its own revision history by declaring `history: false`
//! rather than by template inspection.
//!
//! ```yaml
//! doc_sections:
//!   default: {}          # applies to every unlisted type
//!   research-brief:
//!     history: false     # per-type override on top of `default`
//!   runbook:
//!     history: false
//!     toc: true          # auto `## Table of Contents` on write
//!     numbering: true    # headings renumbered in decimal form on write
//! ```
//!
//! Resolution precedence, lowest to highest:
//! 1. built-in global defaults: `history` / `comments` / `related` on;
//!    `toc` / `numbering` off;
//! 2. configured `doc_sections.default` (sparse: omitted keys keep the
//!    built-in default);
//! 3. built-in per-type exceptions: `protocol` and `research-brief`
//!    declare `history: false` (sparse: other toggles inherit layer 2);
//! 4. explicit configured `doc_sections.<type>` block (sparse: overrides
//!    individual toggles over the resolved lower layers).
//!
//! Resolution is two-pass and independent of YAML key order. A
//! configured type key must be an exact name from the effective doc
//! schema — a built-in doc type or one declared by a valid `doc_types:`
//! manifest in the same config (`issue` is not a doc type; a
//! placement-only `.dir` entry registers no type). Unknown type keys,
//! unknown section keys, and non-boolean values error loudly (the config
//! strictness convention, same as `archive:` / `index:` /
//! `lint.blocks:`). A disabled section is not appended by the tool and
//! is not linted.

use std::collections::{BTreeMap, BTreeSet};

use serde_yaml::{Mapping, Value};
use thiserror::Error;

/// A built-in doc section the tool auto-manages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// The auto `## History` (append-only `- <ts> <description>`
    /// entries, created/updated on writes).
    History,
    /// The threaded `## Comments` section (element headings with
    /// attribution lines and verbatim markdown bodies).
    Comments,
    /// The `## Related` link section (`related add` appends here).
    Related,
    /// The auto `## Table of Contents` section (inserted/refreshed on
    /// write when enabled).
    Toc,
}

impl Section {
    /// The nask.yaml `doc_sections:` key for this section.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::History => "history",
            Self::Comments => "comments",
            Self::Related => "related",
            Self::Toc => "toc",
        }
    }
}

/// Every `doc_sections:` toggle name: the [`Section`] keys plus the
/// `numbering` doc-format option (not a section, so it lives outside the
/// enum). The guide gates read this as the vocabulary the conformance
/// configuration page must carry.
pub const TOGGLE_KEYS: &[&str] = &["history", "comments", "related", "toc", "numbering"];

/// The enable toggles of one doc type's built-in sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is a distinct user-facing section toggle parsed straight from `doc_sections:` config; packing them would obscure the 1:1 mapping to config keys"
)]
pub struct SectionToggles {
    /// The auto `## History` is appended on create/update.
    pub history: bool,
    /// The threaded `## Comments` section is accepted and linted.
    pub comments: bool,
    /// The `## Related` section is managed and linted.
    pub related: bool,
    /// The auto `## Table of Contents` section is inserted/refreshed on
    /// every write. Opt-in (default `false`): the section reshapes the
    /// document.
    pub toc: bool,
    /// Headings are renumbered in decimal outline form on every write.
    /// Opt-in (default `false`): the numbering reshapes the document.
    pub numbering: bool,
}

impl Default for SectionToggles {
    fn default() -> Self {
        Self {
            history: true,
            comments: true,
            related: true,
            toc: false,
            numbering: false,
        }
    }
}

impl SectionToggles {
    const fn get(self, section: Section) -> bool {
        match section {
            Section::History => self.history,
            Section::Comments => self.comments,
            Section::Related => self.related,
            Section::Toc => self.toc,
        }
    }
}

/// A sparse per-toggle override: an omitted toggle inherits the
/// resolved lower layer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ToggleOverrides {
    history: Option<bool>,
    comments: Option<bool>,
    related: Option<bool>,
    toc: Option<bool>,
    numbering: Option<bool>,
}

impl ToggleOverrides {
    /// The built-in per-type exception: `protocol` and `research-brief`
    /// carry their own revision history, so `history` defaults off unless
    /// an explicit per-type block overrides it.
    const HISTORY_DISABLED: Self = Self {
        history: Some(false),
        comments: None,
        related: None,
        toc: None,
        numbering: None,
    };

    fn apply(self, base: SectionToggles) -> SectionToggles {
        SectionToggles {
            history: self.history.unwrap_or(base.history),
            comments: self.comments.unwrap_or(base.comments),
            related: self.related.unwrap_or(base.related),
            toc: self.toc.unwrap_or(base.toc),
            numbering: self.numbering.unwrap_or(base.numbering),
        }
    }
}

/// The parsed `doc_sections:` configuration: the resolved global toggle
/// set plus fully resolved per-type toggle sets.
///
/// Resolution precedence, lowest to highest:
/// 1. built-in global defaults (`history` / `comments` / `related` on;
///    `toc` / `numbering` off);
/// 2. configured `doc_sections.default` (sparse over layer 1);
/// 3. built-in per-type exceptions (`protocol` / `research-brief`
///    `history: false`, sparse);
/// 4. explicit configured `doc_sections.<type>` block (sparse).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct DocSectionsConfig {
    /// The resolved toggles applied to every doc type not listed in `per_type`.
    pub default: SectionToggles,
    /// Fully resolved per-type toggle sets, including the built-in
    /// `protocol` / `research-brief` exception entries.
    pub per_type: BTreeMap<String, SectionToggles>,
}

impl Default for DocSectionsConfig {
    fn default() -> Self {
        Self::resolve(ToggleOverrides::default(), BTreeMap::new())
    }
}

/// Errors from parsing the `doc_sections:` block.
#[derive(Debug, Error)]
pub enum DocSectionsError {
    /// The `doc_sections:` value is not a mapping, a type key names no
    /// known doc type, a type block is not a mapping, a section key is
    /// unknown, or a toggle is not a boolean. The message names the
    /// offending key.
    #[error("config error: {0}")]
    Config(String),
}

impl DocSectionsConfig {
    /// Resolve the sparse `default` and per-type overrides over the
    /// built-in layers. The global default resolves first, then every
    /// per-type block applies over the resolved lower layer, so the
    /// result does not depend on YAML key order.
    fn resolve(
        default_overrides: ToggleOverrides,
        type_overrides: BTreeMap<String, ToggleOverrides>,
    ) -> Self {
        let default = default_overrides.apply(SectionToggles::default());
        let mut per_type = BTreeMap::new();
        for doc_type in ["protocol", "research-brief"] {
            per_type.insert(
                doc_type.to_string(),
                ToggleOverrides::HISTORY_DISABLED.apply(default),
            );
        }
        for (doc_type, overrides) in type_overrides {
            let base = per_type.get(&doc_type).copied().unwrap_or(default);
            per_type.insert(doc_type, overrides.apply(base));
        }
        Self { default, per_type }
    }

    /// Parse the `doc_sections:` block of a nask.yaml document. A
    /// missing block yields the built-in defaults; a malformed block
    /// errors loudly. The `default` key sets the fallback toggle set;
    /// every other key is a doc type whose sparse block overrides
    /// individual toggles on top of the resolved lower layers.
    ///
    /// Configured type names must be exact keys of the effective doc
    /// schema: the built-in doc types plus any type declared by a valid
    /// `doc_types:` manifest in the same YAML. A placement-only
    /// `doc_types.<name>.dir` entry registers no type. When the schema
    /// side does not parse, the name check is suppressed so the schema
    /// loader reports the manifest error.
    ///
    /// # Errors
    ///
    /// [`DocSectionsError::Config`] when `doc_sections:` is not a
    /// mapping, a type key is unknown, a type block is not a mapping, a
    /// section key is unknown, or a toggle value is not a boolean.
    pub fn load_from_config(yaml: &str) -> Result<Self, DocSectionsError> {
        let known_types = crate::config::standalone_doc_type_names(yaml);
        Self::load_from_config_with_known_types(yaml, known_types.as_ref())
    }

    /// Parse `doc_sections:` with externally computed known doc type
    /// names (used by the vault and the config loader, which know a
    /// legacy `.nask/schema.yaml` base). `None` suppresses the name check
    /// because the schema side failed to parse and its loader reports
    /// that error.
    pub(crate) fn load_from_config_with_known_types(
        yaml: &str,
        known_types: Option<&BTreeSet<String>>,
    ) -> Result<Self, DocSectionsError> {
        let mapping: Mapping = serde_yaml::from_str(yaml)
            .map_err(|e| DocSectionsError::Config(format!("invalid nask.yaml: {e}")))?;
        let Some(value) = mapping.get(Value::String("doc_sections".to_string())) else {
            return Ok(Self::default());
        };
        let block = value.as_mapping().ok_or_else(|| {
            DocSectionsError::Config(
                "doc_sections must be a mapping of type -> sections".to_string(),
            )
        })?;

        let mut default_overrides = ToggleOverrides::default();
        let mut type_overrides = BTreeMap::new();
        for (key_value, value) in block {
            let key = key_value.as_str().ok_or_else(|| {
                DocSectionsError::Config("doc_sections keys must be strings".to_string())
            })?;
            if key == "default" {
                default_overrides = parse_toggles(key, value)?;
                continue;
            }
            if let Some(known) = known_types
                && !known.contains(key)
            {
                return Err(DocSectionsError::Config(format!(
                    "unknown doc type {key:?} in doc_sections (expected a built-in doc type or one declared under doc_types:)"
                )));
            }
            type_overrides.insert(key.to_string(), parse_toggles(key, value)?);
        }
        Ok(Self::resolve(default_overrides, type_overrides))
    }

    /// Whether `section` is enabled for `doc_type`: the resolved
    /// per-type toggles when declared (including the built-in exception
    /// types), else the resolved `default` toggles.
    #[must_use]
    pub fn enabled(&self, doc_type: &str, section: Section) -> bool {
        self.per_type
            .get(doc_type)
            .map_or(self.default.get(section), |toggles| toggles.get(section))
    }

    /// Whether heading renumbering is enabled for `doc_type` (the
    /// `numbering:` toggle — a doc-format option, not a section, so it
    /// lives outside the [`Section`] enum), resolved like [`Self::enabled`].
    #[must_use]
    pub fn numbering_enabled(&self, doc_type: &str) -> bool {
        self.per_type
            .get(doc_type)
            .map_or(self.default.numbering, |toggles| toggles.numbering)
    }
}

/// Parse one doc type's `doc_sections:` block into sparse toggle
/// overrides. Only `history` / `comments` / `related` / `toc` /
/// `numbering` are known keys, every value must be a boolean, and an
/// omitted key stays `None` so it inherits the resolved lower layer.
///
/// # Errors
///
/// [`DocSectionsError::Config`] when the block is not a mapping, a
/// section key is unknown, or a toggle is not a boolean.
fn parse_toggles(type_name: &str, value: &Value) -> Result<ToggleOverrides, DocSectionsError> {
    let block = value.as_mapping().ok_or_else(|| {
        DocSectionsError::Config(format!(
            "doc_sections.{type_name} must be a mapping of section -> bool"
        ))
    })?;
    let mut overrides = ToggleOverrides::default();
    for (key_value, value) in block {
        let key = key_value.as_str().ok_or_else(|| {
            DocSectionsError::Config(format!("doc_sections.{type_name} keys must be strings"))
        })?;
        let enabled = value.as_bool().ok_or_else(|| {
            DocSectionsError::Config(format!("doc_sections.{type_name}.{key} must be a boolean"))
        })?;
        match key {
            "history" => overrides.history = Some(enabled),
            "comments" => overrides.comments = Some(enabled),
            "related" => overrides.related = Some(enabled),
            "toc" => overrides.toc = Some(enabled),
            "numbering" => overrides.numbering = Some(enabled),
            other => {
                return Err(DocSectionsError::Config(format!(
                    "unknown key {other:?} in doc_sections.{type_name} (expected history, comments, related, toc, numbering)"
                )));
            }
        }
    }
    Ok(overrides)
}
