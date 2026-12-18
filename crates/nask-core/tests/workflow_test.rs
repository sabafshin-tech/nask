// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Status-machine tests — the simple default workflow and
//! the opt-in review-as-state FSM.
//!
//! Semantics verified empirically and from source:
//! - the simple default: `open`/`in_progress`/`blocked`/`deferred` move
//!   freely among themselves; only `in_progress` may close; the
//!   review-chain statuses are unreachable.
//! - the full FSM: statuses WITH an exit rule use the rule exactly (both
//!   directions), no-op transitions error; rule-less statuses in the
//!   sequence move forward exactly +1 (skips error with the next-step
//!   message), backward any distance, no-op allowed; an off-sequence
//!   rule-less status enterable from a rule-less source is an escape
//!   hatch (`deferred` under the full FSM).
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::issue::{ALL_STATUSES, Issue, IssueError, IssueStatus, Priority};
use nask_core::vault::Vault;
use nask_core::workflow::{
    DEFAULT_CONFIG_YAML, EffectiveWorkflow, StatusMachine, TypeMachine, default_fsm, default_simple,
};

fn make_issue() -> Issue {
    Issue {
        id: "NASK-ab12".to_string(),
        title: "FSM probe".to_string(),
        r#type: "task".to_string(),
        parent: None,
        status: IssueStatus::Open,
        priority: Priority::PriorityUnassigned,
        labels: vec![],
        created_at: "2026-08-01T10:00:00Z".to_string(),
        updated_at: "2026-08-01T10:00:00Z".to_string(),
        body: "Body".to_string(),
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

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-workflow-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Pins the shipped default FSM literal shape. It deliberately diverges
/// from the imported nd reference config by one edge: the `review` exit
/// rules carry `integrate` (the direct review→integrate path the close
/// gate needs), which the nd reference does not. Do not "restore nd
/// parity" by dropping it.
#[test]
fn default_fsm_pins_the_shipped_config() {
    let machine = default_fsm();
    assert!(machine.fsm);
    assert_eq!(
        machine.custom,
        vec![
            IssueStatus::Review,
            IssueStatus::NeedsChanges,
            IssueStatus::Fix,
            IssueStatus::ReReview,
            IssueStatus::Integrate,
        ]
    );
    assert_eq!(
        machine.sequence,
        vec![
            IssueStatus::Open,
            IssueStatus::InProgress,
            IssueStatus::Review,
            IssueStatus::Fix,
            IssueStatus::ReReview,
            IssueStatus::Integrate,
            IssueStatus::Closed,
        ]
    );
    assert_eq!(
        machine.exit_rules.get(&IssueStatus::Review).unwrap(),
        &vec![
            IssueStatus::Fix,
            IssueStatus::NeedsChanges,
            IssueStatus::Integrate,
            IssueStatus::Blocked,
            IssueStatus::Deferred,
        ]
    );
    assert_eq!(
        machine.exit_rules.get(&IssueStatus::Integrate).unwrap(),
        &vec![IssueStatus::Closed, IssueStatus::Open, IssueStatus::Blocked,]
    );
}

// ---------------------------------------------------------------------------
// Reachability guard
//
// A machine is only usable when every status it can hold reaches the
// terminal status, and when approval is a legal move from the reviewing
// state. Pinning the literal shape of the exit rules does not assert
// either property, so a dead end stays invisible until someone walks it.
// ---------------------------------------------------------------------------

/// The statuses a machine can hold, `closed` excluded: the sequence, the
/// custom set, and every exit-rule source and target.
fn census_statuses(machine: &StatusMachine) -> Vec<IssueStatus> {
    let mut statuses: Vec<IssueStatus> = Vec::new();
    for status in machine
        .sequence
        .iter()
        .copied()
        .chain(machine.custom.iter().copied())
        .chain(machine.exit_rules.keys().copied())
        .chain(machine.exit_rules.values().flatten().copied())
    {
        if status != IssueStatus::Closed && !statuses.contains(&status) {
            statuses.push(status);
        }
    }
    statuses
}

/// The transitive closure of the machine's transition relation — every
/// status reachable from `from` by repeated legal transitions. The
/// relation is the machine's own predicate (exit rules dominate the
/// sequence), so the walk agrees with what the engine actually permits.
fn reachable_from(machine: &StatusMachine, from: IssueStatus) -> Vec<IssueStatus> {
    let mut seen = vec![from];
    let mut frontier = vec![from];
    while let Some(current) = frontier.pop() {
        for target in ALL_STATUSES.iter().copied() {
            if !seen.contains(&target) && machine.can_transition(current, target).is_ok() {
                seen.push(target);
                frontier.push(target);
            }
        }
    }
    seen
}

/// The statuses the machine can hold that cannot reach `closed` — its
/// dead ends.
fn dead_ends(machine: &StatusMachine) -> Vec<IssueStatus> {
    census_statuses(machine)
        .into_iter()
        .filter(|status| !reachable_from(machine, *status).contains(&IssueStatus::Closed))
        .collect()
}

/// Every status the machine can hold must reach `closed`.
fn assert_no_dead_ends(machine: &StatusMachine, label: &str) {
    let dead = dead_ends(machine);
    assert!(
        dead.is_empty(),
        "{label}: cannot reach closed — dead ends: {dead:?}"
    );
}

#[test]
fn default_fsm_reaches_integrate_directly_and_has_no_dead_ends() {
    // Approval must be a legal move from the reviewing state. A machine
    // that can only express approval by traversing a rework status cannot
    // distinguish a passed review from a failed one in the audit trail.
    let machine = default_fsm();
    assert!(
        machine
            .can_transition(IssueStatus::Review, IssueStatus::Integrate)
            .is_ok(),
        "review must reach integrate directly: {}",
        err_message(machine.can_transition(IssueStatus::Review, IssueStatus::Integrate))
    );
    assert_no_dead_ends(&machine, "default FSM");
}

#[test]
fn default_simple_has_no_dead_ends() {
    assert_no_dead_ends(&default_simple(), "simple default");
}

#[test]
fn dead_end_census_reports_a_genuine_dead_end() {
    // Negative control: without it the census assertions above could pass
    // vacuously. Here `review` and `fix` rule each other in and out of the
    // terminal status, so neither can ever reach `closed`.
    let yaml = "status_fsm: true\n\
                status_custom: review,fix\n\
                status_sequence: open,in_progress,review,fix,closed\n\
                status_exit_rules: review:fix;fix:review\n";
    let machine = StatusMachine::load_from_config(yaml).unwrap();
    let dead = dead_ends(&machine);
    assert!(dead.contains(&IssueStatus::Review), "dead ends: {dead:?}");
    assert!(dead.contains(&IssueStatus::Fix), "dead ends: {dead:?}");
}

#[test]
fn default_machine_is_the_simple_workflow() {
    let machine = StatusMachine::default();
    assert!(machine.fsm, "the simple workflow is enforced");
    assert_eq!(
        machine.sequence,
        vec![
            IssueStatus::Open,
            IssueStatus::InProgress,
            IssueStatus::Closed,
        ]
    );
    // The active statuses move freely among themselves.
    for (from, to) in [
        (IssueStatus::Open, IssueStatus::InProgress),
        (IssueStatus::Open, IssueStatus::Blocked),
        (IssueStatus::Open, IssueStatus::Deferred),
        (IssueStatus::InProgress, IssueStatus::Open),
        (IssueStatus::Blocked, IssueStatus::Deferred),
        (IssueStatus::Deferred, IssueStatus::InProgress),
        (IssueStatus::Blocked, IssueStatus::Open),
    ] {
        assert!(
            machine.can_transition(from, to).is_ok(),
            "simple workflow must allow {from} -> {to}"
        );
    }
    // Close is gated on the done-adjacent in_progress.
    assert!(machine.can_close(IssueStatus::InProgress).is_ok());
    for from in [
        IssueStatus::Open,
        IssueStatus::Blocked,
        IssueStatus::Deferred,
    ] {
        let message = err_message(machine.can_close(from));
        assert!(
            message.contains(&format!("FSM: cannot close from {from}")),
            "{message}"
        );
        assert!(message.contains("only in_progress may close"), "{message}");
    }
    // The review-chain statuses are outside the simple workflow and are
    // NOT advertised as escape hatches (they are unreachable).
    let message = err_message(machine.can_transition(IssueStatus::Open, IssueStatus::Review));
    assert!(
        message.contains("allowed targets: open, in_progress, blocked, deferred"),
        "{message}"
    );
    assert!(!message.contains("escape hatch"), "{message}");
}

#[test]
fn default_simple_text_round_trips() {
    // The helper text `nask doctor --fix` / `--write-full` emit parses
    // back into the same simple machine.
    let machine =
        StatusMachine::load_from_config(&nask_core::workflow::simple_status_config_text()).unwrap();
    let default = default_simple();
    assert!(machine.fsm && default.fsm);
    assert_eq!(machine.custom, default.custom);
    assert_eq!(machine.sequence, default.sequence);
    assert_eq!(machine.exit_rules, default.exit_rules);
}

#[test]
fn load_from_config_parses_fsm_settings() {
    let yaml = r#"version: "1"
prefix: NASK
status_fsm: true
status_custom: review,needs_changes,fix,re_review,integrate
status_sequence: open,in_progress,review,fix,re_review,integrate,closed
status_exit_rules: review:fix,needs_changes,integrate,blocked,deferred;blocked:open,in_progress,review,deferred
"#;
    let machine = StatusMachine::load_from_config(yaml).unwrap();
    assert!(machine.fsm);
    assert_eq!(machine.sequence.len(), 7);
    assert_eq!(machine.exit_rules.len(), 2);
    assert!(
        machine
            .exit_rules
            .get(&IssueStatus::Blocked)
            .unwrap()
            .contains(&IssueStatus::Review)
    );
}

#[test]
fn load_from_config_defaults_to_the_simple_workflow_when_keys_absent() {
    for yaml in ["", "version: \"1\"\nprefix: NASK\n"] {
        let machine = StatusMachine::load_from_config(yaml).unwrap();
        assert!(machine.fsm, "yaml: {yaml:?}");
        assert_eq!(machine.sequence.len(), 3, "yaml: {yaml:?}");
        assert!(
            machine.can_close(IssueStatus::InProgress).is_ok(),
            "yaml: {yaml:?}"
        );
        assert!(
            machine.can_close(IssueStatus::Open).is_err(),
            "yaml: {yaml:?}"
        );
    }
}

#[test]
fn load_from_config_errors_on_status_keys_without_status_fsm() {
    // The other status keys only take effect with an explicit flag: a
    // typo'd opt-in must never silently fall back.
    let error = StatusMachine::load_from_config(
        "status_sequence: open,in_progress,closed\nstatus_exit_rules: 'in_progress:closed'\n",
    )
    .expect_err("orphan status keys must error");
    let message = error.to_string();
    assert!(message.contains("status_fsm"), "{message}");
    assert!(message.contains("status_sequence"), "{message}");
    assert!(message.contains("status_fsm: true"), "{message}");
}

#[test]
fn load_from_config_opts_out_with_status_fsm_false() {
    let machine = StatusMachine::load_from_config("status_fsm: false\n").unwrap();
    assert!(!machine.fsm);
    assert!(
        machine
            .can_transition(IssueStatus::Open, IssueStatus::Closed)
            .is_ok()
    );
}

#[test]
fn load_from_config_errors_on_malformed_rules() {
    let yaml = "status_fsm: true\nstatus_sequence: open\nstatus_exit_rules: 'not a rule'\n";
    assert!(StatusMachine::load_from_config(yaml).is_err());
}

// ---------------------------------------------------------------------------
// Transition enforcement (reference semantics)
// ---------------------------------------------------------------------------

fn machine() -> StatusMachine {
    default_fsm()
}

fn err_message(result: Result<(), IssueError>) -> String {
    match result {
        Ok(()) => panic!("expected an FSM error"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn fsm_rejects_forward_skips_with_next_step_message() {
    // Every rejection names the escape hatch — the skip arm must be
    // consistent with the rule'd arm, not just close rejections.
    let message = err_message(machine().can_transition(IssueStatus::Open, IssueStatus::Review));
    assert!(
        message.contains("FSM: cannot skip from open to review"),
        "{message}"
    );
    assert!(message.contains("next step is in_progress"), "{message}");
    assert!(message.contains("escape hatch: deferred"), "{message}");
    // Skipping toward `closed` is the close wall: the message names the
    // close-only rule and the escape hatch, not just the next step.
    let message =
        err_message(machine().can_transition(IssueStatus::InProgress, IssueStatus::Closed));
    assert!(
        message.contains("FSM: cannot close from in_progress"),
        "{message}"
    );
    assert!(message.contains("only integrate may close"), "{message}");
    assert!(message.contains("escape hatch: deferred"), "{message}");
    assert!(message.contains("next step is review"), "{message}");
}

#[test]
fn fsm_allows_one_step_forward_backward_and_noop_on_rule_less() {
    assert!(
        machine()
            .can_transition(IssueStatus::Open, IssueStatus::InProgress)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::InProgress, IssueStatus::Review)
            .is_ok()
    );
    // Backward moves are unrestricted on rule-less in-sequence statuses.
    assert!(
        machine()
            .can_transition(IssueStatus::InProgress, IssueStatus::Open)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::Closed, IssueStatus::Open)
            .is_ok()
    );
    // No-op transitions are allowed on rule-less statuses.
    assert!(
        machine()
            .can_transition(IssueStatus::Open, IssueStatus::Open)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::InProgress, IssueStatus::InProgress)
            .is_ok()
    );
}

#[test]
fn fsm_exit_rules_govern_both_directions() {
    // review's rule does not list re_review, even though it is two steps
    // ahead in the sequence. The message keeps the allowed-targets list
    // and names the escape hatch.
    let message = err_message(machine().can_transition(IssueStatus::Review, IssueStatus::ReReview));
    assert!(
        message.contains("allowed targets: fix, needs_changes, integrate, blocked, deferred"),
        "{message}"
    );
    assert!(message.contains("escape hatch: deferred"), "{message}");
    // Rework paths from the recommended rules.
    assert!(
        machine()
            .can_transition(IssueStatus::Review, IssueStatus::Fix)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::Fix, IssueStatus::ReReview)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::ReReview, IssueStatus::Integrate)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::Integrate, IssueStatus::Open)
            .is_ok()
    );
    // Targets outside the rule are rejected.
    let message = err_message(machine().can_transition(IssueStatus::Fix, IssueStatus::InProgress));
    assert!(
        message.contains("allowed targets: review, re_review, blocked"),
        "{message}"
    );
}

