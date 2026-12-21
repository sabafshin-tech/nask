// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Conformance tests: SECTIONS + FRONTMATTER rules against the per-type
//! manifest (effective schema `doc_types.<type>.sections` + field types).
//!
//! Contract under test:
//! - Missing required section = Error by default; configurable per rule
//!   (error | warn | silent) in nask.yaml.
//! - Missing optional section = no finding; empty required section =
//!   warning (configurable); extra sections allowed by default, strict
//!   mode is opt-in.
//! - Repeatable sections match a pattern and enforce min/max.
//! - FRONTMATTER validates declared field types.
//! - `--fix` backfills missing sections from the template skeleton.
//! - Built-in templates agree with the default manifest: every required
//!   section a type declares exists in its template (walk test), and
//!   declared patterns match templated headings independently of
//!   reference-link parsing.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::conformance::{
    ConformanceConfig, RuleSeverity, backfill_candidate, backfill_missing_sections, check,
    strip_template_prose,
};
use nask_core::doc_sections::DocSectionsConfig;
use nask_core::lint::Severity;
use nask_core::schema::{FieldKind, FieldType, SectionKind, parse_schema};
use serde_yaml::{Mapping, Value};

const MANIFEST_SCHEMA: &str = r#"
doc_types:
  adr:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "Context"
        level: 3
        kind: required
      - name: "Decision Outcome"
        level: 3
        kind: required
      - name: "Option"
        pattern: "^Option \\d+: .*"
        level: 4
        kind: repeatable
        min: 1
      - name: "Related"
        kind: required
  doc:
    fields:
      title:
        kind: mandatory
      status:
        kind: mandatory
        field_type: string
      score:
        kind: optional
        field_type: int
      enabled:
        kind: optional
        field_type: bool
      tags:
        kind: custom
        field_type: list
    sections:
      - name: "Summary"
        kind: required
      - name: "Context"
        kind: required
      - name: "Details"
        kind: optional
      - name: "Open questions"
        kind: optional
      - name: "Related"
        kind: required
"#;

fn fm(entries: &[(&str, Value)]) -> Mapping {
    entries
        .iter()
        .map(|(k, v)| (Value::String((*k).to_string()), v.clone()))
        .collect()
}

#[test]
fn default_config_makes_missing_required_an_error() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let config = ConformanceConfig::default();
    // adr body missing every required section.
    let text = "# Title\n\nbody\n";
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "adr",
        &Mapping::new(),
        text,
    );
    let sections: Vec<_> = findings.iter().filter(|f| f.rule == "SECTIONS").collect();
    assert_eq!(sections.len(), 4, "{sections:?}");
    for finding in &sections {
        assert_eq!(finding.severity, Severity::Error);
    }
    assert!(sections.iter().any(|f| f.message.contains("Context")));
    assert!(sections.iter().any(|f| f.message.contains("Related")));
}

#[test]
fn conformant_doc_produces_no_findings() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let config = ConformanceConfig::default();
    let text = "# Title\n\n## Summary\n\ncontent\n\n## Context\n\ncontent\n\n## Related\n\n- [[other-doc]]\n";
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "doc",
        &Mapping::new(),
        text,
    );
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn severity_config_can_warn_or_silence() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let text = "# Title\n\nbody without sections\n";
    let warn = ConformanceConfig {
        sections: RuleSeverity::Warn,
        ..Default::default()
    };
    let findings = check(
        &schema,
        &warn,
        &DocSectionsConfig::default(),
        "doc",
        &Mapping::new(),
        text,
    );
    let sections: Vec<_> = findings.iter().filter(|f| f.rule == "SECTIONS").collect();
    assert_ne!(
        sections,
        [] as [&nask_core::conformance::ConformanceFinding; 0]
    );
    assert!(sections.iter().all(|f| f.severity == Severity::Warning));
    let silent = ConformanceConfig {
        sections: RuleSeverity::Silent,
        ..Default::default()
    };
    let findings = check(
        &schema,
        &silent,
        &DocSectionsConfig::default(),
        "doc",
        &Mapping::new(),
        text,
    );
    assert!(
        findings.iter().all(|f| f.rule != "SECTIONS"),
        "{findings:?}"
    );
}

#[test]
fn missing_optional_section_is_no_finding() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let config = ConformanceConfig::default();
    let text =
        "# Title\n\n## Summary\n\ncontent\n\n## Context\n\ncontent\n\n## Related\n\n- [[x]]\n";
    // `Details` and `Open questions` are optional — absent is fine.
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "doc",
        &Mapping::new(),
        text,
    );
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn empty_required_section_is_warning() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let config = ConformanceConfig::default();
    // Summary has no content before Context.
    let text = "# Title\n\n## Summary\n\n## Context\n\ncontent\n\n## Related\n\n- [[x]]\n";
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "doc",
        &Mapping::new(),
        text,
    );
    let empty: Vec<_> = findings
        .iter()
        .filter(|f| f.rule == "SECTIONS" && f.message.contains("empty"))
        .collect();
    assert_eq!(empty.len(), 1, "{findings:?}");
    assert_eq!(empty[0].severity, Severity::Warning);
    // The empty-section severity is configurable too.
    let loud = ConformanceConfig {
        empty_section: RuleSeverity::Error,
        ..Default::default()
    };
    let findings = check(
        &schema,
        &loud,
        &DocSectionsConfig::default(),
        "doc",
        &Mapping::new(),
        text,
    );
    let empty: Vec<_> = findings
        .iter()
        .filter(|f| f.rule == "SECTIONS" && f.message.contains("empty"))
        .collect();
    assert_eq!(empty[0].severity, Severity::Error);
}

