// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Typed-doc schema tests.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::schema::{
    FieldKind, SchemaError, SectionKind, builtin_schema, parse_schema, validate_doc,
};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-schema-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

const MINIMAL_SCHEMA: &str = r"
doc_types:
  adr:
    fields:
      status:
        kind: mandatory
      title:
        kind: mandatory
      summary:
        kind: optional
      tags:
        kind: custom
";

const AUTO_FIELD_SCHEMA: &str = r"
doc_types:
  doc:
    fields:
      title:
        kind: mandatory
";

const UNSORTED_SCHEMA: &str = r"
doc_types:
  zebra:
    fields: {}
  alpha:
    fields: {}
  mike:
    fields: {}
";

#[test]
fn parses_minimal_schema() {
    let schema = parse_schema(MINIMAL_SCHEMA).expect("schema should parse");
    assert_eq!(schema.doc_types.len(), 1);
    let adr = &schema.doc_types["adr"];
    assert_eq!(adr.fields["status"].kind, FieldKind::Mandatory);
    assert_eq!(adr.fields["summary"].kind, FieldKind::Optional);
    assert_eq!(adr.fields["tags"].kind, FieldKind::Custom);
}

#[test]
fn auto_fields_are_reserved() {
    let schema = parse_schema(AUTO_FIELD_SCHEMA).unwrap();
    for name in ["id", "created", "updated"] {
        assert!(
            schema.doc_types["doc"].fields.contains_key(name),
            "auto field {name} should be present in the field set"
        );
        assert_eq!(
            schema.doc_types["doc"].fields[name].kind,
            FieldKind::Auto,
            "auto field {name} should be Auto kind"
        );
    }
}

#[test]
fn validate_missing_mandatory_field_errors() {
    let schema = parse_schema(MINIMAL_SCHEMA).unwrap();
    let mut frontmatter = serde_yaml::Mapping::new();
    frontmatter.insert("title".into(), "My ADR".into());
    // status missing
    match validate_doc(&schema, "adr", &frontmatter) {
        Err(SchemaError::MissingMandatory(field)) => assert_eq!(field, "status"),
        other => panic!("expected MissingMandatory(status), got {other:?}"),
    }
}

#[test]
fn validate_passes_with_all_mandatory_fields() {
    let schema = parse_schema(MINIMAL_SCHEMA).unwrap();
    let mut frontmatter = serde_yaml::Mapping::new();
    frontmatter.insert("title".into(), "My ADR".into());
    frontmatter.insert("status".into(), "draft".into());
    frontmatter.insert("custom_key".into(), "anything".into());
    validate_doc(&schema, "adr", &frontmatter).expect("should validate");
}

#[test]
fn validate_unknown_doc_type_errors() {
    let schema = parse_schema(MINIMAL_SCHEMA).unwrap();
    let frontmatter = serde_yaml::Mapping::new();
    match validate_doc(&schema, "nonexistent", &frontmatter) {
        Err(SchemaError::UnknownDocType { requested, valid }) => {
            assert_eq!(requested, "nonexistent");
            assert!(!valid.is_empty(), "valid types must be listed");
        }
        other => panic!("expected UnknownDocType, got {other:?}"),
    }
    // The Display message lists the valid types.
    let err = validate_doc(&schema, "nonexistent", &frontmatter).expect_err("unknown");
    assert!(
        err.to_string().contains("unknown doc type: nonexistent"),
        "{err}"
    );
    assert!(err.to_string().contains("valid types:"), "{err}");
}

#[test]
fn unknown_doc_type_lists_valid_types_sorted() {
    // The valid-types list must be sorted — the doc comment promises it,
    // and the message is a CLI surface (deterministic output regardless
    // of schema declaration order).
    let schema = parse_schema(UNSORTED_SCHEMA).unwrap();
    let frontmatter = serde_yaml::Mapping::new();
    let Err(SchemaError::UnknownDocType { requested, valid }) =
        validate_doc(&schema, "nope", &frontmatter)
    else {
        panic!("expected UnknownDocType");
    };
    assert_eq!(requested, "nope");
    assert_eq!(
        valid,
        vec!["alpha", "mike", "zebra"],
        "valid types must be sorted"
    );
}

#[test]
fn invalid_schema_yaml_errors() {
    match parse_schema("doc_types: [not a mapping") {
        Err(SchemaError::Parse(_)) => {}
        other => panic!("expected Parse error, got {other:?}"),
    }
}