#[test]
fn fsm_noop_transitions_error_on_rule_d_statuses() {
    let message = err_message(machine().can_transition(IssueStatus::Review, IssueStatus::Review));
    assert!(
        message.contains("allowed targets: fix, needs_changes, integrate, blocked, deferred"),
        "{message}"
    );
}

#[test]
fn fsm_close_wall_names_closers_and_escape_hatch() {
    // The close wall is discoverable — the error names the close-only
    // rule (integrate under the default machine), the escape hatch
    // (deferred, enterable only from a status whose exit rule lists it
    // or from a rule-less status), and the allowed targets.
    let message = err_message(machine().can_close(IssueStatus::Review));
    assert!(
        message.contains("FSM: cannot close from review"),
        "{message}"
    );
    assert!(message.contains("only integrate may close"), "{message}");
    assert!(message.contains("escape hatch: deferred"), "{message}");
    assert!(
        message.contains(
            "enterable only from a status whose exit rule lists it or from a rule-less status"
        ),
        "{message}"
    );
    assert!(
        message.contains("allowed targets: fix, needs_changes, integrate, blocked, deferred"),
        "{message}"
    );

    // The same wall from a rule-less source (open): skipping to closed
    // is a close attempt.
    let message = err_message(machine().can_transition(IssueStatus::Open, IssueStatus::Closed));
    assert!(message.contains("FSM: cannot close from open"), "{message}");
    assert!(message.contains("only integrate may close"), "{message}");
    assert!(message.contains("escape hatch: deferred"), "{message}");

    // Rule-based close rejection (blocked's rule lists no closed).
    let message = err_message(machine().can_transition(IssueStatus::Blocked, IssueStatus::Closed));
    assert!(
        message.contains("FSM: cannot close from blocked"),
        "{message}"
    );
    assert!(message.contains("only integrate may close"), "{message}");

    // The escape hatch itself may close (deferred is rule-less and
    // off-sequence).
    assert!(
        machine().can_close(IssueStatus::Deferred).is_ok(),
        "deferred closes via the escape hatch"
    );
}

