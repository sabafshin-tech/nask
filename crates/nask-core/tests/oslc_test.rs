// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The OSLC-CM vocabulary: the nask-status → standard-state mapping, the
//! six derived state predicates, and the nask-type → standard-class
//! mapping.
//!
//! The mapping and the derivation are one table: each predicate is true
//! exactly when the issue's status maps to that standard state (or one of
//! its refinements), so the standard's own constraint
//! (`inProgress ⇒ ¬fixed ∧ ¬closed`) holds for every status by
//! construction. The mapping is declared in the vault config
//! (`status_oslc_state`), pinned to the core table.
//!
//! The type side is the same discipline: every built-in nask type either
//! carries one of the standard's classes or is a declared extension (the
//! standard has no container or leaf class), and the class is derived
//! from the type name, never stored.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::PathBuf;

use nask_core::config;
use nask_core::issue::{ALL_STATUSES, Issue, IssueStatus, Priority};
use nask_core::oslc::{
    BUILT_IN_TYPE_CLASSES, OslcState, OslcTypeClass, StatePredicate, StatePredicates, type_class,
};
use nask_core::vault::Vault;

/// The six booleans in the predicate order `[closed, inProgress, fixed,
/// reviewed, verified, approved]`.
// The six parameters are the standard's six predicate names — naming
// them keeps the table below readable as the declaration it mirrors.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "the six parameters are the standard's predicate names, mirroring the table"
)]
const fn preds(
    closed: bool,
    in_progress: bool,
    fixed: bool,
    reviewed: bool,
    verified: bool,
    approved: bool,
) -> StatePredicates {
    StatePredicates {
        closed,
        in_progress,
        fixed,
        reviewed,
        verified,
        approved,
    }
}

/// The declared mapping and derived rows, one per status:
/// `(status, standard state, predicates)`.
const TABLE: &[(IssueStatus, Option<OslcState>, StatePredicates)] = &[
    (
        IssueStatus::Open,
        None,
        preds(false, false, false, false, false, false),
    ),
    (
        IssueStatus::InProgress,
        Some(OslcState::Inprogress),
        preds(false, true, false, false, false, false),
    ),
    (
        IssueStatus::Review,
        Some(OslcState::Reviewed),
        preds(false, false, false, true, false, false),
    ),
    (
        IssueStatus::NeedsChanges,
        Some(OslcState::Reviewed),
        preds(false, false, false, true, false, false),
    ),
    (
        IssueStatus::Fix,
        Some(OslcState::Fixed),
        preds(false, false, true, false, false, false),
    ),
    (
        IssueStatus::ReReview,
        Some(OslcState::Reviewed),
        preds(false, false, false, true, false, false),
    ),
    (
        IssueStatus::Integrate,
        Some(OslcState::Approved),
        preds(false, false, false, false, false, true),
    ),
    (
        IssueStatus::Blocked,
        None,
        preds(false, false, false, false, false, false),
    ),
    (
        IssueStatus::Deferred,
        None,
        preds(false, false, false, false, false, false),
    ),
    (
        IssueStatus::Closed,
        Some(OslcState::Closed),
        preds(true, false, false, false, false, false),
    ),
];

#[test]
fn every_status_carries_the_declared_oslc_state() {
    for (status, expected, _) in TABLE {
        assert_eq!(
            status.oslc_state(),
            *expected,
            "the declared mapping of {status} drifted"
        );
    }
    // The table covers the whole status set.
    assert_eq!(TABLE.len(), nask_core::issue::ALL_STATUSES.len());
    for status in nask_core::issue::ALL_STATUSES {
        assert!(
            TABLE.iter().any(|(candidate, _, _)| candidate == status),
            "the table must cover {status}"
        );
    }
}

#[test]
fn every_predicate_row_derives_from_status() {
    for (status, _, expected) in TABLE {
        assert_eq!(
            status.state_predicates(),
            *expected,
            "the derived predicates of {status} drifted"
        );
    }
}