#[test]
fn issue_validation_uses_builtin_spec_when_schema_lacks_issue() {
    // The docs-side `issue` type is dropped from the default schema, but
    // issue *files* still validate: validate_doc falls back to a built-in
    // issue spec (title/status/type mandatory, priority optional, labels
    // custom) when the schema does not declare one.
    let schema = parse_schema(AUTO_FIELD_SCHEMA).unwrap(); // no issue type
    let mut frontmatter = serde_yaml::Mapping::new();
    frontmatter.insert("title".into(), "A task".into());
    frontmatter.insert("status".into(), "open".into());
    frontmatter.insert("type".into(), "task".into());
    validate_doc(&schema, "issue", &frontmatter).expect("built-in fallback should pass");

    // Mandatory fields of the built-in spec are still enforced.
    let mut missing_status = serde_yaml::Mapping::new();
    missing_status.insert("title".into(), "A task".into());
    missing_status.insert("type".into(), "task".into());
    match validate_doc(&schema, "issue", &missing_status) {
        Err(SchemaError::MissingMandatory(field)) => assert_eq!(field, "status"),
        other => panic!("expected MissingMandatory(status), got {other:?}"),
    }

    // Value-level constraints still run (status enum).
    let mut bad_status = serde_yaml::Mapping::new();
    bad_status.insert("title".into(), "A task".into());
    bad_status.insert("status".into(), "banana".into());
    bad_status.insert("type".into(), "task".into());
    match validate_doc(&schema, "issue", &bad_status) {
        Err(SchemaError::InvalidValue { field, .. }) => assert_eq!(field, "status"),
        other => panic!("expected InvalidValue(status), got {other:?}"),
    }

    // A schema that DOES declare issue keeps winning over the built-in.
    let declared = parse_schema(ISSUE_SCHEMA).unwrap();
    let mut fm = serde_yaml::Mapping::new();
    fm.insert("title".into(), "A task".into());
    fm.insert("status".into(), "open".into());
    fm.insert("type".into(), "task".into());
    validate_doc(&declared, "issue", &fm).expect("declared issue type should win");
}

#[test]
fn schema_yaml_round_trip() {
    let schema = parse_schema(MINIMAL_SCHEMA).unwrap();
    let yaml = serde_yaml::to_string(&schema).unwrap();
    let reparsed = parse_schema(&yaml).unwrap();
    assert_eq!(schema.doc_types.len(), reparsed.doc_types.len());
    let _ = temp_dir("roundtrip");
}

// ---------------------------------------------------------------------------
// Issue value validation
// ---------------------------------------------------------------------------

/// The built-in `issue` doc type as written by `nask init`.
const ISSUE_SCHEMA: &str = r"
doc_types:
  issue:
    fields:
      title:
        kind: mandatory
      status:
        kind: mandatory
      priority:
        kind: optional
      labels:
        kind: custom
";

fn issue_frontmatter(status: &str) -> serde_yaml::Mapping {
    let mut frontmatter = serde_yaml::Mapping::new();
    frontmatter.insert("title".into(), "T".into());
    frontmatter.insert("status".into(), status.into());
    frontmatter.insert("priority".into(), "PriorityUnassigned".into());
    frontmatter
}

#[test]
fn issue_type_rejects_unknown_status_value() {
    let schema = parse_schema(ISSUE_SCHEMA).unwrap();
    let frontmatter = issue_frontmatter("bogus");
    match validate_doc(&schema, "issue", &frontmatter) {
        Err(SchemaError::InvalidValue { field, .. }) => assert_eq!(field, "status"),
        other => panic!("expected InvalidValue(status), got {other:?}"),
    }
}

#[test]
fn issue_type_rejects_numeric_and_out_of_set_priority() {
    let schema = parse_schema(ISSUE_SCHEMA).unwrap();
    // A numeric priority is not a named value: integers and out-of-set
    // strings are both loud value findings.
    for value in [
        serde_yaml::Value::from(4),
        serde_yaml::Value::from(9),
        serde_yaml::Value::from("Bogus"),
        serde_yaml::Value::from("P1"),
    ] {
        let mut frontmatter = issue_frontmatter("open");
        frontmatter.insert("priority".into(), value.clone());
        match validate_doc(&schema, "issue", &frontmatter) {
            Err(SchemaError::InvalidValue { field, .. }) => {
                assert_eq!(field, "priority", "{value:?}");
            }
            other => panic!("expected InvalidValue(priority) for {value:?}, got {other:?}"),
        }
    }
}

#[test]
fn issue_type_accepts_named_priority_values() {
    let schema = parse_schema(ISSUE_SCHEMA).unwrap();
    for value in ["High", "Medium", "Low", "PriorityUnassigned"] {
        let mut frontmatter = issue_frontmatter("open");
        frontmatter.insert("priority".into(), value.into());
        validate_doc(&schema, "issue", &frontmatter).expect(value);
    }
    // An absent priority is the unassigned state.
    let mut no_priority = issue_frontmatter("open");
    no_priority.remove(serde_yaml::Value::String("priority".to_string()));
    validate_doc(&schema, "issue", &no_priority).expect("absent priority");
}

#[test]
fn issue_type_accepts_valid_status_values() {
    let schema = parse_schema(ISSUE_SCHEMA).unwrap();
    for status in ["open", "in_progress", "blocked", "deferred", "closed"] {
        let frontmatter = issue_frontmatter(status);
        validate_doc(&schema, "issue", &frontmatter).expect(status);
    }
}

// ── Built-in schema ───────────────────────────────────────────────────