#[test]
fn fsm_off_sequence_targets_are_escape_hatches() {
    // blocked and needs_changes are not in the sequence: reaching them from
    // rule-less sources is always allowed.
    assert!(
        machine()
            .can_transition(IssueStatus::Open, IssueStatus::Blocked)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::Open, IssueStatus::NeedsChanges)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::InProgress, IssueStatus::NeedsChanges)
            .is_ok()
    );
    // deferred is an escape hatch from everywhere.
    assert!(
        machine()
            .can_transition(IssueStatus::Open, IssueStatus::Deferred)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::InProgress, IssueStatus::Deferred)
            .is_ok()
    );
}

#[test]
fn fsm_deferred_source_is_unrestricted() {
    assert!(
        machine()
            .can_transition(IssueStatus::Deferred, IssueStatus::Open)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::Deferred, IssueStatus::InProgress)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::Deferred, IssueStatus::Review)
            .is_ok()
    );
    assert!(
        machine()
            .can_transition(IssueStatus::Deferred, IssueStatus::Closed)
            .is_ok()
    );
}

#[test]
fn fsm_escape_hatches_still_respect_rules_on_rule_d_sources() {
    // re_review's rule does not include deferred; blocked's rule does not
    // include closed.
    let message =
        err_message(machine().can_transition(IssueStatus::ReReview, IssueStatus::Deferred));
    assert!(
        message.contains("allowed targets: integrate, needs_changes, blocked"),
        "{message}"
    );
    let message = err_message(machine().can_transition(IssueStatus::Blocked, IssueStatus::Closed));
    assert!(
        message.contains("allowed targets: open, in_progress, review, deferred"),
        "{message}"
    );
    // blocked → deferred is on blocked's rule.
    assert!(
        machine()
            .can_transition(IssueStatus::Blocked, IssueStatus::Deferred)
            .is_ok()
    );
}

