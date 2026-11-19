// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Unit tests for `crate::params`, sibling-file co-located:
//! `#[cfg(test)] mod tests;` in `params.rs` points here, so the
//! source body carries no test code (privacy via `use super::*`).
#![allow(clippy::unwrap_used, clippy::expect_used)] // tests unwrap freely

use super::*;

fn base_params() -> DocLinkAddParams {
    DocLinkAddParams {
        id: "abc123".to_string(),
        expect_version: Some("deadbeef".to_string()),
        label: "label".to_string(),
        uri: "https://example.com".to_string(),
        related: None,
        path: vec!["Example".to_string()],
    }
}

#[test]
fn empty_path_defaults_to_section_placement() {
    let params = DocLinkAddParams {
        path: Vec::new(),
        ..base_params()
    };
    assert_eq!(
        params.placement().unwrap(),
        LinkPlacement::Section,
        "no --related and no path lands in the named-section branch"
    );
}

#[test]
fn related_flag_lands_in_related_section() {
    let params = DocLinkAddParams {
        related: Some(true),
        path: Vec::new(),
        ..base_params()
    };
    assert_eq!(params.placement().unwrap(), LinkPlacement::Related);
}

#[test]
fn related_false_with_path_is_a_plain_section_add() {
    let params = DocLinkAddParams {
        related: Some(false),
        path: vec!["Example".to_string()],
        ..base_params()
    };
    assert_eq!(params.placement().unwrap(), LinkPlacement::Section);
}

#[test]
fn related_with_heading_path_is_rejected_once_for_both_frontends() {
    let params = DocLinkAddParams {
        related: Some(true),
        path: vec!["Example".to_string()],
        ..base_params()
    };
    let error = params.placement().unwrap_err();
    assert!(
        error.to_string().contains("no heading path allowed"),
        "exclusion message names the conflict: {error}"
    );
}

#[test]
fn params_round_trip_through_their_wire_shape() {
    // The MCP transport deserializes exactly this JSON shape; the
    // serde attrs (defaults, deny_unknown_fields) are load-bearing.
    let json = serde_json::json!({
        "id": "abc123",
        "expect_version": "deadbeef",
        "label": "label",
        "uri": "https://example.com",
        "related": true,
    });
    let params: DocLinkAddParams = serde_json::from_value(json).unwrap();
    assert_eq!(params.placement().unwrap(), LinkPlacement::Related);
    assert!(
        params.path.is_empty(),
        "omitted path deserializes to the empty default"
    );
}

#[test]
fn unknown_fields_are_denied_on_the_wire() {
    let json = serde_json::json!({
        "id": "abc123",
        "expect_version": "deadbeef",
        "label": "l",
        "uri": "u",
        "bogus": 1,
    });
    assert!(
        serde_json::from_value::<DocLinkAddParams>(json).is_err(),
        "deny_unknown_fields keeps the wire contract strict"
    );
}

#[test]
fn target_alias_is_accepted_on_issue_ref_params() {
    // The MCP surface names the subject `target` on
    // read/edit/elements, while the id-named params keep `id`
    // canonical — a client pattern-matching across tools sends `target`
    // and trips deny_unknown_fields. The id-named tools accept `target`
    // as a serde alias (zero wire break; `id` stays canonical).
    let aliased: IssueRefParams =
        serde_json::from_value(serde_json::json!({"target": "NASK-aaaaaa"}))
            .expect("target alias accepted");
    assert_eq!(aliased.id, "NASK-aaaaaa");
    let canonical: IssueRefParams =
        serde_json::from_value(serde_json::json!({"id": "NASK-aaaaaa"}))
            .expect("canonical id accepted");
    assert_eq!(canonical.id, "NASK-aaaaaa");
    let loosened = serde_json::json!({"target": "NASK-aaaaaa", "bogus": 1});
    assert!(
        serde_json::from_value::<IssueRefParams>(loosened).is_err(),
        "the alias must not loosen deny_unknown_fields"
    );
}

#[test]
fn target_alias_is_accepted_on_doc_rename_params() {
    // `doc_rename` is the id-named tool that does not accept the
    // `target` alias (a caller using it costs two failed calls:
    // unknown field 'target', then missing 'expect_version').
    let aliased: DocRenameParams = serde_json::from_value(serde_json::json!({
        "target": "my-doc",
        "new_stem": "renamed-doc",
        "expect_version": "deadbeef",
    }))
    .expect("target alias accepted");
    assert_eq!(aliased.id, "my-doc");
    let loosened = serde_json::json!({
        "target": "my-doc",
        "new_stem": "renamed-doc",
        "expect_version": "deadbeef",
        "bogus": 1,
    });
    assert!(
        serde_json::from_value::<DocRenameParams>(loosened).is_err(),
        "the alias must not loosen deny_unknown_fields"
    );
}