#[test]
fn inprogress_excludes_fixed_and_closed_across_the_whole_status_set() {
    // The standard's own constraint (`oslc_cm:inProgress` true ⇒
    // `oslc_cm:fixed` and `oslc_cm:closed` false) is the derivation's
    // fixture: it holds for every status, not only the mapped one.
    for status in nask_core::issue::ALL_STATUSES {
        let predicates = status.state_predicates();
        assert!(
            !(predicates.in_progress && (predicates.fixed || predicates.closed)),
            "inProgress must exclude fixed and closed (violated by {status})"
        );
    }

    // The named fixture: `in_progress` is the inProgress row and neither
    // fixed nor closed.
    let fixture = IssueStatus::InProgress.state_predicates();
    assert!(fixture.in_progress);
    assert!(!fixture.fixed);
    assert!(!fixture.closed);
}

#[test]
fn verified_has_no_nask_counterpart() {
    for status in nask_core::issue::ALL_STATUSES {
        assert!(
            !status.state_predicates().verified,
            "no nask status is oslc_cm:Verified — {status} must not claim it"
        );
        assert_ne!(
            status.oslc_state(),
            Some(OslcState::Verified),
            "{status} must not map to the unclaimed Verified individual"
        );
    }
}

#[test]
fn every_standard_individual_and_predicate_is_declared() {
    let states: Vec<&str> = OslcState::ALL.iter().map(|state| state.as_str()).collect();
    assert_eq!(
        states,
        [
            "Closed",
            "Inprogress",
            "Fixed",
            "Approved",
            "Reviewed",
            "Verified"
        ],
        "the standard's whole individual set is declared"
    );
    let wire: Vec<&str> = StatePredicate::ALL
        .iter()
        .map(|predicate| predicate.wire_name())
        .collect();
    assert_eq!(
        wire,
        [
            "closed",
            "inProgress",
            "fixed",
            "reviewed",
            "verified",
            "approved"
        ],
        "the standard's predicate names are the wire names"
    );
    // Every predicate round-trips through its wire name.
    for predicate in StatePredicate::ALL {
        assert_eq!(
            StatePredicate::from_wire(predicate.wire_name()),
            Some(predicate)
        );
    }
    assert_eq!(StatePredicate::from_wire("done"), None);
}

/// A minimal renderable issue of `kind` in `status`.
fn issue_fixture(kind: &str, status: IssueStatus) -> Issue {
    Issue {
        id: "NASK-zz99".to_string(),
        title: "Predicate fixture".to_string(),
        r#type: kind.to_string(),
        parent: None,
        status,
        priority: Priority::PriorityUnassigned,
        labels: vec![],
        created_at: "2026-08-01T10:00:00Z".to_string(),
        updated_at: "2026-08-01T10:00:00Z".to_string(),
        body: "Body.".to_string(),
        history: vec![],
        subtasks: vec![],
        related_issues: vec![],
        supersedes: vec![],
        superseded_by: vec![],
        comments: vec![],
        project: None,
        slug: String::new(),
        linked_commits: None,
        extra: serde_yaml::Mapping::new(),
    }
}

/// The frontmatter keys of a rendered issue.
fn frontmatter_keys(issue: &Issue) -> Vec<String> {
    let rendered = nask_core::issue::render_issue(issue);
    let frontmatter = rendered
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map(|(frontmatter, _)| frontmatter.to_string())
        .expect("the rendered issue carries a frontmatter block");
    frontmatter
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(key, _)| key.trim().to_string())
        .collect()
}

#[test]
fn predicates_are_not_frontmatter() {
    // `status` is the only stored lifecycle field: the predicates are
    // computed and never render into the issue frontmatter.
    let keys = frontmatter_keys(&issue_fixture("task", IssueStatus::Fix));
    for predicate in StatePredicate::ALL {
        assert!(
            !keys.iter().any(|key| key == predicate.wire_name()),
            "{} must never be stored in the frontmatter: {keys:?}",
            predicate.wire_name()
        );
    }
    assert!(
        keys.iter().any(|key| key == "status"),
        "status is the stored field: {keys:?}"
    );
}