#[test]
fn extra_sections_allowed_by_default_strict_opt_in() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let config = ConformanceConfig::default();
    let text = "# Title\n\n## Summary\n\ncontent\n\n## Context\n\ncontent\n\n## My Extra Section\n\ncontent\n\n## Related\n\n- [[x]]\n";
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "doc",
        &Mapping::new(),
        text,
    );
    assert!(
        findings.iter().all(|f| !f.message.contains("extra")),
        "{findings:?}"
    );
    let strict = ConformanceConfig {
        strict: true,
        ..Default::default()
    };
    let findings = check(
        &schema,
        &strict,
        &DocSectionsConfig::default(),
        "doc",
        &Mapping::new(),
        text,
    );
    let extra: Vec<_> = findings
        .iter()
        .filter(|f| f.rule == "SECTIONS" && f.message.contains("extra"))
        .collect();
    assert_eq!(extra.len(), 1, "{findings:?}");
    assert_eq!(extra[0].severity, Severity::Error);
}

#[test]
fn repeatable_sections_match_pattern_and_enforce_min() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let config = ConformanceConfig::default();
    // No Option N blocks -> repeatable min 1 violated.
    let text = "# Title\n\n### Context\n\ncontent\n\n### Decision Outcome\n\nchosen\n\n## Related\n\n- [[x]]\n";
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "adr",
        &Mapping::new(),
        text,
    );
    assert!(
        findings
            .iter()
            .any(|f| f.message.contains("Option") && f.message.contains("at least")),
        "{findings:?}"
    );
    // Two Option blocks satisfy the min and are not flagged as extras.
    let text = "# Title\n\n### Context\n\ncontent\n\n### Decision Outcome\n\nchosen\n\n#### Option 1: A\n\npros/cons\n\n#### Option 2: B\n\npros/cons\n\n## Related\n\n- [[x]]\n";
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "adr",
        &Mapping::new(),
        text,
    );
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn frontmatter_type_mismatch_is_a_finding() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let config = ConformanceConfig::default();
    // status must be a string, score an int, enabled a bool, tags a list.
    let frontmatter = fm(&[
        ("status", Value::Number(42.into())),
        ("score", Value::String("high".into())),
        ("enabled", Value::String("yes".into())),
        ("tags", Value::String("one".into())),
    ]);
    let text =
        "# Title\n\n## Summary\n\ncontent\n\n## Context\n\ncontent\n\n## Related\n\n- [[x]]\n";
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "doc",
        &frontmatter,
        text,
    );
    let bad: Vec<_> = findings
        .iter()
        .filter(|f| f.rule == "FRONTMATTER")
        .collect();
    assert_eq!(bad.len(), 4, "{bad:?}");
    assert!(bad.iter().any(|f| f.message.contains("status")));
    assert!(bad.iter().any(|f| f.message.contains("score")));
    assert!(bad.iter().any(|f| f.message.contains("enabled")));
    assert!(bad.iter().any(|f| f.message.contains("tags")));
    assert!(bad.iter().all(|f| f.severity == Severity::Error));
    // Correct types pass.
    let frontmatter = fm(&[
        ("status", Value::String("draft".into())),
        ("score", Value::Number(5.into())),
        ("enabled", Value::Bool(true)),
        ("tags", Value::Sequence(vec![Value::String("a".into())])),
    ]);
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "doc",
        &frontmatter,
        text,
    );
    assert!(
        findings.iter().all(|f| f.rule != "FRONTMATTER"),
        "{findings:?}"
    );
}

#[test]
fn frontmatter_severity_is_configurable() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let frontmatter = fm(&[("status", Value::Number(42.into()))]);
    let text =
        "# Title\n\n## Summary\n\ncontent\n\n## Context\n\ncontent\n\n## Related\n\n- [[x]]\n";
    let config = ConformanceConfig {
        frontmatter: RuleSeverity::Silent,
        ..Default::default()
    };
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "doc",
        &frontmatter,
        text,
    );
    assert!(
        findings.iter().all(|f| f.rule != "FRONTMATTER"),
        "{findings:?}"
    );
}

/// The frontmatter YAML-syntax scan (duplicate keys, ambiguous scalars,
/// non-string keys) fires with its own severities and honors overrides.
#[test]
fn frontmatter_yaml_syntax_findings_fire_with_default_severities() {
    let text = "---\ntitle: A\ntitle: B\nnote: yes\n1: numbered\n---\n# T\n\n## Summary\n\nc\n\n## Context\n\nc\n\n## Related\n\n- [[x]]\n";
    let config = ConformanceConfig::default();
    let findings = nask_core::conformance::frontmatter_yaml_findings(&config, text);
    let duplicate = findings
        .iter()
        .find(|f| f.message.contains("duplicate frontmatter key"))
        .expect("duplicate key finding");
    assert_eq!(
        duplicate.severity,
        Severity::Error,
        "dup keys error by default"
    );
    assert_eq!(duplicate.rule, "FRONTMATTER");
    let ambiguous = findings
        .iter()
        .find(|f| f.message.contains("bare scalar `yes`"))
        .expect("ambiguous scalar finding");
    assert_eq!(
        ambiguous.severity,
        Severity::Warning,
        "style warns by default"
    );
    let key = findings
        .iter()
        .find(|f| f.message.contains("key `1` parses as"))
        .expect("non-string key finding");
    assert_eq!(key.severity, Severity::Warning);
}

#[test]
fn frontmatter_yaml_syntax_severities_are_configurable() {
    let text = "---\ntitle: A\ntitle: B\nnote: yes\n---\n# T\n\n## Summary\n\nc\n\n## Context\n\nc\n\n## Related\n\n- [[x]]\n";
    let config = ConformanceConfig {
        frontmatter_duplicate: RuleSeverity::Silent,
        frontmatter_style: RuleSeverity::Error,
        ..Default::default()
    };
    let findings = nask_core::conformance::frontmatter_yaml_findings(&config, text);
    assert!(
        findings
            .iter()
            .all(|f| !f.message.contains("duplicate frontmatter key")),
        "silent duplicate rule: {findings:?}"
    );
    let ambiguous = findings
        .iter()
        .find(|f| f.message.contains("bare scalar `yes`"))
        .expect("style finding still fires");
    assert_eq!(
        ambiguous.severity,
        Severity::Error,
        "style promoted to error"
    );
}