#[test]
fn builtin_schema_parses_all_default_doc_types() {
    let schema = builtin_schema();
    // All 10+ doc types from the default schema must be present.
    for doc_type in [
        "doc",
        "decision",
        "meeting",
        "journal",
        "adr",
        "api-reference",
        "decision-brief",
    ] {
        assert!(
            schema.doc_types.contains_key(doc_type),
            "built-in schema missing doc type: {doc_type}"
        );
    }
    assert!(
        !schema.doc_types.contains_key("bug-report"),
        "bug-report is retired as a doc type; bug reports are tracker issues"
    );
    // Auto fields are present on every type.
    let adr = &schema.doc_types["adr"];
    for name in ["id", "created", "updated"] {
        assert_eq!(
            adr.fields[name].kind,
            FieldKind::Auto,
            "auto field {name} should be Auto in adr type"
        );
    }
}

#[test]
fn builtin_schema_validates_docs() {
    let schema = builtin_schema();
    let mut fm = serde_yaml::Mapping::new();
    fm.insert("title".into(), "Test Doc".into());
    validate_doc(&schema, "doc", &fm).expect("doc type should validate");
}

#[test]
fn builtin_readme_manifest_declares_seven_required_sections_and_optional_support() {
    let schema = builtin_schema();
    let readme = &schema.doc_types["readme"];
    let names: Vec<&str> = readme.sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "What {{ title }} is",
            "Highlights",
            "Quick start",
            "Documentation",
            "Feedback and participation",
            "Status",
            "Support",
            "Licence",
        ]
    );
    for section in &readme.sections {
        assert_eq!(section.level, 2, "{}", section.name);
        let expected = if section.name == "Support" {
            SectionKind::Optional
        } else {
            SectionKind::Required
        };
        assert_eq!(section.kind, expected, "{}", section.name);
    }
    assert_eq!(readme.sections[7].pattern.as_deref(), Some("^Licen[cs]e$"));
    assert!(
        readme.sections[..7]
            .iter()
            .all(|section| section.pattern.is_none()),
        "only Licence carries a pattern"
    );
    let fields: Vec<&str> = readme.fields.keys().map(String::as_str).collect();
    assert_eq!(fields, vec!["created", "id", "title", "updated"]);
    assert_eq!(readme.fields["title"].kind, FieldKind::Mandatory);
}

#[test]
fn builtin_readme_variants_keep_their_declared_sections() {
    let schema = builtin_schema();
    let expected: &[(&str, &[&str])] = &[
        (
            "readme-internal",
            &[
                "Quick Start",
                "Prerequisites",
                "Installation",
                "Usage / Core features",
                "Architecture",
                "Docs",
                "Common operations",
                "On-call",
                "Known gotchas",
                "Related",
            ],
        ),
        (
            "readme-library",
            &[
                "Install",
                "Quick start",
                "Features",
                "API",
                "Configuration",
                "Contributing",
                "License",
                "Related",
            ],
        ),
        (
            "readme-cli",
            &[
                "Installation",
                "Quick start",
                "Commands",
                "Flags & options",
                "Configuration",
                "Examples",
                "Shell completion",
                "Exit codes",
                "Supported platforms",
                "Contributing",
                "License",
                "Related",
            ],
        ),
        (
            "readme-service",
            &[
                "Quick Start",
                "Endpoints",
                "Authentication",
                "Rate limits",
                "Errors",
                "Deployment",
                "Operations",
                "On-call",
                "Related",
            ],
        ),
        (
            "readme-monorepo",
            &[
                "Layout",
                "Workspace",
                "Common commands",
                "Adding a package",
                "Dependency rules",
                "Package index",
                "Contributing",
                "License",
                "Related",
            ],
        ),
    ];
    for (name, sections) in expected {
        let variant = &schema.doc_types[*name];
        let names: Vec<&str> = variant.sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names, *sections,
            "variant {name} manifest must stay untouched"
        );
        assert!(
            variant
                .sections
                .iter()
                .all(|section| section.pattern.is_none()),
            "variant {name} keeps its literal section names"
        );
    }
}

#[test]
fn builtin_schema_rejects_unknown_type() {
    let schema = builtin_schema();
    let fm = serde_yaml::Mapping::new();
    match validate_doc(&schema, "nonexistent-type", &fm) {
        Err(SchemaError::UnknownDocType { requested, valid }) => {
            assert_eq!(requested, "nonexistent-type");
            assert!(
                valid.iter().any(|t| t == "doc"),
                "built-in types must be listed: {valid:?}"
            );
            assert!(
                valid.iter().any(|t| t == "adr"),
                "built-in types must be listed: {valid:?}"
            );
        }
        other => panic!("expected UnknownDocType, got {other:?}"),
    }
}

// ── nask.yaml doc_types: overrides ────────────────────────────────────

use nask_core::schema::SchemaConfig;
use nask_core::schema::apply_doc_type_overrides;

/// A nask.yaml fragment with a `doc` override that shrinks the built-in
/// manifest to a single required section.
const OVERRIDE_YAML: &str = r#"
version: "1"
prefix: NASK
doc_types:
  doc:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "Summary"
        kind: required
