// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Issue dependency-edge tests: the directed `blocked_by` / `blocks`
//! frontmatter pair — mirror maintenance, self-cycle rejection, cycle
//! writes allowed (doctor flags them), target validation, the archive
//! transport, the element-op surface, and the typed-traversal filter.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
#![expect(
    clippy::similar_names,
    reason = "the dependency domain's natural pair — a blocked issue and its blocker — reads clearer than artificial variants"
)]

use nask_core::doc;
use nask_core::element_ops::{CommentAddOp, DepsAddOp, DepsRemoveOp, ElementOp};
use nask_core::issue::{self, IssueStatus};
use nask_core::links::{self, LinksError};
use nask_core::unified::{
    ElementView, ReadView, ReadViewOptions, ReadViewResult, edit_elements, read_view,
};
use nask_core::vault::Vault;
use std::fs;

fn temp_vault(name: &str) -> Vault {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-deps-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "NASK").unwrap()
}

fn create_issue(vault: &Vault, title: &str) -> issue::Issue {
    issue::create_issue(vault, title, Some("body")).unwrap()
}

/// Close an issue through the canonical write path (compacts to the
/// archive) and return the (archived) issue.
fn close_issue(vault: &Vault, mut issue: issue::Issue) -> issue::Issue {
    issue.close("done", "2026-08-08T00:00:00Z", false).unwrap();
    issue::write_issue(vault, &issue).unwrap();
    issue
}

/// Read an issue and return its version token.
fn vault_issue_version(vault: &Vault, id: &str) -> String {
    issue::read_issue(vault, id).unwrap().version()
}

/// Parse one edge field of the on-disk issue file.
fn issue_field(vault: &Vault, id: &str, field: &str) -> Vec<String> {
    let text = fs::read_to_string(issue::find_issue_path(vault, id).unwrap()).unwrap();
    let parsed = issue::parse_issue("issue.md", &text).unwrap();
    match field {
        "blocked_by" => parsed.blocked_by,
        "blocks" => parsed.blocks,
        _ => panic!("unknown field {field}"),
    }
}