// ---------------------------------------------------------------------------
// Close gating
// ---------------------------------------------------------------------------

#[test]
fn fsm_close_gates_on_transition_to_closed() {
    // Rule-less source: the close wall names the close-only rule, the
    // escape hatch, and the next step.
    let message = err_message(machine().can_close(IssueStatus::Open));
    assert!(message.contains("FSM: cannot close from open"), "{message}");
    assert!(message.contains("only integrate may close"), "{message}");
    assert!(message.contains("escape hatch: deferred"), "{message}");
    assert!(message.contains("next step is in_progress"), "{message}");
    // Rule'd source: allowed-targets error naming the escape hatch.
    let message = err_message(machine().can_close(IssueStatus::Review));
    assert!(message.contains("allowed targets: fix, needs_changes, integrate, blocked, deferred"));
    assert!(message.contains("escape hatch: deferred"), "{message}");
    // integrate's rule lists closed: close is the gated exit.
    assert!(machine().can_close(IssueStatus::Integrate).is_ok());
    // deferred is off-sequence: closing from deferred is allowed.
    assert!(machine().can_close(IssueStatus::Deferred).is_ok());
    // blocked's rule does not list closed.
    assert!(machine().can_close(IssueStatus::Blocked).is_err());
}

// ---------------------------------------------------------------------------
// Issue-level enforcement
// ---------------------------------------------------------------------------

#[test]
fn set_status_checked_enforces_the_fsm() {
    let mut issue = make_issue();
    let message = err_message(issue.set_status_checked(
        IssueStatus::Review,
        "2026-08-02T00:00:00Z",
        &machine(),
    ));
    assert!(
        message.contains("FSM: cannot skip from open to review"),
        "{message}"
    );
    assert_eq!(
        issue.status,
        IssueStatus::Open,
        "failed transition must not mutate"
    );

    issue
        .set_status_checked(IssueStatus::InProgress, "2026-08-02T00:00:00Z", &machine())
        .unwrap();
    issue
        .set_status_checked(IssueStatus::Review, "2026-08-02T00:00:01Z", &machine())
        .unwrap();
    assert_eq!(issue.status, IssueStatus::Review);
}

#[test]
fn close_checked_enforces_the_fsm() {
    let mut issue = make_issue();
    let message =
        err_message(issue.close_checked("Done", "2026-08-02T00:00:00Z", &machine(), false));
    assert!(message.contains("FSM: cannot close from open"), "{message}");
    assert!(message.contains("only integrate may close"), "{message}");
    assert!(message.contains("escape hatch: deferred"), "{message}");
    assert_eq!(issue.status, IssueStatus::Open);

    // Walk the pipeline to integrate, then close succeeds.
    for (status, now) in [
        (IssueStatus::InProgress, "2026-08-02T00:00:01Z"),
        (IssueStatus::Review, "2026-08-02T00:00:02Z"),
        (IssueStatus::Fix, "2026-08-02T00:00:03Z"),
        (IssueStatus::ReReview, "2026-08-02T00:00:04Z"),
        (IssueStatus::Integrate, "2026-08-02T00:00:05Z"),
    ] {
        issue.set_status_checked(status, now, &machine()).unwrap();
    }
    issue
        .close_checked("Shipped", "2026-08-02T00:00:06Z", &machine(), false)
        .unwrap();
    assert_eq!(issue.status, IssueStatus::Closed);
}