"#;

#[test]
fn doc_types_override_replaces_builtin_manifest() {
    let config = SchemaConfig::load_from_config(OVERRIDE_YAML).unwrap();
    let mut schema = builtin_schema();
    apply_doc_type_overrides(&mut schema, &config).unwrap();

    // The override REPLACES the built-in `doc` manifest: exactly the
    // declared section survives, nothing from the built-in is merged in.
    let doc = &schema.doc_types["doc"];
    let names: Vec<&str> = doc.sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["Summary"], "override must replace sections");
    let field_names: Vec<&str> = doc.fields.keys().map(String::as_str).collect();
    assert_eq!(
        field_names,
        vec!["created", "id", "title", "updated"],
        "override fields + injected auto fields (BTreeMap order)"
    );
    // The built-in `status` field is gone too — the whole manifest is
    // replaced, not merged.
    assert!(!field_names.contains(&"status"), "{field_names:?}");

    // Other types keep their built-in manifests untouched.
    let decision = &schema.doc_types["decision"];
    let decision_names: Vec<&str> = decision.sections.iter().map(|s| s.name.as_str()).collect();
    assert!(
        decision_names.contains(&"Decision"),
        "built-in decision manifest must survive: {decision_names:?}"
    );
    assert_eq!(decision.sections.len(), 6, "{decision_names:?}");
}

#[test]
fn doc_types_override_with_extra_fields_replaces_not_merges() {
    // An override declaring MORE fields than the built-in still replaces
    // it wholesale — extra fields never deep-merge onto the built-in.
    let yaml = r#"
doc_types:
  adr:
    fields:
      title:
        kind: mandatory
      status:
        kind: mandatory
      severity:
        kind: custom
    sections:
      - name: "Context"
        level: 3
        kind: required
"#;
    let config = SchemaConfig::load_from_config(yaml).unwrap();
    let mut schema = builtin_schema();
    apply_doc_type_overrides(&mut schema, &config).unwrap();

    let adr = &schema.doc_types["adr"];
    let field_names: Vec<&str> = adr.fields.keys().map(String::as_str).collect();
    assert!(
        !field_names.contains(&"summary"),
        "built-in adr field summary must not survive: {field_names:?}"
    );
    assert!(
        !field_names.contains(&"tags"),
        "built-in adr field tags must not survive: {field_names:?}"
    );
    assert!(field_names.contains(&"severity"), "{field_names:?}");
    assert_eq!(
        field_names.len(),
        6,
        "title+status+severity+3 auto fields: {field_names:?}"
    );
    // The built-in adr sections (Decision Drivers, Considered Options,
    // Option, Decision Outcome, Metadata notes, Related) must not survive.
    let sections: Vec<&str> = adr.sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(sections, vec!["Context"]);
}

#[test]
fn doc_types_override_gets_auto_fields_injected() {
    // Override manifests carry the implicit auto fields like any schema
    // manifest — id/created/updated are reserved on every doc type.
    let config = SchemaConfig::load_from_config(OVERRIDE_YAML).unwrap();
    let doc = &config.doc_types["doc"];
    for name in ["id", "created", "updated"] {
        assert_eq!(
            doc.fields[name].kind,
            FieldKind::Auto,
            "auto field {name} must be injected into the override"
        );
    }
}

#[test]
fn doc_types_new_type_name_registers() {
    // `doc_types:` accepts names the base schema does not
    // declare — an unknown name REGISTERS A NEW DOC TYPE instead of
    // erroring. The typo-guard loss is mitigated by the mandatory-template
    // create rule and the doctor pairing checks.
    let config = SchemaConfig::load_from_config(
        "doc_types:\n  incident:\n    fields:\n      title:\n        kind: mandatory\n      severity:\n        kind: mandatory\n    sections:\n      - name: \"Impact\"\n        kind: required\n",
    )
    .unwrap();
    let mut schema = builtin_schema();
    apply_doc_type_overrides(&mut schema, &config).expect("new type must register");
    let incident = schema
        .doc_types
        .get("incident")
        .expect("incident must be in the effective schema");
    assert!(incident.fields.contains_key("severity"));
    assert_eq!(incident.sections.len(), 1);
    // The built-in types stay untouched.
    assert!(schema.doc_types.contains_key("decision"));
}

#[test]
fn doc_types_multi_name_apply_is_all_or_nothing() {
    // A config with one valid and one rejected name must not partially
    // apply the valid sibling: the apply is all-or-nothing. The only
    // apply-time rejection left is the tracker-owned `issue` type — an
    // interleaved check+insert loop would apply `doc` before `issue`
    // errors, latent while load_schema discards the schema on failure,
    // but a pub-API contract violation that must not regress.
    let config = SchemaConfig::load_from_config(
        "doc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n    sections:\n      - name: \"Override-Marker\"\n        kind: required\n  issue:\n    fields:\n      title:\n        kind: mandatory\n",
    )
    .unwrap();
    let mut schema = builtin_schema();
    let builtin_doc = schema.doc_types["doc"].clone();
    let err = apply_doc_type_overrides(&mut schema, &config).expect_err("issue type");
    let msg = err.to_string();
    assert!(msg.contains("issue"), "{msg}");
    assert!(msg.contains("not overridable"), "{msg}");
    // The valid sibling `doc` must NOT have been applied either — its
    // manifest is byte-identical to the built-in after the failed apply.
    assert!(
        !schema.doc_types["doc"]
            .sections
            .iter()
            .any(|section| section.name == "Override-Marker")
    );
    assert_eq!(
        schema.doc_types["doc"], builtin_doc,
        "valid sibling manifest must be untouched on error"
    );
}

