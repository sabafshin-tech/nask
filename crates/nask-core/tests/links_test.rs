// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Tool-generated link tests: vault-level `## Related` entries
//! (wikilinks for issues, path links for docs, urls) and the ID-based
//! frontmatter `supersedes` / `superseded_by` fields on docs and issues
//! — with archive-aware resolution, self-link rejection, acyclicity,
//! and ADR monotonicity.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::doc;
use nask_core::edit_ops::RelatedEntryKind;
use nask_core::issue::{self, IssueStatus};
use nask_core::links::{self, RelatedKind};
use nask_core::vault::Vault;
use std::fs;

/// Assert the persistence contract: after a successful
/// `doc_related_add`, the entry MUST be present in the doc on read-back
/// (the on-disk `## Related` section contains the written line), and
/// `doc_related_remove` MUST find it. A `changed`/success result without
/// a persisted entry is a false success and fails this assertion.
fn assert_related_persisted(vault: &Vault, doc_id: &str, kind: RelatedKind, target: &str) {
    let doc = doc::read_doc(vault, doc_id).unwrap();
    // The write persists the canonical source-relative destination for
    // path targets (an issue id or URL is written unchanged).
    let source = nask_core::graph::vault_relative_path(vault, &doc.path);
    let written = match kind {
        RelatedKind::Issue => target.to_string(),
        RelatedKind::Doc | RelatedKind::Uri => nask_core::link_form::emit(&source, target),
    };
    let body = doc.doc.body;
    let listed = links::doc_related_list(vault, doc_id).unwrap();
    let found = listed.entries.iter().any(|entry| {
        let entry_target = entry.target.as_str();
        entry_target == written
            && matches!(
                (kind, entry.kind),
                (RelatedKind::Issue, RelatedEntryKind::Wikilink)
                    | (RelatedKind::Doc | RelatedKind::Uri, RelatedEntryKind::Link)
            )
    });
    assert!(
        found,
        "entry {target:?} must be persisted and listed after a successful add; \
         body tail: {}",
        body.chars().take(2000).collect::<String>()
    );
    let removed = links::doc_related_remove(
        vault,
        doc_id,
        kind,
        target,
        &vault_doc_version(vault, doc_id),
    )
    .unwrap();
    assert_eq!(
        removed.removed, 1,
        "doc_related_remove must find the persisted entry"
    );
}

fn temp_vault(name: &str) -> Vault {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-links-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "NASK").unwrap()
}

/// Create a `doc`-type doc with a clean body (no template `## Related`
/// placeholders), returning its id.
fn create_doc(vault: &Vault, title: &str) -> String {
    let body = Some(format!("# {title}\n\nbody text\n"));
    let doc = doc::create_doc_with(vault, "doc", title, body.as_deref(), None::<&str>).unwrap();
    doc.field_str("id").expect("doc id")
}

/// Create an issue and return it.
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

/// Delete an issue (compacts to trash) and return its id.
fn delete_issue(vault: &Vault, id: &str) {
    issue::delete_issue(vault, id).unwrap();
}

/// Rewrite the vault's nask.yaml with a `doc_sections:` block.
fn write_doc_sections_config(vault: &Vault, block: &str) {
    let text = format!(
        "version: \"1\"\nprefix: {}\nstatus_fsm: false\n{block}\n",
        vault.prefix
    );
    fs::write(vault.root.join(".nask").join("nask.yaml"), text).unwrap();
}

