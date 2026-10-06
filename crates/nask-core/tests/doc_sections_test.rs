// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doc-sections config tests: the `doc_sections:` block of nask.yaml
//! enables/disables the built-in doc sections (`history`, `comments`,
//! `related`) per doc type.
//!
//! Contract under test:
//! - A missing `doc_sections:` key yields the defaults (all sections
//!   enabled for every type).
//! - `default` applies to every type not listed; a per-type block
//!   overrides individual sections on top of the defaults.
//! - Unknown section keys and non-boolean values error loudly (the
//!   config strictness convention); a non-mapping `doc_sections:`
//!   errors too.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]

use nask_core::doc_sections::{DocSectionsConfig, Section, SectionToggles};

const EMPTY_YAML: &str = "version: \"1\"\nprefix: TEST\n";

const DEFAULT_YAML: &str = r#"
version: "1"
prefix: TEST
doc_sections:
  default:
    history: true
    comments: true
    related: true
"#;

const OVERRIDE_YAML: &str = r#"
version: "1"
prefix: TEST
doc_sections:
  default: {}
  runbook:
    history: false
  research-brief:
    history: false
    comments: false
"#;

#[test]
fn missing_doc_sections_key_yields_all_enabled_defaults() {
    let config = DocSectionsConfig::load_from_config(EMPTY_YAML).unwrap();
    // Most types default to all sections enabled.
    for doc_type in ["doc", "runbook"] {
        for section in [Section::History, Section::Comments, Section::Related] {
            assert!(
                config.enabled(doc_type, section),
                "{doc_type} {section:?} must default to enabled"
            );
        }
    }
    // protocol and research-brief have history disabled by default
    // (their templates carry their own revision history — built-in).
    for doc_type in ["protocol", "research-brief"] {
        assert!(
            !config.enabled(doc_type, Section::History),
            "{doc_type} history must default to disabled"
        );
        assert!(config.enabled(doc_type, Section::Comments));
        assert!(config.enabled(doc_type, Section::Related));
    }
}

#[test]
fn explicit_default_block_is_all_enabled() {
    let config = DocSectionsConfig::load_from_config(DEFAULT_YAML).unwrap();
    assert_eq!(config.default, SectionToggles::default());
    assert!(config.enabled("doc", Section::History));
    assert!(config.enabled("any-type", Section::Related));
}

#[test]
fn per_type_override_applies_and_others_fall_back_to_default() {
    let config = DocSectionsConfig::load_from_config(OVERRIDE_YAML).unwrap();
    // runbook: history disabled, comments/related fall back to enabled.
    assert!(!config.enabled("runbook", Section::History));
    assert!(config.enabled("runbook", Section::Comments));
    assert!(config.enabled("runbook", Section::Related));
    // research-brief: history + comments disabled, related enabled.
    assert!(!config.enabled("research-brief", Section::History));
    assert!(!config.enabled("research-brief", Section::Comments));
    assert!(config.enabled("research-brief", Section::Related));
    // An unlisted type keeps the defaults.
    assert!(config.enabled("doc", Section::History));
    assert!(config.enabled("doc", Section::Comments));
    assert!(config.enabled("doc", Section::Related));
}

#[test]
fn unknown_section_key_errors_loudly() {
    let yaml = "doc_sections:\n  default:\n    histroy: true\n";
    let error = DocSectionsConfig::load_from_config(yaml).unwrap_err();
    assert!(error.to_string().contains("histroy"), "{error}");
}

#[test]
fn non_bool_section_value_errors_loudly() {
    let yaml = "doc_sections:\n  default:\n    history: \"yes\"\n";
    let error = DocSectionsConfig::load_from_config(yaml).unwrap_err();
    assert!(error.to_string().contains("history"), "{error}");
}

#[test]
fn non_mapping_doc_sections_errors_loudly() {
    let yaml = "doc_sections: [history]\n";
    let error = DocSectionsConfig::load_from_config(yaml).unwrap_err();
    assert!(error.to_string().contains("doc_sections"), "{error}");
}

#[test]
fn non_mapping_type_block_errors_loudly() {
    let yaml = "doc_sections:\n  runbook: true\n";
    let error = DocSectionsConfig::load_from_config(yaml).unwrap_err();
    assert!(error.to_string().contains("runbook"), "{error}");
}