#[test]
fn doc_types_issue_reports_not_overridable() {
    // `issue` is a real file type but the tracker owns its shape —
    // doc_types only overrides doc types. The error must say so instead
    // of the misleading "unknown doc type: issue (valid types: ...)".
    let config = SchemaConfig::load_from_config(
        "doc_types:\n  issue:\n    fields:\n      title:\n        kind: mandatory\n",
    )
    .unwrap();
    let mut schema = builtin_schema();
    let err = apply_doc_type_overrides(&mut schema, &config).expect_err("issue override");
    let msg = err.to_string();
    assert!(msg.contains("issue"), "{msg}");
    assert!(msg.contains("not overridable"), "{msg}");
    // The tracker-owned type must not be advertised as merely unknown.
    assert!(!msg.contains("valid types"), "{msg}");
    // And nothing may be applied (all-or-nothing holds here too).
    assert!(!schema.doc_types.contains_key("issue"), "no partial apply");
}

#[test]
fn doc_types_bug_report_is_refused_as_a_retired_name() {
    // The retired doc type cannot be re-registered through a nask.yaml
    // override: the refusal names the retirement and the single-edit
    // remedy, and the apply stays all-or-nothing.
    let config = SchemaConfig::load_from_config(
        "doc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n    \
         sections:\n      - name: \"Override-Marker\"\n        kind: required\n  \
         bug-report:\n    fields:\n      title:\n        kind: mandatory\n",
    )
    .unwrap();
    let mut schema = builtin_schema();
    let builtin_doc = schema.doc_types["doc"].clone();
    let err = apply_doc_type_overrides(&mut schema, &config).expect_err("retired name");
    assert_eq!(
        err.to_string(),
        "doc_types.bug-report: \"bug-report\" is a retired doc type name — bug reports are \
         tracker issues; remove it from .nask/nask.yaml"
    );
    assert!(
        !schema.doc_types.contains_key("bug-report"),
        "the retired type is never inserted"
    );
    assert!(
        !schema.doc_types["doc"]
            .sections
            .iter()
            .any(|section| section.name == "Override-Marker"),
        "a valid sibling override is not applied"
    );
    assert_eq!(
        schema.doc_types["doc"], builtin_doc,
        "the override stays all-or-nothing"
    );
}

#[test]
fn doc_types_malformed_manifest_errors_naming_the_problem() {
    // Unknown `kind` value → error names the type and the field.
    let err = SchemaConfig::load_from_config(
        "doc_types:\n  doc:\n    fields:\n      title:\n        kind: solid\n",
    )
    .expect_err("bad kind");
    let msg = err.to_string();
    assert!(msg.contains("doc_types.doc"), "{msg}");
    assert!(msg.contains("kind"), "{msg}");

    // Unknown field key inside a field spec → error names the key.
    let err = SchemaConfig::load_from_config(
        "doc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n        bogus: 1\n",
    )
    .expect_err("unknown field key");
    let msg = err.to_string();
    assert!(msg.contains("doc_types.doc"), "{msg}");
    assert!(msg.contains("bogus"), "{msg}");

    // Unknown section key → error names the key.
    let err = SchemaConfig::load_from_config(
        "doc_types:\n  doc:\n    fields: {}\n    sections:\n      - name: X\n        kind: required\n        bogus_key: true\n",
    )
    .expect_err("unknown section key");
    let msg = err.to_string();
    assert!(msg.contains("bogus_key"), "{msg}");

    // Out-of-range heading level → error names level and value.
    let err = SchemaConfig::load_from_config(
        "doc_types:\n  doc:\n    fields: {}\n    sections:\n      - name: X\n        level: 99\n        kind: required\n",
    )
    .expect_err("bad level");
    let msg = err.to_string();
    assert!(msg.contains("level"), "{msg}");
    assert!(msg.contains("99"), "{msg}");

    // min > max on a repeatable section → error names both bounds.
    let err = SchemaConfig::load_from_config(
        "doc_types:\n  doc:\n    fields: {}\n    sections:\n      - name: X\n        kind: repeatable\n        min: 3\n        max: 1\n",
    )
    .expect_err("min > max");
    let msg = err.to_string();
    assert!(msg.contains("min"), "{msg}");
    assert!(msg.contains("max"), "{msg}");

    // Uncompilable pattern → error names the pattern.
    let err = SchemaConfig::load_from_config(
        "doc_types:\n  doc:\n    fields: {}\n    sections:\n      - name: X\n        kind: repeatable\n        pattern: \"[\"\n",
    )
    .expect_err("bad pattern");
    let msg = err.to_string();
    assert!(msg.contains("pattern"), "{msg}");
}