/// The config keys parse from nask.yaml text.
#[test]
fn config_parses_frontmatter_yaml_severities() {
    let config = ConformanceConfig::load_from_config(
        "conformance:\n  frontmatter_duplicate: warn\n  frontmatter_style: silent\n",
    );
    assert_eq!(config.frontmatter_duplicate, RuleSeverity::Warn);
    assert_eq!(config.frontmatter_style, RuleSeverity::Silent);
    // Absent keys keep their defaults.
    let defaults = ConformanceConfig::default();
    assert_eq!(defaults.frontmatter_duplicate, RuleSeverity::Error);
    assert_eq!(defaults.frontmatter_style, RuleSeverity::Warn);
}

/// The RELISSUE/RELTARGET severities parse from nask.yaml too.
#[test]
fn config_parses_relissue_reltarget_severities() {
    let config = ConformanceConfig::load_from_config(
        "conformance:\n  relissue: warn\n  reltarget: silent\n",
    );
    assert_eq!(config.relissue, RuleSeverity::Warn);
    assert_eq!(config.reltarget, RuleSeverity::Silent);
    // Absent keys keep their defaults (error).
    let defaults = ConformanceConfig::default();
    assert_eq!(defaults.relissue, RuleSeverity::Error);
    assert_eq!(defaults.reltarget, RuleSeverity::Error);
}

/// The TABLE-SEPARATOR severity parses from nask.yaml too.
#[test]
fn config_parses_table_separator_severity() {
    let config = ConformanceConfig::load_from_config("conformance:\n  table_separator: warn\n");
    assert_eq!(config.table_separator, RuleSeverity::Warn);
    // Absent key keeps the default (error).
    let defaults = ConformanceConfig::default();
    assert_eq!(defaults.table_separator, RuleSeverity::Error);
}

#[test]
fn config_parses_from_nask_yaml_text() {
    let config = ConformanceConfig::load_from_config(
        "conformance:\n  sections: warn\n  frontmatter: silent\n  empty_section: error\n  strict: true\n",
    );
    assert_eq!(config.sections, RuleSeverity::Warn);
    assert_eq!(config.frontmatter, RuleSeverity::Silent);
    assert_eq!(config.empty_section, RuleSeverity::Error);
    assert!(config.strict);
    // Absent block -> defaults.
    let defaults = ConformanceConfig::load_from_config("prefix: NASK\n");
    assert_eq!(defaults, ConformanceConfig::default());
}

#[test]
fn builtin_templates_contain_every_required_section() {
    // Manifest ↔ template agreement walk: every required section declared
    // in the default schema must exist in the matching built-in template
    // rendered with a sample title, so a doc created from a template can
    // never fail its own conformance check (for example, the changelog
    // template must carry the `## Related` section the manifest requires).
    let schema = parse_schema(nask_core::resources::DEFAULT_SCHEMA_YAML).unwrap();
    let config = ConformanceConfig::default();
    let sample_title = "Sample Project";
    let ctx = nask_core::template::ctx_for(sample_title, "NASK-0000", "2026-01-01T00:00:00Z");
    for (name, source) in nask_core::template::BUILTIN_TEMPLATES {
        let Some(_) = schema.doc_types.get(*name) else {
            continue; // registry aliases (e.g. `meeting`) share a template.
        };
        let rendered = nask_core::template::render(source, &ctx).expect("template renders");
        let findings = check(
            &schema,
            &config,
            &DocSectionsConfig::default(),
            name,
            &title_fm(sample_title),
            &rendered,
        );
        let missing: Vec<_> = findings
            .iter()
            .filter(|f| f.message.contains("missing required section"))
            .collect();
        assert!(
            missing.is_empty(),
            "template `{name}` is missing required sections its own manifest declares: {missing:?}"
        );
    }
}

#[test]
fn builtin_templates_match_manifest_declarations_with_title_context() {
    // Gate the whole built-in family through the same conformance matcher
    // with a sample title context: every required declaration, templated or
    // static, resolves and matches a heading of the rendered template, and
    // no declaration is left unresolved.
    let schema = parse_schema(nask_core::resources::DEFAULT_SCHEMA_YAML).unwrap();
    let config = ConformanceConfig::default();
    let sample_title = "Sample Project";
    let ctx = nask_core::template::ctx_for(sample_title, "NASK-0000", "2026-01-01T00:00:00Z");
    let mut checked = 0usize;
    for (name, source) in nask_core::template::BUILTIN_TEMPLATES {
        let Some(_) = schema.doc_types.get(*name) else {
            continue;
        };
        checked += 1;
        let rendered = nask_core::template::render(source, &ctx).expect("template renders");
        let findings = check(
            &schema,
            &config,
            &DocSectionsConfig::default(),
            name,
            &title_fm(sample_title),
            &rendered,
        );
        let unresolved: Vec<_> = findings
            .iter()
            .filter(|f| f.message.contains("cannot be resolved"))
            .collect();
        assert!(
            unresolved.is_empty(),
            "template `{name}` leaves manifest declarations unresolved: {unresolved:?}"
        );
        let missing: Vec<_> = findings
            .iter()
            .filter(|f| f.message.contains("missing required section"))
            .collect();
        assert!(
            missing.is_empty(),
            "template `{name}` does not match its manifest declarations: {missing:?}"
        );
    }
    assert!(checked > 0, "no built-in template was checked");
}

#[test]
fn required_section_pattern_matches_bracketed_heading() {
    // The changelog's `Unreleased` requirement must not depend on the
    // reference-link block at the file bottom: `## [Unreleased]` parses
    // to the plain title `Unreleased` only while a `[Unreleased]: <url>`
    // definition exists somewhere in the doc. A declared pattern makes
    // the match explicit and content-independent.
    let schema = parse_schema(
        r#"
doc_types:
  changelog:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "Unreleased"
        kind: required
        pattern: '^\[?Unreleased\]?$'
"#,
    )
    .unwrap();
    let config = ConformanceConfig::default();
    // No reference-link definitions anywhere: `[Unreleased]` is literal
    // text and the heading title is `[Unreleased]`.
    let text = "# T\n\n## [Unreleased]\n\n### Added\n\n- x\n";
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "changelog",
        &Mapping::new(),
        text,
    );
    assert!(
        !findings.iter().any(|f| f.message.contains("Unreleased")),
        "{findings:?}"
    );
    // The pattern-aware match also keeps the doc out of the backfill
    // candidate set (no false "Unreleased missing" trigger).
    assert!(!backfill_candidate(&schema, "changelog", text));
}

