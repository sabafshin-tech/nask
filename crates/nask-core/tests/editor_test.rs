// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Editor-integration tests: the JSON Schema (Draft 7) for `nask.yaml`
//! (`nask_core::editor::nask_yaml_json_schema`) and the
//! `.vscode/settings.json` installer (`install_vscode_schema`).
//!
//! The editor schema is STATIC per the config surface: it describes the
//! shape of every block nask parses, never vault-specific state.
//! `doc_types:` overrides change the EFFECTIVE doc-type schema
//! (`doc::load_schema`, served at `nask://schema`), not this document —
//! the tests below pin that distinction down.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::collections::BTreeSet;
use std::fs;

use nask_core::doc;
use nask_core::editor::{EditorError, install_vscode_schema, nask_yaml_json_schema};
use nask_core::schema::{FieldKind, SectionKind};
use nask_core::vault::Vault;

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-editor-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A realistic nask.yaml exercising every block nask parses, in canonical
/// form (the shape `nask init --write-full` documents).
const SAMPLE_NASK_YAML: &str = r#"
version: "1"
prefix: PROJ
author: dev
projects: [core, docs]
paths:
  docs: content/docs
  issues: content/issues
archive:
  format: jsonl
  archive_statuses: [closed]
  hydrate_statuses: [open, closed]
  compact_dirty_ratio: 0.5
graph:
  stale_policy: notify
conformance:
  sections: error
  frontmatter: warn
  empty_section: warning
  frontmatter_duplicate: error
  frontmatter_style: silent
  relissue: error
  reltarget: error
  supersede_cycle: error
  supersede_orphan: error
  supersede_self: error
  supersede_symmetry: warn
  supersede_adr: error
  details_summary: warn
  table_separator: error
  stem_ambiguity: warn
  slug_mismatch: warn
  missing_project: error
  unknown_project: error
  strict: true
doc_sections:
  default:
    history: true
    comments: true
    related: true
    toc: false
    numbering: false
  adr:
    history: false
index:
  auto: true
lint:
  blocks: strict
tools:
  preset: safe
  deny: [doc_delete]
  enable: [doc_show]
  clients:
    opencode:
      preset: all
git_links:
  prefixes: ["PROJ-[a-z0-9]+"]
  case_insensitive: true
  max_commits: 100
status_fsm: true
status_custom: "needs_changes"
status_sequence: "open, in_progress, review, fix, re_review, integrate, closed"
status_exit_rules: "review: fix,needs_changes;integrate: closed"
types:
  task:
    initial: open
    sequence: "open, in_progress, review, fix, re_review, integrate, closed"
    exit_rules: "review: fix,needs_changes;integrate: closed"
    leaf: false
    done_when_children_done: false
doc_types:
  doc:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "Summary"
        kind: required
disabled_templates:
  - decision-log
"#;

/// Validate a nask.yaml text against the emitted JSON Schema and return
/// the (rendered) validation errors, if any.
fn validate_against_schema(nask_yaml: &str) -> Vec<String> {
    let schema = nask_yaml_json_schema();
    let validator = jsonschema::validator_for(&schema).expect("emitted schema must be valid");
    let instance: serde_json::Value =
        serde_yaml::from_str(nask_yaml).expect("sample must parse as YAML");
    validator
        .iter_errors(&instance)
        .map(|error| error.to_string())
        .collect()
}

/// The editor schema ships as a bundle resource
/// (`resources/schemas/nask-yaml.json`) — the file is the
/// single source of truth and `nask_yaml_json_schema()` loads it. This
/// parity test pins that the on-disk file parses as JSON and its
/// content is byte-identical (after the deterministic `BTreeMap`
/// serialization `nask config schema --print` also uses) to the emitted
/// schema, so a hand-edit of the resource can never silently drift from
/// what the CLI and the jsonschema validation tests see.
#[test]
fn emitted_schema_is_byte_identical_to_the_bundled_resource() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let resource = manifest_dir.join("resources/schemas/nask-yaml.json");
    assert!(
        resource.exists(),
        "missing bundled schema resource {} — the schema must live on disk",
        resource.display()
    );
    let on_disk = fs::read_to_string(&resource).expect("bundled schema resource is readable");
    // The resource is valid JSON (Draft 7 documents it as such).
    let from_file: serde_json::Value =
        serde_json::from_str(&on_disk).expect("bundled schema resource must parse as JSON");
    // The emitted schema is equal to the file, and serializes to the
    // exact same pretty text `nask config schema --print` produces (BTreeMap
    // key order makes the round-trip byte-identical).
    let emitted = nask_yaml_json_schema();
    assert_eq!(
        from_file, emitted,
        "resource file must equal the emitted schema"
    );
    assert_eq!(
        serde_json::to_string_pretty(&from_file).expect("pretty"),
        serde_json::to_string_pretty(&emitted).expect("pretty"),
        "resource file must serialize to the exact --print text"
    );
}

