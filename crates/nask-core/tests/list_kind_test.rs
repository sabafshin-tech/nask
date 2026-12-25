// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The unified `list(kind)` engine seam.
//!
//! Contract under test:
//! - [`nask_core::issue::filter_issues`] — the ONE shared issue filter
//!   (status + type + labels + parent) serving the CLI `issue list`
//!   porcelain and the `list` tool's issue arm. The `issue_type` filter
//!   validates LOUDLY against the vault's type machine, naming the valid
//!   types.
//! - [`nask_core::doc::validate_doc_type`] — the loud doc-side type
//!   gate: an unknown type errors loudly on the unified `list` tool,
//!   naming the valid doc types.
//! - [`nask_core::unified::paginate`] — the limit/offset window over
//!   list payloads (the default limit is the `search` precedent, 20).
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::PathBuf;
use std::sync::LazyLock;

use nask_core::{
    doc,
    issue::{self, IssueStatus},
    unified::paginate,
    vault::Vault,
    workflow::TypeMachine,
};

fn temp_vault(name: &str) -> Vault {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-listkind-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").expect("vault init")
}

/// The pool template issue: created once in the shared pool vault and
/// cloned per call.
///
/// The pool vault is process-scoped and shared by every test in this binary,
/// so it deliberately builds its path from the containment root without the
/// thread-registered cleanup: a registration would reap the pool when the
/// first creating test thread exits, racing its concurrent users. Creating
/// per call would race the slug allocator too, whose scan-then-write window
/// two callers can enter together.
static POOLED_TEMPLATE: LazyLock<issue::Issue> = LazyLock::new(|| {
    let vault = Vault::init(&pool_vault_root(), "NASK").expect("pool vault init");
    issue::create_issue(&vault, "Pooled", None).expect("create issue")
});

/// The process-scoped pool vault every pooled issue shares.
fn pool_vault_root() -> PathBuf {
    nask_core::test_support::scratch_root()
        .join(format!("nask-listkind-pool-{}", std::process::id()))
}

/// An in-memory issue with the given type/status/labels (no file
/// writes — `filter_issues` operates on the parsed pool): a clone of the
/// shared pool template.
fn pooled_issue(id: &str, issue_type: &str, status: IssueStatus, labels: &[&str]) -> issue::Issue {
    let mut issue = POOLED_TEMPLATE.clone();
    issue.id = id.to_string();
    issue.r#type = issue_type.to_string();
    issue.status = status;
    issue.labels = labels.iter().map(|label| (*label).to_string()).collect();
    issue
}

