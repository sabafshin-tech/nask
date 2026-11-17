// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The opt-in dependency close guard (`deps.close_gating`): `block`
//! refuses an explicit close while an open blocker exists (before any
//! mutation, naming the blockers), `report` closes with a bounded
//! warning, `off` (the default) keeps today's behaviour. The guard reads
//! the SAME readiness predicate the ready listing reads, so the two
//! surfaces can never disagree.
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

use std::fs;
use std::path::{Path, PathBuf};

use nask_core::close_guard::{self, CloseGating};
use nask_core::config;
use nask_core::config_edit::{self, ConfigOp};
use nask_core::issue::{self, Issue, IssueStatus};
use nask_core::links;
use nask_core::readiness;
use nask_core::vault::Vault;
use nask_core::warning::{WarningFix, WarningSeverity};
use nask_core::workflow::{self, StatusMachine};

const NOW: &str = "2026-08-08T00:00:00Z";

fn temp_vault(name: &str) -> Vault {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-close-guard-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "NASK").unwrap()
}

fn create_issue(vault: &Vault, title: &str) -> Issue {
    issue::create_issue(vault, title, Some("body")).unwrap()
}

/// Write a `blocked_by` edge through the dependency seam.
fn add_blocker(vault: &Vault, blocked: &Issue, blocker: &Issue) {
    let token = issue::read_issue(vault, &blocked.id).unwrap().version();
    links::issue_deps_add(vault, &blocked.id, &blocker.id, &token).unwrap();
}

/// Re-read an issue after out-of-band writes so its edge lists are fresh.
fn reread(vault: &Vault, id: &str) -> Issue {
    issue::read_issue(vault, id).unwrap_or_else(|error| panic!("reread({id}): {error}"))
}

/// Pin `deps.close_gating` into the vault config (replacing any previous
/// value — several tests switch modes).
fn publish_gating(vault: &Vault, mode: &str) {
    use std::fmt::Write as _;
    let path = config::config_path(vault);
    let current = fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = current
        .lines()
        .filter(|line| {
            !line.starts_with("deps:") && !line.trim_start().starts_with("close_gating:")
        })
        .collect();
    let mut text = lines.join("\n");
    text.push_str("\ndeps:\n");
    let _ = writeln!(text, "  close_gating: {mode}");
    fs::write(&path, text).unwrap();
}

/// Move an in-memory issue onto a close-capable status for the machine.
fn ready_to_close(mut issue: Issue) -> Issue {
    issue
        .set_status(IssueStatus::InProgress, NOW)
        .expect("in-memory status set");
    issue
}

#[test]
fn the_key_is_registered_as_a_settable_off_default() {
    let entry = config::find_entry("deps.close_gating").expect("deps.close_gating is registered");
    assert_eq!(entry.kind.values(), Some(&["off", "report", "block"][..]));
    assert_eq!(entry.default, Some("off"));
    assert_eq!(entry.set_ability, config::ConfigSetAbility::Set);
    assert_eq!(entry.domain, config::ConfigDomain::Deps);
    let page = config::reference_page();
    assert!(page.contains("deps.close_gating"), "{page}");
    assert!(page.contains("## deps"), "{page}");
    for mode in [CloseGating::Off, CloseGating::Report, CloseGating::Block] {
        assert_eq!(CloseGating::parse(mode.as_str()), Some(mode));
    }
    assert_eq!(CloseGating::default(), CloseGating::Off);
}