#[test]
fn schema_is_draft7_and_covers_the_config_surface() {
    let schema = nask_yaml_json_schema();
    assert_eq!(
        schema["$schema"], "http://json-schema.org/draft-07/schema#",
        "Draft 7 is the repo's pinned choice; SchemaStore recommends draft-07 \
         and yaml-language-server supports draft-04/07/2019-09/2020-12"
    );
    assert_eq!(schema["type"], "object");

    let properties = schema["properties"].as_object().expect("properties");
    // Registry-driven coverage: every top-level block the config registry
    // declares MUST be schema-representable. The registry is the machine
    // source; the deeper walk lives in
    // `registry_coverage_is_schema_representable` below.
    let blocks: std::collections::BTreeSet<&str> = nask_core::config::REGISTRY
        .iter()
        .filter(|entry| entry.set_ability != nask_core::config::ConfigSetAbility::Rejected)
        .filter_map(|entry| entry.key.split('.').next())
        .collect();
    for key in &blocks {
        assert!(properties.contains_key(*key), "missing property {key:?}");
    }

    // An unknown top-level key is loud on the runtime surfaces (the
    // registry-derived key walk reports it), so the schema rejects it.
    assert_eq!(
        schema["additionalProperties"], false,
        "an unknown top-level key is loud; the editor must not accept one"
    );

    // Enum values mirror the parsers exactly.
    let severity = &schema["definitions"]["severity"]["enum"];
    assert_eq!(
        severity,
        &serde_json::json!(["error", "warn", "warning", "silent"]),
        "RuleSeverity::parse also accepts the legacy `warning` alias"
    );
    let field_kind = &schema["definitions"]["field-spec"]["properties"]["kind"]["enum"];
    assert_eq!(
        field_kind,
        &serde_json::json!(["mandatory", "optional", "custom"]),
        "doc field-spec must not advertise kind: auto (rejected on user-declared fields)"
    );
    let section_kind = &schema["definitions"]["section-spec"]["properties"]["kind"]["enum"];
    assert_eq!(
        section_kind,
        &serde_json::json!(["required", "optional", "repeatable"])
    );
    // An empty `enum_values` set is refused at config load (schema.rs
    // `validate_field_spec`), so the editor schema mirrors the rejection
    // with `minItems: 1` on both field-spec shapes.
    for def in ["field-spec", "issue-field-spec"] {
        assert_eq!(
            schema["definitions"][def]["properties"]["enum_values"]["minItems"], 1,
            "{def} enum_values must mirror the runtime empty-set rejection"
        );
    }
    assert_eq!(
        schema["properties"]["archive"]["properties"]["format"]["enum"],
        serde_json::json!(["jsonl"]),
        "ArchiveFormat::parse accepts only jsonl"
    );
    assert_eq!(
        schema["properties"]["lint"]["properties"]["blocks"]["enum"],
        serde_json::json!(["strict", "heuristic"])
    );
    assert_eq!(
        schema["definitions"]["tool-preset"]["enum"],
        serde_json::json!(["all", "safe", "all-write"]),
        "ToolPreset is kebab-case; the destructive-deny tier is named `safe` (safe tracker writes \
         stay permitted)"
    );

    // additionalProperties is false at the top level and in every
    // namespace-closed block, so the editor flags what `config check`
    // rejects; the open-ended namespaces stay typed at their child level.
    for block in [
        "paths",
        "archive",
        "conformance",
        "deps",
        "index",
        "lint",
        "tools",
        "git_links",
        "graph",
    ] {
        assert_eq!(
            schema["properties"][block]["additionalProperties"], false,
            "{block} is namespace-closed; the key walk flags an unknown child"
        );
    }
    assert_eq!(
        schema["properties"]["archive"]["additionalProperties"], false,
        "the archive block is namespace-closed"
    );
    assert_eq!(
        schema["definitions"]["section-toggles"]["additionalProperties"],
        false
    );
    assert_eq!(
        schema["properties"]["types"]["additionalProperties"]["additionalProperties"],
        false
    );
    assert_eq!(
        schema["definitions"]["doc-type-manifest"]["additionalProperties"],
        false
    );
    assert_eq!(
        schema["definitions"]["issue-field-spec"]["additionalProperties"],
        false
    );
}

