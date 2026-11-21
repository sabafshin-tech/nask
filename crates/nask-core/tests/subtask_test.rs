// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! In-issue subtask checklist tests: `## Subtasks` section
//! parsing (tolerant), positional toggling (source-preserving), History
//! entries with actor/reason, and section creation on first set.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::issue::{Issue, IssueStatus, Priority, create_issue, parse_issue, render_issue};
use nask_core::subtask::{
    SubtaskError, set_subtask, set_subtask_in_body, subtasks, unchecked_count, unchecked_in_body,
};

/// A body with a `## Subtasks` section: 3 items, mixed state.
const BODY_WITH_SUBTASKS: &str = "\
Design the layout.

## Subtasks

- [ ] Fix the bug
- [x] Ship it
- [ ] Write docs
";

/// The evidence-quote shape: a checklist — including a literal
/// `## Subtasks` heading — quoted inside a fence. None of it is the
/// issue's checklist.
const BODY_WITH_FENCED_CHECKLIST: &str = "\
The tool reported:

```markdown
## Subtasks

- [ ] fenced item one
- [x] fenced item two
```

That is all.
";

fn make_issue() -> Issue {
    Issue {
        id: "NASK-ab12".to_string(),
        title: "Fix the thing".to_string(),
        r#type: "task".to_string(),
        parent: None,
        status: IssueStatus::Open,
        priority: Priority::PriorityUnassigned,
        labels: vec!["bug".to_string()],
        created_at: "2026-08-01T10:00:00Z".to_string(),
        updated_at: "2026-08-01T10:00:00Z".to_string(),
        body: BODY_WITH_SUBTASKS.to_string(),
        history: vec![],
        subtasks: vec![],
        related_issues: vec![],
        supersedes: vec![],
        superseded_by: vec![],
        blocked_by: vec![],
        blocks: vec![],
        comments: vec![],
        project: None,
        slug: String::new(),
        linked_commits: None,
        extra: serde_yaml::Mapping::new(),
    }
}

// ---------------------------------------------------------------------------
// parsing
// ---------------------------------------------------------------------------

#[test]
fn subtasks_parses_items_with_indices_and_states() {
    let items = subtasks(BODY_WITH_SUBTASKS).expect("section present");
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].index, 1);
    assert!(!items[0].done);
    assert_eq!(items[0].text, "Fix the bug");
    assert_eq!(items[1].index, 2);
    assert!(items[1].done);
    assert_eq!(items[1].text, "Ship it");
    assert_eq!(items[2].index, 3);
    assert!(!items[2].done);
    assert_eq!(items[2].text, "Write docs");
}

#[test]
fn subtasks_is_tolerant_of_x_uppercase_bullets_and_indentation() {
    let body = "\
## Subtasks

- [X] uppercase checked
  - [x] indented checked
* [ ] star bullet
+ [ ] plus bullet
";
    let items = subtasks(body).expect("section present");
    assert_eq!(items.len(), 4);
    assert!(items[0].done, "[X] counts as done");
    assert_eq!(items[0].text, "uppercase checked");
    assert!(items[1].done, "indented [x] counts as done");
    assert_eq!(items[1].text, "indented checked");
    assert!(!items[2].done);
    assert_eq!(items[2].text, "star bullet");
    assert!(!items[3].done);
    assert_eq!(items[3].text, "plus bullet");
}

#[test]
fn subtasks_ignores_non_checkbox_lines_inside_section() {
    let body = "\
## Subtasks

Do these in order:

- [ ] first

Paragraph between items.

- [x] second
";
    let items = subtasks(body).expect("section present");
    assert_eq!(items.len(), 2, "prose lines must not become items");
    assert_eq!(items[0].text, "first");
    assert_eq!(items[1].text, "second");
    // Positional identity counts checkbox items only.
    assert_eq!(items[0].index, 1);
    assert_eq!(items[1].index, 2);
}