#[test]
fn predicate_lookup_reads_the_same_row() {
    for (status, _, expected) in TABLE {
        for predicate in StatePredicate::ALL {
            assert_eq!(
                predicate.holds(*status),
                expected.get(predicate),
                "{} lookup on {status} must match the derived row",
                predicate.wire_name()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The type classes: the nask-type → standard-class mapping.
// ---------------------------------------------------------------------------

/// The declared type-class rows, in the built-in map's order:
/// `(nask type, standard class)`.
const TYPE_TABLE: &[(&str, Option<OslcTypeClass>)] = &[
    ("task", Some(OslcTypeClass::Task)),
    ("bug", Some(OslcTypeClass::Defect)),
    ("feature", Some(OslcTypeClass::Enhancement)),
    ("sub-issue", None),
    ("epic", None),
];

#[test]
fn every_built_in_type_maps_to_a_class_or_is_a_declared_extension() {
    // The independent source: the built-in default type map a keyless
    // vault falls back to. The class mapping must cover exactly its
    // types — no more (the standard has classes no nask type maps onto),
    // no fewer (a built-in type may not be left unclassified).
    let machine = nask_core::workflow::TypeMachine::default();
    let mut mapped: Vec<&str> = BUILT_IN_TYPE_CLASSES
        .iter()
        .map(|(name, _)| *name)
        .collect();
    let mut declared: Vec<&str> = machine.types.keys().map(String::as_str).collect();
    mapped.sort_unstable();
    declared.sort_unstable();
    assert_eq!(
        mapped, declared,
        "the class mapping must cover exactly the built-in type map"
    );

    for (name, expected) in TYPE_TABLE {
        assert_eq!(
            type_class(name),
            *expected,
            "the declared class of {name} drifted"
        );
    }
}

#[test]
fn bug_feature_and_task_carry_the_standard_classes() {
    assert_eq!(type_class("bug"), Some(OslcTypeClass::Defect));
    assert_eq!(type_class("feature"), Some(OslcTypeClass::Enhancement));
    assert_eq!(type_class("task"), Some(OslcTypeClass::Task));
}

#[test]
fn epic_and_sub_issue_are_extensions_with_no_standard_class() {
    // The standard has no container class for `epic` and no leaf class
    // for `sub-issue`; both are real built-in types, so their rows are
    // declared extensions rather than gaps.
    for name in ["epic", "sub-issue"] {
        assert!(
            BUILT_IN_TYPE_CLASSES
                .iter()
                .any(|(declared, _)| *declared == name),
            "{name} must be a declared row"
        );
        assert_eq!(type_class(name), None, "{name} must be an extension");
    }
    // A vault-declared custom type is an extension by the same rule.
    assert_eq!(type_class("story"), None);
}

#[test]
fn the_class_set_is_the_three_mapped_classes() {
    let names: Vec<&str> = OslcTypeClass::ALL
        .iter()
        .map(|class| class.as_str())
        .collect();
    assert_eq!(
        names,
        ["Defect", "Enhancement", "Task"],
        "the standard classes nask maps onto"
    );
    // `oslc_cm:ReviewTask` and `oslc_cm:ChangeNotice` have no nask type:
    // nask expresses review as a state, not a type.
    for absent in ["ReviewTask", "ChangeNotice"] {
        assert!(
            !names.contains(&absent),
            "{absent} must not be mapped: no nask type carries it"
        );
    }
}

#[test]
fn the_class_is_derived_from_the_type_name_and_never_stored() {
    // `type` is the only stored kind field: the standard class is
    // derived from the type name and never renders into the frontmatter.
    let keys = frontmatter_keys(&issue_fixture("bug", IssueStatus::Open));
    assert!(
        keys.iter().any(|key| key == "type"),
        "type is the stored kind field: {keys:?}"
    );
    for key in &keys {
        assert!(
            !key.contains("rdf") && !key.contains("oslc"),
            "{key} must never be stored: the class is derived, not stored"
        );
    }
}

// ---------------------------------------------------------------------------
// The config declaration (`status_oslc_state`): the mapping is declared
// in the vault config and pinned to this module's table.
// ---------------------------------------------------------------------------

/// A fresh temp vault with the minimal init config.
fn temp_vault(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nask-oslc-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "TEST").unwrap();
    dir
}

/// The workspace root: `crates/nask-core/../../`.
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

/// The declared block the tests write into a candidate config.
const DECLARATION: &str = "status_oslc_state:\n  in_progress: Inprogress\n  fix: Fixed\n  integrate: Approved\n  closed: Closed\n  review: Reviewed\n  re_review: Reviewed\n  needs_changes: Reviewed\n";

#[test]
fn the_vault_config_declares_the_core_mapping_exactly() {
    // The machine-readable declaration lives in `.nask/nask.yaml` and is
    // complete: every status with a standard super-state is declared with
    // the core's individual, and the pure extensions are absent.
    let text = fs::read_to_string(workspace_root().join(".nask/nask.yaml"))
        .expect("the workspace vault config is readable");
    let mapping: serde_yaml::Mapping = serde_yaml::from_str(&text).unwrap();
    let declared = mapping
        .get(serde_yaml::Value::String("status_oslc_state".to_string()))
        .and_then(serde_yaml::Value::as_mapping)
        .expect("the vault declares status_oslc_state");
    let declared: Vec<(String, String)> = declared
        .iter()
        .map(|(key, value)| {
            (
                key.as_str().unwrap().to_string(),
                value.as_str().unwrap().to_string(),
            )
        })
        .collect();
    let expected: Vec<(String, String)> = ALL_STATUSES
        .iter()
        .filter_map(|status| {
            status
                .oslc_state()
                .map(|state| (status.to_string(), state.to_string()))
        })
        .collect();
    let mut declared = declared;
    declared.sort();
    let mut expected = expected;
    expected.sort();
    assert_eq!(
        declared, expected,
        "the vault's status_oslc_state declaration must mirror the core mapping"
    );
}

#[test]
fn the_declaration_matching_the_core_passes_the_config_check() {
    let root = temp_vault("declaration-ok");
    let vault = Vault::discover(&root).unwrap();
    let findings = config::validate_text(&vault, DECLARATION, &[]);
    assert!(
        !findings
            .iter()
            .any(|finding| finding.starts_with("status_oslc_state")),
        "the exact declaration must load: {findings:?}"
    );
}

#[test]
fn a_divergent_declaration_is_refused_loudly() {
    let root = temp_vault("declaration-divergent");
    let vault = Vault::discover(&root).unwrap();
    let candidate = DECLARATION.replace("fix: Fixed", "fix: Reviewed");
    let findings = config::validate_text(&vault, &candidate, &[]);
    assert!(
        findings
            .iter()
            .any(|finding| finding.starts_with("status_oslc_state") && finding.contains("fix")),
        "a divergent value must be refused naming the key: {findings:?}"
    );
}

#[test]
fn an_unknown_status_in_the_declaration_is_refused_loudly() {
    let root = temp_vault("declaration-unknown");
    let vault = Vault::discover(&root).unwrap();
    let candidate = format!("{DECLARATION}  triage: Fixed\n");
    let findings = config::validate_text(&vault, &candidate, &[]);
    assert!(
        findings
            .iter()
            .any(|finding| finding.starts_with("status_oslc_state") && finding.contains("triage")),
        "an unknown status must be refused naming it: {findings:?}"
    );
}

#[test]
fn a_partial_declaration_is_refused_loudly() {
    let root = temp_vault("declaration-partial");
    let vault = Vault::discover(&root).unwrap();
    let findings = config::validate_text(&vault, "status_oslc_state:\n  fix: Fixed\n", &[]);
    assert!(
        findings
            .iter()
            .any(|finding| finding.starts_with("status_oslc_state")),
        "an incomplete declaration must be refused: {findings:?}"
    );
}

#[test]
fn predicate_names_are_reserved_issue_field_names() {
    // A declared issue field named after a predicate would shadow the
    // built-in DSL field; the declaration is refused loudly instead.
    let root = temp_vault("reserved-dsl");
    let vault = Vault::discover(&root).unwrap();
    for predicate in StatePredicate::ALL {
        let candidate = format!(
            "issue_fields:\n  {}:\n    kind: optional\n",
            predicate.wire_name()
        );
        let findings = config::validate_text(&vault, &candidate, &[]);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains(predicate.wire_name())
                    && finding.contains("not overridable")),
            "{} must be a reserved DSL field name: {findings:?}",
            predicate.wire_name()
        );
    }
}