#[test]
fn schema_enum_definitions_match_the_registry_value_sets() {
    let schema = nask_yaml_json_schema();
    for key in [
        "lint.blocks",
        "conformance.writes",
        "deps.close_gating",
        "archive.format",
        "graph.stale_policy",
        "tools.preset",
    ] {
        let entry = nask_core::config::REGISTRY
            .iter()
            .find(|entry| entry.key == key)
            .unwrap_or_else(|| panic!("the config registry declares {key}"));
        let values = entry
            .kind
            .values()
            .unwrap_or_else(|| panic!("{key} is a ConfigKind::Enum registry row"));
        let expected: BTreeSet<&str> = values.iter().copied().collect();
        assert_eq!(
            expected.len(),
            values.len(),
            "{key}'s registry enum values are unique"
        );
        let (block, field) = key
            .split_once('.')
            .expect("a key has block and field segments");
        let node = resolve_ref(&schema, &schema["properties"][block]["properties"][field]);
        let members = node["enum"]
            .as_array()
            .unwrap_or_else(|| panic!("the editor schema declares an enum for {key}"));
        let actual: BTreeSet<&str> = members
            .iter()
            .map(|member| member.as_str().expect("enum members are strings"))
            .collect();
        assert_eq!(
            actual.len(),
            members.len(),
            "the editor schema enum for {key} has no duplicate members"
        );
        assert_eq!(
            actual, expected,
            "the editor schema enum for {key} must equal the ConfigKind::Enum value set"
        );
    }

    let severity_entry = nask_core::config::REGISTRY
        .iter()
        .find(|entry| entry.key == "conformance.sections")
        .expect("the config registry declares conformance.sections");
    let severity_values = severity_entry
        .kind
        .values()
        .expect("conformance.sections is a ConfigKind::Enum registry row");
    let mut expected_severity: BTreeSet<&str> = severity_values.iter().copied().collect();
    // `RuleSeverity::parse` accepts `warning` as a legacy alias of `warn`.
    expected_severity.insert("warning");
    let severity_members = schema["definitions"]["severity"]["enum"]
        .as_array()
        .expect("the editor schema declares the severity enum");
    let actual_severity: BTreeSet<&str> = severity_members
        .iter()
        .map(|member| member.as_str().expect("enum members are strings"))
        .collect();
    assert_eq!(
        actual_severity.len(),
        severity_members.len(),
        "the editor schema severity enum has no duplicate members"
    );
    assert_eq!(
        actual_severity, expected_severity,
        "the editor schema severity enum must equal the registry severity values plus the legacy `warning` alias"
    );
}

/// Resolve a `$ref` node against the schema's definitions.
fn resolve_ref<'a>(
    schema: &'a serde_json::Value,
    node: &'a serde_json::Value,
) -> &'a serde_json::Value {
    if let Some(reference) = node.get("$ref").and_then(serde_json::Value::as_str) {
        let name = reference.rsplit('/').next().unwrap_or(reference);
        return &schema["definitions"][name];
    }
    node
}

/// Whether the registry key walks to a schema location. Literal
/// segments match declared `properties` or descend through a dynamic
/// level (`additionalProperties` object); a `<...>` placeholder matches
/// any declared property or consumes a dynamic level. A dynamic level
/// with `additionalProperties: false` accepts nothing.
fn schema_has_key(schema: &serde_json::Value, key: &str) -> bool {
    fn is_placeholder(segment: &str) -> bool {
        segment.starts_with('<') && segment.ends_with('>')
    }

    fn matches(schema: &serde_json::Value, node: &serde_json::Value, segments: &[&str]) -> bool {
        let Some((segment, rest)) = segments.split_first() else {
            return true;
        };
        let resolved = resolve_ref(schema, node);
        // A declared property matches a literal name or any placeholder.
        let declared = resolved
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|properties| {
                properties.iter().any(|(name, child)| {
                    (is_placeholder(segment) || name == segment) && matches(schema, child, rest)
                })
            });
        if declared {
            return true;
        }
        // A dynamic level consumes the segment and continues in its
        // schema when it is an object; `true` (open) accepts the rest.
        match resolved.get("additionalProperties") {
            Some(serde_json::Value::Bool(false)) | None => false,
            Some(dynamic) if dynamic.is_object() => matches(schema, dynamic, rest),
            _ => true,
        }
    }

    matches(schema, schema, &key.split('.').collect::<Vec<_>>())
}