#[test]
fn doc_types_block_shape_errors() {
    // Non-mapping block.
    let err = SchemaConfig::load_from_config("doc_types: [a]").expect_err("non-mapping");
    assert!(err.to_string().contains("mapping"), "{err}");

    // Non-string type name.
    let err = SchemaConfig::load_from_config("doc_types:\n  12:\n    fields: {}\n")
        .expect_err("non-string key");
    assert!(err.to_string().contains("string"), "{err}");

    // Malformed YAML overall.
    let err = SchemaConfig::load_from_config("doc_types: [not closed").expect_err("bad yaml");
    assert!(err.to_string().contains("invalid nask.yaml"), "{err}");

    // A missing block yields no overrides.
    let config = SchemaConfig::load_from_config("version: \"1\"\nprefix: NASK\n").unwrap();
    assert!(config.doc_types.is_empty());
}

// ── Declared closed value sets (`enum_values`) ────────────────────────

/// A nask.yaml declaring one issue field with a closed value set.
const SEVERITY_ENUM: &str = "issue_fields:\n  severity:\n    kind: optional\n    enum_values: [Blocker, Critical, Major, Minor, SeverityUnassigned]\n";

#[test]
fn declared_field_value_set_parses_and_round_trips() {
    let config = SchemaConfig::load_from_config(SEVERITY_ENUM).unwrap();
    assert_eq!(
        config.issue_fields["severity"].enum_values,
        Some(vec![
            "Blocker".to_string(),
            "Critical".to_string(),
            "Major".to_string(),
            "Minor".to_string(),
            "SeverityUnassigned".to_string(),
        ])
    );

    // The constraint is optional: a field without it carries no
    // enum_values key, so its serialized form is unchanged.
    let plain =
        SchemaConfig::load_from_config("issue_fields:\n  sprint:\n    kind: optional\n").unwrap();
    let text = serde_yaml::to_string(&plain.issue_fields["sprint"]).unwrap();
    assert!(!text.contains("enum_values"), "unconstrained spec: {text}");
    let text = serde_yaml::to_string(&config.issue_fields["severity"]).unwrap();
    assert!(text.contains("enum_values"), "constrained spec: {text}");

    // A doc-type field declares the same constraint.
    let config = SchemaConfig::load_from_config(
        "doc_types:\n  adr:\n    fields:\n      status:\n        kind: optional\n        enum_values: [proposed, accepted]\n",
    )
    .unwrap();
    assert_eq!(
        config.doc_types["adr"].fields["status"].enum_values,
        Some(vec!["proposed".to_string(), "accepted".to_string()])
    );
}

#[test]
fn declared_field_value_set_rejects_a_non_string_field_type() {
    // A closed value set constrains the field to one of its (string)
    // members, so a non-string `field_type` alongside it can never be
    // satisfied — the declaration is rejected loudly instead of the set
    // being silently ignored.
    let err = SchemaConfig::load_from_config(
        "issue_fields:\n  severity:\n    kind: optional\n    field_type: int\n    enum_values: [1, 2]\n",
    )
    .expect_err("int field_type with enum_values");
    let msg = err.to_string();
    assert!(msg.contains("issue_fields.severity"), "{msg}");
    assert!(msg.contains("enum_values"), "{msg}");
    assert!(msg.contains("int"), "{msg}");

    let err = SchemaConfig::load_from_config(
        "doc_types:\n  adr:\n    fields:\n      status:\n        kind: optional\n        field_type: list\n        enum_values: [a]\n",
    )
    .expect_err("list field_type with enum_values");
    let msg = err.to_string();
    assert!(msg.contains("doc_types.adr.fields.status"), "{msg}");
    assert!(msg.contains("enum_values"), "{msg}");

    // `field_type: string` (and no field_type at all) are both fine.
    SchemaConfig::load_from_config(
        "issue_fields:\n  severity:\n    kind: optional\n    field_type: string\n    enum_values: [Major, Minor]\n",
    )
    .expect("string field_type with enum_values");
    SchemaConfig::load_from_config(SEVERITY_ENUM).expect("no field_type with enum_values");
}

#[test]
fn declared_field_value_set_rejects_an_empty_set() {
    // An empty closed set is unsatisfiable — no value can ever be one of
    // no members — so the declaration is rejected loudly at parse time,
    // like the non-string `field_type` case above, instead of producing
    // a FRONTMATTER finding that names no allowed member.
    let err = SchemaConfig::load_from_config(
        "issue_fields:\n  severity:\n    kind: optional\n    enum_values: []\n",
    )
    .expect_err("empty enum_values");
    let msg = err.to_string();
    assert!(msg.contains("issue_fields.severity"), "{msg}");
    assert!(msg.contains("enum_values"), "{msg}");
    assert!(msg.contains("empty"), "{msg}");

    // The doc-type field shape is rejected the same way.
    let err = SchemaConfig::load_from_config(
        "doc_types:\n  adr:\n    fields:\n      status:\n        kind: optional\n        enum_values: []\n",
    )
    .expect_err("empty enum_values on a doc field");
    let msg = err.to_string();
    assert!(msg.contains("doc_types.adr.fields.status"), "{msg}");
    assert!(msg.contains("enum_values"), "{msg}");
}

