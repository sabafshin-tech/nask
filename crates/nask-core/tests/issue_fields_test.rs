// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The `issue_fields:` block of nask.yaml — parse and validation
//! (frozen-core rejection, `kind: auto` rejection, unknown
//! `kind/field_type`), the synthesized issue spec (validate + lint
//! wiring), create/update enforcement, the archive round-trip of custom
//! fields, and the editor schema.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::doc;
use nask_core::editor::nask_yaml_json_schema;
use nask_core::issue::{
    IssueError, IssueStatus, apply_issue_fields, create_issue_full_with_fields, now_rfc3339,
    read_issue, write_issue,
};
use nask_core::schema::{self, FieldKind, FieldType, SchemaConfig};
use nask_core::vault::Vault;
use serde_yaml::{Mapping, Value};

fn temp_vault(name: &str) -> Vault {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-issue-fields-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "NASK").unwrap()
}

/// Overwrite the vault's nask.yaml, appending the given block after the
/// minimal version/prefix header.
fn write_nask_yaml(vault: &Vault, extra: &str) {
    fs::write(
        vault.root.join(".nask/nask.yaml"),
        format!("version: \"1\"\nprefix: NASK\n{extra}"),
    )
    .unwrap();
}

/// A canonical issue frontmatter mapping without any custom fields.
fn plain_issue_fm() -> Mapping {
    serde_yaml::from_str(
        "id: NASK-ab12\ntitle: Plain\ntype: task\nstatus: open\npriority: PriorityUnassigned\nlabels: []\ncreated_at: 2026-08-01T10:00:00Z\nupdated_at: 2026-08-01T10:00:00Z\n",
    )
    .unwrap()
}

// ---------------------------------------------------------------------------
// issue_fields: block parsing + validation
// ---------------------------------------------------------------------------

#[test]
fn issue_fields_parse_adds_declared_fields() {
    let config = SchemaConfig::load_from_config(
        "version: \"1\"\nissue_fields:\n  sprint:\n    kind: optional\n    field_type: int\n  assignee:\n    kind: mandatory\n",
    )
    .unwrap();
    assert_eq!(config.issue_fields.len(), 2);
    assert_eq!(config.issue_fields["sprint"].kind, FieldKind::Optional);
    assert_eq!(
        config.issue_fields["sprint"].field_type,
        Some(FieldType::Int)
    );
    assert_eq!(config.issue_fields["assignee"].kind, FieldKind::Mandatory);
    assert_eq!(config.issue_fields["assignee"].field_type, None);
}

#[test]
fn issue_fields_frozen_core_names_rejected_loudly() {
    // Every fixed-core / tool-reserved name is NOT overridable: the error
    // must name the field and say it is not overridable.
    for name in [
        "id",
        "title",
        "type",
        "status",
        "created_at",
        "updated_at",
        "parent",
        "labels",
        "project",
        "related_issues",
        "supersedes",
        "superseded_by",
        "linked_commits",
        "subtasks",
        "history",
        "comments",
        "slug",
        "body",
        "content_hash",
        "word_count",
    ] {
        let err = SchemaConfig::load_from_config(&format!(
            "issue_fields:\n  {name}:\n    kind: optional\n"
        ))
        .expect_err("frozen core must be rejected");
        let msg = err.to_string();
        assert!(msg.contains(name), "error must name the field: {msg}");
        assert!(
            msg.contains("not overridable"),
            "error must say not overridable: {msg}"
        );
    }
}

#[test]
fn issue_fields_priority_declares_the_standard_set_only() {
    // `priority` is the one core field the vault declares: the standard
    // set is the only accepted declaration (the value set is
    // type-enforced by the core), so a divergent set, a mandatory kind,
    // or a missing set is refused loudly.
    let config = SchemaConfig::load_from_config(
        "issue_fields:\n  priority:\n    kind: optional\n    enum_values: [High, Medium, Low, PriorityUnassigned]\n",
    )
    .unwrap();
    assert_eq!(
        config.issue_fields["priority"]
            .enum_values
            .as_ref()
            .unwrap(),
        &vec![
            "High".to_string(),
            "Medium".to_string(),
            "Low".to_string(),
            "PriorityUnassigned".to_string()
        ],
    );

    for block in [
        "issue_fields:\n  priority:\n    kind: optional\n    enum_values: [High, Low]\n",
        "issue_fields:\n  priority:\n    kind: mandatory\n    enum_values: [High, Medium, Low, PriorityUnassigned]\n",
        "issue_fields:\n  priority:\n    kind: optional\n",
    ] {
        let err = SchemaConfig::load_from_config(block).expect_err("must be refused loudly");
        let msg = err.to_string();
        assert!(msg.contains("priority"), "{msg}");
    }
}