#[test]
fn set_status_checked_enforces_the_default_simple_workflow() {
    let mut issue = make_issue();
    // The default machine is the simple workflow: review is outside it.
    let message = err_message(issue.set_status_checked(
        IssueStatus::Review,
        "2026-08-02T00:00:00Z",
        &StatusMachine::default(),
    ));
    assert!(
        message.contains("FSM: cannot transition from open to review"),
        "{message}"
    );
    assert!(
        message.contains("allowed targets: open, in_progress, blocked, deferred"),
        "{message}"
    );
    assert_eq!(issue.status, IssueStatus::Open);
    // A free move inside the simple set works; a close from open does not.
    issue
        .set_status_checked(
            IssueStatus::Deferred,
            "2026-08-02T00:00:01Z",
            &StatusMachine::default(),
        )
        .unwrap();
    assert_eq!(issue.status, IssueStatus::Deferred);
    let message = err_message(issue.close_checked(
        "Done",
        "2026-08-02T00:00:02Z",
        &StatusMachine::default(),
        false,
    ));
    assert!(
        message.contains("FSM: cannot close from deferred"),
        "{message}"
    );
    assert!(message.contains("only in_progress may close"), "{message}");
}

#[test]
fn set_status_checked_is_free_form_with_explicit_opt_out() {
    let mut issue = make_issue();
    let free = StatusMachine::load_from_config("status_fsm: false\n").unwrap();
    issue
        .set_status_checked(IssueStatus::Review, "2026-08-02T00:00:00Z", &free)
        .unwrap();
    assert_eq!(issue.status, IssueStatus::Review);
}

#[test]
fn reopen_remains_the_clean_closed_to_open_path_under_fsm() {
    let mut issue = make_issue();
    issue.close("Done", "2026-08-02T00:00:00Z", false).unwrap();
    // A raw status set on a closed issue stays rejected (nask-strict;
    // a raw update is more permissive but leaves stale close fields).
    let message = err_message(issue.set_status_checked(
        IssueStatus::Open,
        "2026-08-02T00:00:01Z",
        &machine(),
    ));
    assert!(
        message.contains("closed issues can only be reopened"),
        "{message}"
    );
    issue.reopen("2026-08-02T00:00:02Z").unwrap();
    assert_eq!(issue.status, IssueStatus::Open);
}

// ---------------------------------------------------------------------------
// Vault config integration
// ---------------------------------------------------------------------------