/// The pool vault is shared by every test thread in this binary, so
/// concurrent `pooled_issue` callers must never collide: every call
/// returns its own issue, and the shared vault never ends up with two
/// issue files carrying the same slug suffix.
#[test]
fn pooled_issue_creation_is_race_free_under_concurrency() {
    use std::collections::HashMap;
    use std::sync::Barrier;
    use std::thread;

    const CALLERS: usize = 32;
    let start = Barrier::new(CALLERS);
    thread::scope(|scope| {
        for _ in 0..CALLERS {
            let start = &start;
            scope.spawn(move || {
                // Enter the shared pool path together, the way parallel
                // tests in one binary do.
                start.wait();
                let issue = pooled_issue("NASK-race01", "task", IssueStatus::Open, &["ui"]);
                assert_eq!(issue.id, "NASK-race01");
                assert_eq!(issue.r#type, "task");
                assert_eq!(issue.status, IssueStatus::Open);
                assert_eq!(issue.labels, vec!["ui".to_string()]);
            });
        }
    });

    // `<PREFIX>-<6-base36>-<slug>.md`: the slug suffix must be unique
    // across the pool, however the creates interleaved.
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut duplicates: Vec<String> = Vec::new();
    for entry in fs::read_dir(pool_vault_root().join("issues").join("open")).expect("pool open dir")
    {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        let slug = stem
            .splitn(3, '-')
            .nth(2)
            .expect("id-slug stem")
            .to_string();
        if let Some(previous) = seen.insert(slug.clone(), name.clone()) {
            duplicates.push(format!("{slug}: {name} collides with {previous}"));
        }
    }
    assert!(
        duplicates.is_empty(),
        "concurrent creates shared a slug: {duplicates:?}"
    );
}

// ---------------------------------------------------------------------------
// filter_issues — the shared issue-side filter (status + type + labels + parent)
// ---------------------------------------------------------------------------

#[test]
fn filter_issues_applies_status_type_and_labels() {
    let vault = temp_vault("filter");
    let machine: TypeMachine = vault.type_machine().expect("type machine");
    let issues = vec![
        pooled_issue("NASK-aaa001", "task", IssueStatus::Open, &["infra"]),
        pooled_issue(
            "NASK-aaa002",
            "bug",
            IssueStatus::InProgress,
            &["infra", "ui"],
        ),
        pooled_issue("NASK-aaa003", "task", IssueStatus::Open, &[]),
        pooled_issue("NASK-aaa004", "feature", IssueStatus::Open, &["ui"]),
    ];

    // No filters: everything survives.
    let mut all = issues.clone();
    issue::filter_issues(&mut all, None, None, &[], None, &machine).expect("no filters");
    assert_eq!(all.len(), 4);

    // Status only.
    let mut by_status = issues.clone();
    issue::filter_issues(
        &mut by_status,
        Some(IssueStatus::InProgress),
        None,
        &[],
        None,
        &machine,
    )
    .expect("status filter");
    assert_eq!(
        by_status.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["NASK-aaa002"]
    );

    // Type only: exact frontmatter `type` match.
    let mut by_type = issues.clone();
    issue::filter_issues(&mut by_type, None, Some("task"), &[], None, &machine)
        .expect("type filter");
    assert_eq!(
        by_type.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["NASK-aaa001", "NASK-aaa003"]
    );

    // Labels: any-match semantics (the CLI `--label` contract).
    let mut by_label = issues.clone();
    issue::filter_issues(
        &mut by_label,
        None,
        None,
        &["ui".to_string()],
        None,
        &machine,
    )
    .expect("label filter");
    assert_eq!(
        by_label.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["NASK-aaa002", "NASK-aaa004"]
    );

    // Combined: status ∧ type ∧ label intersect.
    let mut combined = issues;
    issue::filter_issues(
        &mut combined,
        Some(IssueStatus::Open),
        Some("task"),
        &["infra".to_string()],
        None,
        &machine,
    )
    .expect("combined filter");
    assert_eq!(
        combined.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["NASK-aaa001"]
    );
}

/// An unknown issue type is a LOUD error naming the valid types — never
/// a silent empty result.
#[test]
fn filter_issues_rejects_unknown_type_loudly_naming_valid_values() {
    let vault = temp_vault("filter-unknown-type");
    let machine = vault.type_machine().expect("type machine");
    let mut issues = vec![pooled_issue("NASK-aaa001", "task", IssueStatus::Open, &[])];

    let error = issue::filter_issues(&mut issues, None, Some("taask"), &[], None, &machine)
        .expect_err("unknown type must be loud");
    let message = error.to_string();
    assert!(
        message.contains("taask"),
        "the error names the offending type: {message}"
    );
    assert!(
        message.contains("task") && message.contains("bug") && message.contains("feature"),
        "the error lists the valid types: {message}"
    );
    // The pool is untouched by the failed filter.
    assert_eq!(issues.len(), 1);
}

/// The `parent` clause of the shared filter: the LIVE children of the
/// named parent only (the parent itself never appears), an unknown
/// parent value is an EMPTY result (filter semantics, never an error), a
/// childless or leaf-type parent yields empty, and the clause composes
/// with the status/type/label filters as an intersection.
#[test]
fn filter_issues_applies_the_parent_clause() {
    let vault = temp_vault("filter-parent");
    let machine: TypeMachine = vault.type_machine().expect("type machine");

    let mut epic = pooled_issue("NASK-aaa001", "epic", IssueStatus::Open, &[]);
    epic.parent = None;
    let mut child_open = pooled_issue("NASK-aaa002", "task", IssueStatus::Open, &["ui"]);
    child_open.parent = Some("NASK-aaa001".to_string());
    let mut child_closed = pooled_issue("NASK-aaa003", "task", IssueStatus::Closed, &[]);
    child_closed.parent = Some("NASK-aaa001".to_string());
    let mut other_child = pooled_issue("NASK-aaa004", "task", IssueStatus::Open, &[]);
    other_child.parent = Some("NASK-aaa999".to_string());
    let issues = vec![epic, child_open, child_closed, other_child];

    // No parent filter: nothing is dropped (the default is unchanged).
    let mut all = issues.clone();
    issue::filter_issues(&mut all, None, None, &[], None, &machine).expect("no filters");
    assert_eq!(all.len(), 4);

    // The children of the named parent, and only those.
    let mut children = issues.clone();
    issue::filter_issues(
        &mut children,
        None,
        None,
        &[],
        Some("NASK-aaa001"),
        &machine,
    )
    .expect("parent filter");
    assert_eq!(
        children.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["NASK-aaa002", "NASK-aaa003"]
    );

    // An unknown parent value is an empty result, never an error.
    let mut unknown = issues.clone();
    issue::filter_issues(&mut unknown, None, None, &[], Some("NASK-zzz999"), &machine)
        .expect("an unknown parent is filter semantics, not an error");
    assert!(unknown.is_empty(), "an unknown parent yields empty");

    // A childless parent yields empty too.
    let mut childless = issues.clone();
    issue::filter_issues(
        &mut childless,
        None,
        None,
        &[],
        Some("NASK-aaa002"),
        &machine,
    )
    .expect("a childless parent is not an error");
    assert!(childless.is_empty(), "a childless parent yields empty");

    // Composed with status/type/label: the intersection of every clause.
    let mut composed = issues;
    issue::filter_issues(
        &mut composed,
        Some(IssueStatus::Open),
        Some("task"),
        &["ui".to_string()],
        Some("NASK-aaa001"),
        &machine,
    )
    .expect("composed filter");
    assert_eq!(
        composed.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["NASK-aaa002"]
    );
}

// ---------------------------------------------------------------------------
// validate_doc_type — the loud doc-side type gate
// ---------------------------------------------------------------------------

#[test]
fn validate_doc_type_accepts_known_and_rejects_unknown_loudly() {
    let vault = temp_vault("doc-type-gate");
    doc::validate_doc_type(&vault, "doc").expect("the built-in `doc` type is valid");
    doc::validate_doc_type(&vault, "adr").expect("the built-in `adr` type is valid");

    let error =
        doc::validate_doc_type(&vault, "no-such-type").expect_err("unknown doc type must be loud");
    let message = error.to_string();
    assert!(
        message.contains("no-such-type"),
        "the error names the offending type: {message}"
    );
    assert!(
        message.contains("doc") && message.contains("adr"),
        "the error lists the valid doc types: {message}"
    );
}

// ---------------------------------------------------------------------------
// paginate — the limit/offset window
// ---------------------------------------------------------------------------

#[test]
fn paginate_windows_by_limit_and_offset() {
    let items: Vec<usize> = (0..30).collect();

    // Default: no limit, no offset — everything (an unbounded shape stays
    // reachable explicitly).
    assert_eq!(paginate(items.clone(), None, 0).expect("no window"), items);

    // Limit only: the first `limit` items (default limit = 20 lives at
    // the caller; the window itself is mechanical).
    assert_eq!(
        paginate(items.clone(), Some(3), 0).expect("limit window"),
        vec![0, 1, 2]
    );

    // Offset only.
    assert_eq!(
        paginate(items.clone(), None, 28).expect("offset window"),
        vec![28, 29]
    );

    // Offset + limit: the page.
    assert_eq!(
        paginate(items.clone(), Some(5), 10).expect("paged window"),
        vec![10, 11, 12, 13, 14]
    );

    // Offset past the end: an empty page, not an error.
    assert_eq!(
        paginate(items.clone(), Some(5), 99).expect("past-end window"),
        [] as [usize; 0]
    );

    // Limit beyond the remainder: whatever is left.
    assert_eq!(
        paginate(items, Some(50), 25).expect("long page"),
        vec![25, 26, 27, 28, 29]
    );
}

/// A zero limit is loud pagination misuse ("limit must be >= 1").
#[test]
fn paginate_rejects_zero_limit_loudly() {
    let error = paginate::<usize>(vec![], Some(0), 0).expect_err("limit 0 must be loud");
    assert!(
        error.to_string().contains("limit"),
        "the error names the parameter: {error}"
    );
}

// ---------------------------------------------------------------------------
// List pagination DTO wire shape
// ---------------------------------------------------------------------------

/// The shared `PageInfo` rides flat in every `ListResult` arm under the
/// same `limit`, `offset`, `total` field names, beside the `kind` tag and
/// the row fields.
#[test]
fn list_result_carries_one_shared_page_info_on_every_arm() {
    use nask_api::{ListBody, ListResult, PageInfo};

    let cases = [
        (
            ListResult {
                body: ListBody::Doc {
                    docs: Vec::new(),
                    unimported: Vec::new(),
                    errors: Vec::new(),
                },
                page: PageInfo::new(5, 0, 12),
            },
            "doc",
        ),
        (
            ListResult {
                body: ListBody::Issue { issues: Vec::new() },
                page: PageInfo::new(5, 55, 57),
            },
            "issue",
        ),
        (
            ListResult {
                body: ListBody::Ready { issues: Vec::new() },
                page: PageInfo::new(20, 0, 3),
            },
            "ready",
        ),
    ];
    for (result, kind) in cases {
        let json = serde_json::to_value(&result).expect("list result serializes");
        assert_eq!(json["kind"], kind, "{json}");
        for field in ["limit", "offset", "total"] {
            assert!(json.get(field).is_some(), "missing {field}: {json}");
        }
    }
}

/// The CLI list envelopes carry the same `limit`, `offset`, `total`
/// field names as the MCP `list` result.
#[test]
fn cli_list_results_carry_the_same_page_fields() {
    use nask_api::{DocListResult, IssueListResult, PageInfo};

    let docs = DocListResult {
        docs: Vec::new(),
        unimported: Vec::new(),
        errors: Vec::new(),
        page: PageInfo::new(3, 0, 3),
    };
    let json = serde_json::to_value(&docs).expect("doc list serializes");
    assert_eq!(json["limit"], 3, "{json}");
    assert_eq!(json["offset"], 0, "{json}");
    assert_eq!(json["total"], 3, "{json}");
    assert!(json.get("docs").is_some(), "{json}");

    let issues = IssueListResult {
        issues: Vec::new(),
        page: PageInfo::new(2, 0, 3),
    };
    let json = serde_json::to_value(&issues).expect("issue list serializes");
    assert_eq!(json["limit"], 2, "{json}");
    assert_eq!(json["offset"], 0, "{json}");
    assert_eq!(json["total"], 3, "{json}");
    assert!(json.get("issues").is_some(), "{json}");
}

/// The continuation is derived from `offset + rows.len() < total`: a
/// partial page names the next offset, while a full page, a tail page,
/// and an offset past the end carry none.
#[test]
fn page_info_derives_the_continuation_from_offset_rows_and_total() {
    use nask_api::PageInfo;

    let partial = PageInfo::new(5, 0, 12);
    assert_eq!(partial.next_offset(5), Some(5));
    let tail = PageInfo::new(5, 5, 12);
    assert_eq!(tail.next_offset(7), None);
    let full = PageInfo::new(10, 0, 12);
    assert_eq!(full.next_offset(12), None);
    let past_end = PageInfo::new(5, 20, 12);
    assert_eq!(past_end.next_offset(0), None);
    let empty = PageInfo::new(0, 0, 0);
    assert_eq!(empty.next_offset(0), None);
}