#[test]
fn issue_fields_auto_kind_rejected_loudly() {
    let err = SchemaConfig::load_from_config("issue_fields:\n  sprint:\n    kind: auto\n")
        .expect_err("kind: auto must be rejected on user fields");
    let msg = err.to_string();
    assert!(msg.contains("issue_fields.sprint"), "{msg}");
    assert!(msg.contains("auto"), "{msg}");
}

#[test]
fn issue_fields_unknown_kind_or_field_type_loud_error() {
    let err = SchemaConfig::load_from_config("issue_fields:\n  sprint:\n    kind: solid\n")
        .expect_err("unknown kind");
    let msg = err.to_string();
    assert!(msg.contains("issue_fields.sprint"), "{msg}");
    assert!(msg.contains("kind"), "{msg}");

    let err = SchemaConfig::load_from_config(
        "issue_fields:\n  sprint:\n    kind: optional\n    field_type: blob\n",
    )
    .expect_err("unknown field_type");
    let msg = err.to_string();
    assert!(msg.contains("issue_fields.sprint"), "{msg}");
    assert!(msg.contains("field_type"), "{msg}");

    let err = SchemaConfig::load_from_config(
        "issue_fields:\n  sprint:\n    kind: optional\n    bogus_key: 1\n",
    )
    .expect_err("unknown spec key");
    assert!(err.to_string().contains("issue_fields.sprint"), "{err}");
}

// ---------------------------------------------------------------------------
// Synthesized issue spec: validate + lint wiring
// ---------------------------------------------------------------------------

#[test]
fn validate_enforces_declared_mandatory_issue_fields() {
    let vault = temp_vault("validate");
    write_nask_yaml(
        &vault,
        "issue_fields:\n  sprint:\n    kind: mandatory\n    field_type: int\n",
    );
    let schema = doc::load_schema(&vault).unwrap();
    assert_eq!(schema.issue_fields.len(), 1, "schema carries the block");

    // Without the declared mandatory field → missing mandatory error.
    let err = schema::validate_doc(&schema, "issue", &plain_issue_fm()).unwrap_err();
    assert!(
        err.to_string().contains("missing mandatory field: sprint"),
        "{err}"
    );

    // With the field → passes.
    let mut fm = plain_issue_fm();
    fm.insert(Value::String("sprint".to_string()), Value::from(12));
    schema::validate_doc(&schema, "issue", &fm).unwrap();

    // A present-but-wrong-type field is still mandatory-PRESENT at
    // validate time: schema checks presence, the FRONTMATTER lint rule
    // checks types (see lint_enforces_declared_issue_field_types).
    let mut fm2 = plain_issue_fm();
    fm2.insert(
        Value::String("sprint".to_string()),
        Value::String("x".into()),
    );
    schema::validate_doc(&schema, "issue", &fm2).unwrap();
}