/// A temp vault whose `nask.yaml` declares the severity value set.
fn temp_enum_vault(name: &str) -> nask_core::vault::Vault {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-schema-enum-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let vault = nask_core::vault::Vault::init(&dir, "NASK").unwrap();
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        format!("version: \"1\"\nprefix: NASK\n{SEVERITY_ENUM}"),
    )
    .unwrap();
    vault
}

/// Lint one file in `vault` and return its FRONTMATTER finding messages.
fn frontmatter_messages(vault: &nask_core::vault::Vault, path: &std::path::Path) -> Vec<String> {
    let schema = nask_core::doc::load_schema(vault).unwrap();
    let rules = nask_core::lint::vault_markdown_rules(vault);
    let (graph, machine, layout, issues, trashed, links) =
        nask_core::lint::lint_context(vault).unwrap();
    let input = nask_core::lint::LintInput {
        vault,
        placement: nask_core::config::PlacementTable::load(vault),
        register: nask_core::target::RegisterSnapshot::load(vault),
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
        blocks_mode: nask_core::lint::BlockParserMode::Heuristic,
    };
    nask_core::lint::lint_file(&input, path)
        .unwrap()
        .findings
        .iter()
        .filter(|finding| finding.rule == "FRONTMATTER")
        .map(|finding| finding.message.clone())
        .collect()
}