#[test]
fn skeleton_backfill_inserts_required_headings_without_template_prose() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    // The template skeleton with the sections a conformant doc needs.
    let template = "# {{ title }}\n\n## Summary\n\n<summary>\n\n## Context\n\n<context>\n\n## Open questions\n\n<questions>\n\n## Related\n\n- [[PREFIX-xxxx]]\n";
    let doc = "# Hello\n\n## Summary\n\nfilled\n\n## Related\n\n- [[other]]\n";
    let backfilled = backfill_missing_sections(&schema, "doc", doc, template).unwrap();
    // Context (required, missing) is inserted as a bare heading — the
    // template's placeholder prose is NEVER copied (the no-prose default).
    assert!(backfilled.contains("## Context"), "{backfilled}");
    assert!(
        !backfilled.contains("<context>"),
        "template placeholder prose must not be inserted: {backfilled}"
    );
    // Sections that exist keep their content.
    assert!(backfilled.contains("## Summary\n\nfilled"), "{backfilled}");
    assert!(backfilled.contains("## Related"), "{backfilled}");
    // Open questions (optional) is NOT backfilled.
    assert!(!backfilled.contains("Open questions"), "{backfilled}");
    // Missing sections land before Related (the canonical tail).
    assert!(
        backfilled.find("## Context").unwrap() < backfilled.find("## Related").unwrap(),
        "{backfilled}"
    );
    // Idempotent: a second pass has nothing left to backfill (None).
    let again = backfill_missing_sections(&schema, "doc", &backfilled, template);
    assert!(again.is_none(), "second pass must find nothing: {again:?}");
}

#[test]
fn strip_template_prose_removes_placeholder_prefix_and_keeps_user_content() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    // The doc's Context section is the template rendered verbatim (the
    // injected-prose residue); its Summary starts with the placeholder
    // but carries user content below it — only the template bytes go.
    let template = "# {{ title }}\n\n## Summary\n\n<summary>\n\n## Context\n\n<context>\n\n## Related\n\n- [[PREFIX-xxxx]]\n";
    let doc = "# Hello\n\n## Summary\n\n<summary>\n\nUser content stays here.\n\n## Context\n\n<context>\n\n## Related\n\n- [[other]]\n";
    let strip = strip_template_prose(&schema, "doc", doc, template).expect("residue found");
    assert_eq!(
        strip.sections,
        vec!["Summary".to_string(), "Context".to_string()],
        "{strip:?}"
    );
    assert!(
        !strip.text.contains("<context>") && !strip.text.contains("<summary>"),
        "template placeholder prose is removed: {}",
        strip.text
    );
    assert!(
        strip.text.contains("User content stays here."),
        "user content is never removed: {}",
        strip.text
    );
    assert!(
        strip.text.contains("- [[other]]"),
        "the managed Related section is never stripped: {}",
        strip.text
    );
    assert!(strip.lines_removed > 0, "{strip:?}");
    // The headings survive (the doc stays structurally conformant).
    assert!(strip.text.contains("## Summary"), "{}", strip.text);
    assert!(strip.text.contains("## Context"), "{}", strip.text);
    nask_core::parse::Document::parse(&strip.text).expect("stripped doc must parse");
}

#[test]
fn strip_template_prose_skips_managed_sections_and_pure_docs() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let template =
        "# {{ title }}\n\n## Summary\n\n<summary>\n\n## Related\n\n<!-- - [[PREFIX-xxxx]] -->\n";
    // Summary is template-verbatim, Related is managed (tool-owned): only
    // Summary is stripped, the Related placeholder comments stay.
    let doc = "# Hello\n\n## Summary\n\n<summary>\n\n## Related\n\n<!-- - [[PREFIX-xxxx]] -->\n";
    let strip = strip_template_prose(&schema, "doc", doc, template).expect("residue found");
    assert_eq!(strip.sections, vec!["Summary".to_string()], "{strip:?}");
    assert!(
        strip.text.contains("<!-- - [[PREFIX-xxxx]] -->"),
        "managed Related content is preserved: {}",
        strip.text
    );
    // Nothing is template-verbatim: no strip (None).
    let clean = "# Hello\n\n## Summary\n\nreal words\n\n## Context\n\nreal words\n\n## Related\n\n- [[other]]\n";
    assert!(
        strip_template_prose(&schema, "doc", clean, template).is_none(),
        "a doc without template residue must not be rewritten"
    );
}

#[test]
fn strip_template_prose_handles_nested_level_three_sections() {
    let schema = parse_schema(
        r#"
doc_types:
  note:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "Summary"
        level: 3
        kind: required
      - name: "Methodology"
        level: 3
        kind: required
      - name: "Related"
        kind: required
"#,
    )
    .unwrap();
    let template = "# {{ title }}\n\n### Summary\n\n<one paragraph>\n\n### Methodology\n\n<how>\n\n#### Channel table\n\n| C | W | F |\n| --- | --- | --- |\n| x | y | z |\n\n## Related\n\n<!-- stub -->\n";
    // Both level-3 sections were injected verbatim (including the nested
    // level-4 heading inside Methodology) plus a real user paragraph.
    let doc = "# Hello\n\n### Summary\n\n<one paragraph>\n\n### Methodology\n\n<how>\n\n#### Channel table\n\n| C | W | F |\n| --- | --- | --- |\n| x | y | z |\n\nUser analysis.\n\n## Related\n\n- [[other]]\n";
    let strip = strip_template_prose(&schema, "note", doc, template).expect("residue found");
    assert!(strip.sections.contains(&"Summary".to_string()), "{strip:?}");
    assert!(
        !strip.text.contains("<one paragraph>"),
        "nested-injected prose is removed: {}",
        strip.text
    );
    assert!(
        strip.text.contains("User analysis."),
        "content after the injected block stays: {}",
        strip.text
    );
    assert!(
        !strip.text.contains("#### Channel table"),
        "the nested template heading goes with its injected parent: {}",
        strip.text
    );
    assert!(
        strip.text.contains("- [[other]]"),
        "managed Related stays: {}",
        strip.text
    );
}