/// Every `additionalProperties: false` site in the schema, as stable
/// dotted paths (`*` marks a dynamic entry level). `$ref` nodes are
/// reported by their definition name so the inventory is readable.
fn strict_sites(schema: &serde_json::Value) -> std::collections::BTreeSet<String> {
    fn walk(
        schema: &serde_json::Value,
        node: &serde_json::Value,
        path: &str,
        out: &mut std::collections::BTreeSet<String>,
    ) {
        if node.get("additionalProperties") == Some(&serde_json::Value::Bool(false)) {
            out.insert(path.to_string());
        }
        if let Some(properties) = node
            .get("properties")
            .and_then(serde_json::Value::as_object)
        {
            for (name, child) in properties {
                let child_path = if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}.{name}")
                };
                walk(schema, resolve_ref(schema, child), &child_path, out);
            }
        }
        if let Some(dynamic) = node.get("additionalProperties")
            && dynamic.is_object()
        {
            walk(
                schema,
                resolve_ref(schema, dynamic),
                &format!("{path}.*"),
                out,
            );
        }
    }
    let mut out = std::collections::BTreeSet::new();
    walk(schema, schema, "", &mut out);
    out
}

#[test]
fn registry_coverage_is_schema_representable() {
    // Coverage gate: the registry and the editor schema cannot drift —
    // every key the registry declares must be describable by the schema.
    // A new key without schema support fails here; a schema that drops a
    // block fails here too.
    let schema = nask_yaml_json_schema();
    for entry in nask_core::config::REGISTRY {
        // `id_length` is deliberately absent: the runtime rejects it, and
        // the schema documents accepted keys (the editor.rs contract).
        if entry.set_ability == nask_core::config::ConfigSetAbility::Rejected {
            continue;
        }
        assert!(
            schema_has_key(&schema, entry.key),
            "registry key {} is not schema-representable",
            entry.key
        );
    }
}

#[test]
fn default_issue_type_map_is_schema_representable() {
    let schema = nask_yaml_json_schema();
    let workflow = nask_core::workflow::EffectiveWorkflow::built_in_simple();
    let mut types = serde_json::Map::new();
    for issue_type in &workflow.issue_types {
        let exit_rules = issue_type
            .exit_rules
            .iter()
            .map(|rule| format!("{}:{}", rule.from, rule.to.join(",")))
            .collect::<Vec<_>>()
            .join(";");
        types.insert(
            issue_type.name.clone(),
            serde_json::json!({
                "initial": issue_type.initial,
                "sequence": issue_type.sequence.join(","),
                "exit_rules": exit_rules,
                "leaf": issue_type.leaf,
                "done_when_children_done": issue_type.done_when_children_done,
            }),
        );
    }
    let instance = serde_json::json!({ "types": types });
    let validator = jsonschema::validator_for(&schema).expect("the emitted schema is valid");
    let errors: Vec<String> = validator
        .iter_errors(&instance)
        .map(|error| error.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "the default issue type map must be an instance of the schema's open `types` map: {errors:?}"
    );
    assert!(
        schema["properties"]["types"].get("properties").is_none(),
        "`types` stays an open map keyed by user-chosen names, not a closed enumeration"
    );
}