#[test]
fn a_vault_without_the_key_gates_off() {
    let vault = temp_vault("default-off");
    assert_eq!(vault.close_gating().unwrap(), CloseGating::Off);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn config_set_writes_the_value_and_an_unknown_one_is_refused() {
    let vault = temp_vault("config-set");
    let token = config::version_token(&config::read_text(&vault).unwrap());
    let applied = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "deps.close_gating",
        Some("block"),
        &token,
        false,
        &[],
    )
    .unwrap();
    assert!(applied.changed);
    assert_eq!(applied.new.as_deref(), Some("block"));
    assert_eq!(vault.close_gating().unwrap(), CloseGating::Block);

    // An unknown value fails the loader validation; the file stays put.
    let before = config::read_text(&vault).unwrap();
    let token = config::version_token(&before);
    let error = config_edit::apply(
        &vault,
        ConfigOp::Set,
        "deps.close_gating",
        Some("bogus"),
        &token,
        false,
        &[],
    )
    .unwrap_err();
    assert!(
        matches!(error, config::ConfigError::ValidationFailed { .. }),
        "{error}"
    );
    assert!(error.to_string().contains("deps"), "{error}");
    assert_eq!(config::read_text(&vault).unwrap(), before);
    assert_eq!(vault.close_gating().unwrap(), CloseGating::Block);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_candidate_validator_rejects_an_unknown_gating_value() {
    let vault = temp_vault("loader");
    let findings = config::validate_text(&vault, "deps:\n  close_gating: bogus\n", &[]);
    assert!(
        findings
            .iter()
            .any(|finding| finding.starts_with("deps: ") && finding.contains("bogus")),
        "{findings:?}"
    );
    let accepted = config::validate_text(&vault, "deps:\n  close_gating: report\n", &[]);
    assert!(accepted.is_empty(), "{accepted:?}");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn off_allows_the_close_with_no_warning() {
    let vault = temp_vault("off");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    let machine = StatusMachine::default();
    let mut issue = ready_to_close(reread(&vault, &blocked.id));
    let warning =
        close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false).unwrap();
    assert!(warning.is_none(), "off never warns: {warning:?}");
    assert_eq!(issue.status, IssueStatus::Closed);
    assert!(
        issue
            .history
            .iter()
            .any(|entry| entry.contains("closed: done")),
        "the close was recorded: {:?}",
        issue.history
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn report_closes_with_a_warning_naming_the_open_blockers() {
    let vault = temp_vault("report");
    let blocked = create_issue(&vault, "Blocked work");
    let first = create_issue(&vault, "First blocker");
    let second = create_issue(&vault, "Second blocker");
    add_blocker(&vault, &blocked, &first);
    add_blocker(&vault, &blocked, &second);
    publish_gating(&vault, "report");

    let machine = StatusMachine::default();
    let mut issue = ready_to_close(reread(&vault, &blocked.id));
    let warning = close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false)
        .unwrap()
        .expect("report warns when blockers are open");
    assert_eq!(warning.rule, "BLOCKED-OPEN");
    assert_eq!(warning.severity, WarningSeverity::Warning);
    assert_eq!(warning.fix, WarningFix::Manual);
    assert!(
        warning.message.contains(&first.id) && warning.message.contains(&second.id),
        "the warning names both blockers: {}",
        warning.message
    );
    assert!(
        warning.message.contains("(open)"),
        "the warning annotates the blocker statuses: {}",
        warning.message
    );
    assert!(
        warning.path.starts_with("issues/.archive/closed.jsonl#")
            && warning.path.contains(&blocked.id),
        "the warning carries the post-close (archive) location: {}",
        warning.path
    );
    assert_eq!(issue.status, IssueStatus::Closed, "report proceeds");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn block_refuses_before_any_mutation_and_names_the_open_blockers() {
    let vault = temp_vault("block");
    let blocked = create_issue(&vault, "Blocked work");
    let first = create_issue(&vault, "First blocker");
    let second = create_issue(&vault, "Second blocker");
    add_blocker(&vault, &blocked, &first);
    add_blocker(&vault, &blocked, &second);
    publish_gating(&vault, "block");

    let machine = StatusMachine::default();
    let mut issue = ready_to_close(reread(&vault, &blocked.id));
    let history_before = issue.history.clone();
    let error =
        close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains(&first.id) && message.contains(&second.id),
        "the refusal names both blockers: {message}"
    );
    assert!(
        message.contains("(open)"),
        "the refusal annotates the blocker statuses: {message}"
    );
    assert!(message.contains("cannot close"), "{message}");
    assert_eq!(issue.status, IssueStatus::InProgress, "nothing mutated");
    assert_eq!(
        issue.history, history_before,
        "no history entry was written"
    );
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn evaluate_is_the_shared_decision_for_a_status_write() {
    let vault = temp_vault("evaluate");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    // off (the default): silent.
    let issue = reread(&vault, &blocked.id);
    assert!(
        close_guard::evaluate(&vault, &issue, false)
            .unwrap()
            .is_none()
    );

    publish_gating(&vault, "block");
    let error = close_guard::evaluate(&vault, &issue, false).unwrap_err();
    assert!(error.to_string().contains(&blocker.id), "{error}");
    assert!(
        close_guard::evaluate(&vault, &issue, true)
            .unwrap()
            .is_none(),
        "force overrides the block refusal"
    );

    publish_gating(&vault, "report");
    let warning = close_guard::evaluate(&vault, &issue, false)
        .unwrap()
        .expect("report warns");
    assert_eq!(warning.rule, "BLOCKED-OPEN");
    assert!(warning.message.contains(&blocker.id), "{warning:?}");
    let forced = close_guard::evaluate(&vault, &issue, true)
        .unwrap()
        .expect("force does not suppress the informational warning");
    assert_eq!(forced.rule, "BLOCKED-OPEN");
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn block_allows_close_when_no_open_blocker_exists() {
    let vault = temp_vault("block-ready");
    let free = create_issue(&vault, "Free work");
    let blocked = create_issue(&vault, "Blocked work");
    let closed_blocker = create_issue(&vault, "Closed blocker");
    let deleted_blocker = create_issue(&vault, "Deleted blocker");
    let unresolvable = create_issue(&vault, "Unresolvable blocker");
    add_blocker(&vault, &blocked, &closed_blocker);
    add_blocker(&vault, &blocked, &deleted_blocker);
    add_blocker(&vault, &blocked, &unresolvable);
    publish_gating(&vault, "block");

    // A closed blocker (compacted to the archive) never blocks.
    let mut closing = reread(&vault, &closed_blocker.id);
    closing.close("done", NOW, false).unwrap();
    issue::write_issue(&vault, &closing).unwrap();
    // A deleted blocker never blocks.
    issue::delete_issue(&vault, &deleted_blocker.id).unwrap();
    // An unresolvable target never blocks.
    fs::remove_file(issue::find_issue_path(&vault, &unresolvable.id).unwrap()).unwrap();

    let machine = StatusMachine::default();
    // The unresolvable target's file is gone, so its close reads from the
    // in-memory record; the others re-read from disk.
    for issue in [
        reread(&vault, &free.id),
        reread(&vault, &blocked.id),
        unresolvable,
    ] {
        let id = issue.id.clone();
        let mut issue = ready_to_close(issue);
        let warning = close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false)
            .unwrap_or_else(|error| panic!("{id} closes under block: {error}"));
        assert!(warning.is_none(), "{id}: no warning without open blockers");
        assert_eq!(issue.status, IssueStatus::Closed, "{id} closed");
    }
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn force_overrides_the_block_refusal_and_report_still_warns() {
    let vault = temp_vault("force");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    let machine = StatusMachine::default();
    publish_gating(&vault, "block");
    let mut issue = ready_to_close(reread(&vault, &blocked.id));
    let warning = close_guard::close_issue(&vault, &mut issue, "forced", NOW, &machine, true)
        .expect("force overrides the block refusal");
    assert!(warning.is_none());
    assert_eq!(issue.status, IssueStatus::Closed);

    // `force` answers a refusal; the `report` warning is informational,
    // so a forced close still names what stayed open.
    publish_gating(&vault, "report");
    let mut issue = ready_to_close(reread(&vault, &blocked.id));
    let warning = close_guard::close_issue(&vault, &mut issue, "forced", NOW, &machine, true)
        .unwrap()
        .expect("report warns regardless of force");
    assert_eq!(warning.rule, "BLOCKED-OPEN");
    assert!(warning.message.contains(&blocker.id), "{warning:?}");
    assert_eq!(issue.status, IssueStatus::Closed);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn the_guard_applies_under_the_simple_fsm_and_free_form_machines() {
    let simple = temp_vault("machine-simple");
    let blocked = create_issue(&simple, "Blocked work");
    let blocker = create_issue(&simple, "Blocker");
    add_blocker(&simple, &blocked, &blocker);
    publish_gating(&simple, "block");
    let machine = StatusMachine::default();
    let mut issue = ready_to_close(reread(&simple, &blocked.id));
    assert!(
        close_guard::close_issue(&simple, &mut issue, "done", NOW, &machine, false).is_err(),
        "the simple machine refuses too"
    );
    let mut issue = ready_to_close(reread(&simple, &blocked.id));
    close_guard::close_issue(&simple, &mut issue, "done", NOW, &machine, true).unwrap();
    assert_eq!(issue.status, IssueStatus::Closed);
    fs::remove_dir_all(&simple.root).ok();

    let fsm = temp_vault("machine-fsm");
    let mut text = fs::read_to_string(config::config_path(&fsm)).unwrap();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&workflow::fsm_status_config_text());
    fs::write(config::config_path(&fsm), text).unwrap();
    let blocked = create_issue(&fsm, "Blocked work");
    let blocker = create_issue(&fsm, "Blocker");
    add_blocker(&fsm, &blocked, &blocker);
    publish_gating(&fsm, "block");
    let machine = fsm.status_machine().unwrap();
    let mut issue = reread(&fsm, &blocked.id);
    issue.set_status(IssueStatus::Integrate, NOW).unwrap();
    assert!(
        close_guard::close_issue(&fsm, &mut issue, "done", NOW, &machine, false).is_err(),
        "the FSM refuses while a blocker is open"
    );
    let mut issue = reread(&fsm, &blocked.id);
    issue.set_status(IssueStatus::Integrate, NOW).unwrap();
    close_guard::close_issue(&fsm, &mut issue, "done", NOW, &machine, true).unwrap();
    assert_eq!(
        issue.status,
        IssueStatus::Closed,
        "force closes under the FSM"
    );
    fs::remove_dir_all(&fsm.root).ok();

    // Free-form transitions (`status_fsm: false`): the same guard, the
    // `close` branch of the seam.
    let free_form = temp_vault("machine-free");
    let mut text = fs::read_to_string(config::config_path(&free_form)).unwrap();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("status_fsm: false\n");
    fs::write(config::config_path(&free_form), text).unwrap();
    let blocked = create_issue(&free_form, "Blocked work");
    let blocker = create_issue(&free_form, "Blocker");
    add_blocker(&free_form, &blocked, &blocker);
    publish_gating(&free_form, "block");
    let machine = free_form.status_machine().unwrap();
    assert!(!machine.fsm, "the free-form machine is opted out");
    let mut issue = reread(&free_form, &blocked.id);
    assert!(
        close_guard::close_issue(&free_form, &mut issue, "done", NOW, &machine, false).is_err(),
        "the free-form vault refuses too"
    );
    let mut issue = reread(&free_form, &blocked.id);
    close_guard::close_issue(&free_form, &mut issue, "done", NOW, &machine, true).unwrap();
    assert_eq!(issue.status, IssueStatus::Closed);
    fs::remove_dir_all(&free_form.root).ok();
}

#[test]
fn ready_and_the_close_guard_never_disagree() {
    let vault = temp_vault("non-divergence");
    let free = create_issue(&vault, "Free work");
    let blocked = create_issue(&vault, "Blocked work");
    let first = create_issue(&vault, "First blocker");
    let second = create_issue(&vault, "Second blocker");
    let closed_blocker = create_issue(&vault, "Closed blocker");
    let deleted_blocker = create_issue(&vault, "Deleted blocker");
    let unresolvable = create_issue(&vault, "Unresolvable blocker");
    add_blocker(&vault, &blocked, &first);
    add_blocker(&vault, &blocked, &second);
    add_blocker(&vault, &blocked, &closed_blocker);
    add_blocker(&vault, &blocked, &deleted_blocker);
    add_blocker(&vault, &blocked, &unresolvable);
    // A hand-edited self-edge: the op refuses it, the predicate still answers.
    let mut self_blocked = create_issue(&vault, "Self blocked");
    self_blocked.blocked_by.push(self_blocked.id.clone());
    issue::write_issue(&vault, &self_blocked).unwrap();

    let mut closing = reread(&vault, &closed_blocker.id);
    closing.close("done", NOW, false).unwrap();
    issue::write_issue(&vault, &closing).unwrap();
    issue::delete_issue(&vault, &deleted_blocker.id).unwrap();
    fs::remove_file(issue::find_issue_path(&vault, &unresolvable.id).unwrap()).unwrap();

    publish_gating(&vault, "block");
    let snapshot = readiness::gather(&vault).unwrap();
    let machine = StatusMachine::default();
    let mut issues = vec![
        reread(&vault, &free.id),
        reread(&vault, &blocked.id),
        reread(&vault, &first.id),
        reread(&vault, &second.id),
        // The unresolvable target's file is gone; its in-memory record
        // still answers the predicate (the edge list is empty either way).
        unresolvable,
        reread(&vault, &self_blocked.id),
    ];
    for issue in &mut issues {
        let ready = snapshot.is_ready(issue);
        issue.set_status(IssueStatus::InProgress, NOW).unwrap();
        let permitted =
            close_guard::close_issue(&vault, issue, "done", NOW, &machine, false).is_ok();
        assert_eq!(
            ready, permitted,
            "ready vs the close guard disagree for {}",
            issue.id
        );
    }
    // The closed-archived blocker is ready itself — its role in the
    // fixture is as a satisfied edge target (a closed issue cannot close
    // again, so it stays out of the close-attempt loop).
    assert!(snapshot.is_ready(&reread(&vault, &closed_blocker.id)));
    assert!(
        !snapshot.is_ready(&reread(&vault, &blocked.id)),
        "the fixture's blocked issue is not ready"
    );
    assert!(
        !snapshot.is_ready(&reread(&vault, &self_blocked.id)),
        "the fixture's self-edged issue is not ready"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A wrong-shaped `deps` block (the bad-indent slip) must never fall
/// open: the loader refuses it loudly and a close cannot proceed
/// unguarded.
#[test]
fn a_non_mapping_deps_block_is_loud_and_never_falls_open() {
    let vault = temp_vault("deps-shape");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    // `deps:` parses to null and `close_gating:` lands at the top level.
    let path = config::config_path(&vault);
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("deps:\nclose_gating: block\n");
    fs::write(&path, text).unwrap();

    let error = vault.close_gating().unwrap_err();
    assert!(error.to_string().contains("deps"), "{error}");

    let machine = StatusMachine::default();
    let mut issue = ready_to_close(reread(&vault, &blocked.id));
    let error =
        close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false).unwrap_err();
    assert!(error.to_string().contains("deps"), "{error}");
    assert_eq!(
        issue.status,
        IssueStatus::InProgress,
        "a wrong-shaped block never falls open"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// Append raw lines to the vault config (the fixture spelling under test).
fn append_config(vault: &Vault, text: &str) {
    let path = config::config_path(vault);
    let mut current = fs::read_to_string(&path).unwrap();
    if !current.ends_with('\n') {
        current.push('\n');
    }
    current.push_str(text);
    fs::write(&path, current).unwrap();
}

/// A misnamed key inside a well-shaped `deps` block (`close_gatting`) is
/// the unknown-key spelling of the same fail-open class: loud on the
/// config surfaces, and the guard refuses instead of reading the default.
#[test]
fn a_misnamed_deps_key_is_loud_and_never_falls_open() {
    let vault = temp_vault("deps-typo");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);
    append_config(&vault, "deps:\n  close_gatting: block\n");

    let text = fs::read_to_string(config::config_path(&vault)).unwrap();
    let findings = config::block_key_findings(&text);
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("close_gatting")),
        "the key walk names the typo: {findings:?}"
    );

    let error = vault.close_gating().unwrap_err();
    assert!(error.to_string().contains("close_gatting"), "{error}");

    let machine = StatusMachine::default();
    let mut issue = ready_to_close(reread(&vault, &blocked.id));
    let error =
        close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false).unwrap_err();
    assert!(error.to_string().contains("close_gatting"), "{error}");
    assert_eq!(
        issue.status,
        IssueStatus::InProgress,
        "a misnamed opt-in never falls open"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A stray top-level `close_gating` key (the misindent slip, `deps` still a
/// mapping) is the misplaced spelling of the same class: loud, and the
/// guard refuses.
#[test]
fn a_misplaced_close_gating_key_is_loud_and_never_falls_open() {
    let vault = temp_vault("deps-stray");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);
    append_config(&vault, "deps:\n  other: 1\nclose_gating: block\n");

    let text = fs::read_to_string(config::config_path(&vault)).unwrap();
    let findings = config::block_key_findings(&text);
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("close_gating")
                && finding.contains("unknown top-level key")),
        "the key walk names the stray: {findings:?}"
    );

    let error = vault.close_gating().unwrap_err();
    assert!(error.to_string().contains("close_gating"), "{error}");

    let machine = StatusMachine::default();
    let mut issue = ready_to_close(reread(&vault, &blocked.id));
    let error =
        close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false).unwrap_err();
    assert!(error.to_string().contains("close_gating"), "{error}");
    assert_eq!(
        issue.status,
        IssueStatus::InProgress,
        "a misplaced opt-in never falls open"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A guard-shaped key at the top level (`closeGating`) is the misspelled
/// opt-in: loud on the config surfaces and refused by the guard, so a
/// blocked issue cannot close unguarded. The spelling rule is
/// position-independent — the same spelling is loud inside `deps`.
#[test]
fn a_top_level_guard_near_miss_is_loud_and_never_falls_open() {
    let vault = temp_vault("guard-near-miss");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    for name in [
        "closeGating",
        "Close_Gating",
        "close-gating",
        "clsoe_gating",
        "closegatinng",
        "closegatin",
    ] {
        let path = config::config_path(&vault);
        fs::write(
            &path,
            format!("version: \"1\"\nprefix: NASK\n{name}: block\n"),
        )
        .unwrap();

        let text = fs::read_to_string(&path).unwrap();
        let findings = config::block_key_findings(&text);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "{name}: the key walk names the guard spelling: {findings:?}"
        );

        let error = vault.close_gating().unwrap_err();
        assert!(
            error.to_string().contains("close_gating"),
            "{name}: the guard refuses: {error}"
        );

        let machine = StatusMachine::default();
        let mut issue = ready_to_close(reread(&vault, &blocked.id));
        let error =
            close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false).unwrap_err();
        assert!(
            error.to_string().contains("close_gating"),
            "{name}: {error}"
        );
        assert_eq!(
            issue.status,
            IssueStatus::InProgress,
            "{name}: a top-level near miss never falls open"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// A declared child of a namespace-closed domain out of position
/// (`conformace: {writes: block}`) is loud by membership — the position
/// rule generalises past the guard key once block-name similarity is gone.
#[test]
fn a_misplaced_strict_child_is_loud() {
    let vault = temp_vault("strict-child");
    let path = config::config_path(&vault);
    fs::write(
        &path,
        "version: \"1\"\nprefix: NASK\nconformace:\n  writes: block\n",
    )
    .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let findings = config::block_key_findings(&text);
    assert!(
        findings
            .iter()
            .any(|finding| finding.contains("conformance") && finding.contains("writes")),
        "a closed-domain child out of position must be loud: {findings:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A misspelled `deps` block name (`dependencies:`) carrying the guard
/// child is the same fail-open class: the key walk is loud and the guard
/// refuses instead of reading the default, so a blocked issue cannot
/// close unguarded.
#[test]
fn a_misspelled_block_name_is_loud_and_never_falls_open() {
    let vault = temp_vault("deps-block-typo");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    // Every near-miss spelling of the block name: `dependencies` is the
    // finding's fixture; the rest are the one-edit relatives.
    for block in ["dependencies", "debs", "dep", "deps_", "Deps"] {
        let path = config::config_path(&vault);
        fs::write(
            &path,
            format!("version: \"1\"\nprefix: NASK\n{block}:\n  close_gating: block\n"),
        )
        .unwrap();

        let text = fs::read_to_string(&path).unwrap();
        let findings = config::block_key_findings(&text);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "{block}: the key walk names the stray guard child: {findings:?}"
        );

        let error = vault.close_gating().unwrap_err();
        assert!(
            error.to_string().contains("close_gating"),
            "{block}: the guard refuses: {error}"
        );

        let machine = StatusMachine::default();
        let mut issue = ready_to_close(reread(&vault, &blocked.id));
        let error =
            close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false).unwrap_err();
        assert!(
            error.to_string().contains("close_gating"),
            "{block}: {error}"
        );
        assert_eq!(
            issue.status,
            IssueStatus::InProgress,
            "{block}: a misspelled block never falls open"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// The guard-name rule is membership: a case/separator variant of the guard
/// key (`CLOSE_GATING`, `CLOSE-GATING`, `close_GATING`, `CLOSE_gating`,
/// `Close_Gating`) is loud on the key walk and refused by the guard, at the
/// top level and under a misspelled block name, so a blocked issue cannot
/// close unguarded.
#[test]
fn a_case_or_separator_variant_of_the_guard_key_is_loud_and_never_falls_open() {
    let vault = temp_vault("guard-membership");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    for name in [
        "CLOSE_GATING",
        "CLOSE-GATING",
        "close_GATING",
        "CLOSE_gating",
        "Close_Gating",
    ] {
        for candidate in [
            format!("{name}: block\n"),
            format!("dependencies:\n  {name}: block\n"),
        ] {
            let path = config::config_path(&vault);
            fs::write(&path, format!("version: \"1\"\nprefix: NASK\n{candidate}")).unwrap();

            let text = fs::read_to_string(&path).unwrap();
            let findings = config::block_key_findings(&text);
            assert!(
                findings
                    .iter()
                    .any(|finding| finding.contains("close_gating")),
                "{candidate:?}: the key walk names the guard spelling: {findings:?}"
            );

            let error = vault.close_gating().unwrap_err();
            assert!(
                error.to_string().contains("close_gating"),
                "{candidate:?}: the guard refuses: {error}"
            );

            let machine = StatusMachine::default();
            let mut issue = ready_to_close(reread(&vault, &blocked.id));
            let error = close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false)
                .unwrap_err();
            assert!(
                error.to_string().contains("close_gating"),
                "{candidate:?}: {error}"
            );
            assert_eq!(
                issue.status,
                IssueStatus::InProgress,
                "{candidate:?}: a case variant never falls open"
            );
        }
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// A guard child carried inside a sequence under an unknown key is the same
/// fail-open class: the key walk is loud and the guard refuses, so a blocked
/// issue cannot close unguarded.
#[test]
fn a_sequence_borne_guard_child_is_loud_and_never_falls_open() {
    let vault = temp_vault("guard-sequence");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    for candidate in [
        "foo:\n  - close_gating: block\n",
        "foo:\n  - - close_gating: block\n",
        "foo:\n  - bar:\n      close_gating: block\n",
        "foo:\n  bar:\n    - close_gating: block\n",
    ] {
        let path = config::config_path(&vault);
        fs::write(&path, format!("version: \"1\"\nprefix: NASK\n{candidate}")).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        let findings = config::block_key_findings(&text);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "{candidate:?}: the key walk names the sequence-borne guard child: {findings:?}"
        );

        let error = vault.close_gating().unwrap_err();
        assert!(
            error.to_string().contains("close_gating"),
            "{candidate:?}: the guard refuses: {error}"
        );

        let machine = StatusMachine::default();
        let mut issue = ready_to_close(reread(&vault, &blocked.id));
        let error =
            close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false).unwrap_err();
        assert!(
            error.to_string().contains("close_gating"),
            "{candidate:?}: {error}"
        );
        assert_eq!(
            issue.status,
            IssueStatus::InProgress,
            "{candidate:?}: a sequence-borne guard child never falls open"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// A guard-shaped key inside a known block whose value is not a mapping
/// (`archive:` as a sequence, or a non-mapping `archive.archive_statuses`) is the
/// same fail-open class: the whole-document guard scan is loud and the guard
/// refuses, so loud and refused cannot diverge by position.
#[test]
fn a_guard_key_inside_a_known_block_is_loud_and_never_falls_open() {
    let vault = temp_vault("guard-known-block");
    let blocked = create_issue(&vault, "Blocked work");
    let blocker = create_issue(&vault, "Blocker");
    add_blocker(&vault, &blocked, &blocker);

    for candidate in [
        "archive:\n  - close_gating: block\n",
        "archive:\n  archive_statuses:\n    - close_gating: block\n",
    ] {
        let path = config::config_path(&vault);
        fs::write(&path, format!("version: \"1\"\nprefix: NASK\n{candidate}")).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        let findings = config::block_key_findings(&text);
        assert!(
            findings
                .iter()
                .any(|finding| finding.contains("close_gating")),
            "{candidate:?}: the key walk names the guard key: {findings:?}"
        );

        let error = vault.close_gating().unwrap_err();
        assert!(
            error.to_string().contains("close_gating"),
            "{candidate:?}: the guard refuses: {error}"
        );

        let machine = StatusMachine::default();
        let mut issue = ready_to_close(reread(&vault, &blocked.id));
        let error =
            close_guard::close_issue(&vault, &mut issue, "done", NOW, &machine, false).unwrap_err();
        assert!(
            error.to_string().contains("close_gating"),
            "{candidate:?}: {error}"
        );
        assert_eq!(
            issue.status,
            IssueStatus::InProgress,
            "{candidate:?}: a guard key inside a known block never falls open"
        );
    }
    fs::remove_dir_all(&vault.root).ok();
}

/// The transports own no second close path: every explicit close routes
/// through the guarded seam — the close operation through
/// [`close_guard::close_issue`], a status write through
/// [`close_guard::set_status`] — so a raw `Issue::close` /
/// `close_checked` / `set_status` / `set_status_checked` call site in
/// transport source, in method or UFCS form, is a bypass by definition.
#[test]
fn no_transport_close_path_bypasses_the_shared_seam() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut offenders: Vec<String> = Vec::new();
    for crate_src in ["crates/nask-cli/src", "crates/nask-mcp/src"] {
        let mut files = Vec::new();
        rust_files(&root.join(crate_src), &mut files);
        assert!(!files.is_empty(), "{crate_src} must hold sources");
        for file in files {
            let text = fs::read_to_string(&file).unwrap();
            for (index, line) in text.lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                if line.contains(".close_checked(")
                    || line.contains(".close(")
                    || line.contains(".set_status_checked(")
                    || line.contains(".set_status(")
                    || line.contains("Issue::close_checked(")
                    || line.contains("Issue::close(")
                    || line.contains("Issue::set_status_checked(")
                    || line.contains("Issue::set_status(")
                {
                    offenders.push(format!("{}:{}: {}", file.display(), index + 1, line.trim()));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "raw close/status call sites outside the guarded seam: {offenders:#?}"
    );
}

/// Recursively collect `.rs` files under `dir`, excluding build output.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("walk dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "target" | ".git" | "node_modules") {
                continue;
            }
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}