#[test]
fn backfill_preserves_frontmatter_and_history() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let template = "# {{ title }}\n\n## Summary\n\n<summary>\n\n## Context\n\n<context>\n\n## Related\n\n- [[PREFIX-xxxx]]\n";
    // A real nask doc: frontmatter + auto History at the end.
    let doc = "---\nid: NASK-0001\ntype: doc\ntitle: Hello\n---\n# Hello\n\n## Summary\n\nfilled\n\n## History\n\n- 2026-08-07T00:00:00Z created\n";
    let backfilled = backfill_missing_sections(&schema, "doc", doc, template).unwrap();
    // The frontmatter is byte-preserved and Context lands before History.
    assert!(
        backfilled.starts_with("---\nid: NASK-0001\ntype: doc\ntitle: Hello\n---\n"),
        "{backfilled}"
    );
    assert!(
        backfilled.find("## Context").unwrap() < backfilled.find("## History").unwrap(),
        "{backfilled}"
    );
    // The backfilled text still parses as a document.
    nask_core::parse::Document::parse(&backfilled).expect("backfilled doc must parse");
}

#[test]
fn no_sections_manifest_means_no_sections_findings() {
    let schema = parse_schema(MANIFEST_SCHEMA).unwrap();
    let config = ConformanceConfig::default();
    // Type without a sections entry: nothing to check.
    let findings = check(
        &schema,
        &config,
        &DocSectionsConfig::default(),
        "unknown-type",
        &Mapping::new(),
        "# T\n\nbody\n",
    );
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn field_type_enum_round_trips() {
    let yaml = serde_yaml::to_string(&FieldType::String).unwrap();
    assert_eq!(yaml.trim(), "string");
    let parsed: FieldType = serde_yaml::from_str("list").unwrap();
    assert_eq!(parsed, FieldType::List);
    // The manifest's `kind` and `field_type` parse from the sample.
    let parsed = parse_schema(MANIFEST_SCHEMA).unwrap();
    let doc = &parsed.doc_types["doc"];
    assert_eq!(doc.fields["status"].kind, FieldKind::Mandatory);
    assert_eq!(doc.fields["status"].field_type, Some(FieldType::String));
    assert_eq!(doc.fields["score"].field_type, Some(FieldType::Int));
    assert_eq!(doc.sections.len(), 5);
}

// ---------------------------------------------------------------------------
// Templated section names (T1)
// ---------------------------------------------------------------------------

const TEMPLATED_SCHEMA: &str = r#"
doc_types:
  readme:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "What {{ title }} is"
        kind: required
      - name: "Summary"
        kind: required
"#;

fn title_fm(title: &str) -> Mapping {
    fm(&[("title", Value::String(title.to_string()))])
}

fn sections_of(
    findings: &[nask_core::conformance::ConformanceFinding],
) -> Vec<&nask_core::conformance::ConformanceFinding> {
    findings.iter().filter(|f| f.rule == "SECTIONS").collect()
}

#[test]
fn templated_section_matches_case_markdown_and_newline_titles() {
    let schema = parse_schema(TEMPLATED_SCHEMA).unwrap();
    let config = ConformanceConfig::default();
    let doc_sections = DocSectionsConfig::default();
    let cases = [
        ("Acme", "## What Acme is"),
        ("ACME", "## what acme IS"),
        ("**Acme**", "## What Acme is"),
        ("Acme\nCorp", "## What Acme Corp is"),
    ];
    for (title, heading) in cases {
        let text = format!("# {title}\n\n{heading}\n\ncontent\n\n## Summary\n\ncontent\n");
        let findings = check(
            &schema,
            &config,
            &doc_sections,
            "readme",
            &title_fm(title),
            &text,
        );
        assert!(
            sections_of(&findings).is_empty(),
            "title {title:?} should match heading {heading:?}: {findings:?}"
        );
    }

    // A miss names both the declaration and the rendered heading.
    let text = "# Acme\n\n## What Other is\n\ncontent\n\n## Summary\n\ncontent\n";
    let findings = check(
        &schema,
        &config,
        &doc_sections,
        "readme",
        &title_fm("Acme"),
        text,
    );
    let sections = sections_of(&findings);
    assert_eq!(sections.len(), 1, "{findings:?}");
    assert!(
        sections[0].message.starts_with("missing required section:"),
        "{sections:?}"
    );
    assert!(
        sections[0].message.contains("What {{ title }} is"),
        "names the declaration: {sections:?}"
    );
    assert!(
        sections[0].message.contains("What Acme is"),
        "names the rendered heading: {sections:?}"
    );
}

#[test]
fn unresolved_templated_section_yields_one_resolution_finding() {
    let schema = parse_schema(TEMPLATED_SCHEMA).unwrap();
    let doc_sections = DocSectionsConfig::default();
    let text = "# T\n\n## Summary\n\ncontent\n";

    // Missing title.
    let findings = check(
        &schema,
        &ConformanceConfig::default(),
        &doc_sections,
        "readme",
        &Mapping::new(),
        text,
    );
    let sections = sections_of(&findings);
    assert_eq!(sections.len(), 1, "exactly one finding: {findings:?}");
    assert_eq!(sections[0].severity, Severity::Error);
    assert_eq!(
        sections[0].message,
        "section \"What {{ title }} is\" cannot be resolved: the document has no title"
    );
    assert!(!sections[0].message.contains("missing required section"));

    // Empty/whitespace title.
    let findings = check(
        &schema,
        &ConformanceConfig::default(),
        &doc_sections,
        "readme",
        &title_fm("   "),
        text,
    );
    let sections = sections_of(&findings);
    assert_eq!(sections.len(), 1, "{findings:?}");
    assert_eq!(
        sections[0].message,
        "section \"What {{ title }} is\" cannot be resolved: the document title is empty"
    );

    // Rendered heading empty while the title is present.
    let empty_schema = parse_schema(
        r#"
doc_types:
  readme:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "{% if false %}What {{ title }} is{% endif %}"
        kind: required
      - name: "Summary"
        kind: required
"#,
    )
    .unwrap();
    let findings = check(
        &empty_schema,
        &ConformanceConfig::default(),
        &doc_sections,
        "readme",
        &title_fm("Acme"),
        text,
    );
    let sections = sections_of(&findings);
    assert_eq!(sections.len(), 1, "{findings:?}");
    assert!(
        sections[0]
            .message
            .ends_with("cannot be resolved: the rendered heading is empty"),
        "{sections:?}"
    );

    // Configured severity applies to the resolution finding.
    let warn = ConformanceConfig {
        sections: RuleSeverity::Warn,
        ..Default::default()
    };
    let findings = check(
        &schema,
        &warn,
        &doc_sections,
        "readme",
        &Mapping::new(),
        text,
    );
    assert_eq!(sections_of(&findings)[0].severity, Severity::Warning);
    let silent = ConformanceConfig {
        sections: RuleSeverity::Silent,
        ..Default::default()
    };
    let findings = check(
        &schema,
        &silent,
        &doc_sections,
        "readme",
        &Mapping::new(),
        text,
    );
    assert!(sections_of(&findings).is_empty(), "{findings:?}");
}

#[test]
fn strict_coverage_suppresses_extra_findings_at_unresolved_level() {
    let schema = parse_schema(TEMPLATED_SCHEMA).unwrap();
    let strict = ConformanceConfig {
        strict: true,
        ..Default::default()
    };
    let doc_sections = DocSectionsConfig::default();

    // Resolved: the templated heading covers its level; an extra is flagged.
    let text = "# Acme\n\n## What Acme is\n\nx\n\n## Summary\n\ny\n\n## Extra\n\nz\n";
    let findings = check(
        &schema,
        &strict,
        &doc_sections,
        "readme",
        &title_fm("Acme"),
        text,
    );
    let extra: Vec<_> = sections_of(&findings)
        .into_iter()
        .filter(|f| f.message.contains("extra section"))
        .collect();
    assert_eq!(extra.len(), 1, "{findings:?}");
    assert!(extra[0].message.contains("Extra"), "{findings:?}");

    // Unresolved at level 2: no extra-section wall, one resolution finding.
    let text = "# T\n\n## Summary\n\nx\n\n## Random\n\ny\n";
    let findings = check(
        &schema,
        &strict,
        &doc_sections,
        "readme",
        &Mapping::new(),
        text,
    );
    let sections = sections_of(&findings);
    assert_eq!(sections.len(), 1, "{findings:?}");
    assert!(sections[0].message.contains("cannot be resolved"));
}

#[test]
fn templated_backfill_writes_concrete_single_line_heading_in_order() {
    let schema = parse_schema(TEMPLATED_SCHEMA).unwrap();
    let template = "# {{ title }}\n\n## What {{ title }} is\n\n<what>\n\n## Summary\n\n<summary>\n";
    let doc = "---\ntitle: \"Acme\nCorp\"\n---\n# Acme Corp\n\n## Summary\n\nfilled\n";
    assert!(backfill_candidate(&schema, "readme", doc));
    let backfilled = backfill_missing_sections(&schema, "readme", doc, template)
        .expect("templated required section backfilled");
    assert!(backfilled.contains("## What Acme Corp is"), "{backfilled}");
    assert!(
        !backfilled.contains("## What Acme\nCorp is"),
        "heading must be single-line: {backfilled}"
    );
    assert!(
        !backfilled.contains("<what>"),
        "template prose must not be copied: {backfilled}"
    );
    // Idempotent afterwards.
    assert!(!backfill_candidate(&schema, "readme", &backfilled));
    assert!(backfill_missing_sections(&schema, "readme", &backfilled, template).is_none());

    // Unresolved templated declaration: never a backfill candidate.
    let unresolved = "---\nid: X\n---\n# T\n\n## Summary\n\nfilled\n";
    assert!(!backfill_candidate(&schema, "readme", unresolved));
    assert!(backfill_missing_sections(&schema, "readme", unresolved, template).is_none());
}

#[test]
fn strip_template_prose_resolves_templated_sections() {
    let schema = parse_schema(TEMPLATED_SCHEMA).unwrap();
    let template = "# {{ title }}\n\n## What {{ title }} is\n\n<what>\n\n## Summary\n\n<summary>\n";
    let doc = "---\ntitle: Acme\n---\n# Acme\n\n## What Acme is\n\n<what>\n\nUser content.\n\n## Summary\n\n<summary>\n";
    let strip = strip_template_prose(&schema, "readme", doc, template).expect("residue found");
    assert!(
        !strip.text.contains("<what>"),
        "templated section prose stripped: {}",
        strip.text
    );
    assert!(strip.text.contains("User content."), "{}", strip.text);
    assert!(
        strip.sections.contains(&"What Acme is".to_string()),
        "{strip:?}"
    );

    // Missing title: the templated declaration cannot resolve, nothing stripped.
    let unresolved = "---\nid: X\n---\n# T\n\n## What T is\n\n<what>\n\n## Summary\n\n<summary>\n";
    assert!(strip_template_prose(&schema, "readme", unresolved, template).is_none());
}

#[test]
fn templated_section_keeps_literal_markdown_from_inline_code_and_escapes() {
    let schema = parse_schema(TEMPLATED_SCHEMA).unwrap();
    let config = ConformanceConfig::default();
    let doc_sections = DocSectionsConfig::default();

    // Inline-code title: the parsed heading title is already plain text
    // (`What Using __init__ method is`); comparing it must not re-parse
    // `__init__` as emphasis.
    let title = "Using `__init__` method";
    let body = "---\ntitle: \"Using `__init__` method\"\n---\n\n# Using `__init__` method\n\n## What Using `__init__` method is\n\ncontent\n\n## Summary\n\ncontent\n";
    let findings = check(
        &schema,
        &config,
        &doc_sections,
        "readme",
        &title_fm(title),
        body,
    );
    assert!(
        sections_of(&findings).is_empty(),
        "inline-code title must match its heading: {findings:?}"
    );

    // Escaped literal Markdown in the title matches the heading whose
    // plain title keeps the literal asterisks.
    let title = "\\*Acme\\*";
    let body = "# \\*Acme\\*\n\n## What \\*Acme\\* is\n\ncontent\n\n## Summary\n\ncontent\n";
    let findings = check(
        &schema,
        &config,
        &doc_sections,
        "readme",
        &title_fm(title),
        body,
    );
    assert!(
        sections_of(&findings).is_empty(),
        "escaped-markup title must match its heading: {findings:?}"
    );
}

#[test]
fn templated_backfill_with_inline_code_title_is_idempotent() {
    let schema = parse_schema(TEMPLATED_SCHEMA).unwrap();
    let template = "# {{ title }}\n\n## What {{ title }} is\n\n<what>\n\n## Summary\n\n<summary>\n";
    let doc = "---\ntitle: \"Using `__init__` method\"\n---\n# Using `__init__` method\n\n## Summary\n\nfilled\n";
    assert!(backfill_candidate(&schema, "readme", doc));
    let first = backfill_missing_sections(&schema, "readme", doc, template)
        .expect("first pass inserts the templated heading");
    assert!(
        first.contains("## What Using `__init__` method is"),
        "{first}"
    );
    assert!(
        !backfill_candidate(&schema, "readme", &first),
        "first pass satisfies the declaration"
    );
    assert!(
        backfill_missing_sections(&schema, "readme", &first, template).is_none(),
        "second pass inserts nothing"
    );
}

// ---------------------------------------------------------------------------
// Readme default skeleton (T2)
// ---------------------------------------------------------------------------

const README_DECLARED_SECTIONS: &[&str] = &[
    "What {{ title }} is",
    "Highlights",
    "Quick start",
    "Documentation",
    "Feedback and participation",
    "Status",
    "Support",
    "Licence",
];

fn readme_body(title: &str, licence_heading: &str) -> String {
    format!(
        "# {title}\n\n\
         ## What {title} is\n\nabout\n\n\
         ## Highlights\n\n- one\n\n\
         ## Quick start\n\nrun\n\n\
         ## Documentation\n\ndocs\n\n\
         ## Feedback and participation\n\nfeedback\n\n\
         ## Status\n\nactive\n\n\
         ## {licence_heading}\n\nlicence\n"
    )
}

#[test]
fn builtin_readme_manifest_declares_seven_required_sections_and_optional_support() {
    let schema = parse_schema(nask_core::resources::DEFAULT_SCHEMA_YAML).unwrap();
    let readme = &schema.doc_types["readme"];
    let names: Vec<&str> = readme.sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, README_DECLARED_SECTIONS);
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
    for section in &readme.sections[..7] {
        assert_eq!(section.pattern, None, "{}", section.name);
    }
    assert!(
        !names.contains(&"Related"),
        "Related stays undeclared but managed"
    );
}