#[test]
fn declared_value_set_is_enforced_by_the_frontmatter_rule() {
    let vault = temp_enum_vault("enforce");
    let issue = nask_core::issue::create_issue_full_with_fields(
        &vault,
        "Enum me",
        Some("body"),
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[(
            "severity".to_string(),
            serde_yaml::Value::String("Major".into()),
        )],
    )
    .unwrap();
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();

    // (a) An in-set value passes the FRONTMATTER rule.
    let messages = frontmatter_messages(&vault, &path);
    assert!(
        !messages.iter().any(|message| message.contains("severity")),
        "in-set value must not be flagged: {messages:?}"
    );

    // (b) An out-of-set value is a loud FRONTMATTER finding naming the
    // allowed set.
    let text = fs::read_to_string(&path).unwrap();
    let tampered = text.replace("severity: \"Major\"", "severity: \"Bogus\"");
    assert_ne!(tampered, text, "tamper must change the frontmatter");
    fs::write(&path, tampered).unwrap();
    let messages = frontmatter_messages(&vault, &path);
    let finding = messages
        .iter()
        .find(|message| message.contains("severity"))
        .unwrap_or_else(|| {
            panic!("out-of-set value must raise a FRONTMATTER finding: {messages:?}")
        });
    assert!(
        finding.contains("Bogus"),
        "finding must name the value: {finding}"
    );
    assert!(
        finding.contains("SeverityUnassigned"),
        "finding must name the allowed set: {finding}"
    );

    // (c) A non-string value is a type mismatch: the set constrains the
    // field to a string.
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("severity: \"Bogus\"", "severity: 99")).unwrap();
    let messages = frontmatter_messages(&vault, &path);
    let finding = messages
        .iter()
        .find(|message| message.contains("severity"))
        .unwrap_or_else(|| {
            panic!("non-string value must raise a FRONTMATTER type finding: {messages:?}")
        });
    assert!(
        finding.contains("must be a string"),
        "non-string value must be a type mismatch: {finding}"
    );

    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doctor_diagnoses_a_field_constrained_only_by_a_value_set() {
    // The doctor conformance pass skips a type with no manifest content;
    // a field value set IS content, so a type constrained only by a set
    // must still be diagnosed (the check and `vault lint` agree).
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-schema-enum-doctor-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let vault = nask_core::vault::Vault::init(&dir, "NASK").unwrap();
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\ndoc_types:\n  adr:\n    fields:\n      title:\n        kind: mandatory\n      status:\n        kind: optional\n        enum_values: [proposed, accepted]\n",
    )
    .unwrap();
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(
        vault.docs_dir().join("record.md"),
        "---\nid: NASK-rec001\ntype: adr\ntitle: A record\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-01T00:00:00Z\nstatus: bogus\n---\n\nBody.\n",
    )
    .unwrap();

    let options = nask_core::doctor::DoctorOptions {
        paths: &[],
        only: &[],
        fix: false,
        dry_run: false,
        skeleton_only: false,
        annotations: &[],
    };
    let run = nask_core::doctor::doctor_run(&vault, &options).unwrap();
    let rows: Vec<&String> = run.events.iter().flat_map(|event| &event.lines).collect();
    assert!(
        rows.iter()
            .any(|row| row.contains("status") && row.contains("proposed")),
        "doctor must report the out-of-set value: {rows:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_types_override_drives_conformance_sections() {
    // The SECTIONS conformance rule must follow the override manifest,
    // not the replaced built-in (a shallow replace by identity).
    let config = SchemaConfig::load_from_config(OVERRIDE_YAML).unwrap();
    let mut schema = builtin_schema();
    apply_doc_type_overrides(&mut schema, &config).unwrap();

    let conformance = nask_core::conformance::ConformanceConfig::default();
    let doc_sections = nask_core::doc_sections::DocSectionsConfig::default();
    let frontmatter = serde_yaml::Mapping::new();

    // A body with Context (required by the built-in) but no Summary is
    // flagged ONLY for the override's Summary.
    let text = "---\ntype: doc\n---\n\n## Context\n\nok\n";
    let findings = nask_core::conformance::check(
        &schema,
        &conformance,
        &doc_sections,
        "doc",
        &frontmatter,
        text,
    );
    let messages: Vec<String> = findings
        .iter()
        .map(|finding| finding.message.clone())
        .collect();
    assert!(
        messages
            .iter()
            .any(|m| m.contains("missing required section: `Summary`")),
        "{messages:?}"
    );
    for builtin_requirement in ["Context", "Details", "Related"] {
        assert!(
            !messages.iter().any(|m| m.contains(builtin_requirement)),
            "built-in requirement {builtin_requirement} must not be enforced: {messages:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Templated section names (T1)
// ---------------------------------------------------------------------------

const TEMPLATED_MANIFEST: &str = r#"
doc_types:
  probe:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "What {{ title }} is"
        kind: required
"#;

#[test]
fn templated_section_name_rejects_unknown_variable_naming_legal_set() {
    let err = SchemaConfig::load_from_config(
        "doc_types:\n  probe:\n    fields:\n      title:\n        kind: mandatory\n    sections:\n      - name: \"What {{ id }} is\"\n        kind: required\n",
    )
    .expect_err("unknown template variable must be refused");
    let msg = err.to_string();
    assert!(msg.contains("doc_types.probe"), "{msg}");
    assert!(msg.contains("id"), "{msg}");
    assert!(
        msg.contains("{title}") || msg.contains("title"),
        "must name the legal set: {msg}"
    );
}

#[test]
fn templated_section_name_rejects_malformed_template() {
    let err = SchemaConfig::load_from_config(
        "doc_types:\n  probe:\n    fields: {}\n    sections:\n      - name: \"What {{ title is\"\n        kind: required\n",
    )
    .expect_err("malformed template must be refused");
    let msg = err.to_string();
    assert!(msg.contains("doc_types.probe"), "{msg}");
    assert!(
        msg.contains("template") || msg.contains("parse"),
        "must name the template problem: {msg}"
    );
}

#[test]
fn templated_section_name_rejects_pattern_conflict() {
    let err = SchemaConfig::load_from_config(
        "doc_types:\n  probe:\n    fields: {}\n    sections:\n      - name: \"What {{ title }} is\"\n        pattern: \"^What .*\"\n        kind: required\n",
    )
    .expect_err("templated name + pattern must be refused");
    let msg = err.to_string();
    assert!(msg.contains("doc_types.probe"), "{msg}");
    assert!(msg.contains("pattern"), "{msg}");
}

#[test]
fn static_section_name_rejects_empty_or_whitespace() {
    for name in ["", "   ", "\t\n"] {
        let yaml = format!(
            "doc_types:\n  probe:\n    fields: {{}}\n    sections:\n      - name: \"{name}\"\n        kind: required\n"
        );
        let err = SchemaConfig::load_from_config(&yaml).expect_err("empty static name refused");
        let msg = err.to_string();
        assert!(msg.contains("doc_types.probe"), "{msg}");
        assert!(
            msg.contains("empty") || msg.contains("whitespace"),
            "must explain the empty name: {msg}"
        );
    }
}

#[test]
fn parse_schema_validates_manifest_names_too() {
    // Built-in parity: parse_schema must run the same manifest validation
    // as the override loader (a bad name cannot hide in an embedded schema).
    let err = parse_schema(
        "doc_types:\n  probe:\n    fields: {}\n    sections:\n      - name: \"What {{ id }} is\"\n        kind: required\n",
    )
    .expect_err("parse_schema must validate section names");
    assert!(err.to_string().contains("id"), "{err}");
    let schema = parse_schema(TEMPLATED_MANIFEST).expect("valid templated manifest parses");
    assert_eq!(
        schema.doc_types["probe"].sections[0].name,
        "What {{ title }} is"
    );
}

#[test]
fn templated_section_name_round_trips_through_schema_yaml() {
    let schema = parse_schema(TEMPLATED_MANIFEST).unwrap();
    let yaml = serde_yaml::to_string(&schema).unwrap();
    let reparsed = parse_schema(&yaml).unwrap();
    assert_eq!(schema, reparsed);
    assert_eq!(
        reparsed.doc_types["probe"].sections[0].name,
        "What {{ title }} is"
    );
}