#[test]
fn lint_enforces_declared_issue_field_types() {
    let vault = temp_vault("lint");
    write_nask_yaml(
        &vault,
        "issue_fields:\n  sprint:\n    kind: optional\n    field_type: int\n",
    );
    let issue = create_issue_full_with_fields(
        &vault,
        "Lint me",
        Some("body"),
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[("sprint".to_string(), Value::from(3))],
    )
    .unwrap();
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();

    // Tamper: turn the int into a string on disk.
    let text = fs::read_to_string(&path).unwrap();
    let tampered = text.replace("sprint: 3", "sprint: nope");
    assert_ne!(tampered, text, "tamper must change the frontmatter");
    fs::write(&path, tampered).unwrap();

    let schema = doc::load_schema(&vault).unwrap();
    let rules = nask_core::lint::vault_markdown_rules(&vault);
    let (graph, machine, layout, issues, trashed, links) =
        nask_core::lint::lint_context(&vault).unwrap();
    let input = nask_core::lint::LintInput {
        vault: &vault,
        placement: nask_core::config::PlacementTable::load(&vault),
        register: nask_core::target::RegisterSnapshot::load(&vault),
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
    let report = nask_core::lint::lint_file(&input, &path).unwrap();
    let hits: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| finding.rule == "FRONTMATTER")
        .collect();
    assert!(
        hits.iter()
            .any(|finding| finding.message.contains("sprint")),
        "FRONTMATTER rule must fire on the declared issue field: {:?}",
        report.findings
    );

    // An unknown undeclared issue field stays allowed (passthrough): no
    // FRONTMATTER finding for it.
    let text = fs::read_to_string(&path).unwrap();
    let clean = text.replace("sprint: nope", "sprint: 3\nrandom_key: keep");
    assert_ne!(clean, text, "tamper back must change the frontmatter");
    fs::write(&path, clean).unwrap();
    let report = nask_core::lint::lint_file(&input, &path).unwrap();
    assert!(
        !report
            .findings
            .iter()
            .any(|finding| finding.message.contains("random_key")),
        "undeclared issue fields must pass through: {:?}",
        report.findings
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Create-time enforcement
// ---------------------------------------------------------------------------

#[test]
fn create_requires_declared_mandatory_issue_fields() {
    let vault = temp_vault("create-mandatory");
    write_nask_yaml(
        &vault,
        "issue_fields:\n  sprint:\n    kind: mandatory\n    field_type: int\n",
    );
    let err = create_issue_full_with_fields(
        &vault,
        "Ship it",
        Some("body"),
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[],
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("missing mandatory field(s): sprint"), "{msg}");

    // With the field supplied → the issue creates and the frontmatter
    // carries it.
    let issue = create_issue_full_with_fields(
        &vault,
        "Ship it",
        Some("body"),
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[("sprint".to_string(), Value::from(12))],
    )
    .unwrap();
    assert_eq!(
        issue.extra.get(Value::String("sprint".to_string())),
        Some(&Value::from(12))
    );
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("sprint: 12"), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_field_reserved_key_rejected_loudly() {
    let vault = temp_vault("create-reserved");
    for (key, value) in [
        ("title", Value::String("hijacked".to_string())),
        ("status", Value::String("closed".to_string())),
        ("id", Value::String("NASK-zzzz".to_string())),
        (
            "created_at",
            Value::String("2026-01-01T00:00:00Z".to_string()),
        ),
    ] {
        let err = create_issue_full_with_fields(
            &vault,
            "Ship it",
            Some("body"),
            "task",
            None,
            None,
            None,
            None,
            &[],
            &[(key.to_string(), value)],
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(key), "{msg}");
        assert!(msg.contains("tracker-owned"), "{msg}");
        assert!(
            !msg.contains("--field"),
            "the CLI flag name must not leak into the shared core error: {msg}"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_field_tracker_owned_priority_and_labels_name_typed_params() {
    // The raw fields map still rejects the tracker-owned keys even
    // though typed birth-state params now exist — ownership is at the
    // mechanism level. The rejection names the typed priority/label
    // parameters and stays transport-neutral.
    let vault = temp_vault("create-reserved-typed");
    for (key, value) in [
        ("priority", Value::from(3)),
        (
            "labels",
            Value::Sequence(vec![Value::String("ci".to_string())]),
        ),
    ] {
        let err = create_issue_full_with_fields(
            &vault,
            "Ship it",
            Some("body"),
            "task",
            None,
            None,
            None,
            None,
            &[],
            &[(key.to_string(), value)],
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(key), "{msg}");
        assert!(msg.contains("tracker-owned"), "{msg}");
        assert!(
            msg.contains("typed priority/label parameters"),
            "the priority/labels rejection must name the typed params: {msg}"
        );
        assert!(!msg.contains("--field"), "{msg}");
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_field_undeclared_key_passes_through_and_survives_mutation() {
    let vault = temp_vault("create-undeclared");
    let issue = create_issue_full_with_fields(
        &vault,
        "Triage",
        Some("body"),
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[(
            "triage_marker".to_string(),
            Value::String("keep".to_string()),
        )],
    )
    .unwrap();
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("triage_marker: \"keep\""),
        "undeclared --field must land in the frontmatter"
    );

    // A mutation must NOT drop it (the undeclared-key passthrough rides
    // along).
    let mut issue = read_issue(&vault, &issue.id).unwrap();
    issue
        .set_status(IssueStatus::InProgress, &now_rfc3339())
        .unwrap();
    write_issue(&vault, &issue).unwrap();
    let moved = nask_core::issue::find_issue_path(&vault, &issue.id).unwrap();
    let text = fs::read_to_string(&moved).unwrap();
    assert!(text.contains("triage_marker: \"keep\""), "{text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_field_type_mismatch_loud() {
    let vault = temp_vault("create-type");
    write_nask_yaml(
        &vault,
        "issue_fields:\n  sprint:\n    kind: optional\n    field_type: int\n",
    );
    let err = create_issue_full_with_fields(
        &vault,
        "Ship it",
        Some("body"),
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[("sprint".to_string(), Value::String("abc".to_string()))],
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("sprint"), "{msg}");
    assert!(msg.contains("int"), "{msg}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_field_value_set_mismatch_loud() {
    let vault = temp_vault("create-enum");
    write_nask_yaml(
        &vault,
        "issue_fields:\n  severity:\n    kind: optional\n    enum_values: [Blocker, Major]\n  assignee:\n    kind: optional\n",
    );
    // An in-set value passes, and a declared field without a value set
    // stays unconstrained: the set is the only thing enforced.
    let issue = create_issue_full_with_fields(
        &vault,
        "Ship it",
        Some("body"),
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[
            ("severity".to_string(), Value::String("Major".to_string())),
            ("assignee".to_string(), Value::String("alice".to_string())),
        ],
    )
    .expect("an in-set value and a set-less declared field are accepted");
    assert!(
        nask_core::issue::find_issue_path(&vault, &issue.id)
            .expect("the accepted create lands a file")
            .exists()
    );

    // An out-of-set value is rejected at set time, naming the field, the
    // value, and the allowed set.
    let err = create_issue_full_with_fields(
        &vault,
        "Bogus severity",
        Some("body"),
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[("severity".to_string(), Value::String("Bogus".to_string()))],
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("severity"), "{msg}");
    assert!(
        msg.contains("Bogus"),
        "the rejection names the value: {msg}"
    );
    assert!(
        msg.contains("Blocker") && msg.contains("Major"),
        "the rejection names the allowed set: {msg}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Update-time enforcement
// ---------------------------------------------------------------------------

#[test]
fn update_field_sets_extra_and_enforces_declared_fields() {
    let vault = temp_vault("update");
    write_nask_yaml(
        &vault,
        "issue_fields:\n  sprint:\n    kind: mandatory\n    field_type: int\n",
    );
    let issue = create_issue_full_with_fields(
        &vault,
        "Ship it",
        Some("body"),
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[("sprint".to_string(), Value::from(12))],
    )
    .unwrap();

    let mut issue = read_issue(&vault, &issue.id).unwrap();
    // An undeclared key passes through on update.
    apply_issue_fields(
        &vault,
        &mut issue.extra,
        &[("assignee".to_string(), Value::String("alice".to_string()))],
    )
    .unwrap();
    // The declared mandatory field is present → the enforcement passes
    // even with no new fields.
    apply_issue_fields(&vault, &mut issue.extra, &[]).unwrap();

    // Reserved keys are rejected on update too (transport-neutral
    // message).
    let err = apply_issue_fields(
        &vault,
        &mut issue.extra,
        &[("status".to_string(), Value::String("open".to_string()))],
    )
    .unwrap_err();
    assert!(err.to_string().contains("tracker-owned"), "{err}");

    // Declared field_type mismatches are rejected at set time.
    let err = apply_issue_fields(
        &vault,
        &mut issue.extra,
        &[("sprint".to_string(), Value::String("x".to_string()))],
    )
    .unwrap_err();
    assert!(err.to_string().contains("sprint"), "{err}");

    // Removing the declared mandatory field makes the enforcement fail.
    issue.extra.remove(Value::String("sprint".to_string()));
    let err = apply_issue_fields(&vault, &mut issue.extra, &[]).unwrap_err();
    assert!(
        err.to_string()
            .contains("missing mandatory field(s): sprint"),
        "{err}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn update_field_value_set_mismatch_loud() {
    let vault = temp_vault("update-enum");
    write_nask_yaml(
        &vault,
        "issue_fields:\n  severity:\n    kind: optional\n    enum_values: [Blocker, Major]\n",
    );
    let mut extra = Mapping::new();
    // An in-set value applies.
    apply_issue_fields(
        &vault,
        &mut extra,
        &[("severity".to_string(), Value::String("Major".to_string()))],
    )
    .expect("an in-set value applies");
    // An out-of-set value is rejected at set time, naming the field, the
    // value, and the allowed set — and never reaches the extra mapping.
    let err = apply_issue_fields(
        &vault,
        &mut extra,
        &[("severity".to_string(), Value::String("Bogus".to_string()))],
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("severity"), "{msg}");
    assert!(
        msg.contains("Bogus"),
        "the rejection names the value: {msg}"
    );
    assert!(
        msg.contains("Blocker") && msg.contains("Major"),
        "the rejection names the allowed set: {msg}"
    );
    // A non-string value can never satisfy a string set.
    let err = apply_issue_fields(
        &vault,
        &mut extra,
        &[("severity".to_string(), Value::from(99))],
    )
    .unwrap_err();
    assert!(err.to_string().contains("severity"), "{err}");
    assert_eq!(
        extra.get(Value::String("severity".to_string())),
        Some(&Value::String("Major".to_string())),
        "a rejected value never overwrites the mapping"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn create_without_fields_errors_on_issue_error_type() {
    let vault = temp_vault("create-err-type");
    write_nask_yaml(&vault, "issue_fields:\n  sprint:\n    kind: mandatory\n");
    let err = create_issue_full_with_fields(
        &vault,
        "Ship it",
        None,
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[],
    )
    .unwrap_err();
    assert!(matches!(err, IssueError::Parse(_)), "{err:?}");
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Archive: custom issue fields ride the JSONL record
// ---------------------------------------------------------------------------

#[test]
fn archive_round_trip_carries_custom_issue_fields() {
    let vault = temp_vault("archive");
    write_nask_yaml(
        &vault,
        "issue_fields:\n  sprint:\n    kind: optional\n    field_type: int\n",
    );
    let mut issue = create_issue_full_with_fields(
        &vault,
        "Close me",
        Some("body"),
        "task",
        None,
        None,
        None,
        None,
        &[],
        &[
            ("sprint".to_string(), Value::from(12)),
            (
                "triage_marker".to_string(),
                Value::String("keep".to_string()),
            ),
        ],
    )
    .unwrap();
    issue.close("done", &now_rfc3339(), false).unwrap();
    write_issue(&vault, &issue).unwrap();

    // The record carries the custom fields (flatten serialization).
    let record = fs::read_to_string(vault.issues_dir().join(".archive/closed.jsonl")).unwrap();
    assert!(record.contains("sprint"), "{record}");
    assert!(record.contains("triage_marker"), "{record}");

    // Reopen restores them.
    let reopened = read_issue(&vault, &issue.id).unwrap();
    assert_eq!(
        reopened.extra.get(Value::String("sprint".to_string())),
        Some(&Value::from(12))
    );
    assert_eq!(
        reopened
            .extra
            .get(Value::String("triage_marker".to_string())),
        Some(&Value::String("keep".to_string()))
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// Editor schema
// ---------------------------------------------------------------------------

#[test]
fn editor_schema_describes_issue_fields_block() {
    let schema = nask_yaml_json_schema();
    let properties = schema["properties"].as_object().expect("properties");
    let issue_fields = properties
        .get("issue_fields")
        .expect("issue_fields property");
    assert_eq!(issue_fields["type"], "object");
    assert_eq!(
        issue_fields["additionalProperties"]["$ref"],
        "#/definitions/issue-field-spec"
    );

    let spec = &schema["definitions"]["issue-field-spec"];
    let kinds = spec["properties"]["kind"]["enum"].as_array().unwrap();
    for kind in ["mandatory", "optional", "custom"] {
        assert!(kinds.iter().any(|v| v == kind), "kind {kind} missing");
    }
    assert!(
        !kinds.iter().any(|v| v == "auto"),
        "issue-field-spec must not advertise kind: auto"
    );
    let types = spec["properties"]["field_type"]["enum"].as_array().unwrap();
    for field_type in ["string", "int", "bool", "list", "map"] {
        assert!(
            types.iter().any(|v| v == field_type),
            "field_type {field_type} missing"
        );
    }
    assert_eq!(
        spec["properties"]["enum_values"]["type"], "array",
        "the closed value set must be describable in the editor schema"
    );
    assert_eq!(spec["properties"]["enum_values"]["items"]["type"], "string");
}