#[test]
fn additional_properties_false_sites_are_the_strict_blocks() {
    // The claim in `editor.rs` — the schema is strict at the top level
    // and in every namespace-closed block — pinned as an inventory:
    // each site is the schema counterpart of a level the runtime key
    // walk closes. Tightening or loosening a site without the walk
    // following is a deliberate change, not a silent drift.
    let schema = nask_yaml_json_schema();
    let sites = strict_sites(&schema);
    let expected: std::collections::BTreeSet<String> = [
        "",
        "archive",
        "archive.segment",
        "conformance",
        "deps",
        "doc_sections.*",
        "doc_sections.default",
        "doc_types.*",
        "doc_types.*.fields.*",
        "git_links",
        "graph",
        "index",
        "issue_fields.*",
        "lint",
        "paths",
        "tools",
        "types.*",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(
        sites, expected,
        "additionalProperties:false sites drifted from the strict-block inventory"
    );
    // Every namespace-closed block is one the runtime key walk flags an
    // unknown child in, and every open-ended namespace keeps a tolerant
    // child level; `config_test.rs` cross-checks the two sides.
    for block in [
        "paths",
        "archive",
        "conformance",
        "deps",
        "index",
        "lint",
        "tools",
        "git_links",
        "graph",
    ] {
        assert!(
            sites.contains(block),
            "the key walk closes {block:?} but the schema tolerates it"
        );
    }
}

#[test]
fn doc_types_describe_the_manifest_shape_not_concrete_types() {
    // The editor schema describes the doc_types ENTRY SHAPE — a doc_type
    // override is user data whose shape is validated, so the schema must
    // not enumerate concrete type names (the valid names depend on the
    // base manifest, which can be a legacy schema.yaml).
    let schema = nask_yaml_json_schema();
    let doc_types = &schema["properties"]["doc_types"];
    assert_eq!(doc_types["type"], "object");
    assert!(
        !doc_types.as_object().unwrap().contains_key("adr")
            && !doc_types.as_object().unwrap().contains_key("doc"),
        "no concrete built-in type name may be pinned in the editor schema"
    );

    // The shape mirrors FieldSpec / SectionSpec / DocType from schema.rs:
    // fields {name: {kind, field_type}}, sections [{name, level, kind,
    // min, max, pattern}], deny_unknown_fields at every level. The entry
    // is a $ref into definitions (shared with nothing else — a static
    // document).
    assert_eq!(
        doc_types["additionalProperties"],
        serde_json::json!({"$ref": "#/definitions/doc-type-manifest"}),
        "doc_types entries must be validated by their SHAPE"
    );
    let manifest = &schema["definitions"]["doc-type-manifest"];
    let field_spec = &schema["definitions"]["field-spec"];
    assert_eq!(
        field_spec["properties"]["kind"]["enum"],
        serde_json::json!(["mandatory", "optional", "custom"]),
        "doc field-spec must not advertise kind: auto (rejected on user-declared fields)"
    );
    assert_eq!(
        field_spec["properties"]["field_type"]["enum"],
        serde_json::json!(["string", "int", "bool", "list", "map"])
    );
    assert_eq!(
        field_spec["properties"]["enum_values"]["type"], "array",
        "the closed value set must be describable in the editor schema"
    );
    assert_eq!(
        field_spec["properties"]["enum_values"]["items"]["type"],
        "string"
    );
    assert_eq!(
        field_spec["additionalProperties"], false,
        "FieldSpec denies unknown fields"
    );
    assert_eq!(field_spec["required"], serde_json::json!(["kind"]));
    let section = &schema["definitions"]["section-spec"];
    assert_eq!(section["properties"]["level"]["minimum"], 1);
    assert_eq!(section["properties"]["level"]["maximum"], 6);
    assert_eq!(section["required"], serde_json::json!(["name", "kind"]));
    assert_eq!(
        section["additionalProperties"], false,
        "SectionSpec denies unknown fields"
    );
    assert_eq!(
        manifest["anyOf"],
        serde_json::json!([
            {"required": ["fields"]},
            {"required": ["dir"], "not": {"required": ["sections"]}}
        ]),
        "an entry carries a manifest, or a placement directory alone"
    );
    assert_eq!(
        manifest["properties"]["dir"]["type"], "string",
        "the placement directory is a relative path"
    );

    // A placement-only entry validates; sections without a fields map do
    // not, because the manifest parser requires `fields` once a section
    // skeleton is present.
    let dir_only = "doc_types:\n  doc:\n    dir: reference\n";
    assert!(
        validate_against_schema(dir_only).is_empty(),
        "a placement-only entry must validate"
    );
    let dir_with_sections = "doc_types:\n  doc:\n    dir: reference\n    sections:\n      - name: \"Summary\"\n        kind: required\n";
    assert!(
        !validate_against_schema(dir_with_sections).is_empty(),
        "a section skeleton without a fields map must not validate"
    );

    // An override snippet that `doc::load_schema` accepts must validate
    // against the editor schema (user data in the described shape).
    let override_yaml = r#"
doc_types:
  doc:
    fields:
      title:
        kind: mandatory
      tags:
        kind: custom
        field_type: list
      severity:
        kind: optional
        enum_values: [Blocker, Critical, Major, Minor, SeverityUnassigned]
    sections:
      - name: "Summary"
        kind: required
      - name: "Option N:"
        kind: repeatable
        level: 3
        pattern: "^Option \\d+: .*"
        min: 1
        max: 5
"#;
    assert!(
        validate_against_schema(override_yaml).is_empty(),
        "override must validate"
    );
}

#[test]
fn runtime_only_constraints_are_annotated_not_enforced() {
    // min <= max and pattern-compile are NOT expressible in JSON Schema
    // Draft 7 (no cross-field comparison, no regex compilation) — the
    // editor schema stays shape-only and documents the runtime gate with
    // $comment annotations, so editors surface the constraint without
    // schema conditionals that could reject valid configs.
    let schema = nask_yaml_json_schema();
    let section_props = &schema["definitions"]["section-spec"]["properties"];
    let min_comment = section_props["min"]["$comment"]
        .as_str()
        .unwrap_or_default();
    assert!(
        min_comment.contains("min") && min_comment.contains("max"),
        "min must carry a $comment naming the runtime check: {min_comment}"
    );
    assert!(
        min_comment.contains("validate_manifest"),
        "the $comment must name the runtime gate: {min_comment}"
    );
    let max_comment = section_props["max"]["$comment"]
        .as_str()
        .unwrap_or_default();
    assert!(
        max_comment.contains("min") && max_comment.contains("max"),
        "max must carry a $comment naming the runtime check: {max_comment}"
    );
    let pattern_comment = section_props["pattern"]["$comment"]
        .as_str()
        .unwrap_or_default();
    assert!(
        pattern_comment.contains("compile"),
        "pattern must carry a $comment naming the compile check: {pattern_comment}"
    );
    // The doc_types description documents the new-type registration
    // flow: names are free-form, types register, templates pair.
    let doc_types_desc = schema["properties"]["doc_types"]["description"]
        .as_str()
        .unwrap_or_default();
    assert!(
        doc_types_desc.contains("REGISTERS A NEW DOC TYPE"),
        "doc_types description must document new-type registration: {doc_types_desc}"
    );
    assert!(
        doc_types_desc.contains("templates/docs/<type>/<type>.md"),
        "doc_types description must document the mandatory template: {doc_types_desc}"
    );
}

#[test]
fn overrides_change_the_effective_schema_not_the_editor_schema() {
    // The distinction pinned here: doc_types overrides change what the
    // CONFORMANCE schema enforces (doc::load_schema / nask://schema) —
    // the editor schema for nask.yaml stays static.
    let dir = temp_dir("override-distinction");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let nask_yaml = dir.join(".nask/nask.yaml");
    let base = fs::read_to_string(&nask_yaml).unwrap();
    fs::write(
        &nask_yaml,
        format!(
            "{base}\ndoc_types:\n  adr:\n    fields:\n      status:\n        kind: mandatory\n    sections:\n      - name: \"Decision\"\n        kind: required\n"
        ),
    )
    .unwrap();

    let effective = doc::load_schema(&vault).expect("effective schema");
    let adr = &effective.doc_types["adr"];
    assert_eq!(adr.fields["status"].kind, FieldKind::Mandatory);
    assert_eq!(adr.sections[0].kind, SectionKind::Required);
    assert_eq!(adr.sections[0].name, "Decision");
    // The built-in adr manifest does NOT have a required `status` field
    // override shape — the override replaced it wholesale.
    assert_eq!(
        effective.doc_types["adr"].sections.len(),
        1,
        "shallow replace: the override's section list wins"
    );

    // The editor schema still describes the same shape — it is a static
    // document with no vault input at all.
    let editor_schema = nask_yaml_json_schema();
    assert_eq!(
        editor_schema["definitions"]["doc-type-manifest"]["type"],
        "object"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn install_writes_schema_file_and_settings_mapping() {
    let dir = temp_dir("install");
    let vault = Vault::init(&dir, "TEST").unwrap();

    let settings = install_vscode_schema(&vault).expect("install should succeed");
    assert_eq!(settings, dir.join(".vscode/settings.json"));

    // The schema file lives in the vault's .nask/ and is valid Draft 7.
    let schema_file = dir.join(".nask/nask-schema.json");
    assert!(schema_file.is_file(), "schema file must be written");
    let schema: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&schema_file).unwrap()).unwrap();
    assert_eq!(schema["$schema"], "http://json-schema.org/draft-07/schema#");

    // settings.json maps the workspace-relative schema path to the
    // nask.yaml glob.
    let text = fs::read_to_string(&settings).unwrap();
    let settings_json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        settings_json["yaml.schemas"][".nask/nask-schema.json"],
        ".nask/nask.yaml"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn install_merges_preserving_other_keys_and_other_schema_mappings() {
    let dir = temp_dir("install-merge");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let settings_file = dir.join(".vscode/settings.json");
    fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
    fs::write(
        &settings_file,
        r#"{
  "editor.tabSize": 4,
  "yaml.schemas": {
    "/abs/other-schema.json": "*.other.yml"
  }
}
"#,
    )
    .unwrap();

    install_vscode_schema(&vault).expect("install should merge");
    let merged: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_file).unwrap()).unwrap();
    assert_eq!(merged["editor.tabSize"], 4, "unrelated keys preserved");
    assert_eq!(
        merged["yaml.schemas"]["/abs/other-schema.json"], "*.other.yml",
        "existing yaml.schemas mapping preserved"
    );
    assert_eq!(
        merged["yaml.schemas"][".nask/nask-schema.json"], ".nask/nask.yaml",
        "nask mapping merged in"
    );

    // Re-install is idempotent: other keys and mappings survive.
    install_vscode_schema(&vault).expect("re-install should merge");
    let again: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_file).unwrap()).unwrap();
    assert_eq!(again["editor.tabSize"], 4);
    assert_eq!(
        again["yaml.schemas"]["/abs/other-schema.json"],
        "*.other.yml"
    );
    assert_eq!(
        again["yaml.schemas"][".nask/nask-schema.json"],
        ".nask/nask.yaml"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn install_errors_loudly_on_malformed_settings() {
    let dir = temp_dir("install-bad");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let settings_file = dir.join(".vscode/settings.json");
    fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
    fs::write(&settings_file, "{ not json").unwrap();

    match install_vscode_schema(&vault) {
        Err(EditorError::InvalidSettings { path, .. }) => {
            assert!(
                path.contains("settings.json"),
                "error must name the file: {path}"
            );
        }
        other => panic!("expected InvalidSettings, got {other:?}"),
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn install_errors_when_settings_is_not_an_object() {
    let dir = temp_dir("install-array");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let settings_file = dir.join(".vscode/settings.json");
    fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
    fs::write(&settings_file, "[1, 2, 3]").unwrap();

    match install_vscode_schema(&vault) {
        Err(EditorError::InvalidSettings { .. }) => {}
        other => panic!("expected InvalidSettings, got {other:?}"),
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn install_errors_when_yaml_schemas_is_not_an_object() {
    let dir = temp_dir("install-schemas-type");
    let vault = Vault::init(&dir, "TEST").unwrap();
    let settings_file = dir.join(".vscode/settings.json");
    fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
    fs::write(&settings_file, r#"{ "yaml.schemas": "not-an-object" }"#).unwrap();

    match install_vscode_schema(&vault) {
        Err(EditorError::InvalidSchemas { path, .. }) => {
            assert!(
                path.contains("settings.json"),
                "error must name the file: {path}"
            );
        }
        other => panic!("expected InvalidSchemas, got {other:?}"),
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn emitted_schema_validates_a_real_nask_yaml() {
    let errors = validate_against_schema(SAMPLE_NASK_YAML);
    assert!(errors.is_empty(), "sample must validate: {errors:?}");
}

#[test]
fn emitted_schema_rejects_what_the_parsers_reject() {
    let cases: &[(&str, &str)] = &[
        // Unknown enum values are rejected exactly like the parsers
        // (the offending token appears in the rendered error).
        (
            "doc_types:\n  doc:\n    fields:\n      title:\n        kind: bogus\n",
            "bogus",
        ),
        ("archive:\n  format: xml\n", "xml"),
        ("lint:\n  blocks: maybe\n", "maybe"),
        ("conformance:\n  sections: loud\n", "loud"),
        ("tools:\n  preset: everything\n", "everything"),
        ("archive:\n  archive_statuses: [nope]\n", "nope"),
        // additionalProperties false at the top level and where the key
        // walk or a parser rejects unknown keys: the closed blocks,
        // doc_sections toggles, types entries, manifests.
        ("unknown_top_key: 1\n", "unknown_top_key"),
        ("paths:\n  unknown_key: 1\n", "unknown_key"),
        ("graph:\n  unknown_key: 1\n", "unknown_key"),
        ("deps:\n  unknown_key: 1\n", "unknown_key"),
        ("archive:\n  unknown_key: 1\n", "unknown_key"),
        ("doc_sections:\n  adr:\n    nope: true\n", "nope"),
        ("types:\n  task:\n    bogus: 1\n", "bogus"),
        (
            "doc_types:\n  doc:\n    fields:\n      title:\n        kind: mandatory\n        nope: 1\n",
            "nope",
        ),
        // Semantic bounds mirrored from validate_manifest.
        (
            "doc_types:\n  doc:\n    sections:\n      - name: X\n        kind: required\n        level: 9\n",
            "9",
        ),
        ("archive:\n  compact_dirty_ratio: 0\n", "0"),
    ];
    for (bad_yaml, expected_token) in cases {
        let errors = validate_against_schema(bad_yaml);
        assert!(
            !errors.is_empty(),
            "{bad_yaml:?} must FAIL validation (expected {expected_token:?})"
        );
        assert!(
            errors.iter().any(|error| error.contains(expected_token)),
            "expected {expected_token:?} in errors for {bad_yaml:?}: {errors:?}"
        );
    }
}

/// The editor schema must be schema-representable for every key the
/// runtime config loaders accept — the archive `compact_dirty_ratio` and the
/// `graph.stale_policy` tri-state — and must reject exactly where the runtime
/// rejects (the archive block and graph deny unknown children).
#[test]
fn archive_and_graph_keys_are_schema_representable() {
    let schema = nask_yaml_json_schema();
    let archive = &schema["properties"]["archive"]["properties"];
    assert_eq!(archive["compact_dirty_ratio"]["type"], "number");
    assert_eq!(archive["compact_dirty_ratio"]["exclusiveMinimum"], 0);
    assert_eq!(archive["compact_dirty_ratio"]["maximum"], 1);
    let graph = &schema["properties"]["graph"]["properties"];
    assert_eq!(
        graph["stale_policy"]["enum"],
        serde_json::json!(["rebuild", "notify", "off"]),
        "StalePolicy::parse accepts rebuild|notify|off"
    );
    // The key walk flags an unknown child of `graph`, so the schema
    // rejects one too.
    assert_eq!(
        schema["properties"]["graph"]["additionalProperties"], false,
        "the key walk flags an unknown graph child"
    );

    // The reproduction block (runtime-accepted) validates.
    let accepted = "archive:\n  compact_dirty_ratio: 0.5\ngraph:\n  stale_policy: notify\n";
    assert!(
        validate_against_schema(accepted).is_empty(),
        "runtime-accepted config must validate: {:?}",
        validate_against_schema(accepted)
    );

    // Negative cases mirror the loaders' own loud rejections.
    for (bad, token) in [
        ("graph:\n  stale_policy: bogus\n", "bogus"),
        ("archive:\n  compact_dirty_ratio: 1.5\n", "1.5"),
        ("archive:\n  compact_dirty_ratio: 0\n", "0"),
        ("archive:\n  nope: 1\n", "nope"),
    ] {
        let errors = validate_against_schema(bad);
        assert!(!errors.is_empty(), "{bad:?} must fail validation");
        assert!(
            errors.iter().any(|error| error.contains(token)),
            "expected {token:?} in errors for {bad:?}: {errors:?}"
        );
    }
}

#[test]
fn the_editor_schema_and_the_runtime_agree_on_the_shared_table() {
    for case in nask_core::test_support::PLACEMENT_VALUE_CASES {
        let mut entry = serde_yaml::Mapping::new();
        entry.insert(
            serde_yaml::Value::String("dir".to_string()),
            serde_yaml::Value::String(case.value.to_string()),
        );
        let mut types = serde_yaml::Mapping::new();
        types.insert(
            serde_yaml::Value::String("doc".to_string()),
            serde_yaml::Value::Mapping(entry),
        );
        let mut config = serde_yaml::Mapping::new();
        config.insert(
            serde_yaml::Value::String("doc_types".to_string()),
            serde_yaml::Value::Mapping(types),
        );
        let text = serde_yaml::to_string(&config).unwrap();
        let errors = validate_against_schema(&text);
        assert_eq!(
            errors.is_empty(),
            case.schema_accepts,
            "schema verdict for {:?}: {errors:?}",
            case.value
        );
        assert!(
            case.schema_accepts || !case.runtime_accepts,
            "no row may have the schema refuse a runtime-accepted value: {:?}",
            case.value
        );
    }
}

#[test]
#[cfg(windows)]
fn a_drive_relative_dir_would_replace_the_base_on_windows() {
    // The hazard the runtime predicate exists for: a path with a prefix
    // replaces the base when joined, and `C:foo` is drive-relative (not
    // absolute) on Windows.
    assert_eq!(
        std::path::PathBuf::from("docs").join("C:foo"),
        std::path::PathBuf::from("C:foo")
    );
}
