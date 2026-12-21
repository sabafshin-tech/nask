// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Doc-sections config tests: the `doc_sections:` block of nask.yaml
//! enables/disables the built-in doc sections (`history`, `comments`,
//! `related`) per doc type.
//!
//! Contract under test:
//! - A missing `doc_sections:` key yields the built-in defaults:
//!   `history` / `comments` / `related` enabled, `toc` / `numbering`
//!   disabled, and `protocol` / `research-brief` history disabled.
//! - Precedence is built-in defaults < configured `default` < built-in
//!   per-type exceptions (`protocol` / `research-brief` history: false)
//!   < explicit per-type block; per-type blocks are sparse overrides so
//!   omitted toggles inherit the resolved lower layer.
//! - Resolution is two-pass and independent of YAML key order.
//! - Configured type keys must match exact names from the effective doc
//!   schema (built-ins or valid `doc_types:` manifests in the same
//!   config); unknown type keys error loudly and `issue` is not a doc
//!   type. A placement-only `doc_types.<name>.dir` registers no type.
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

const SPARSE_INHERIT_YAML: &str = r#"
version: "1"
prefix: TEST
doc_sections:
  default:
    history: false
    numbering: true
  doc:
    toc: true
"#;

#[test]
fn sparse_per_type_block_inherits_configured_default() {
    let config = DocSectionsConfig::load_from_config(SPARSE_INHERIT_YAML).unwrap();
    assert!(!config.default.history);
    assert!(config.default.comments);
    assert!(config.default.related);
    assert!(!config.default.toc);
    assert!(config.default.numbering);
    // `doc` sets `toc` only: history/numbering inherit the configured
    // default, and the remaining toggles keep the built-in defaults.
    assert!(!config.enabled("doc", Section::History));
    assert!(config.enabled("doc", Section::Toc));
    assert!(config.enabled("doc", Section::Comments));
    assert!(config.enabled("doc", Section::Related));
    assert!(config.numbering_enabled("doc"));
    // An unlisted type resolves from layers 1+2.
    assert!(!config.enabled("runbook", Section::History));
    assert!(!config.enabled("runbook", Section::Toc));
    assert!(config.numbering_enabled("runbook"));
}

#[test]
fn resolution_is_independent_of_yaml_key_order() {
    let type_first = r#"
version: "1"
prefix: TEST
doc_sections:
  doc:
    toc: true
  default:
    history: false
    numbering: true
"#;
    let type_first = DocSectionsConfig::load_from_config(type_first).unwrap();
    let default_first = DocSectionsConfig::load_from_config(SPARSE_INHERIT_YAML).unwrap();
    assert_eq!(type_first, default_first);
    assert!(!type_first.enabled("doc", Section::History));
    assert!(type_first.enabled("doc", Section::Toc));
    assert!(type_first.numbering_enabled("doc"));
}

#[test]
fn builtin_history_exceptions_layer_over_configured_default() {
    let yaml = r#"
version: "1"
prefix: TEST
doc_sections:
  default:
    history: true
    toc: true
    numbering: true
"#;
    let config = DocSectionsConfig::load_from_config(yaml).unwrap();
    for doc_type in ["protocol", "research-brief"] {
        assert!(
            !config.enabled(doc_type, Section::History),
            "{doc_type} keeps its built-in history: false"
        );
        assert!(
            config.enabled(doc_type, Section::Toc),
            "{doc_type} inherits toc from configured default"
        );
        assert!(
            config.numbering_enabled(doc_type),
            "{doc_type} inherits numbering from configured default"
        );
        assert!(config.enabled(doc_type, Section::Comments));
        assert!(config.enabled(doc_type, Section::Related));
    }
}

#[test]
fn explicit_per_type_block_overrides_builtin_history_exception() {
    let yaml = r#"
version: "1"
prefix: TEST
doc_sections:
  default:
    history: false
    toc: true
  protocol:
    history: true
  research-brief:
    comments: false
"#;
    let config = DocSectionsConfig::load_from_config(yaml).unwrap();
    assert!(
        config.enabled("protocol", Section::History),
        "explicit history: true overrides the built-in exception"
    );
    assert!(config.enabled("protocol", Section::Toc));
    assert!(
        !config.enabled("research-brief", Section::History),
        "omitted history keeps the built-in exception"
    );
    assert!(!config.enabled("research-brief", Section::Comments));
    assert!(config.enabled("research-brief", Section::Toc));
}

#[test]
fn explicit_per_type_block_keeps_builtin_exception_for_omitted_history() {
    let yaml = r#"
version: "1"
prefix: TEST
doc_sections:
  default:
    history: true
    toc: true
  protocol:
    comments: false
"#;
    let config = DocSectionsConfig::load_from_config(yaml).unwrap();
    assert!(
        !config.enabled("protocol", Section::History),
        "omitted history keeps the built-in history: false exception"
    );
    assert!(!config.enabled("protocol", Section::Comments));
    assert!(config.enabled("protocol", Section::Toc));
}

#[test]
fn unknown_type_key_errors_loudly() {
    let yaml = "version: \"1\"\nprefix: TEST\ndoc_sections:\n  dco:\n    history: false\n";
    let error = DocSectionsConfig::load_from_config(yaml).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("unknown doc type"), "{message}");
    assert!(message.contains("dco"), "{message}");
    assert!(message.contains("doc_types:"), "{message}");
}

#[test]
fn default_block_alone_is_valid() {
    let config =
        DocSectionsConfig::load_from_config("doc_sections:\n  default:\n    history: false\n")
            .unwrap();
    assert!(!config.enabled("doc", Section::History));
}

#[test]
fn known_builtin_and_declared_doc_types_are_accepted() {
    for doc_type in ["runbook", "protocol", "session-note", "meeting"] {
        let yaml = format!("doc_sections:\n  {doc_type}:\n    history: false\n");
        DocSectionsConfig::load_from_config(&yaml).unwrap_or_else(|error| {
            panic!("built-in doc type {doc_type} must be accepted: {error}")
        });
    }
    let yaml = r"
doc_sections:
  design-record:
    history: false
doc_types:
  design-record:
    fields:
      title:
        kind: mandatory
";
    let config = DocSectionsConfig::load_from_config(yaml).unwrap();
    assert!(!config.enabled("design-record", Section::History));
}

#[test]
fn doc_type_names_are_exact_and_case_sensitive() {
    let error = DocSectionsConfig::load_from_config("doc_sections:\n  Doc:\n    history: false\n")
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown doc type"), "{error}");
    assert!(error.contains("Doc"), "{error}");
}

#[test]
fn issue_is_not_a_doc_type() {
    let error =
        DocSectionsConfig::load_from_config("doc_sections:\n  issue:\n    history: false\n")
            .unwrap_err()
            .to_string();
    assert!(error.contains("unknown doc type"), "{error}");
    assert!(error.contains("issue"), "{error}");
}

#[test]
fn placement_only_doc_types_dir_does_not_register_a_type() {
    let yaml = r"
doc_sections:
  dco:
    history: false
doc_types:
  dco:
    dir: knowledge
";
    let error = DocSectionsConfig::load_from_config(yaml)
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown doc type"), "{error}");
    assert!(error.contains("dco"), "{error}");
}

#[test]
fn malformed_doc_type_manifest_suppresses_the_name_check() {
    let yaml = r"
doc_sections:
  design-record:
    history: false
doc_types:
  design-record:
    fields:
      title:
        kind: bogus
";
    let config = DocSectionsConfig::load_from_config(yaml).unwrap();
    assert!(!config.enabled("design-record", Section::History));
}