#[test]
fn subtasks_stops_at_next_heading() {
    let body = "\
## Subtasks

- [ ] a

## Other Section

- [ ] not a subtask
";
    let items = subtasks(body).expect("section present");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].text, "a");
}

#[test]
fn subtasks_returns_none_without_section_or_items() {
    assert_eq!(subtasks("Just a description"), None);
    assert_eq!(subtasks("## Subtasks\n\nNo checkboxes here.\n"), None);
    assert_eq!(subtasks(""), None);
}

#[test]
fn unchecked_count_counts_open_items() {
    let items = subtasks(BODY_WITH_SUBTASKS).unwrap();
    assert_eq!(unchecked_count(&items), 2);
    assert_eq!(unchecked_count(&[]), 0);
}

// ---------------------------------------------------------------------------
// fenced / indented code masking
// ---------------------------------------------------------------------------

/// A checklist quoted inside a fence is evidence text, not a checklist:
/// the whole fenced block — including a quoted `## Subtasks` heading and
/// its items — is ignored.
#[test]
fn subtasks_ignores_fenced_checklist_and_quoted_heading() {
    assert_eq!(
        subtasks(BODY_WITH_FENCED_CHECKLIST),
        None,
        "fenced checklist must not parse as subtasks"
    );
    assert_eq!(unchecked_in_body(BODY_WITH_FENCED_CHECKLIST), 0);
}

/// A real section with real items plus a fenced quotation: only the real
/// items parse, and positional indices follow them.
#[test]
fn subtasks_skips_fenced_items_inside_real_section() {
    let body = "\
## Subtasks

- [ ] real one

```markdown
- [ ] fenced noise
```

- [x] real two
";
    let items = subtasks(body).expect("section present");
    assert_eq!(items.len(), 2, "{items:?}");
    assert_eq!(items[0].index, 1);
    assert_eq!(items[0].text, "real one");
    assert!(!items[0].done);
    assert_eq!(items[1].index, 2);
    assert_eq!(items[1].text, "real two");
    assert!(items[1].done);
}

/// Tilde fences and indented code blocks are masked too.
#[test]
fn subtasks_ignores_tilde_fenced_and_indented_checklists() {
    let body = "\
## Subtasks

- [ ] real

~~~
- [ ] tilde-fenced noise
~~~

    - [ ] indented noise

- [x] real two
";
    let items = subtasks(body).expect("section present");
    assert_eq!(items.len(), 2, "{items:?}");
    assert_eq!(items[0].text, "real");
    assert_eq!(items[1].text, "real two");
}

/// A fence that opens inside the section closes the masking at its own
/// close: content after the fence parses again.
#[test]
fn subtasks_resumes_after_fence_close() {
    let body = "\
## Subtasks

```text
- [ ] hidden
```

- [ ] visible
";
    let items = subtasks(body).expect("section present");
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].text, "visible");
}

/// A checkbox line quoting a fence opener mid-line is not a fence opener
/// (`CommonMark`: the fence must open the line).
#[test]
fn subtasks_checkbox_text_containing_backticks_is_still_a_real_item() {
    let body = "\
## Subtasks

- [x] document the ``` fence
";
    let items = subtasks(body).expect("section present");
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].text, "document the ``` fence");
}

