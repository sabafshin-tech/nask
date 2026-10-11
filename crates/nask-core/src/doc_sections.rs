// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Built-in doc section configuration: the `doc_sections:` block of
//! nask.yaml enables or disables the auto-managed doc sections
//! (`## History`, `## Comments`, `## Related`) and the doc-format
//! toggles (auto `## Table of Contents`, heading numbering) per doc
//! type.
//!
//! This replaces the template-detection skip heuristic for `## History`
//! (the `doc_sections` config): a type whose template carries its own
//! revision history does not exempt itself by inspection — the vault
//! declares it:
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
//! Missing keys default to enabled for the built-in sections
//! (`history` / `comments` / `related`) — the established convention —
//! and to **disabled** for the doc-format toggles (`toc` /
//! `numbering`): those reshape the document's content, so they are
//! opt-in. Unknown section keys and non-boolean values error loudly
//! (the config strictness convention, same as `archive:` / `index:` /
//! `lint.blocks:`). A disabled section is not appended by the tool and
//! is not linted.

use std::collections::BTreeMap;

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

/// The parsed `doc_sections:` configuration: a `default` toggle set
/// plus per-type overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::module_name_repetitions)]
pub struct DocSectionsConfig {
    /// The toggles applied to every doc type not listed in `per_type`.
    pub default: SectionToggles,
    /// Per-type overrides (keyed by doc type name).
    pub per_type: BTreeMap<String, SectionToggles>,
}

impl Default for DocSectionsConfig {
    fn default() -> Self {
        let mut per_type = BTreeMap::new();
        // Types whose templates carry their own revision history declare
        // `history: false` — built-in, not config-file-dependent.
        for doc_type in ["protocol", "research-brief"] {
            per_type.insert(
                doc_type.to_string(),
                SectionToggles {
                    history: false,
                    ..SectionToggles::default()
                },
            );
        }
        Self {
            default: SectionToggles::default(),
            per_type,
        }
    }
}

/// Errors from parsing the `doc_sections:` block.
#[derive(Debug, Error)]
pub enum DocSectionsError {
    /// The `doc_sections:` value is not a mapping, a type block is not
    /// a mapping, a section key is unknown, or a toggle is not a
    /// boolean. The message names the offending key.
    #[error("config error: {0}")]
    Config(String),
}

impl DocSectionsConfig {
    /// Parse the `doc_sections:` block of a nask.yaml document. A
    /// missing block yields the defaults (all sections enabled); a
    /// malformed block errors loudly. The `default` key sets the
    /// fallback toggles; every other key is a doc type whose block
    /// overrides individual sections.
    ///
    /// # Errors
    ///
    /// [`DocSectionsError::Config`] when `doc_sections:` is not a
    /// mapping, a type block is not a mapping, a section key is
    /// unknown, or a toggle value is not a boolean.
    pub fn load_from_config(yaml: &str) -> Result<Self, DocSectionsError> {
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

        let mut config = Self::default();
        for (key_value, value) in block {
            let key = key_value.as_str().ok_or_else(|| {
                DocSectionsError::Config("doc_sections keys must be strings".to_string())
            })?;
            let toggles = parse_toggles(key, value)?;
            if key == "default" {
                config.default = toggles;
            } else {
                config.per_type.insert(key.to_string(), toggles);
            }
        }
        Ok(config)
    }

    /// Whether `section` is enabled for `doc_type`: the type's override
    /// when declared, else the `default` toggles.
    #[must_use]
    pub fn enabled(&self, doc_type: &str, section: Section) -> bool {
        self.per_type
            .get(doc_type)
            .map_or(self.default.get(section), |toggles| toggles.get(section))
    }

    /// Whether heading renumbering is enabled for `doc_type` (the
    /// `numbering:` toggle — a doc-format option, not a section, so it
    /// lives outside the [`Section`] enum).
    #[must_use]
    pub fn numbering_enabled(&self, doc_type: &str) -> bool {
        self.per_type
            .get(doc_type)
            .map_or(self.default.numbering, |toggles| toggles.numbering)
    }
}

/// Parse one doc type's `doc_sections:` block into toggles. Only
/// `history` / `comments` / `related` / `toc` / `numbering` are known
/// keys, and every value must be a boolean — anything else errors
/// loudly.
///
/// # Errors
///
/// [`DocSectionsError::Config`] when the block is not a mapping, a
/// section key is unknown, or a toggle is not a boolean.
fn parse_toggles(type_name: &str, value: &Value) -> Result<SectionToggles, DocSectionsError> {
    let block = value.as_mapping().ok_or_else(|| {
        DocSectionsError::Config(format!(
            "doc_sections.{type_name} must be a mapping of section -> bool"
        ))
    })?;
    let mut toggles = SectionToggles::default();
    for (key_value, value) in block {
        let key = key_value.as_str().ok_or_else(|| {
            DocSectionsError::Config(format!("doc_sections.{type_name} keys must be strings"))
        })?;
        let enabled = value.as_bool().ok_or_else(|| {
            DocSectionsError::Config(format!("doc_sections.{type_name}.{key} must be a boolean"))
        })?;
        match key {
            "history" => toggles.history = enabled,
            "comments" => toggles.comments = enabled,
            "related" => toggles.related = enabled,
            "toc" => toggles.toc = enabled,
            "numbering" => toggles.numbering = enabled,
            other => {
                return Err(DocSectionsError::Config(format!(
                    "unknown key {other:?} in doc_sections.{type_name} (expected history, comments, related, toc, numbering)"
                )));
            }
        }
    }
    Ok(toggles)
}