#[test]
fn readme_template_renders_h1_and_declared_sections_in_order() {
    let schema = parse_schema(nask_core::resources::DEFAULT_SCHEMA_YAML).unwrap();
    let config = ConformanceConfig::default();
    let (_, source) = nask_core::template::BUILTIN_TEMPLATES
        .iter()
        .find(|(name, _)| *name == "readme")
        .expect("readme template");
    for title in ["acme", "nask"] {
        let ctx = nask_core::template::ctx_for(title, "NASK-0000", "2026-01-01T00:00:00Z");
        let rendered = nask_core::template::render(source, &ctx).expect("template renders");
        let document = nask_core::parse::Document::parse(&rendered).expect("rendered doc parses");
        let headings: Vec<(u8, String)> = nask_core::parse::flat_headings(&document.body)
            .into_iter()
            .map(|heading| (heading.level, heading.title))
            .collect();
        assert_eq!(
            headings.first(),
            Some(&(1, title.to_string())),
            "H1 renders the title: {rendered}"
        );
        let h2s: Vec<String> = headings
            .iter()
            .filter(|(level, _)| *level == 2)
            .map(|(_, title)| title.clone())
            .collect();
        let expected = vec![
            format!("What {title} is"),
            "Highlights".to_string(),
            "Quick start".to_string(),
            "Documentation".to_string(),
            "Feedback and participation".to_string(),
            "Status".to_string(),
            "Support".to_string(),
            "Licence".to_string(),
        ];
        assert_eq!(h2s, expected, "rendered readme headings: {rendered}");
        for old in [
            "What this contains",
            "Features",
            "Usage",
            "Configuration",
            "Key concepts",
            "Contributing",
            "License",
            "Project status",
            "Related",
        ] {
            assert!(
                !h2s.iter().any(|heading| heading == old),
                "old readme section {old:?} must be gone: {h2s:?}"
            );
        }
        let findings = check(
            &schema,
            &config,
            &DocSectionsConfig::default(),
            "readme",
            &title_fm(title),
            &rendered,
        );
        assert!(
            sections_of(&findings).is_empty(),
            "rendered readme template must be conformant for {title}: {findings:?}"
        );
    }
}