/// A fenced quotation before the real section does not create a section:
/// only the real `## Subtasks` heading counts.
#[test]
fn subtasks_fenced_quoted_heading_does_not_open_a_section() {
    let body = "\
```markdown
## Subtasks

- [ ] quoted
```

## Subtasks

- [ ] real
";
    let items = subtasks(body).expect("real section present");
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].text, "real");
}

/// The close guard-rail counts only real checklists: an issue whose body
/// quotes a fenced checklist closes without `--force`, and a real
/// unchecked item still blocks.
#[test]
fn close_guard_ignores_fenced_checklists_but_still_blocks_real_ones() {
    let mut issue = make_issue();
    issue.body = BODY_WITH_FENCED_CHECKLIST.to_string();
    issue
        .close("Done", "t1", false)
        .expect("fenced quotation must not block close");

    let mut blocked = make_issue();
    blocked.body = BODY_WITH_FENCED_CHECKLIST.to_string();
    blocked
        .body
        .push_str("\n## Subtasks\n\n- [ ] real unchecked\n");
    let err = blocked.close("Done", "t1", false);
    assert!(
        matches!(err, Err(nask_core::issue::IssueError::UncheckedSubtasks(1))),
        "real unchecked item must still block: {err:?}"
    );
}

/// `set_subtask` addresses real items by position, ignoring fenced ones.
#[test]
fn set_subtask_addresses_only_real_items_past_fences() {
    let mut issue = make_issue();
    issue.body = "\
## Subtasks

```markdown
- [ ] fenced noise
```

- [ ] real first
- [ ] real second
"
    .to_string();
    let change = set_subtask(&mut issue, 1, true, None, "t1", None).expect("real index 1");
    assert_eq!(change.item.text, "real first");
    assert!(change.changed);
    assert!(
        issue.body.contains("- [x] real first"),
        "the real first item must be flipped: {}",
        issue.body
    );
    assert!(
        issue.body.contains("- [ ] fenced noise"),
        "the fenced item must stay untouched: {}",
        issue.body
    );
}

/// A fence that opens in the prose before `## Subtasks` and never closes
/// keeps masking into the section (nothing after it parses).
#[test]
fn subtasks_inside_unterminated_fence_are_not_parsed() {
    let body = "\
```markdown
## Subtasks

- [ ] swallowed
";
    assert_eq!(subtasks(body), None);
}

// ---------------------------------------------------------------------------
// section presence vs item presence
// ---------------------------------------------------------------------------

/// A REAL `## Subtasks` heading whose content is wholly code parses to
/// zero visible items. `set_subtask` must insert the first item into the
/// EXISTING section — an append path adding a second heading makes every
/// repeat call add another (headings 1→2→3→4, the item unaddressable,
/// MD024 on the result).
#[test]
fn set_subtask_inserts_into_masked_empty_section_without_duplicate_heading() {
    let mut issue = make_issue();
    issue.body = "\
## Description

Prose.

## Subtasks

```markdown
- [ ] example item
```
"
    .to_string();
    // Precondition: the real heading is invisible to the item read.
    assert_eq!(subtasks(&issue.body), None);

    let change = set_subtask(&mut issue, 1, true, None, "t1", None).expect("insert");
    assert!(change.changed);
    assert!(change.item.done);
    assert_eq!(change.item.text, "");
    assert!(!change.created, "the section existed; only the item is new");
    assert_eq!(
        issue.body,
        "\
## Description

Prose.

## Subtasks

- [x]

```markdown
- [ ] example item
```
",
        "the item lands inside the real section and the fenced quote stays intact"
    );
    let items = subtasks(&issue.body).expect("inserted item is visible");
    assert_eq!(items.len(), 1);
    assert!(items[0].done);

    // Repeat sets address the inserted item — never append again.
    let toggled = set_subtask(&mut issue, 1, false, None, "t2", None).expect("toggle back");
    assert!(toggled.changed);
    assert_eq!(
        issue.body,
        "\
## Description

Prose.

## Subtasks

- [ ]

```markdown
- [ ] example item
```
",
        "the second set flips the inserted marker in place"
    );
    let items = subtasks(&issue.body).expect("one item");
    assert_eq!(items.len(), 1);
    assert!(!items[0].done);
}

/// Repeated `set` calls on a masked-empty section must converge
/// (headings 1→1→1), not grow (1→2→3→4).
#[test]
fn repeated_set_on_masked_empty_section_stays_single_headed() {
    let mut issue = make_issue();
    issue.body = "## Subtasks\n\n```markdown\n- [ ] example\n```\n".to_string();
    for step in 1..=3 {
        set_subtask(&mut issue, 1, true, None, &format!("t{step}"), None).expect("set");
        assert_eq!(
            issue.body.matches("## Subtasks").count(),
            1,
            "step {step} must not append a heading: {}",
            issue.body
        );
    }
    let items = subtasks(&issue.body).expect("one item");
    assert_eq!(items.len(), 1);
    assert!(items[0].done);
}

/// The truly-empty (unfenced) section converges on the same path: it
/// must not append a duplicate heading per set.
#[test]
fn set_subtask_converges_truly_empty_section() {
    let mut issue = make_issue();
    issue.body = "## Subtasks\n".to_string();
    // A zero-item section still reports count 0 for index 2.
    let err = set_subtask(&mut issue, 2, true, None, "t0", None).unwrap_err();
    assert!(
        matches!(err, SubtaskError::IndexOutOfRange { index: 2, count: 0 }),
        "got {err:?}"
    );
    let change = set_subtask(&mut issue, 1, true, None, "t1", None).expect("insert");
    assert!(!change.created, "the section existed");
    assert_eq!(
        issue.body, "## Subtasks\n\n- [x]\n",
        "the item lands right under the heading"
    );
    let items = subtasks(&issue.body).expect("inserted item");
    assert_eq!(items.len(), 1);
    assert!(items[0].done);
}

/// The archive-facing seam shares the insert behaviour: the section
/// exists, so no second heading; indexes above 1 report count 0.
#[test]
fn set_subtask_in_body_inserts_into_existing_empty_section() {
    let body = "## Subtasks\n\n```markdown\n- [ ] example\n```\n";
    let err = set_subtask_in_body(body, 2, true).unwrap_err();
    assert!(
        matches!(err, SubtaskError::IndexOutOfRange { index: 2, count: 0 }),
        "got {err:?}"
    );
    let (new_body, item) = set_subtask_in_body(body, 1, true).expect("insert");
    assert!(item.done);
    assert_eq!(
        new_body, "## Subtasks\n\n- [x]\n\n```markdown\n- [ ] example\n```\n",
        "the item lands before the fenced quote — the fence stays intact"
    );
    assert_eq!(subtasks(&new_body).expect("item").len(), 1);
    // Section-less bodies still create the section (unchanged contract).
    let (created_body, _) = set_subtask_in_body("Just prose.", 1, false).expect("create");
    assert_eq!(created_body, "Just prose.\n\n## Subtasks\n\n- [ ]");
}

/// A heading that ends the body without a trailing newline still gets a
/// well-formed item (blank line after the heading).
#[test]
fn set_subtask_inserts_after_heading_without_trailing_newline() {
    let mut issue = make_issue();
    issue.body = "Prose.\n\n## Subtasks".to_string();
    set_subtask(&mut issue, 1, false, None, "t1", None).expect("insert");
    assert_eq!(issue.body, "Prose.\n\n## Subtasks\n\n- [ ]\n");
    assert_eq!(subtasks(&issue.body).expect("item").len(), 1);
}

// ---------------------------------------------------------------------------
// set_subtask: source-preserving toggle
// ---------------------------------------------------------------------------

#[test]
fn set_subtask_checks_item_source_preserving() {
    let mut issue = make_issue();
    let change =
        set_subtask(&mut issue, 1, true, None, "t1", Some("alice")).expect("index 1 exists");
    assert!(change.changed);
    assert_eq!(change.item.index, 1);
    assert!(change.item.done);
    assert_eq!(change.item.text, "Fix the bug");
    assert_eq!(
        issue.body,
        "\
Design the layout.

## Subtasks

- [x] Fix the bug
- [x] Ship it
- [ ] Write docs
"
    );
    // Byte-exact: only the marker changed.
    assert_eq!(
        issue.body.replace("[x] Fix the bug", "[ ] Fix the bug"),
        BODY_WITH_SUBTASKS
    );
}

#[test]
fn set_subtask_unchecks_item() {
    let mut issue = make_issue();
    let change = set_subtask(&mut issue, 2, false, None, "t1", None).expect("index 2 exists");
    assert!(change.changed);
    assert!(!change.item.done);
    assert_eq!(change.item.text, "Ship it");
    assert!(issue.body.contains("- [ ] Ship it"), "{}", issue.body);
}

#[test]
fn set_subtask_unchecks_uppercase_x() {
    let mut issue = make_issue();
    issue.body = "## Subtasks\n\n- [X] noisy\n".to_string();
    set_subtask(&mut issue, 1, false, None, "t1", None).expect("index 1 exists");
    assert_eq!(issue.body, "## Subtasks\n\n- [ ] noisy\n");
}

#[test]
fn set_subtask_out_of_range_errors_with_count() {
    let mut issue = make_issue();
    let err = set_subtask(&mut issue, 4, true, None, "t1", None).unwrap_err();
    assert!(
        matches!(err, SubtaskError::IndexOutOfRange { index: 4, count: 3 }),
        "got {err:?}"
    );
    let err_zero = set_subtask(&mut issue, 0, true, None, "t1", None).unwrap_err();
    assert!(
        matches!(
            err_zero,
            SubtaskError::IndexOutOfRange { index: 0, count: 3 }
        ),
        "got {err_zero:?}"
    );
    // A failed set touches nothing.
    assert_eq!(issue.body, BODY_WITH_SUBTASKS);
    assert_eq!(issue.history, [] as [std::string::String; 0]);
}

#[test]
fn set_subtask_creates_section_on_first_set() {
    let mut issue = make_issue();
    issue.body = "Just a description".to_string();
    let change = set_subtask(
        &mut issue,
        1,
        true,
        Some("done as part of X"),
        "t1",
        Some("alice"),
    )
    .expect("first set must create the section");
    assert!(change.changed);
    assert!(change.item.done);
    assert_eq!(change.item.text, "");
    assert_eq!(issue.body, "Just a description\n\n## Subtasks\n\n- [x]");
    // The created section is a normal checklist afterwards.
    assert_eq!(subtasks(&issue.body).expect("section").len(), 1);
}

#[test]
fn set_subtask_creates_section_unchecked_on_first_undone() {
    let mut issue = make_issue();
    issue.body = "Just a description".to_string();
    set_subtask(&mut issue, 1, false, None, "t1", None).expect("first set");
    assert_eq!(issue.body, "Just a description\n\n## Subtasks\n\n- [ ]");
}

#[test]
fn set_subtask_index_beyond_missing_section_errors_with_zero_count() {
    let mut issue = make_issue();
    issue.body = "Just a description".to_string();
    let err = set_subtask(&mut issue, 5, true, None, "t1", None).unwrap_err();
    assert!(
        matches!(err, SubtaskError::IndexOutOfRange { index: 5, count: 0 }),
        "got {err:?}"
    );
}

#[test]
fn set_subtask_noop_keeps_body_and_history_untouched() {
    let mut issue = make_issue();
    // Item 2 is already checked; checking it again is a no-op.
    let change =
        set_subtask(&mut issue, 2, true, None, "t1", Some("alice")).expect("index 2 exists");
    assert!(!change.changed);
    assert_eq!(
        issue.body, BODY_WITH_SUBTASKS,
        "body must be byte-identical"
    );
    assert!(issue.history.is_empty(), "no history entry on no-op");
    assert_eq!(issue.updated_at, "2026-08-01T10:00:00Z");
}

#[test]
fn set_subtask_rejects_whitespace_reason() {
    let mut issue = make_issue();
    for bad in ["", "   ", "\t\n"] {
        let err = set_subtask(&mut issue, 1, true, Some(bad), "t1", None).unwrap_err();
        assert!(matches!(err, SubtaskError::EmptyReason), "got {err:?}");
    }
    // Validation failure must not mutate anything.
    assert_eq!(issue.body, BODY_WITH_SUBTASKS);
    assert_eq!(issue.history, [] as [std::string::String; 0]);
}

#[test]
fn set_subtask_rejects_line_break_reasons_before_any_mutation() {
    // The History entry is one `- ` line; a raw break in the reason would
    // render an entry the issue cannot parse (and the write would
    // leave the corrupt file behind). The shared single-line guard refuses
    // it before anything is touched.
    let mut issue = make_issue();
    let body_before = issue.body.clone();
    let updated_before = issue.updated_at.clone();
    for bad in [
        "first line\nsecond line",
        "first line\rsecond line",
        "first line\r\nsecond line",
    ] {
        let err = set_subtask(&mut issue, 1, true, Some(bad), "t1", None).unwrap_err();
        assert!(
            matches!(err, SubtaskError::LineBreak(_)),
            "the shared line-safety guard reports a line break: {err:?}"
        );
        assert!(
            err.to_string().contains("single line"),
            "the refusal names the single-line contract: {err}"
        );
    }
    assert_eq!(issue.body, body_before, "no body mutation on refusal");
    assert!(issue.history.is_empty(), "no history entry on refusal");
    assert_eq!(issue.updated_at, updated_before, "no timestamp bump");
}

// ---------------------------------------------------------------------------
// history entries
// ---------------------------------------------------------------------------

#[test]
fn set_subtask_appends_history_with_actor_and_reason() {
    let mut issue = make_issue();
    set_subtask(&mut issue, 1, true, Some("fixed it"), "t1", Some("alice")).unwrap();
    assert_eq!(
        issue.history.last().unwrap(),
        "t1 subtask 1 done by alice — fixed it"
    );
    assert_eq!(issue.updated_at, "t1");
}

#[test]
fn set_subtask_history_omits_actor_and_reason_when_absent() {
    let mut issue = make_issue();
    set_subtask(&mut issue, 3, true, None, "t1", None).unwrap();
    assert_eq!(issue.history.last().unwrap(), "t1 subtask 3 done");
}

#[test]
fn set_subtask_uncheck_records_undone_history() {
    let mut issue = make_issue();
    set_subtask(
        &mut issue,
        2,
        false,
        Some("was premature"),
        "t1",
        Some("alice"),
    )
    .unwrap();
    assert_eq!(
        issue.history.last().unwrap(),
        "t1 subtask 2 undone by alice — was premature"
    );
    // Undo is recorded in the same append-only History.
    set_subtask(&mut issue, 2, true, None, "t2", Some("alice")).unwrap();
    assert_eq!(issue.history.last().unwrap(), "t2 subtask 2 done by alice");
    assert_eq!(issue.history.len(), 2);
}

#[test]
fn set_subtask_history_uses_reason_only_form_without_actor() {
    let mut issue = make_issue();
    set_subtask(&mut issue, 1, true, Some("verified"), "t1", None).unwrap();
    assert_eq!(
        issue.history.last().unwrap(),
        "t1 subtask 1 done — verified"
    );
}

// ---------------------------------------------------------------------------
// file round-trips
// ---------------------------------------------------------------------------

fn temp_vault(name: &str) -> nask_core::vault::Vault {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-subtask-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    nask_core::vault::Vault::init(&dir, "NASK").unwrap()
}

#[test]
fn subtask_set_round_trip_stays_valid_and_documented() {
    let vault = temp_vault("hash");
    let issue =
        create_issue(&vault, "Hash me", Some("## Subtasks\n\n- [ ] a\n- [ ] b\n")).expect("create");
    let mut edited = issue.clone();
    set_subtask(
        &mut edited,
        1,
        true,
        Some("done"),
        "2026-08-02T00:00:00Z",
        Some("alice"),
    )
    .expect("set");
    nask_core::issue::write_issue(&vault, &edited).expect("write");

    let path = nask_core::issue::find_issue_path(&vault, &issue.id).expect("path");
    let text = fs::read_to_string(&path).expect("read");
    // The written file carries no content_hash (git-native integrity) and
    // is a render fixed point.
    assert!(!text.contains("content_hash"), "{text}");
    let parsed = parse_issue(&path.display().to_string(), &text).expect("parse");
    assert_eq!(render_issue(&parsed), text);
    // Subtask state survived the round-trip.
    let items = subtasks(&parsed.body).expect("section");
    assert!(items[0].done);
    assert!(!items[1].done);
    assert_eq!(
        parsed.history.last().unwrap(),
        "2026-08-02T00:00:00Z subtask 1 done by alice — done"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn subtask_ops_work_across_status_subdirs() {
    let vault = temp_vault("move");
    let issue = create_issue(&vault, "Move me", Some("## Subtasks\n\n- [ ] a\n")).expect("create");
    // Move the issue to another status subdir through the canonical writer.
    let mut moved = issue.clone();
    moved
        .set_status(IssueStatus::InProgress, "2026-08-02T00:00:00Z")
        .expect("status move");
    nask_core::issue::write_issue(&vault, &moved).expect("write");
    let path = nask_core::issue::find_issue_path(&vault, &issue.id).expect("path");
    assert!(
        path.starts_with(vault.issues_dir().join("in_progress")),
        "{}",
        path.display()
    );

    // Subtask ops resolve through the same path resolution regardless of
    // the containing status subdir.
    let mut read = nask_core::issue::read_issue(&vault, &issue.id).expect("read");
    set_subtask(&mut read, 1, true, None, "t2", Some("alice")).expect("set");
    nask_core::issue::write_issue(&vault, &read).expect("write");

    let back = nask_core::issue::read_issue(&vault, &issue.id).expect("read");
    assert_eq!(back.body, "## Subtasks\n\n- [x] a");
    assert!(
        back.history
            .iter()
            .any(|h| h.contains("subtask 1 done by alice"))
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ---------------------------------------------------------------------------
// structured-state sync
// ---------------------------------------------------------------------------

/// The structured `subtasks` field mirrors the body at parse time; any
/// in-memory body mutation followed by a STRUCT-serializing write (the
/// archive compaction path — materialize-then-recompact on
/// `issue_update`'s archived-target flow) would otherwise carry a
/// stale pre-mutation state into the appended JSONL record.
/// `set_subtask` therefore refreshes the structured state with the body.
#[test]
fn set_subtask_refreshes_structured_subtask_state() {
    let mut issue = make_issue();
    // The parse-time invariant: the structured state matches the body.
    issue.subtasks = subtasks(&issue.body)
        .unwrap_or_default()
        .into_iter()
        .map(|item| nask_core::issue::SubtaskEntry {
            text: item.text,
            done: item.done,
        })
        .collect();
    assert_eq!(issue.subtasks.len(), 3);
    assert!(!issue.subtasks[0].done);

    set_subtask(&mut issue, 1, true, None, "t1", Some("alice")).expect("set");
    assert!(
        issue.subtasks[0].done,
        "the structured state must refresh with the body marker"
    );
    // And the rendered markdown/record round-trips the fresh state.
    let rendered = render_issue(&issue);
    let reparsed = parse_issue("t.md", &rendered).expect("reparse");
    assert!(reparsed.subtasks[0].done, "{rendered}");
    assert_eq!(reparsed.subtasks, issue.subtasks);

    // Section creation on a section-less issue refreshes too.
    let mut bare = make_issue();
    bare.body = "No checklist yet.".to_string();
    bare.subtasks = vec![];
    set_subtask(&mut bare, 1, true, None, "t2", None).expect("create section");
    assert_eq!(bare.subtasks.len(), 1);
    assert!(bare.subtasks[0].done);
}