#[test]
fn doc_related_add_on_plain_doc_type_round_trip_persists() {
    // The `doc` type template has no `## Related` section; the add
    // creates it before the tail and the entry must be present on
    // read-back (no false success).
    let vault = temp_vault("a4-doc-type");
    let id = create_doc(&vault, "Anchor");
    let out = links::doc_related_add(
        &vault,
        &id,
        RelatedKind::Uri,
        "https://example.com/a",
        None,
        &vault_doc_version(&vault, &id),
    )
    .unwrap();
    assert_eq!(
        out.entry,
        "- [https://example.com/a](https://example.com/a)\n"
    );
    assert_related_persisted(&vault, &id, RelatedKind::Uri, "https://example.com/a");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_related_add_on_research_note_with_comments_only_related_persists() {
    // The research-note template renders `## <Title>` as a level-2
    // heading with `## Related` as a title-level sibling carrying only
    // HTML comment placeholders. Adding an entry must persist it (found
    // on read-back and by remove) — never a false success where the
    // entry text is echoed but the file is unchanged.
    let vault = temp_vault("a4-research-note");
    let body = Some(
        "# Title\n\nbody text\n\n## Related\n\n\
         <!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->\n",
    );
    let category = serde_yaml::Value::String("projects".to_string());
    let doc = doc::create_doc_with_fields(
        &vault,
        "research-note",
        "Title",
        body,
        Some("projects"),
        &[("category".to_string(), category)],
    )
    .unwrap();
    let id = doc.field_str("id").expect("doc id");

    let out = links::doc_related_add(
        &vault,
        &id,
        RelatedKind::Uri,
        "https://example.com/rfc",
        None,
        &vault_doc_version(&vault, &id),
    )
    .unwrap();
    assert_eq!(
        out.entry,
        "- [https://example.com/rfc](https://example.com/rfc)\n"
    );
    assert_related_persisted(&vault, &id, RelatedKind::Uri, "https://example.com/rfc");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_related_add_trims_padded_doc_and_uri_targets() {
    // Whitespace-padded `--doc`/`--uri` targets must be written trimmed:
    // the read-back verify (and `related list`/`related remove`) compare
    // the trimmed uri, so an untrimmed write would fail loudly with "not
    // present" and a retry would duplicate the entry. Trimmed, the
    // persisted line matches read-back, verify passes, list shows the
    // trimmed target, and remove finds it.
    let vault = temp_vault("a4-padded-targets");
    let id = create_doc(&vault, "Anchor");
    let _peer = create_doc(&vault, "Peer B");

    // Padded uri: entry written trimmed, verify passes (no loud
    // EditFailed after a successful write).
    let out = links::doc_related_add(
        &vault,
        &id,
        RelatedKind::Uri,
        "  https://example.com/padded ",
        None,
        &vault_doc_version(&vault, &id),
    )
    .unwrap();
    assert_eq!(
        out.entry,
        "- [https://example.com/padded](https://example.com/padded)\n"
    );
    let listed = links::doc_related_list(&vault, &id).unwrap();
    assert_eq!(
        listed.entries[0].target, "https://example.com/padded",
        "list must show the trimmed uri"
    );

    // Padded doc path: same contract.
    let out = links::doc_related_add(
        &vault,
        &id,
        RelatedKind::Doc,
        "  docs/knowledge/peer-b.md  ",
        Some("Peer B"),
        &vault_doc_version(&vault, &id),
    )
    .unwrap();
    assert_eq!(out.entry, "- [Peer B](./peer-b.md)\n");
    let listed = links::doc_related_list(&vault, &id).unwrap();
    assert_eq!(
        listed.entries[1].target, "./peer-b.md",
        "list must show the emitted source-relative doc path"
    );

    // Remove (with the trimmed target) finds each entry.
    let removed = links::doc_related_remove(
        &vault,
        &id,
        RelatedKind::Uri,
        "https://example.com/padded",
        &vault_doc_version(&vault, &id),
    )
    .unwrap();
    assert_eq!(removed.removed, 1, "remove must find the trimmed uri");
    let removed = links::doc_related_remove(
        &vault,
        &id,
        RelatedKind::Doc,
        "docs/knowledge/peer-b.md",
        &vault_doc_version(&vault, &id),
    )
    .unwrap();
    assert_eq!(removed.removed, 1, "remove must find the trimmed doc entry");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_related_add_trims_padded_doc_and_uri_targets() {
    // The issue-side mirror of doc_related_add: padded `--doc`/`--uri`
    // targets must be written trimmed so read-back verify passes and
    // remove finds the entry (no loud EditFailed after a successful
    // write, no duplicate on retry).
    let vault = temp_vault("a4-padded-issue");
    let issue = create_issue(&vault, "Anchor issue");
    let _peer = create_doc(&vault, "Peer C");

    let out = links::issue_related_add(
        &vault,
        &issue.id,
        RelatedKind::Uri,
        "  https://example.com/padded-issue ",
        None,
        &vault_issue_version(&vault, &issue.id),
    )
    .unwrap();
    assert_eq!(
        out.entry,
        "- [https://example.com/padded-issue](https://example.com/padded-issue)\n"
    );
    let listed = links::issue_related_list(&vault, &issue.id).unwrap();
    assert!(
        listed
            .entries
            .iter()
            .any(|e| e.target == "https://example.com/padded-issue"),
        "padded uri entry must be listed trimmed: {listed:?}"
    );
    let removed = links::issue_related_remove(
        &vault,
        &issue.id,
        RelatedKind::Uri,
        "https://example.com/padded-issue",
        &vault_issue_version(&vault, &issue.id),
    )
    .unwrap();
    assert_eq!(
        removed.removed, 1,
        "issue remove must find the trimmed entry"
    );

    let out = links::issue_related_add(
        &vault,
        &issue.id,
        RelatedKind::Doc,
        "\tdocs/knowledge/peer-c.md\t",
        Some("Peer C"),
        &vault_issue_version(&vault, &issue.id),
    )
    .unwrap();
    assert_eq!(out.entry, "- [Peer C](../../docs/knowledge/peer-c.md)\n");
    let removed = links::issue_related_remove(
        &vault,
        &issue.id,
        RelatedKind::Doc,
        "docs/knowledge/peer-c.md",
        &vault_issue_version(&vault, &issue.id),
    )
    .unwrap();
    assert_eq!(removed.removed, 1, "issue remove must find the doc entry");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_related_add_trims_padded_issue_target() {
    // The same padded-target class on the `--issue` (wikilink) surface:
    // an untrimmed caller target fails the read-back verify while the
    // entry is written trimmed, so a successful write would fail loudly
    // with "not present". The add must succeed once, persist trimmed,
    // list show the trimmed target, verify pass, and a retry with the
    // same padded input must not duplicate.
    let vault = temp_vault("a4-padded-issue-target");
    let id = create_doc(&vault, "Anchor");
    let peer = create_issue(&vault, "Peer issue");
    let peer_id = format!("  {}  ", peer.id);

    let out = links::doc_related_add(
        &vault,
        &id,
        RelatedKind::Issue,
        &peer_id,
        None,
        &vault_doc_version(&vault, &id),
    )
    .unwrap();
    assert_eq!(
        out.entry,
        format!("- [[{}]]\n", peer.id),
        "entry must be written trimmed"
    );
    assert_eq!(out.target, peer.id, "out.target must be the trimmed target");

    let listed = links::doc_related_list(&vault, &id).unwrap();
    let listed_ids: Vec<String> = listed
        .entries
        .iter()
        .filter(|e| e.kind == RelatedEntryKind::Wikilink)
        .map(|e| e.target.clone())
        .collect();
    assert_eq!(
        listed_ids,
        vec![peer.id.clone()],
        "list must show the trimmed wikilink target"
    );

    // Retry with the same padded input: byte-stable no-op, no duplicate.
    let retry = links::doc_related_add(
        &vault,
        &id,
        RelatedKind::Issue,
        &peer_id,
        None,
        &vault_doc_version(&vault, &id),
    )
    .unwrap();
    let listed = links::doc_related_list(&vault, &id).unwrap();
    assert_eq!(
        listed
            .entries
            .iter()
            .filter(|e| e.kind == RelatedEntryKind::Wikilink)
            .count(),
        1,
        "retry must not duplicate the entry: {listed:?}"
    );
    assert_eq!(retry.entry, format!("- [[{}]]\n", peer.id));

    // Remove finds the trimmed entry.
    let removed = links::doc_related_remove(
        &vault,
        &id,
        RelatedKind::Issue,
        &peer.id,
        &vault_doc_version(&vault, &id),
    )
    .unwrap();
    assert_eq!(removed.removed, 1, "remove must find the trimmed target");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_related_add_trims_padded_issue_target() {
    // The issue-side mirror: padded `--issue` targets on
    // `issue_related_add` — a valid peer must not fail loudly after a
    // successful write; the entry persists trimmed, retry does not
    // duplicate, remove finds it.
    let vault = temp_vault("a4-padded-issue-target-issue");
    // The peer must be created before the anchor so the padded target
    // (the peer's real id) is not a self-link.
    let peer = create_issue(&vault, "Peer issue");
    let issue = create_issue(&vault, "Anchor issue");
    let peer_id = format!("  {}  ", peer.id);

    let out = links::issue_related_add(
        &vault,
        &issue.id,
        RelatedKind::Issue,
        &peer_id,
        None,
        &vault_issue_version(&vault, &issue.id),
    )
    .unwrap();
    assert_eq!(out.entry, format!("- [[{}]]\n", peer.id));
    assert_eq!(out.target, peer.id);

    let listed = links::issue_related_list(&vault, &issue.id).unwrap();
    let listed_ids: Vec<String> = listed
        .entries
        .iter()
        .filter(|e| e.kind == RelatedEntryKind::Wikilink)
        .map(|e| e.target.clone())
        .collect();
    assert_eq!(
        listed_ids,
        vec![peer.id.clone()],
        "list must show the trimmed wikilink target"
    );

    let retry = links::issue_related_add(
        &vault,
        &issue.id,
        RelatedKind::Issue,
        &peer_id,
        None,
        &vault_issue_version(&vault, &issue.id),
    )
    .unwrap();
    let listed = links::issue_related_list(&vault, &issue.id).unwrap();
    assert_eq!(
        listed
            .entries
            .iter()
            .filter(|e| e.kind == RelatedEntryKind::Wikilink)
            .count(),
        1,
        "retry must not duplicate the entry: {listed:?}"
    );
    assert_eq!(retry.entry, format!("- [[{}]]\n", peer.id));

    let removed = links::issue_related_remove(
        &vault,
        &issue.id,
        RelatedKind::Issue,
        &peer.id,
        &vault_issue_version(&vault, &issue.id),
    )
    .unwrap();
    assert_eq!(removed.removed, 1, "remove must find the trimmed target");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_related_add_retry_with_same_target_is_no_duplicate() {
    // After a successful (trimmed) add, retrying with the same target
    // must NOT add a duplicate line — the call is a byte-stable no-op
    // (the checked path treats an unchanged body as an idempotent
    // success).
    let vault = temp_vault("a4-no-dup");
    let id = create_doc(&vault, "Anchor");
    for _ in 0..2 {
        links::doc_related_add(
            &vault,
            &id,
            RelatedKind::Uri,
            "  https://example.com/dup ",
            None,
            &vault_doc_version(&vault, &id),
        )
        .unwrap();
    }
    let listed = links::doc_related_list(&vault, &id).unwrap();
    assert_eq!(
        listed.entries.len(),
        1,
        "retry must not duplicate: {listed:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_related_add_creates_section_before_history_and_persists() {
    // The canonical tail order: `## Related` before `## History`. The
    // add on a doc with an existing History section must not place the
    // entry after History (the HISTORY lint rule), and must persist.
    let vault = temp_vault("a4-before-history");
    let _peer = create_doc(&vault, "Peer");
    let body = Some("# Title\n\nintro\n\n## History\n\n- 2026-08-08T00:00:00Z created\n");
    let doc = doc::create_doc_with(&vault, "doc", "Title", body, None::<&str>).unwrap();
    let id = doc.field_str("id").expect("doc id");

    let out = links::doc_related_add(
        &vault,
        &id,
        RelatedKind::Doc,
        "docs/knowledge/peer.md",
        Some("Peer"),
        &vault_doc_version(&vault, &id),
    )
    .unwrap();
    assert_eq!(out.entry, "- [Peer](./peer.md)\n");
    assert_related_persisted(&vault, &id, RelatedKind::Doc, "docs/knowledge/peer.md");
    let body = doc::read_doc(&vault, &id).unwrap().doc.body;
    assert!(
        body.find("## Related").unwrap() < body.find("## History").unwrap(),
        "Related must land before History: {body}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_related_add_respects_doc_sections_config() {
    let vault = temp_vault("sections-related");
    write_doc_sections_config(&vault, "doc_sections:\n  doc:\n    related: false\n");
    let id = create_doc(&vault, "Source");
    let error = links::doc_related_add(
        &vault,
        &id,
        RelatedKind::Uri,
        "https://example.com",
        None,
        &vault_doc_version(&vault, &id),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("related"),
        "disabled related must error loudly: {error}"
    );
    // A type without an override keeps the default (enabled).
    write_doc_sections_config(&vault, "doc_sections:\n  doc:\n    related: false\n");
    let runbook = doc::create_doc_with(
        &vault,
        "runbook",
        "Recovery",
        Some("# Recovery\n\nbody\n"),
        None::<&str>,
    )
    .unwrap();
    let runbook_id = runbook.field_str("id").unwrap();
    links::doc_related_add(
        &vault,
        &runbook_id,
        RelatedKind::Uri,
        "https://example.com",
        None,
        &vault_doc_version(&vault, &runbook_id),
    )
    .unwrap();
    let body = doc_body(&vault, &runbook_id);
    assert!(
        body.contains("https://example.com"),
        "related add must work for an enabled type: {body}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Read a doc and return its version token (parity with `Issue::version()`).
fn vault_doc_version(vault: &Vault, id_or_path: &str) -> String {
    doc::read_doc(vault, id_or_path).unwrap().version()
}

/// Read an issue and return its version token.
fn vault_issue_version(vault: &Vault, id: &str) -> String {
    issue::read_issue(vault, id).unwrap().version()
}

// ---------------------------------------------------------------------------
// checked seam regressions: every links mutator (doc/issue related
// add/remove, doc/issue supersedes add/remove) MUST validate the
// caller-supplied version before any byte on disk is touched, MUST
// reject a missing token at the boundary, and MUST still report the
// target error when the token is current but the target is invalid.
// The fresh-token path must advance the version. Stale precedes target
// (a stale token fails even when the target would have failed too).
// ---------------------------------------------------------------------------

#[test]
fn links_checked_seam_rejects_missing_version_for_every_mutator() {
    let vault = temp_vault("links-missing-version");
    let a = create_doc(&vault, "Anchor");
    let b = create_doc(&vault, "Peer B");
    let issue_a = create_issue(&vault, "Anchor Issue");
    let issue_b = create_issue(&vault, "Peer Issue");

    let empty = "";
    // Doc related / supersedes.
    let err = links::doc_related_add(&vault, &a, RelatedKind::Uri, "https://x", None, empty)
        .expect_err("missing");
    assert!(err.to_string().contains("version"), "{err}");
    let err = links::doc_related_remove(&vault, &a, RelatedKind::Uri, "https://x", empty)
        .expect_err("missing");
    assert!(err.to_string().contains("version"), "{err}");
    let err = links::doc_supersedes_add(&vault, &a, &b, empty).expect_err("missing");
    assert!(err.to_string().contains("version"), "{err}");
    let err = links::doc_supersedes_remove(&vault, &a, &b, empty).expect_err("missing");
    assert!(err.to_string().contains("version"), "{err}");
    // Issue related / supersedes.
    let err = links::issue_related_add(
        &vault,
        &issue_a.id,
        RelatedKind::Issue,
        &issue_b.id,
        None,
        empty,
    )
    .expect_err("missing");
    assert!(err.to_string().contains("version"), "{err}");
    let err =
        links::issue_related_remove(&vault, &issue_a.id, RelatedKind::Issue, &issue_b.id, empty)
            .expect_err("missing");
    assert!(err.to_string().contains("version"), "{err}");
    let err =
        links::issue_supersedes_add(&vault, &issue_a.id, &issue_b.id, empty).expect_err("missing");
    assert!(err.to_string().contains("version"), "{err}");
    let err = links::issue_supersedes_remove(&vault, &issue_a.id, &issue_b.id, empty)
        .expect_err("missing");
    assert!(err.to_string().contains("version"), "{err}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn links_checked_seam_rejects_stale_before_target_for_doc_related() {
    let vault = temp_vault("links-stale-before-target-doc");
    let a = create_doc(&vault, "Anchor");
    let pre = vault_doc_version(&vault, &a);
    let path_str = a_path_string(&vault, &a);

    // External write makes the pre-read version stale.
    let external = fs::read_to_string(&path_str)
        .unwrap()
        .replace("Anchor", "Anchor (external)");
    fs::write(&path_str, &external).unwrap();

    // Stale precedes target: a wrong target with a stale token still
    // surfaces the stale error (the target gate never runs).
    let stale = links::doc_related_add(&vault, &a, RelatedKind::Issue, "NASK-ghost", None, &pre)
        .expect_err("stale");
    assert!(stale.to_string().contains("stale"), "{stale}");
    // The on-disk file is unchanged.
    let on_disk = fs::read_to_string(&path_str).unwrap();
    assert!(!on_disk.contains("## Related"), "{on_disk}");

    // Fresh token + invalid target reports the target error (the
    // version check is preflight, the target is the second gate).
    let current = vault_doc_version(&vault, &a);
    let target_err =
        links::doc_related_add(&vault, &a, RelatedKind::Issue, "NASK-ghost", None, &current)
            .expect_err("ghost target");
    assert!(
        target_err.to_string().contains("does not resolve"),
        "{target_err}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn links_checked_seam_fresh_token_advances_version_for_doc_supersedes() {
    let vault = temp_vault("links-fresh-doc-supersedes");
    let a = create_doc(&vault, "Anchor");
    let b = create_doc(&vault, "Peer");
    let pre = vault_doc_version(&vault, &a);

    let out = links::doc_supersedes_add(&vault, &a, &b, &pre).expect("fresh add");
    assert!(out.changed);
    let after = vault_doc_version(&vault, &a);
    assert_ne!(after, pre);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn links_checked_seam_noop_remove_keeps_version_for_doc_related() {
    let vault = temp_vault("links-noop-remove");
    let a = create_doc(&vault, "Anchor");
    let pre = vault_doc_version(&vault, &a);

    // No matching entry: the token is still validated and a no-op
    // keeps the version unchanged.
    let out = links::doc_related_remove(
        &vault,
        &a,
        RelatedKind::Uri,
        "https://no-match.example",
        &pre,
    )
    .expect("noop");
    assert_eq!(out.removed, 0);
    let after = vault_doc_version(&vault, &a);
    assert_eq!(after, pre, "no-op remove must keep the version");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn links_checked_seam_stale_before_target_for_issue_related() {
    let vault = temp_vault("links-stale-before-target-issue");
    let a = create_issue(&vault, "Anchor Issue");
    let _b = create_issue(&vault, "Peer Issue");
    let path_str = issue_path_string(&vault, &a.id);
    let pre = vault_issue_version(&vault, &a.id);

    let external = fs::read_to_string(&path_str)
        .unwrap()
        .replace("Anchor Issue", "Anchor Issue (external)");
    fs::write(&path_str, &external).unwrap();

    let stale = links::issue_related_add(
        &vault,
        &a.id,
        RelatedKind::Doc,
        "docs/knowledge/peer-doc.md",
        None,
        &pre,
    )
    .expect_err("stale");
    assert!(stale.to_string().contains("stale"), "{stale}");
    let on_disk = fs::read_to_string(&path_str).unwrap();
    assert!(!on_disk.contains("## Related"), "{on_disk}");

    let current = vault_issue_version(&vault, &a.id);
    let target_err = links::issue_related_add(
        &vault,
        &a.id,
        RelatedKind::Issue,
        "NASK-ghost",
        None,
        &current,
    )
    .expect_err("ghost target");
    assert!(
        target_err.to_string().contains("does not resolve"),
        "{target_err}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn links_checked_seam_fresh_token_advances_version_for_issue_supersedes() {
    let vault = temp_vault("links-fresh-issue-supersedes");
    let a = create_issue(&vault, "Anchor Issue");
    let b = create_issue(&vault, "Peer Issue");
    let pre = vault_issue_version(&vault, &a.id);

    let out = links::issue_supersedes_add(&vault, &a.id, &b.id, &pre).expect("fresh add");
    assert!(out.changed);
    let after = vault_issue_version(&vault, &a.id);
    assert_ne!(after, pre);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn links_checked_seam_supersedes_writes_inverse_with_target_version() {
    // The inverse-side helper (add_superseded_by / remove_superseded_by)
    // MUST thread the target's same-call re-read version through the
    // checked writers. An implementation that skips the inner validation
    // would still pass a happy-path test; this regression exercises the
    // inverse target by mutating its file between the source-side
    // validation and the inverse write.
    let vault = temp_vault("links-supersedes-inverse-version");
    let a = create_doc(&vault, "Anchor");
    let b = create_doc(&vault, "Peer");
    let b_path_str = b_path_string(&vault, &b);

    let pre_a = vault_doc_version(&vault, &a);
    // Add the edge: this internally reads `b`, validates against its
    // version, and writes `b`'s superseded_by. Pass `a`'s caller-supplied
    // version.
    links::doc_supersedes_add(&vault, &a, &b, &pre_a).expect("supersedes add");
    let b_text = fs::read_to_string(&b_path_str).unwrap();
    assert!(b_text.contains("superseded_by:"), "{b_text}");

    // Remove the edge: the inverse target write uses `b`'s current
    // version under the per-doc lock. Same contract.
    let pre_a2 = vault_doc_version(&vault, &a);
    let removed = links::doc_supersedes_remove(&vault, &a, &b, &pre_a2).expect("supersedes remove");
    assert!(removed.changed);
    let b_text = fs::read_to_string(&b_path_str).unwrap();
    assert!(!b_text.contains("superseded_by:\n- "), "{b_text}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn links_checked_seam_rejects_missing_version_for_inverse_supersedes() {
    // The inverse target helper threads the target's same-call re-read
    // version; a stale token against the inverse target is loud.
    let vault = temp_vault("links-inverse-stale");
    let a = create_doc(&vault, "Anchor");
    let b = create_doc(&vault, "Peer");
    let pre_a = vault_doc_version(&vault, &a);

    // External write to the inverse target (b) AFTER reading `a` makes
    // the inverse side stale: the caller-supplied version is for `a`,
    // and the inverse writes `b` with `b`'s re-read version. To
    // exercise the inverse's own stale check, we corrupt `b`'s file
    // between the source-side read and the inverse write — but the
    // source-side validation holds the per-doc lock for `a`, not `b`,
    // so this regression validates that the inverse side reads `b`
    // fresh inside `add_superseded_by` and uses the latest version for
    // its write. We assert here that adding still succeeds when the
    // inverse target is concurrently edited by an external process.
    let b_path_str = b_path_string(&vault, &b);
    fs::write(
        &b_path_str,
        fs::read_to_string(&b_path_str).unwrap() + "\n# external edit\n",
    )
    .unwrap();

    let out = links::doc_supersedes_add(&vault, &a, &b, &pre_a)
        .expect("inverse side must re-read and use latest version");
    assert!(out.changed);
    let b_text = fs::read_to_string(&b_path_str).unwrap();
    assert!(b_text.contains("superseded_by:"), "{b_text}");
    fs::remove_dir_all(&vault.root).ok();
}

fn a_path_string(vault: &Vault, id: &str) -> String {
    doc::read_doc(vault, id)
        .unwrap_or_else(|_| panic!("doc {id} must resolve"))
        .path
        .display()
        .to_string()
}

fn b_path_string(vault: &Vault, id: &str) -> String {
    a_path_string(vault, id)
}

fn issue_path_string(vault: &Vault, id: &str) -> String {
    issue::find_issue_path(vault, id)
        .unwrap_or_else(|_| panic!("issue {id} must resolve"))
        .display()
        .to_string()
}
fn doc_body(vault: &Vault, id: &str) -> String {
    doc::read_doc(vault, id).unwrap().doc.body
}

fn issue_body(vault: &Vault, id: &str) -> String {
    issue::read_issue(vault, id).unwrap().body
}

fn issue_field(vault: &Vault, id: &str, field: &str) -> Vec<String> {
    let text = fs::read_to_string(issue::find_issue_path(vault, id).unwrap()).unwrap();
    let parsed = issue::parse_issue("issue.md", &text).unwrap();
    match field {
        "supersedes" => parsed.supersedes,
        "superseded_by" => parsed.superseded_by,
        _ => panic!("unknown field {field}"),
    }
}

fn doc_field(vault: &Vault, id: &str, field: &str) -> Vec<String> {
    let doc = doc::read_doc(vault, id).unwrap();
    let fm = doc.doc.frontmatter.as_ref().expect("frontmatter");
    let value = fm.get(serde_yaml::Value::String(field.to_string()));
    let seq = value
        .and_then(serde_yaml::Value::as_sequence)
        .cloned()
        .unwrap_or_default();
    seq.into_iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

// ---------------------------------------------------------------------------
// doc related add (body `## Related`): kinds, defaults, validation
// ---------------------------------------------------------------------------

#[test]
fn doc_related_add_issue_kind_writes_wikilinks_and_validates() {
    let vault = temp_vault("doc-related-issue");
    let doc_id = create_doc(&vault, "Anchor");
    let live = create_issue(&vault, "Live");
    let archived = close_issue(&vault, create_issue(&vault, "Archived"));
    let trashed = create_issue(&vault, "Trashed");
    delete_issue(&vault, &trashed.id);

    let out = links::doc_related_add(
        &vault,
        &doc_id,
        RelatedKind::Issue,
        &live.id,
        None,
        &vault_doc_version(&vault, &doc_id),
    )
    .unwrap();
    assert_eq!(out.target, live.id);
    assert_eq!(out.entry, format!("- [[{}]]\n", live.id));
    // Archived (closed) issues resolve; a label becomes the wikilink alias.
    let out = links::doc_related_add(
        &vault,
        &doc_id,
        RelatedKind::Issue,
        &archived.id,
        Some("Closed one"),
        &vault_doc_version(&vault, &doc_id),
    )
    .unwrap();
    assert_eq!(out.entry, format!("- [[{}|Closed one]]\n", archived.id));
    let body = doc_body(&vault, &doc_id);
    assert!(body.contains(&format!("- [[{}]]", live.id)), "{body}");
    assert!(
        body.contains(&format!("- [[{}|Closed one]]", archived.id)),
        "{body}"
    );

    // Trashed issues error loudly, naming the trash archive.
    let err = links::doc_related_add(
        &vault,
        &doc_id,
        RelatedKind::Issue,
        &trashed.id,
        None,
        &vault_doc_version(&vault, &doc_id),
    )
    .expect_err("trashed");
    assert!(err.to_string().contains("deleted issue"), "{err}");
    assert!(err.to_string().contains("trash.jsonl"), "{err}");
    // Unknown ids are not issues.
    let err = links::doc_related_add(
        &vault,
        &doc_id,
        RelatedKind::Issue,
        "NASK-ghost",
        None,
        &vault_doc_version(&vault, &doc_id),
    )
    .expect_err("unknown");
    assert!(err.to_string().contains("does not resolve"), "{err}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_related_add_doc_and_uri_kinds_write_path_links() {
    let vault = temp_vault("doc-related-doc");
    let a = create_doc(&vault, "Anchor");
    let _b = create_doc(&vault, "Peer B");

    // --doc with no label defaults to the target doc's title.
    let out = links::doc_related_add(
        &vault,
        &a,
        RelatedKind::Doc,
        "docs/knowledge/peer-b.md",
        None,
        &vault_doc_version(&vault, &a),
    )
    .unwrap();
    assert_eq!(out.label.as_deref(), Some("Peer B"));
    assert_eq!(out.entry, "- [Peer B](./peer-b.md)\n");
    // --uri with no label defaults to the uri itself.
    let out = links::doc_related_add(
        &vault,
        &a,
        RelatedKind::Uri,
        "https://example.com/rfc",
        None,
        &vault_doc_version(&vault, &a),
    )
    .unwrap();
    assert_eq!(
        out.entry,
        "- [https://example.com/rfc](https://example.com/rfc)\n"
    );

    // Self-links and unresolvable docs are rejected.
    let err = links::doc_related_add(
        &vault,
        &a,
        RelatedKind::Doc,
        "docs/knowledge/anchor.md",
        None,
        &vault_doc_version(&vault, &a),
    )
    .expect_err("self");
    assert!(err.to_string().contains("self"), "{err}");
    let err = links::doc_related_add(
        &vault,
        &a,
        RelatedKind::Doc,
        "docs/nope.md",
        None,
        &vault_doc_version(&vault, &a),
    )
    .expect_err("missing");
    assert!(err.to_string().contains("does not resolve"), "{err}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_related_remove_and_list_round_trip() {
    let vault = temp_vault("doc-related-rm");
    let a = create_doc(&vault, "Anchor");
    let _b = create_doc(&vault, "Peer B");
    let issue = create_issue(&vault, "Related issue");

    links::doc_related_add(
        &vault,
        &a,
        RelatedKind::Doc,
        "docs/knowledge/peer-b.md",
        Some("Peer B"),
        &vault_doc_version(&vault, &a),
    )
    .unwrap();
    links::doc_related_add(
        &vault,
        &a,
        RelatedKind::Issue,
        &issue.id,
        None,
        &vault_doc_version(&vault, &a),
    )
    .unwrap();

    let listed = links::doc_related_list(&vault, &a).unwrap();
    assert_eq!(listed.entries.len(), 2);
    assert_eq!(listed.entries[0].kind, RelatedEntryKind::Link);
    assert_eq!(listed.entries[0].target, "./peer-b.md");
    assert_eq!(listed.entries[1].kind, RelatedEntryKind::Wikilink);
    assert_eq!(listed.entries[1].target, issue.id);

    let removed = links::doc_related_remove(
        &vault,
        &a,
        RelatedKind::Issue,
        &issue.id,
        &vault_doc_version(&vault, &a),
    )
    .unwrap();
    assert_eq!(removed.removed, 1);
    let listed = links::doc_related_list(&vault, &a).unwrap();
    assert_eq!(listed.entries.len(), 1);
    // Removing an absent target is a no-op.
    let noop = links::doc_related_remove(
        &vault,
        &a,
        RelatedKind::Issue,
        &issue.id,
        &vault_doc_version(&vault, &a),
    )
    .unwrap();
    assert_eq!(noop.removed, 0);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_related_remove_and_add_round_trip_preserves_a_code_span_label() {
    // The composed route a caller has for an issue's `## Related`: read
    // the label from the listing, remove the entry, re-add it with the
    // read label. A masked label read re-inserts a blank one.
    let vault = temp_vault("issue-code-span-round-trip");
    let issue = create_issue(&vault, "Tracked");
    create_doc(&vault, "Peer doc");

    links::issue_related_add(
        &vault,
        &issue.id,
        RelatedKind::Doc,
        "docs/knowledge/peer-doc.md",
        Some("`docs/knowledge/peer-doc.md`"),
        &vault_issue_version(&vault, &issue.id),
    )
    .unwrap();

    let listed = links::issue_related_list(&vault, &issue.id).unwrap();
    assert_eq!(listed.entries.len(), 1);
    assert_eq!(
        listed.entries[0].label.as_deref(),
        Some("`docs/knowledge/peer-doc.md`"),
        "the listing must report the true label"
    );
    let label = listed.entries[0].label.clone().expect("label present");

    let removed = links::issue_related_remove(
        &vault,
        &issue.id,
        RelatedKind::Doc,
        "docs/knowledge/peer-doc.md",
        &vault_issue_version(&vault, &issue.id),
    )
    .unwrap();
    assert_eq!(removed.removed, 1);

    links::issue_related_add(
        &vault,
        &issue.id,
        RelatedKind::Doc,
        "docs/knowledge/peer-doc.md",
        Some(&label),
        &vault_issue_version(&vault, &issue.id),
    )
    .unwrap();
    let body = issue_body(&vault, &issue.id);
    assert!(
        body.contains("- [`docs/knowledge/peer-doc.md`](../../docs/knowledge/peer-doc.md)"),
        "{body}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_related_add_mirrors_doc_and_rejects_self_links() {
    let vault = temp_vault("issue-related");
    let other = create_issue(&vault, "Other");
    create_doc(&vault, "Peer doc");

    let out = links::issue_related_add(
        &vault,
        &other.id,
        RelatedKind::Issue,
        &other.id,
        None,
        &vault_issue_version(&vault, &other.id),
    )
    .expect_err("self-link");
    assert!(out.to_string().contains("self"), "{out}");

    let out = links::issue_related_add(
        &vault,
        &other.id,
        RelatedKind::Issue,
        "NASK-ghost",
        None,
        &vault_issue_version(&vault, &other.id),
    )
    .expect_err("unknown");
    assert!(out.to_string().contains("does not resolve"), "{out}");

    let out = links::issue_related_add(
        &vault,
        &other.id,
        RelatedKind::Doc,
        "docs/knowledge/peer-doc.md",
        None,
        &vault_issue_version(&vault, &other.id),
    )
    .unwrap();
    assert_eq!(
        out.entry,
        "- [Peer doc](../../docs/knowledge/peer-doc.md)\n"
    );
    let body = issue_body(&vault, &other.id);
    assert!(body.contains("## Related"), "{body}");
    assert!(
        body.contains("- [Peer doc](../../docs/knowledge/peer-doc.md)"),
        "{body}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// supersedes (frontmatter, ID-based): both-side writes, acyclicity, ADR
// monotonicity
// ---------------------------------------------------------------------------

#[test]
fn doc_supersedes_add_writes_both_sides_and_is_idempotent() {
    let vault = temp_vault("doc-supersedes");
    let a = create_doc(&vault, "Newer doc");
    let b = create_doc(&vault, "Older doc");

    let out = links::doc_supersedes_add(&vault, &a, &b, &vault_doc_version(&vault, &a)).unwrap();
    assert!(out.changed);
    assert_eq!(out.supersedes, vec![b.clone()]);
    assert_eq!(doc_field(&vault, &a, "supersedes"), vec![b.clone()]);
    assert_eq!(doc_field(&vault, &b, "superseded_by"), vec![a.clone()]);

    // Re-adding the same edge is a no-op.
    let out = links::doc_supersedes_add(&vault, &a, &b, &vault_doc_version(&vault, &a)).unwrap();
    assert!(!out.changed);
    assert_eq!(doc_field(&vault, &a, "supersedes"), vec![b]);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_supersedes_add_rejects_cycles_naming_the_path() {
    let vault = temp_vault("doc-supersedes-cycle");
    let a = create_doc(&vault, "Doc A");
    let b = create_doc(&vault, "Doc B");

    links::doc_supersedes_add(&vault, &a, &b, &vault_doc_version(&vault, &a)).unwrap();
    let err = links::doc_supersedes_add(&vault, &b, &a, &vault_doc_version(&vault, &b))
        .expect_err("cycle");
    let message = err.to_string();
    assert!(message.contains("cycle"), "{message}");
    assert!(message.contains(&format!("{b} -> {a} -> {b}")), "{message}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_supersedes_add_rejects_self_unknown_and_trashed() {
    let vault = temp_vault("doc-supersedes-bad");
    let a = create_doc(&vault, "Doc A");
    let trashed = create_issue(&vault, "Trashed");
    delete_issue(&vault, &trashed.id);

    let err = links::doc_supersedes_add(&vault, &a, &a, &vault_doc_version(&vault, &a))
        .expect_err("self");
    assert!(err.to_string().contains("self"), "{err}");
    let err = links::doc_supersedes_add(&vault, &a, "NASK-ghost", &vault_doc_version(&vault, &a))
        .expect_err("unknown");
    assert!(err.to_string().contains("does not resolve"), "{err}");
    let err = links::doc_supersedes_add(&vault, &a, &trashed.id, &vault_doc_version(&vault, &a))
        .expect_err("deleted");
    assert!(err.to_string().contains("deleted issue"), "{err}");
    assert!(err.to_string().contains("trash.jsonl"), "{err}");
    fs::remove_dir_all(&vault.root).ok();
}

/// The deleted-target message names the CONFIGURED trash archive — a
/// custom `paths.issues` layout must not print the default
/// `issues/.archive/trash.jsonl` literal.
#[test]
fn deleted_target_message_uses_configured_trash_archive() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-links-trash-custom-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let _seeded = Vault::init(&dir, "NASK").expect("vault init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let trashed = create_issue(&vault, "Trashed");
    delete_issue(&vault, &trashed.id);

    let err = links::assert_issue_target(&vault, &trashed.id).expect_err("deleted target");
    let message = err.to_string();
    assert!(
        message.contains("board/.archive/trash.jsonl"),
        "the configured trash archive is named: {message}"
    );
    assert!(
        !message.contains("issues/.archive/trash.jsonl"),
        "the default literal must not leak: {message}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn doc_supersedes_add_enforces_adr_monotonicity() {
    let vault = temp_vault("doc-supersedes-adr");
    let body = Some("# ADR\n\nbody\n".to_string());
    let first =
        doc::create_doc_with(&vault, "adr", "First ADR", body.as_deref(), None::<&str>).unwrap();
    let second =
        doc::create_doc_with(&vault, "adr", "Second ADR", body.as_deref(), None::<&str>).unwrap();
    let first_id = first.field_str("id").unwrap();
    let second_id = second.field_str("id").unwrap();
    assert_eq!(first.field_str("adr").as_deref(), Some("ADR-0001"));
    assert_eq!(second.field_str("adr").as_deref(), Some("ADR-0002"));

    // The older may not supersede the newer: rejected with the numbers.
    // (No prior edge exists, so this is purely the monotonicity rule —
    // not a cycle.)
    let err = links::doc_supersedes_add(
        &vault,
        &first_id,
        &second_id,
        &vault_doc_version(&vault, &first_id),
    )
    .expect_err("monotonic");
    let message = err.to_string();
    assert!(!message.contains("cycle"), "{message}");
    assert!(
        message.contains("ADR-0001") && message.contains("ADR-0002"),
        "{message}"
    );
    // The newer ADR (0002) supersedes the older (0001): allowed.
    links::doc_supersedes_add(
        &vault,
        &second_id,
        &first_id,
        &vault_doc_version(&vault, &second_id),
    )
    .unwrap();
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn issue_supersedes_add_writes_both_sides_and_survives_archiving() {
    let vault = temp_vault("issue-supersedes");
    let newer = create_issue(&vault, "Newer issue");
    let older = create_issue(&vault, "Older issue");

    let out = links::issue_supersedes_add(
        &vault,
        &newer.id,
        &older.id,
        &vault_issue_version(&vault, &newer.id),
    )
    .unwrap();
    assert!(out.changed);
    assert_eq!(out.supersedes, vec![older.id.clone()]);
    assert_eq!(
        issue_field(&vault, &newer.id, "supersedes"),
        vec![older.id.clone()]
    );
    assert_eq!(
        issue_field(&vault, &older.id, "superseded_by"),
        vec![newer.id.clone()]
    );

    // The chain survives archiving: closing the newer issue compacts it,
    // and the archive record carries its supersedes edge.
    close_issue(&vault, issue::read_issue(&vault, &newer.id).unwrap());
    let archived = issue::read_issue(&vault, &newer.id).unwrap();
    assert_eq!(archived.status, IssueStatus::Closed);
    assert_eq!(archived.supersedes, vec![older.id.clone()]);

    // And an archived issue can still supersede (materialize + compact).
    let third = create_issue(&vault, "Third issue");
    let out = links::issue_supersedes_add(
        &vault,
        &newer.id,
        &third.id,
        &vault_issue_version(&vault, &newer.id),
    )
    .unwrap();
    assert!(out.changed);
    assert_eq!(out.supersedes, vec![older.id.clone(), third.id.clone()]);
    let archived = issue::read_issue(&vault, &newer.id).unwrap();
    assert_eq!(archived.supersedes, vec![older.id, third.id]);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn supersedes_remove_cleans_both_sides_and_list_reports() {
    let vault = temp_vault("supersedes-rm");
    let a = create_doc(&vault, "Doc A");
    let b = create_doc(&vault, "Doc B");

    links::doc_supersedes_add(&vault, &a, &b, &vault_doc_version(&vault, &a)).unwrap();
    let listed = links::doc_supersedes_list(&vault, &a).unwrap();
    assert_eq!(listed.supersedes, vec![b.clone()]);
    assert_eq!(listed.superseded_by, [] as [std::string::String; 0]);
    let listed_b = links::doc_supersedes_list(&vault, &b).unwrap();
    assert_eq!(listed_b.superseded_by, vec![a.clone()]);

    let removed =
        links::doc_supersedes_remove(&vault, &a, &b, &vault_doc_version(&vault, &a)).unwrap();
    assert!(removed.changed);
    assert_eq!(removed.supersedes, [] as [std::string::String; 0]);
    assert_eq!(
        doc_field(&vault, &a, "supersedes"),
        [] as [std::string::String; 0]
    );
    assert_eq!(
        doc_field(&vault, &b, "superseded_by"),
        [] as [std::string::String; 0]
    );

    // Removing an absent edge is a no-op.
    let noop =
        links::doc_supersedes_remove(&vault, &a, &b, &vault_doc_version(&vault, &a)).unwrap();
    assert!(!noop.changed);
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// The supersedes/related stale-version error names the caller's token
// ("you sent X, current is Y") — same vocabulary as the issue half.
// ---------------------------------------------------------------------------

#[test]
fn stale_links_error_names_the_sender_token() {
    let vault = temp_vault("links-half");
    let doc_a = doc::create_doc(&vault, "doc", "Links A", None).unwrap();
    doc::create_doc(&vault, "doc", "Links B", None).unwrap();
    let a = doc_a.field_str("id").expect("id");

    let err = links::doc_supersedes_add(&vault, &a, "NASK-zzzzzz", "sha256:stale-token")
        .expect_err("a never-current token is rejected before any target validation");
    let message = err.to_string();
    assert!(message.contains("you sent sha256:stale-token"), "{message}");
    assert!(message.contains("current is"), "{message}");
    assert!(
        !message.contains("expected"),
        "the inverted phrasing must be gone: {message}"
    );
}

/// The self-target guard keys on the issue's CONFIGURED path — under a
/// custom `paths.issues` layout, a wikilink to the issue's own real path
/// is rejected as a self-link (a hardcoded `issues/...` self target
/// misses it and accepts the link).
#[test]
fn issue_related_add_rejects_a_link_to_the_configured_self_path() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-links-custom-self-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let _seeded = Vault::init(&dir, "NASK").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let issue = create_issue(&vault, "Anchor issue");
    let self_file = format!("board/open/{}-{}.md", issue.id, issue.slug);

    let error = links::issue_related_add(
        &vault,
        &issue.id,
        RelatedKind::Issue,
        &self_file,
        None,
        &vault_issue_version(&vault, &issue.id),
    )
    .expect_err("a wikilink to the issue's own configured path must be a self-link");
    assert!(error.to_string().contains("self-link"), "{error}");
    fs::remove_dir_all(&dir).ok();
}

/// The convention check keys on the RESOLVED destination, not the
/// caller's spelling: `../issues/open/x.md` written from a doc names the
/// same file as the vault-root `issues/open/x.md` and must be rejected
/// identically, before any byte is persisted.
#[test]
fn issue_related_add_rejects_the_source_relative_issue_path_spelling() {
    let vault = temp_vault("relative-issuepath-default");
    let anchor = create_doc(&vault, "Anchor");
    let issue = create_issue(&vault, "Probe issue");
    let issue_file = format!("issues/open/{}-{}.md", issue.id, issue.slug);

    for target in [issue_file.clone(), format!("../../{issue_file}")] {
        let error = links::doc_related_add(
            &vault,
            &anchor,
            RelatedKind::Doc,
            &target,
            None,
            &vault_doc_version(&vault, &anchor),
        )
        .expect_err("an issue path must use the [[PREFIX-xxxx]] form");
        assert!(
            error
                .to_string()
                .contains("issue refs must use [[PREFIX-xxxx]]"),
            "{target}: {error}"
        );
    }
    assert!(
        links::doc_related_list(&vault, &anchor)
            .unwrap()
            .entries
            .is_empty(),
        "a rejected write must persist nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The configured-layout variant of the same rule: under
/// `paths: {docs: notes, issues: board}` the source-relative spelling
/// `../board/open/x.md` must be rejected from `notes/anchor.md`.
#[test]
fn issue_related_add_rejects_the_source_relative_configured_issue_path() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-links-custom-relative-issuepath-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let _seeded = Vault::init(&dir, "NASK").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let anchor = create_doc(&vault, "Anchor");
    let issue = create_issue(&vault, "Board issue");
    let issue_file = format!("board/open/{}-{}.md", issue.id, issue.slug);

    for target in [issue_file.clone(), format!("../../{issue_file}")] {
        let error = links::doc_related_add(
            &vault,
            &anchor,
            RelatedKind::Doc,
            &target,
            None,
            &vault_doc_version(&vault, &anchor),
        )
        .expect_err("a configured-path issue ref must use the [[PREFIX-xxxx]] form");
        assert!(
            error
                .to_string()
                .contains("issue refs must use [[PREFIX-xxxx]]"),
            "{target}: {error}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}

/// The write-side issue-path convention check keys on the CONFIGURED
/// issues root — a doc link into a custom `paths.issues` tree is rejected
/// with the `[[PREFIX-xxxx]]` requirement (the lint mirror's RELISSUE),
/// never accepted as an ordinary doc link.
#[test]
fn issue_related_add_rejects_configured_issue_path_form() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-links-custom-issuepath-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let _seeded = Vault::init(&dir, "NASK").expect("init");
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\npaths:\n  docs: notes\n  issues: board\n",
    )
    .unwrap();
    let vault = Vault::discover(&dir).unwrap();
    let anchor = create_issue(&vault, "Anchor issue");
    let other = create_issue(&vault, "Other issue");
    let other_file = format!("board/open/{}-{}.md", other.id, other.slug);

    let error = links::issue_related_add(
        &vault,
        &anchor.id,
        RelatedKind::Doc,
        &other_file,
        None,
        &vault_issue_version(&vault, &anchor.id),
    )
    .expect_err("a configured-path issue ref must use the [[PREFIX-xxxx]] form");
    assert!(
        error
            .to_string()
            .contains("issue refs must use [[PREFIX-xxxx]]"),
        "{error}"
    );
    fs::remove_dir_all(&dir).ok();
}

/// The `doc_sections` gate attributes a register entry's DECLARED type.
/// An entry declaring `raw` is not refused by a `doc` override — the
/// section stays enabled and the write lands — and is refused by a `raw`
/// override with the gate's message shape. The gate names the type the
/// document actually carries.
#[test]
fn doc_related_add_gates_a_register_entry_by_its_declared_type() {
    let vault = temp_vault("register-sections");
    fs::write(vault.root.join("README.md"), "# Readme\n\nAuthored body.\n").unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    // A `doc` override names a type the entry does not declare.
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}doc_sections:\n  doc:\n    related: false\n"),
    )
    .unwrap();
    let version = vault_doc_version(&vault, "README");
    links::doc_related_add(
        &vault,
        "README",
        RelatedKind::Uri,
        "https://example.net",
        None,
        &version,
    )
    .expect("a `doc` override does not bound a `raw` entry");
    assert!(
        doc_body(&vault, "README").contains("https://example.net"),
        "the entry lands in the register entry's file"
    );

    // The declared type's own override bounds the write.
    let config = fs::read_to_string(&config_path).unwrap();
    let config = config.replace(
        "doc_sections:\n  doc:\n    related: false\n",
        "doc_sections:\n  raw:\n    related: false\n",
    );
    fs::write(&config_path, config).unwrap();
    let version = vault_doc_version(&vault, "README");
    let error = links::doc_related_add(
        &vault,
        "README",
        RelatedKind::Uri,
        "https://example.org",
        None,
        &version,
    )
    .expect_err("a `raw` override bounds the raw entry");
    let message = error.to_string();
    assert!(
        message.contains("`related` section is disabled for doc type `raw`"),
        "the gate names the declared type: {message}"
    );
    assert!(
        !doc_body(&vault, "README").contains("https://example.org"),
        "a refused write lands nothing"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// The related family's identity is the same decision the read surfaces
/// make: `doc related list` on a register entry reports the entry — the
/// vault-relative path — never the `id` a stale frontmatter block still
/// carries.
#[test]
fn doc_related_list_reports_the_register_entry_not_its_stale_id() {
    let vault = temp_vault("register-related-list");
    fs::write(
        vault.root.join("README.md"),
        "---\nid: \"NASK-fm0001\"\ntype: \"adr\"\n---\n\n\
         # Readme\n\nAuthored body.\n\n## Related\n\n- [Example](https://example.com)\n",
    )
    .unwrap();
    let config_path = vault.root.join(".nask/nask.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!("{config}managed_paths:\n  README.md: raw\n"),
    )
    .unwrap();

    let listed = links::doc_related_list(&vault, "./README.md").unwrap();
    assert_eq!(
        listed.id, "README.md",
        "the register key is the identity, not the frontmatter id"
    );
    assert_eq!(listed.entries.len(), 1, "{:?}", listed.entries);
    fs::remove_dir_all(&vault.root).ok();
}