#[test]
fn readme_template_is_strict_clean_for_sample_titles() {
    let schema = parse_schema(nask_core::resources::DEFAULT_SCHEMA_YAML).unwrap();
    let strict = ConformanceConfig {
        strict: true,
        ..Default::default()
    };
    let (_, source) = nask_core::template::BUILTIN_TEMPLATES
        .iter()
        .find(|(name, _)| *name == "readme")
        .expect("readme template");
    for title in ["acme", "nask"] {
        let ctx = nask_core::template::ctx_for(title, "NASK-0000", "2026-01-01T00:00:00Z");
        let rendered = nask_core::template::render(source, &ctx).expect("template renders");
        let findings = check(
            &schema,
            &strict,
            &DocSectionsConfig::default(),
            "readme",
            &title_fm(title),
            &rendered,
        );
        assert!(
            sections_of(&findings).is_empty(),
            "strict readme render for {title} must be clean: {findings:?}"
        );
    }
}

#[test]
fn readme_licence_pattern_accepts_both_spellings_and_rejects_other_headings() {
    let schema = parse_schema(nask_core::resources::DEFAULT_SCHEMA_YAML).unwrap();
    let config = ConformanceConfig::default();
    let doc_sections = DocSectionsConfig::default();
    for heading in ["Licence", "License", "licence", "LICENSE"] {
        let text = readme_body("acme", heading);
        let findings = check(
            &schema,
            &config,
            &doc_sections,
            "readme",
            &title_fm("acme"),
            &text,
        );
        assert!(
            sections_of(&findings).is_empty(),
            "{heading} must satisfy the licence declaration: {findings:?}"
        );
    }
    for heading in ["Licensed", "Licence notice", "Licenses"] {
        let text = readme_body("acme", heading);
        let findings = check(
            &schema,
            &config,
            &doc_sections,
            "readme",
            &title_fm("acme"),
            &text,
        );
        let sections = sections_of(&findings);
        assert_eq!(
            sections.len(),
            1,
            "{heading} must produce one finding: {findings:?}"
        );
        assert!(
            sections[0].message.contains("missing required section")
                && sections[0].message.contains("Licence"),
            "{sections:?}"
        );
    }
}