#[test]
fn deps_add_writes_both_sides_and_is_idempotent() {
    let vault = temp_vault("add");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    let token = vault_issue_version(&vault, &blocked.id);

    let out = links::issue_deps_add(&vault, &blocked.id, &blocker.id, &token).unwrap();
    assert!(out.changed);
    assert_eq!(out.blocked_by, vec![blocker.id.clone()]);
    assert!(
        out.blocks.is_empty(),
        "the source declares no outgoing blocks"
    );
    assert_eq!(
        issue_field(&vault, &blocked.id, "blocked_by"),
        vec![blocker.id.clone()]
    );
    assert_eq!(
        issue_field(&vault, &blocker.id, "blocks"),
        vec![blocked.id.clone()],
        "the inverse side is mirror-maintained"
    );
    // Both sides record a semantic history entry.
    let blocked_after = issue::read_issue(&vault, &blocked.id).unwrap();
    assert!(
        blocked_after
            .history
            .iter()
            .any(|entry| entry.contains(&format!("blocked_by: {}", blocker.id))),
        "source history entry: {:?}",
        blocked_after.history
    );
    let blocker_after = issue::read_issue(&vault, &blocker.id).unwrap();
    assert!(
        blocker_after
            .history
            .iter()
            .any(|entry| entry.contains(&format!("blocks: {}", blocked.id))),
        "inverse history entry: {:?}",
        blocker_after.history
    );

    // Re-adding the same edge is a no-op: no duplicate on either side.
    let out = links::issue_deps_add(
        &vault,
        &blocked.id,
        &blocker.id,
        &vault_issue_version(&vault, &blocked.id),
    )
    .unwrap();
    assert!(!out.changed);
    assert_eq!(
        issue_field(&vault, &blocker.id, "blocks"),
        vec![blocked.id],
        "the mirror never duplicates"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deps_add_rejects_self_links_and_writes_nothing() {
    let vault = temp_vault("self");
    let issue = create_issue(&vault, "Lonely");
    let token = vault_issue_version(&vault, &issue.id);
    let error = links::issue_deps_add(&vault, &issue.id, &issue.id, &token).unwrap_err();
    assert!(matches!(error, LinksError::SelfLink(_)), "{error:?}");
    assert_eq!(
        issue_field(&vault, &issue.id, "blocked_by"),
        [] as [std::string::String; 0]
    );
    assert_eq!(
        issue_field(&vault, &issue.id, "blocks"),
        [] as [std::string::String; 0]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deps_add_allows_other_cycles() {
    // The cycle policy: writes are allowed (doctor flags cycles);
    // only self-cycles are rejected at the op.
    let vault = temp_vault("cycle");
    let a = create_issue(&vault, "A");
    let b = create_issue(&vault, "B");
    let out =
        links::issue_deps_add(&vault, &a.id, &b.id, &vault_issue_version(&vault, &a.id)).unwrap();
    assert!(out.changed);
    let out =
        links::issue_deps_add(&vault, &b.id, &a.id, &vault_issue_version(&vault, &b.id)).unwrap();
    assert!(out.changed, "a two-node cycle is a legal write");
    assert_eq!(issue_field(&vault, &a.id, "blocked_by"), vec![b.id.clone()]);
    assert_eq!(issue_field(&vault, &a.id, "blocks"), vec![b.id.clone()]);
    assert_eq!(issue_field(&vault, &b.id, "blocked_by"), vec![a.id.clone()]);
    assert_eq!(issue_field(&vault, &b.id, "blocks"), vec![a.id]);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deps_add_rejects_unknown_deleted_and_doc_targets() {
    let vault = temp_vault("targets");
    let source = create_issue(&vault, "Source");
    let token = vault_issue_version(&vault, &source.id);

    // Unknown id.
    let error = links::issue_deps_add(&vault, &source.id, "NASK-nope", &token).unwrap_err();
    assert!(matches!(error, LinksError::TargetNotFound(_)), "{error:?}");

    // Trashed (deleted) issue.
    let deleted = create_issue(&vault, "Deleted");
    issue::delete_issue(&vault, &deleted.id).unwrap();
    let error = links::issue_deps_add(&vault, &source.id, &deleted.id, &token).unwrap_err();
    assert!(matches!(error, LinksError::Deleted { .. }), "{error:?}");

    // A doc is not an issue: dependency edges are issue-to-issue.
    let doc_id = doc::create_doc_with(&vault, "doc", "Not an issue", None::<&str>, None::<&str>)
        .unwrap()
        .field_str("id")
        .expect("doc id");
    let error = links::issue_deps_add(&vault, &source.id, &doc_id, &token).unwrap_err();
    assert!(matches!(error, LinksError::NotAnIssue(_)), "{error:?}");

    // None of the rejected adds wrote anything.
    assert_eq!(
        issue_field(&vault, &source.id, "blocked_by"),
        [] as [std::string::String; 0]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deps_add_accepts_archived_targets_and_keeps_the_mirror() {
    let vault = temp_vault("archived");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = close_issue(&vault, create_issue(&vault, "Archived blocker"));

    let out = links::issue_deps_add(
        &vault,
        &blocked.id,
        &blocker.id,
        &vault_issue_version(&vault, &blocked.id),
    )
    .unwrap();
    assert!(
        out.changed,
        "closed/archived targets are resolvable by design"
    );
    let archived = issue::read_issue(&vault, &blocker.id).unwrap();
    assert_eq!(archived.status, IssueStatus::Closed);
    assert_eq!(
        archived.blocks,
        vec![blocked.id],
        "the archived record carries the mirror edge"
    );

    // An archived issue can still be the SOURCE of an edge
    // (materialize + re-compact, like the supersedes pair).
    let third = create_issue(&vault, "Third");
    let closed_source = close_issue(&vault, create_issue(&vault, "Archived source"));
    let out = links::issue_deps_add(
        &vault,
        &closed_source.id,
        &third.id,
        &vault_issue_version(&vault, &closed_source.id),
    )
    .unwrap();
    assert!(out.changed);
    let archived_source = issue::read_issue(&vault, &closed_source.id).unwrap();
    assert_eq!(archived_source.blocked_by, vec![third.id.clone()]);
    assert_eq!(
        issue_field(&vault, &third.id, "blocks"),
        vec![closed_source.id]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deps_remove_clears_both_sides_and_validates_the_token_on_noop() {
    let vault = temp_vault("remove");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    let before = vault_issue_version(&vault, &blocked.id);
    links::issue_deps_add(&vault, &blocked.id, &blocker.id, &before).unwrap();

    // A stale token rejects even though the edge exists (stale first).
    let error = links::issue_deps_remove(&vault, &blocked.id, &blocker.id, &before).unwrap_err();
    assert!(
        matches!(error, LinksError::Issue(_)) && error.to_string().contains("stale"),
        "{error:?}"
    );

    let out = links::issue_deps_remove(
        &vault,
        &blocked.id,
        &blocker.id,
        &vault_issue_version(&vault, &blocked.id),
    )
    .unwrap();
    assert!(out.changed);
    assert_eq!(out.blocked_by, [] as [std::string::String; 0]);
    assert_eq!(
        issue_field(&vault, &blocked.id, "blocked_by"),
        [] as [std::string::String; 0]
    );
    assert_eq!(
        issue_field(&vault, &blocker.id, "blocks"),
        [] as [std::string::String; 0]
    );

    // A no-op remove still validates the token.
    let fresh = vault_issue_version(&vault, &blocked.id);
    let out = links::issue_deps_remove(&vault, &blocked.id, &blocker.id, &fresh).unwrap();
    assert!(!out.changed, "an absent edge is a no-op, not an error");
    let error = links::issue_deps_remove(&vault, &blocked.id, &blocker.id, &before).unwrap_err();
    assert!(
        matches!(error, LinksError::Issue(_)) && error.to_string().contains("stale"),
        "{error:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deps_list_reports_both_lists() {
    let vault = temp_vault("list");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    links::issue_deps_add(
        &vault,
        &blocked.id,
        &blocker.id,
        &vault_issue_version(&vault, &blocked.id),
    )
    .unwrap();

    let out = links::issue_deps_list(&vault, &blocked.id).unwrap();
    assert_eq!(out.blocked_by, vec![blocker.id.clone()]);
    assert_eq!(out.blocks, [] as [std::string::String; 0]);
    assert!(out.target.is_none());
    let out = links::issue_deps_list(&vault, &blocker.id).unwrap();
    assert_eq!(out.blocks, vec![blocked.id]);
    assert_eq!(out.blocked_by, [] as [std::string::String; 0]);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deps_add_requires_a_version_token() {
    let vault = temp_vault("token");
    let a = create_issue(&vault, "A");
    let b = create_issue(&vault, "B");
    let error = links::issue_deps_add(&vault, &a.id, &b.id, "").unwrap_err();
    assert!(matches!(error, LinksError::Precondition(_)), "{error:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deps_element_op_writes_both_sides_and_runs_alone() {
    let vault = temp_vault("op");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    let op = ElementOp::DepsAdd(DepsAddOp {
        target: blocker.id.clone(),
    });
    let outcome = edit_elements(
        &vault,
        &blocked.id,
        &vault_issue_version(&vault, &blocked.id),
        &[op],
        false,
        false,
    )
    .unwrap();
    assert!(outcome.result.changed);
    assert_eq!(
        issue_field(&vault, &blocked.id, "blocked_by"),
        vec![blocker.id.clone()]
    );
    assert_eq!(
        issue_field(&vault, &blocker.id, "blocks"),
        vec![blocked.id.clone()]
    );

    // The dry-run form reports the delegation and writes nothing.
    let third = create_issue(&vault, "Third");
    let outcome = edit_elements(
        &vault,
        &blocked.id,
        &vault_issue_version(&vault, &blocked.id),
        &[ElementOp::DepsAdd(DepsAddOp { target: third.id })],
        true,
        false,
    )
    .unwrap();
    assert!(!outcome.result.changed);
    assert_eq!(
        issue_field(&vault, &blocked.id, "blocked_by"),
        vec![blocker.id.clone()]
    );

    // Solo: composing the two-entity write with another op rejects.
    let error = edit_elements(
        &vault,
        &blocked.id,
        &vault_issue_version(&vault, &blocked.id),
        &[
            ElementOp::DepsRemove(DepsRemoveOp {
                target: blocker.id.clone(),
            }),
            ElementOp::CommentAdd(CommentAddOp {
                body: "note".into(),
                reply_to: None,
            }),
        ],
        false,
        false,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("alone"),
        "the solo rejection names the rule: {error}"
    );

    // The remove op clears both sides through the same seam.
    let outcome = edit_elements(
        &vault,
        &blocked.id,
        &vault_issue_version(&vault, &blocked.id),
        &[ElementOp::DepsRemove(DepsRemoveOp {
            target: blocker.id.clone(),
        })],
        false,
        false,
    )
    .unwrap();
    assert!(outcome.result.changed);
    assert_eq!(
        issue_field(&vault, &blocked.id, "blocked_by"),
        [] as [std::string::String; 0]
    );
    assert_eq!(
        issue_field(&vault, &blocker.id, "blocks"),
        [] as [std::string::String; 0]
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deps_element_op_rejects_doc_targets_loudly() {
    let vault = temp_vault("doc-reject");
    let doc_id = doc::create_doc_with(&vault, "doc", "A doc", None::<&str>, None::<&str>)
        .unwrap()
        .field_str("id")
        .expect("doc id");
    let doc_version = doc::read_doc(&vault, &doc_id).unwrap().version();
    let issue = create_issue(&vault, "An issue");
    let error = edit_elements(
        &vault,
        &doc_id,
        &doc_version,
        &[ElementOp::DepsAdd(DepsAddOp { target: issue.id })],
        false,
        false,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("deps_add") && error.to_string().contains("doc"),
        "the rejection names the op and the entity limit: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn deps_view_retired_and_read_serves_the_edge_frontmatter() {
    let vault = temp_vault("listing");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    links::issue_deps_add(
        &vault,
        &blocked.id,
        &blocker.id,
        &vault_issue_version(&vault, &blocked.id),
    )
    .unwrap();

    // The retired `deps` view rejects loudly naming the read tool.
    let error = serde_json::from_value::<ElementView>(serde_json::json!("deps")).unwrap_err();
    assert!(
        error.to_string().contains("read"),
        "the retired deps view names the read tool: {error}"
    );

    // The edge values are served by `read view=meta` on the live issue:
    // the blocked_by field carries the blocker id.
    let out = read_view(
        &vault,
        &blocked.id,
        ReadView::Meta,
        &ReadViewOptions::default(),
    )
    .unwrap();
    let ReadViewResult::Meta(meta) = &out else {
        panic!("expected the meta arm: {out:?}");
    };
    let blocked_by = meta
        .fields
        .iter()
        .find(|field| field.key == "blocked_by")
        .expect("the meta inventory carries the blocked_by field");
    assert!(
        blocked_by.value.contains(&blocker.id),
        "the blocked_by value names the blocker: {blocked_by:?}"
    );

    // A doc target has no dependency element: the issue-to-issue scope
    // stays stated by the deps_add rejection (the edge write gate).
    let doc_id = doc::create_doc_with(&vault, "doc", "A doc", None::<&str>, None::<&str>)
        .unwrap()
        .field_str("id")
        .expect("doc id");
    let error = edit_elements(
        &vault,
        &doc_id,
        &nask_core::doc::read_doc(&vault, &doc_id).unwrap().version(),
        &[ElementOp::DepsAdd(DepsAddOp { target: blocker.id })],
        false,
        false,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("deps_add") && error.to_string().contains("doc"),
        "the rejection names the op and the entity limit: {error}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn neighbors_view_filters_the_dependency_edges() {
    let vault = temp_vault("neighbors");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    links::issue_deps_add(
        &vault,
        &blocked.id,
        &blocker.id,
        &vault_issue_version(&vault, &blocked.id),
    )
    .unwrap();

    let view = read_view(
        &vault,
        &blocked.id,
        ReadView::Neighbors,
        &ReadViewOptions {
            edge: Some("blocked_by".to_string()),
            direction: Some("out".to_string()),
            ..ReadViewOptions::default()
        },
    )
    .expect("blocked_by neighbors view");
    let nask_core::unified::ReadViewResult::Neighbors(result) = view else {
        panic!("expected the neighbors payload, got {view:?}");
    };
    assert_eq!(result.edge, "blocked_by");
    assert_eq!(result.neighbors.len(), 1, "{result:?}");
    assert_eq!(
        result.neighbors[0].node.id.as_deref(),
        Some(blocker.id.as_str())
    );
    assert_eq!(result.neighbors[0].edge, "blocked_by");

    // The reverse direction reveals the same edge from the blocker.
    let view = read_view(
        &vault,
        &blocker.id,
        ReadView::Neighbors,
        &ReadViewOptions {
            edge: Some("blocked_by".to_string()),
            direction: Some("in".to_string()),
            ..ReadViewOptions::default()
        },
    )
    .expect("in neighbors view");
    let nask_core::unified::ReadViewResult::Neighbors(result) = view else {
        panic!("expected the neighbors payload, got {view:?}");
    };
    assert_eq!(result.neighbors.len(), 1, "{result:?}");
    assert_eq!(
        result.neighbors[0].node.id.as_deref(),
        Some(blocked.id.as_str())
    );

    // The `blocks` filter walks the mirror field.
    let view = read_view(
        &vault,
        &blocker.id,
        ReadView::Neighbors,
        &ReadViewOptions {
            edge: Some("blocks".to_string()),
            direction: Some("out".to_string()),
            ..ReadViewOptions::default()
        },
    )
    .expect("blocks neighbors view");
    let nask_core::unified::ReadViewResult::Neighbors(result) = view else {
        panic!("expected the neighbors payload, got {view:?}");
    };
    assert_eq!(result.neighbors.len(), 1, "{result:?}");
    assert_eq!(
        result.neighbors[0].node.id.as_deref(),
        Some(blocked.id.as_str())
    );
    assert_eq!(result.neighbors[0].edge, "blocks");

    // The supersedes filter excludes dependency edges.
    let view = read_view(
        &vault,
        &blocked.id,
        ReadView::Neighbors,
        &ReadViewOptions {
            edge: Some("supersedes".to_string()),
            ..ReadViewOptions::default()
        },
    )
    .expect("supersedes-only view");
    let nask_core::unified::ReadViewResult::Neighbors(result) = view else {
        panic!("expected the neighbors payload, got {view:?}");
    };
    assert!(result.neighbors.is_empty(), "{result:?}");
    fs::remove_dir_all(&vault.root).ok();
}