#[test]
fn init_write_full_pins_the_simple_workflow() {
    let dir = temp_dir("init-simple-full");
    // Minimal init writes only version+prefix (the simple workflow is
    // compiled in). --write-full pins the effective simple block for
    // discovery/editing.
    let vault = Vault::init_full(&dir, "NASK").unwrap();
    let yaml = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(yaml.contains("status_fsm: true"), "{yaml}");
    assert!(yaml.contains(nask_core::workflow::SIMPLE_CUSTOM), "{yaml}");
    assert!(
        yaml.contains(nask_core::workflow::SIMPLE_SEQUENCE),
        "{yaml}"
    );
    assert!(
        yaml.contains(nask_core::workflow::SIMPLE_EXIT_RULES),
        "{yaml}"
    );
    assert!(
        !yaml.contains("review,fix,re_review"),
        "the full FSM must not be written by default: {yaml}"
    );
    let _ = vault;
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_status_machine_reads_the_simple_default() {
    let dir = temp_dir("read-simple");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let machine = vault.status_machine().unwrap();
    assert!(machine.fsm);
    assert_eq!(machine.sequence.len(), 3);
    assert!(machine.can_close(IssueStatus::InProgress).is_ok());
    assert!(machine.can_close(IssueStatus::Open).is_err());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_status_machine_defaults_to_simple_without_keys() {
    let dir = temp_dir("no-status-keys");
    let vault = Vault::init(&dir, "NASK").unwrap();
    // A minimal nask.yaml with no status_* keys: the simple workflow is
    // the default.
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\n",
    )
    .unwrap();
    let machine = vault.status_machine().unwrap();
    assert!(machine.fsm, "the simple workflow must be enforced");
    assert_eq!(machine.sequence.len(), 3);
    assert!(machine.can_close(IssueStatus::InProgress).is_ok());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vault_status_machine_opts_out_with_status_fsm_false() {
    let dir = temp_dir("fsm-opt-out");
    let vault = Vault::init(&dir, "NASK").unwrap();
    fs::write(
        dir.join(".nask/nask.yaml"),
        "version: \"1\"\nprefix: NASK\nstatus_fsm: false\n",
    )
    .unwrap();
    let machine = vault.status_machine().unwrap();
    assert!(!machine.fsm, "explicit status_fsm: false must opt out");
    fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Per-type machines + the default type map
// ---------------------------------------------------------------------------

#[test]
fn type_machine_defaults_to_the_builtin_map_without_types_key() {
    let machine = TypeMachine::load_from_config("version: \"1\"\nprefix: NASK\n").unwrap();
    assert_eq!(machine.default_type(), "task");
    for type_name in ["task", "bug", "feature"] {
        let config = machine.machine_for(type_name).expect("default type");
        assert_eq!(config.initial, IssueStatus::Open, "{type_name}");
        assert!(!config.leaf, "{type_name} must not be leaf");
        assert!(!config.done_when_children_done, "{type_name}");
    }
    let sub = machine.machine_for("sub-issue").expect("leaf type");
    assert!(sub.leaf, "sub-issue is the default leaf type");
    let epic = machine.machine_for("epic").expect("rollup type");
    assert!(epic.done_when_children_done, "epic rolls up from children");
    assert!(!epic.leaf, "epic is not the leaf type");
    // The default types inherit the simple workflow: a close from open
    // is walled, a move inside the simple set is free.
    assert!(
        machine
            .machine_for("task")
            .unwrap()
            .can_close(IssueStatus::Open)
            .is_err(),
        "task must inherit the default close gating"
    );
    assert!(
        machine
            .machine_for("sub-issue")
            .unwrap()
            .can_transition(IssueStatus::Open, IssueStatus::Blocked)
            .is_ok()
    );
}

#[test]
fn type_machine_machine_for_unknown_type_lists_valid_types() {
    let machine = TypeMachine::default();
    let error = machine.machine_for("bogus").unwrap_err().to_string();
    assert!(error.contains("bogus"), "{error}");
    for valid in ["task", "bug", "feature", "sub-issue", "epic"] {
        assert!(error.contains(valid), "error must list {valid}: {error}");
    }
}

#[test]
fn default_config_text_parses_into_the_default_machine() {
    let yaml = format!(
        "version: \"1\"\n{}",
        nask_core::workflow::fsm_status_config_text()
    );
    let machine = TypeMachine::load_from_config(&yaml).unwrap();
    assert_eq!(machine.default_type(), "task");
    assert!(machine.machine_for("sub-issue").unwrap().leaf);
    assert!(machine.machine_for("epic").unwrap().done_when_children_done);
    // Under the explicit full FSM the types inherit its close wall.
    assert!(
        machine
            .machine_for("feature")
            .unwrap()
            .can_close(IssueStatus::Integrate)
            .is_ok()
    );
    assert!(
        machine
            .machine_for("feature")
            .unwrap()
            .can_close(IssueStatus::Open)
            .is_err()
    );
    // The fragment is the single source: the text embeds the default map.
    assert!(DEFAULT_CONFIG_YAML.contains("epic"));
    assert!(DEFAULT_CONFIG_YAML.contains("sub-issue"));
}

#[test]
fn types_map_parses_per_type_overrides() {
    let yaml = r#"version: "1"
status_fsm: true
status_sequence: open,in_progress,review,closed
status_exit_rules: "review:closed,blocked"
types:
  epic:
    initial: in_progress
    sequence: in_progress,review,closed
    exit_rules: "review:closed"
    done_when_children_done: true
  bug:
    leaf: true
"#;
    let machine = TypeMachine::load_from_config(yaml).unwrap();
    let epic = machine.machine_for("epic").unwrap();
    assert_eq!(epic.initial, IssueStatus::InProgress);
    assert_eq!(epic.sequence.len(), 3);
    assert!(epic.done_when_children_done);
    assert!(!epic.leaf);
    // epic's own exit rule governs its transitions.
    assert!(
        epic.can_transition(IssueStatus::Review, IssueStatus::InProgress)
            .is_err(),
        "epic rule does not list in_progress"
    );
    assert!(
        epic.can_transition(IssueStatus::Review, IssueStatus::Closed)
            .is_ok()
    );
    // bug overrides leaf only; it inherits the flat default machine.
    let bug = machine.machine_for("bug").unwrap();
    assert!(bug.leaf);
    assert!(!bug.done_when_children_done);
    assert!(
        bug.can_transition(IssueStatus::Open, IssueStatus::InProgress)
            .is_ok()
    );
    assert!(
        bug.can_transition(IssueStatus::Open, IssueStatus::Review)
            .is_err()
    );
}

#[test]
fn types_map_default_type_falls_back_to_first_entry() {
    let yaml = "types:\n  epic: {}\n  chore: {}\n";
    let machine = TypeMachine::load_from_config(yaml).unwrap();
    assert_eq!(machine.default_type(), "epic");
    assert!(machine.machine_for("chore").is_ok());
}

#[test]
fn types_map_unknown_key_errors() {
    let yaml = "types:\n  task:\n    bogus_key: true\n";
    let error = TypeMachine::load_from_config(yaml).unwrap_err().to_string();
    assert!(error.contains("bogus_key"), "{error}");
}

#[test]
fn types_map_bad_status_errors() {
    let yaml = "types:\n  task:\n    initial: not_a_status\n";
    assert!(TypeMachine::load_from_config(yaml).is_err());
}

#[test]
fn type_machine_honors_status_fsm_false() {
    let yaml = "status_fsm: false\ntypes:\n  task: {}\n";
    let machine = TypeMachine::load_from_config(yaml).unwrap();
    let task = machine.machine_for("task").unwrap();
    assert!(
        task.can_transition(IssueStatus::Open, IssueStatus::Review)
            .is_ok(),
        "status_fsm: false keeps transitions free-form"
    );
}

#[test]
fn type_config_reports_status_reachability() {
    let yaml = r#"types:
  epic:
    initial: in_progress
    sequence: in_progress,review,closed
    exit_rules: "review:closed,blocked"
"#;
    let machine = TypeMachine::load_from_config(yaml).unwrap();
    let epic = machine.machine_for("epic").unwrap();
    assert!(epic.status_is_reachable(IssueStatus::InProgress), "initial");
    assert!(epic.status_is_reachable(IssueStatus::Review));
    assert!(epic.status_is_reachable(IssueStatus::Closed));
    assert!(
        epic.status_is_reachable(IssueStatus::Blocked),
        "rule target"
    );
    assert!(
        !epic.status_is_reachable(IssueStatus::Open),
        "outside the machine"
    );
    assert!(!epic.status_is_reachable(IssueStatus::Deferred));
}

#[test]
fn vault_type_machine_reads_config_and_defaults_to_the_builtin_map() {
    let dir = temp_dir("type-machine");
    let vault = Vault::init(&dir, "NASK").unwrap();
    let machine = vault.type_machine().unwrap();
    assert_eq!(machine.default_type(), "task");
    assert!(machine.machine_for("sub-issue").unwrap().leaf);
    assert!(machine.machine_for("epic").unwrap().done_when_children_done);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn pin_workflow_config_backfills_a_keyless_vault_once() {
    let dir = temp_dir("pin-workflow");
    let vault = Vault::init(&dir, "NASK").unwrap();
    // Keyless: the effective simple config is backfilled, loudly.
    assert!(
        vault.pin_workflow_config().unwrap(),
        "a keyless vault must be pinned"
    );
    let yaml = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert!(yaml.contains("status_fsm: true"), "{yaml}");
    assert!(
        yaml.contains(nask_core::workflow::SIMPLE_SEQUENCE),
        "{yaml}"
    );
    let machine = vault.status_machine().unwrap();
    assert_eq!(machine.sequence.len(), 3, "the simple workflow is pinned");
    // One-time: a second run is a no-op.
    assert!(
        !vault.pin_workflow_config().unwrap(),
        "an explicitly configured vault must not be rewritten"
    );
    let after = fs::read_to_string(dir.join(".nask/nask.yaml")).unwrap();
    assert_eq!(yaml, after, "the pin must be byte-stable on re-run");
    // An explicit-FSM vault is untouched.
    let dir2 = temp_dir("pin-workflow-fsm");
    let fsm_vault =
        Vault::init_with_workflow(&dir2, "NASK", nask_core::workflow::InitWorkflow::Fsm, false)
            .unwrap();
    let fsm_yaml = fs::read_to_string(dir2.join(".nask/nask.yaml")).unwrap();
    assert!(!fsm_vault.pin_workflow_config().unwrap());
    assert_eq!(
        fs::read_to_string(dir2.join(".nask/nask.yaml")).unwrap(),
        fsm_yaml
    );
    fs::remove_dir_all(&dir).ok();
    fs::remove_dir_all(&dir2).ok();
}

// ---------------------------------------------------------------------------
// Template/type coupling: the shared type resolver. One rule serves
// CLI + MCP: an explicit `--type` wins;
// otherwise a template name that is a DECLARED type infers that type;
// type-adjacent undeclared names (`story`, `subtask`) are loud; every
// other template name stays body-only (the default type stands).
// ---------------------------------------------------------------------------

#[test]
fn resolve_issue_type_infers_a_declared_type_from_the_template_name() {
    let machine = TypeMachine::default();
    // Every default-map type infers itself when named as the template.
    for type_name in ["task", "bug", "feature", "sub-issue", "epic"] {
        let resolved = machine.resolve_issue_type(Some(type_name), None).unwrap();
        assert_eq!(
            resolved, type_name,
            "template {type_name} must infer its type"
        );
    }
}

#[test]
fn resolve_issue_type_explicit_type_wins_over_the_template() {
    let machine = TypeMachine::default();
    // Diverging combos are allowed: the explicit intent wins.
    let resolved = machine
        .resolve_issue_type(Some("epic"), Some("bug"))
        .unwrap();
    assert_eq!(resolved, "bug");
    // An explicit type alone resolves itself (no template).
    let resolved = machine.resolve_issue_type(None, Some("feature")).unwrap();
    assert_eq!(resolved, "feature");
}

#[test]
fn resolve_issue_type_non_type_template_stays_the_default_type() {
    let machine = TypeMachine::default();
    // chore/qa-review/security-review are body-only templates, not types.
    for body_only in ["chore", "qa-review", "security-review"] {
        let resolved = machine.resolve_issue_type(Some(body_only), None).unwrap();
        assert_eq!(resolved, "task", "{body_only} must stay body-only");
    }
    // No template at all: the machine's default type.
    assert_eq!(machine.resolve_issue_type(None, None).unwrap(), "task");
}

#[test]
fn resolve_issue_type_rejects_type_adjacent_undeclared_names_loudly() {
    let machine = TypeMachine::default();
    for adjacent in ["story", "subtask"] {
        let error = machine
            .resolve_issue_type(Some(adjacent), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(adjacent), "{error}");
        for valid in ["bug", "epic", "feature", "sub-issue", "task"] {
            assert!(
                error.contains(valid),
                "the loud remedy must name valid type {valid}: {error}"
            );
        }
    }
    // An explicit --type wins even when the template name is
    // type-adjacent — the intent is explicit.
    assert_eq!(
        machine
            .resolve_issue_type(Some("story"), Some("task"))
            .unwrap(),
        "task"
    );
}

#[test]
fn resolve_issue_type_declared_type_adjacent_name_infers() {
    // A vault that DECLARES story makes the name a type like any other:
    // inference applies, exactly as for epic/task/bug/feature/sub-issue.
    let machine = TypeMachine::load_from_config("types:\n  task: {}\n  story: {}\n").unwrap();
    assert_eq!(
        machine.resolve_issue_type(Some("story"), None).unwrap(),
        "story"
    );
}

#[test]
fn default_config_fragment_derives_archive_from_the_machine() {
    // `--write-full` writes the machine-derived `types:`/`archive:`
    // fragment. The full-FSM fragment is byte-identical to the static
    // `default-config.yaml`; the simple fragment carries the simple
    // machine's derived lists — the full-FSM chain never surfaces.
    use nask_core::workflow::{
        DEFAULT_CONFIG_YAML, default_config_fragment, default_fsm, default_simple,
    };
    assert_eq!(
        default_config_fragment(&default_fsm()),
        DEFAULT_CONFIG_YAML,
        "FSM full-config fragment must stay byte-identical"
    );
    let simple = default_config_fragment(&default_simple());
    assert!(
        simple.contains("hydrate_statuses: [open, in_progress, blocked, deferred, closed]\n"),
        "{simple}"
    );
    assert!(
        simple.contains("hydrate_statuses: [open, in_progress, blocked, deferred, closed]\n"),
        "{simple}"
    );
    assert!(
        !simple.contains("needs_changes"),
        "the full-FSM chain must never surface in a simple vault: {simple}"
    );
}

// ---------------------------------------------------------------------------
// Effective workflow — the single derivation shared by the vault_info
// resource and the generated guide tables
// ---------------------------------------------------------------------------

/// The simple default derives the full effective picture: the status
/// machine (statuses, sequence, exit rules, close sources, the escape
/// hatch) and the default issue type map.
#[test]
fn effective_workflow_derives_the_simple_default() {
    let workflow = EffectiveWorkflow::derive(&default_simple(), &TypeMachine::default());
    assert!(workflow.status_machine.fsm);
    assert_eq!(
        workflow.status_machine.statuses,
        ["open", "in_progress", "blocked", "deferred", "closed"]
    );
    assert_eq!(
        workflow.status_machine.sequence,
        ["open", "in_progress", "closed"]
    );
    assert_eq!(workflow.status_machine.custom, ["blocked", "deferred"]);
    assert_eq!(workflow.status_machine.close_sources, ["in_progress"]);
    assert_eq!(
        workflow.status_machine.escape_hatches,
        [] as [std::string::String; 0]
    );
    let open = workflow
        .status_machine
        .exit_rules
        .iter()
        .find(|rule| rule.from == "open")
        .expect("open carries an exit rule");
    assert_eq!(open.to, ["open", "in_progress", "blocked", "deferred"]);
    let in_progress = workflow
        .status_machine
        .exit_rules
        .iter()
        .find(|rule| rule.from == "in_progress")
        .expect("in_progress carries an exit rule");
    assert_eq!(
        in_progress.to,
        ["open", "in_progress", "blocked", "deferred", "closed"]
    );

    let names: Vec<&str> = workflow
        .issue_types
        .iter()
        .map(|issue_type| issue_type.name.as_str())
        .collect();
    assert_eq!(names, ["bug", "epic", "feature", "sub-issue", "task"]);
    for issue_type in &workflow.issue_types {
        assert_eq!(issue_type.initial, "open", "{}", issue_type.name);
        assert_eq!(
            issue_type.sequence,
            ["open", "in_progress", "closed"],
            "{}",
            issue_type.name
        );
        assert!(
            !issue_type.exit_rules.is_empty(),
            "{} inherits the flat machine's rules",
            issue_type.name
        );
    }
    let sub_issue = workflow
        .issue_types
        .iter()
        .find(|issue_type| issue_type.name == "sub-issue")
        .expect("the default map carries sub-issue");
    assert!(sub_issue.leaf);
    assert!(!sub_issue.done_when_children_done);
    let epic = workflow
        .issue_types
        .iter()
        .find(|issue_type| issue_type.name == "epic")
        .expect("the default map carries epic");
    assert!(!epic.leaf);
    assert!(epic.done_when_children_done);
}

/// The full FSM derives its sequence, its integrate-only close wall, and
/// `deferred` as the escape hatch.
#[test]
fn effective_workflow_derives_the_built_in_fsm() {
    let workflow = EffectiveWorkflow::built_in_fsm();
    assert_eq!(
        workflow.status_machine.sequence,
        [
            "open",
            "in_progress",
            "review",
            "fix",
            "re_review",
            "integrate",
            "closed"
        ]
    );
    assert_eq!(workflow.status_machine.close_sources, ["integrate"]);
    assert_eq!(workflow.status_machine.escape_hatches, ["deferred"]);
    let review = workflow
        .status_machine
        .exit_rules
        .iter()
        .find(|rule| rule.from == "review")
        .expect("review carries an exit rule");
    assert_eq!(
        review.to,
        ["fix", "needs_changes", "integrate", "blocked", "deferred"]
    );
}

/// A vault with per-type overrides derives them into the type map while
/// the flat machine stays shared.
#[test]
fn effective_workflow_carries_per_type_overrides() {
    let yaml = "status_fsm: true\n\
                status_sequence: open,closed\n\
                status_exit_rules: open:open,closed;closed:open\n\
                types:\n  task:\n    initial: open\n    leaf: true\n    done_when_children_done: true\n";
    let machine = StatusMachine::load_from_config(yaml).expect("the flat machine loads");
    let types = TypeMachine::load_from_config(yaml).expect("the type map loads");
    let workflow = EffectiveWorkflow::derive(&machine, &types);
    assert_eq!(workflow.status_machine.sequence, ["open", "closed"]);
    assert_eq!(workflow.status_machine.close_sources, ["open"]);
    let task = workflow
        .issue_types
        .iter()
        .find(|issue_type| issue_type.name == "task")
        .expect("the configured task type");
    assert!(task.leaf);
    assert!(task.done_when_children_done);
    assert_eq!(task.initial, "open");
}