#[test]
fn readme_missing_title_yields_one_resolution_finding() {
    let schema = parse_schema(nask_core::resources::DEFAULT_SCHEMA_YAML).unwrap();
    let text = readme_body("acme", "Licence");
    let findings = check(
        &schema,
        &ConformanceConfig::default(),
        &DocSectionsConfig::default(),
        "readme",
        &Mapping::new(),
        &text,
    );
    let sections = sections_of(&findings);
    assert_eq!(sections.len(), 1, "exactly one finding: {findings:?}");
    assert_eq!(
        sections[0].message,
        "section \"What {{ title }} is\" cannot be resolved: the document has no title"
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "the five variant heading inventories are one acceptance table; splitting would separate each template from its expected headings"
)]
#[test]
fn readme_variant_templates_keep_their_headings_unchanged() {
    let sample_title = "Acme";
    let ctx = nask_core::template::ctx_for(sample_title, "NASK-0000", "2026-01-01T00:00:00Z");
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
    for (name, headings) in expected {
        let (_, source) = nask_core::template::BUILTIN_TEMPLATES
            .iter()
            .find(|(template_name, _)| template_name == name)
            .unwrap_or_else(|| panic!("missing variant template {name}"));
        let rendered = nask_core::template::render(source, &ctx).expect("template renders");
        let document = nask_core::parse::Document::parse(&rendered).expect("doc parses");
        let h2s: Vec<String> = nask_core::parse::flat_headings(&document.body)
            .into_iter()
            .filter(|heading| heading.level == 2)
            .map(|heading| heading.title)
            .collect();
        assert_eq!(
            h2s,
            headings
                .iter()
                .map(|heading| (*heading).to_string())
                .collect::<Vec<_>>(),
            "variant template {name} must stay unchanged"
        );
        assert!(
            rendered.contains("# Acme"),
            "variant template {name} keeps its H1 title"
        );
    }
}

#[test]
fn check_spec_with_resolves_a_templated_section_from_an_explicit_title() {
    let schema = parse_schema(
        r#"
doc_types:
  article:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "What {{ title }} is"
        kind: required
      - name: "Summary"
        kind: required
"#,
    )
    .unwrap();
    let spec = &schema.doc_types["article"];
    let config = ConformanceConfig::default();
    let doc_sections = DocSectionsConfig::default();
    let frontmatter = fm(&[("title", Value::String("Ignored".to_string()))]);
    let text = "# Roadmap\n\n## What Roadmap is\n\ns.\n\n## Summary\n\ns.\n";

    let findings = nask_core::conformance::check_spec_with(
        spec,
        &config,
        &doc_sections,
        "article",
        &frontmatter,
        text,
        nask_core::conformance::SpecScope {
            title: nask_core::schema::TitleContext::from_title(Some("Roadmap")),
            owns_managed_sections: false,
        },
    );
    assert!(findings.is_empty(), "{findings:?}");

    // The docs-tree default still resolves from the frontmatter title.
    let findings = check(
        &schema,
        &config,
        &doc_sections,
        "article",
        &frontmatter,
        text,
    );
    assert!(
        findings.iter().any(|finding| finding.rule == "SECTIONS"
            && finding.message.contains("renders to `What Ignored is`")),
        "{findings:?}"
    );
}

#[test]
fn check_spec_with_managed_section_scope_controls_the_strict_exemption() {
    let schema = parse_schema(
        r#"
doc_types:
  article:
    fields:
      title:
        kind: mandatory
    sections:
      - name: "Summary"
        kind: required
      - name: "Details"
        kind: required
"#,
    )
    .unwrap();
    let spec = &schema.doc_types["article"];
    let config = ConformanceConfig {
        strict: true,
        ..ConformanceConfig::default()
    };
    let doc_sections = DocSectionsConfig::default();
    let frontmatter = fm(&[("title", Value::String("Article".to_string()))]);
    let text = "# Article\n\n## Summary\n\ns.\n\n## Details\n\nd.\n\n## History\n\n- h\n\n## \
                Comments\n\nnote\n\n## Related\n\n- r\n";

    let registered = nask_core::conformance::check_spec_with(
        spec,
        &config,
        &doc_sections,
        "article",
        &frontmatter,
        text,
        nask_core::conformance::SpecScope {
            title: nask_core::schema::TitleContext::from_title(Some("Article")),
            owns_managed_sections: false,
        },
    );
    for section in ["History", "Comments", "Related"] {
        assert!(
            registered.iter().any(|finding| finding.rule == "SECTIONS"
                && finding
                    .message
                    .contains(&format!("extra section `{section}`"))),
            "a registered target owns no managed section: {registered:?}"
        );
    }

    let docs_tree = check(
        &schema,
        &config,
        &doc_sections,
        "article",
        &frontmatter,
        text,
    );
    for section in ["History", "Comments", "Related"] {
        assert!(
            docs_tree.iter().all(|finding| !(finding.rule == "SECTIONS"
                && finding
                    .message
                    .contains(&format!("extra section `{section}`")))),
            "a docs-tree doc keeps the strict exemption: {docs_tree:?}"
        );
    }
}
