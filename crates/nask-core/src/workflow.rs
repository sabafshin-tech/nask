// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Status machine (FSM) — the workflow engine.
//!
//! # Default workflow (simple)
//!
//! A vault without any `status_*` key runs the built-in SIMPLE workflow:
//!
//! ```yaml
//! status_fsm: true
//! status_custom: blocked,deferred
//! status_sequence: open,in_progress,closed
//! status_exit_rules: open:open,in_progress,blocked,deferred;in_progress:open,in_progress,blocked,deferred,closed;blocked:open,in_progress,blocked,deferred;deferred:open,in_progress,blocked,deferred
//! ```
//!
//! The four active statuses (`open`, `in_progress`, `blocked`, `deferred`)
//! move freely among themselves; only `in_progress` — the done-adjacent
//! status — may close (`closed`), so an `open`, `blocked`, or `deferred`
//! issue must move to `in_progress` first. The existing close guard-rails
//! apply on top: a close requires a non-empty reason and rejects
//! unchecked `## Subtasks` items unless forced. `nask vault doctor fix` pins
//! this effective configuration explicitly into a keyless vault (one-time
//! and loud).
//!
//! # Full FSM (opt-in)
//!
//! The review-as-state FSM is OPT-IN: `status_fsm: true` plus the
//! `status_sequence` / `status_exit_rules` keys (and optional
//! `status_custom`) — the reference configuration:
//!
//! ```yaml
//! status_fsm: true
//! status_custom: review,needs_changes,fix,re_review,integrate
//! status_sequence: open,in_progress,review,fix,re_review,integrate,closed
//! status_exit_rules: review:fix,needs_changes,integrate,blocked,deferred;needs_changes:fix,in_progress,blocked;fix:review,re_review,blocked;re_review:integrate,needs_changes,blocked;integrate:closed,open,blocked;blocked:open,in_progress,review,deferred
//! ```
//!
//! `nask init --workflow fsm` writes exactly those keys. An explicit
//! `status_fsm: false` opts out entirely: transitions are free-form (any
//! status may move to any other, including to `closed`).
//!
//! # Semantics (the engine is configuration-driven)
//!
//! 1. **Exit rules override the sequence.** A status with an exit rule may
//!    only transition to targets on its rule — in both directions. No-op
//!    transitions on rule'd statuses error with the allowed-targets
//!    message (`FSM: cannot transition from X to Y; allowed targets: ...`),
//!    and the escape hatch is named in the error when one exists.
//! 2. **Rule-less statuses both in the sequence** (e.g. open, `in_progress`,
//!    closed): forward takes exactly one step (skips error with
//!    `FSM: cannot skip from X to Y; next step is Z (escape hatch: ...)`),
//!    backward is unrestricted, and no-op is allowed.
//! 3. **Off-sequence statuses are escape hatches** when they are
//!    rule-less and enterable from a rule-less non-terminal status. Such a
//!    status may be entered from anywhere a rule-less source can reach and
//!    may exit to anything; transition errors name the escape hatch
//!    (e.g. `deferred` under the full FSM). A status reachable only
//!    through exit rules is not an escape hatch.
//! 4. **Close is gated** on the transition to `closed`: under the simple
//!    default only `in_progress` may close; under the full FSM only
//!    `integrate` (and the `deferred` escape hatch). Close rejections say
//!    so: `FSM: cannot close from X; only ... may close (escape hatch:
//!    ...). Allowed targets: ...`.
//!
//! # Configuration
//!
//! Persisted in `.nask/nask.yaml` as flat keys (`status_fsm`,
//! `status_custom`, `status_sequence`, `status_exit_rules`). A keyless
//! vault runs the simple default; the other `status_*` keys without an
//! explicit `status_fsm` are a loud config error (never a silent
//! reinterpretation). `closed` issues can only be reopened (nask-strict;
//! a raw `update --status` from closed is more permissive but leaves
//! stale close fields — `reopen` is the clean path).
//!
//! # Issue type map
//!
//! The built-in default `types:` map (a vault without a `types:` key
//! behaves as if it were present; `nask init --write-full` writes it):
//!
//! ```yaml
//! types:
//!   task: {}
//!   bug: {}
//!   feature: {}
//!   sub-issue:
//!     leaf: true            # leaf types may not be parents
//!   epic:
//!     done_when_children_done: true  # progress rolls up from children
//! ```
//!
//! `task`, `bug`, and `feature` are flat L0 types; `sub-issue` is the
//! leaf (child-only — it requires a parent and may not parent); `epic` is
//! the rollup (non-leaf; doctor suggests closing once every child is
//! closed — computed at read, never auto-transitioned). Hierarchy
//! validation mirrors create: only leaf types are restricted; every other
//! type may parent. Custom types and per-type `initial` / `sequence` /
//! `exit_rules` overrides are configured in nask.yaml; unknown keys error
//! loudly.

use std::collections::HashMap;
use std::str::FromStr;

use serde_yaml::{Mapping, Value};

use crate::issue::{ALL_STATUSES, IssueError, IssueStatus};

/// The full FSM's default sequence: forward moves take exactly one step
/// along it.
pub const DEFAULT_SEQUENCE: &str = "open,in_progress,review,fix,re_review,integrate,closed";

/// The full FSM's default custom statuses (review-as-state).
pub const DEFAULT_CUSTOM: &str = "review,needs_changes,fix,re_review,integrate";

/// The full FSM's default exit rules: semicolon-separated
/// `status:target1,target2`.
pub const DEFAULT_EXIT_RULES: &str = "review:fix,needs_changes,integrate,blocked,deferred;needs_changes:fix,in_progress,blocked;fix:review,re_review,blocked;re_review:integrate,needs_changes,blocked;integrate:closed,open,blocked;blocked:open,in_progress,review,deferred";

/// The simple workflow's default sequence: `open` and `in_progress` are
/// the forward path; `closed` is terminal.
pub const SIMPLE_SEQUENCE: &str = "open,in_progress,closed";

/// The simple workflow's custom statuses (off the forward path).
pub const SIMPLE_CUSTOM: &str = "blocked,deferred";

/// The simple workflow's exit rules: the four active statuses move
/// freely among themselves; only `in_progress` (the done-adjacent
/// status) may close.
pub const SIMPLE_EXIT_RULES: &str = "open:open,in_progress,blocked,deferred;in_progress:open,in_progress,blocked,deferred,closed;blocked:open,in_progress,blocked,deferred;deferred:open,in_progress,blocked,deferred";

/// The flat `status_*` config keys — the explicit-workflow markers
/// (whether the review-as-state FSM or any custom machine).
const STATUS_CONFIG_KEYS: [&str; 4] = [
    "status_fsm",
    "status_custom",
    "status_sequence",
    "status_exit_rules",
];

/// The workflow family `nask init --workflow` writes into a new vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InitWorkflow {
    /// The simple default: `open`/`in_progress`/`blocked`/`deferred`
    /// move freely among themselves; only `in_progress` may close.
    #[default]
    Simple,
    /// The full review-as-state FSM (the configured machine).
    Fsm,
}

/// The explicit simple-workflow `status_*` block (a trailing newline
/// included): `nask vault doctor fix` backfills it into a keyless vault, and
/// `nask init --write-full` writes it through the config template.
#[must_use]
pub fn simple_status_config_text() -> String {
    format!(
        "status_fsm: true\nstatus_custom: {SIMPLE_CUSTOM}\nstatus_sequence: {SIMPLE_SEQUENCE}\nstatus_exit_rules: '{SIMPLE_EXIT_RULES}'\n"
    )
}

/// The explicit full-FSM `status_*` block (a trailing newline
/// included): `nask init --workflow fsm` writes it into a new vault.
#[must_use]
pub fn fsm_status_config_text() -> String {
    format!(
        "status_fsm: true\nstatus_custom: {DEFAULT_CUSTOM}\nstatus_sequence: {DEFAULT_SEQUENCE}\nstatus_exit_rules: '{DEFAULT_EXIT_RULES}'\n"
    )
}

/// Whether `nask.yaml` text carries any explicit `status_*` key. A
/// malformed config counts as explicit — doctor never rewrites a config
/// it cannot parse.
#[must_use]
pub fn has_explicit_status_config(yaml: &str) -> bool {
    let Ok(mapping) = serde_yaml::from_str::<Mapping>(yaml) else {
        return true;
    };
    STATUS_CONFIG_KEYS
        .iter()
        .any(|key| mapping.contains_key(Value::String((*key).to_string())))
}

/// The parsed status machine from vault config.
#[derive(Debug, Clone)]
pub struct StatusMachine {
    /// Whether the FSM enforces transitions (`status_fsm`).
    pub fsm: bool,
    /// Custom statuses beyond the five base ones (`status_custom`).
    pub custom: Vec<IssueStatus>,
    /// The transition sequence (`status_sequence`).
    pub sequence: Vec<IssueStatus>,
    /// Exit rules: allowed targets per source status (`status_exit_rules`).
    pub exit_rules: HashMap<IssueStatus, Vec<IssueStatus>>,
}

impl Default for StatusMachine {
    /// The default status machine: the simple workflow (the built-in
    /// default for a vault with no `status_*` keys).
    fn default() -> Self {
        default_simple()
    }
}

/// The simple workflow — the built-in default for every vault.
///
/// # Panics
///
/// Never in practice: the workflow config text is a compile-time constant
/// validated by `workflow_test`; the one `expect` documents its own
/// justification.
#[must_use]
pub fn default_simple() -> StatusMachine {
    // The defaults are known-valid; unwrap is safe by construction.
    // Justified `expect`: the config text is a compile-time constant of
    // valid YAML/keys (verified by workflow_test); `Default` cannot be
    // fallible, so an invariant panic is the only honest failure mode.
    #[expect(
        clippy::expect_used,
        reason = "compile-time constant workflow config verified by workflow_test; Default cannot be fallible"
    )]
    let machine = StatusMachine::load_from_config(&simple_status_config_text())
        .expect("simple workflow config must parse");
    machine
}

/// The recommended review-as-state machine — the explicit FSM opt-in
/// (`status_fsm: true` + the full sequence/exit-rules keys).
///
/// # Panics
///
/// Never in practice: the FSM config text is a compile-time constant
/// validated by `workflow_test`; the one `expect` documents its own
/// justification.
#[must_use]
pub fn default_fsm() -> StatusMachine {
    // The defaults are known-valid; unwrap is safe by construction.
    // Justified `expect`: the config text is a compile-time constant of
    // valid YAML/keys (verified by workflow_test); `Default` cannot be
    // fallible, so an invariant panic is the only honest failure mode.
    #[expect(
        clippy::expect_used,
        reason = "compile-time constant FSM config verified by workflow_test; Default cannot be fallible"
    )]
    let machine = StatusMachine::load_from_config(&fsm_status_config_text())
        .expect("default FSM config must parse");
    machine
}

impl StatusMachine {
    /// Parse `status_fsm` / `status_custom` / `status_sequence` /
    /// `status_exit_rules` from a vault's `nask.yaml` text.
    ///
    /// A missing `status_fsm` yields the built-in SIMPLE workflow — the
    /// default for every vault. An explicit `status_fsm: false` opts out:
    /// transitions stay free-form. An explicit `status_fsm: true` selects
    /// the configured machine: `status_sequence` and `status_exit_rules`
    /// are REQUIRED (missing or malformed keys error loudly rather than
    /// silently disabling the machine). The other `status_*` keys without
    /// an explicit `status_fsm` are a loud config error — a typo'd opt-in
    /// must never silently fall back.
    ///
    /// # Errors
    ///
    /// [`IssueError::Parse`] when `status_fsm` is true and the sequence or
    /// exit rules cannot be parsed, or when the other `status_*` keys are
    /// set without an explicit `status_fsm`.
    pub fn load_from_config(yaml: &str) -> Result<StatusMachine, IssueError> {
        let mapping: Mapping = serde_yaml::from_str(yaml)
            .map_err(|e| IssueError::Parse(format!("config error: {e}")))?;
        let fsm_value = mapping.get(Value::String("status_fsm".to_string()));
        let enabled = match fsm_value {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) => s == "true",
            Some(_) => false,
            // Absent `status_fsm`: the simple workflow is the default —
            // unless the other status keys are set, which is a loud
            // error (they only take effect with an explicit flag).
            None => {
                if let Some(key) = STATUS_CONFIG_KEYS
                    .iter()
                    .find(|key| mapping.contains_key(Value::String((*key).to_string())))
                {
                    return Err(IssueError::Parse(format!(
                        "config error: {key} is set but status_fsm is missing (add \
                         `status_fsm: true` to activate the configured machine, or \
                         `status_fsm: false` for free-form transitions)"
                    )));
                }
                return Ok(default_simple());
            }
        };
        if !enabled {
            // Explicit opt-out: free-form transitions, no enforcement.
            return Ok(StatusMachine {
                fsm: false,
                custom: Vec::new(),
                sequence: Vec::new(),
                exit_rules: HashMap::new(),
            });
        }

        let custom = parse_status_list(
            config_str(&mapping, "status_custom").unwrap_or(DEFAULT_CUSTOM),
            "status_custom",
        )?;
        let sequence = parse_status_list(
            config_str(&mapping, "status_sequence").ok_or_else(|| {
                IssueError::Parse(
                    "config error: status_fsm is true but status_sequence is missing".to_string(),
                )
            })?,
            "status_sequence",
        )?;
        let rules_text = config_str(&mapping, "status_exit_rules").ok_or_else(|| {
            IssueError::Parse(
                "config error: status_fsm is true but status_exit_rules is missing".to_string(),
            )
        })?;
        let exit_rules = parse_exit_rules(rules_text)?;
        Ok(StatusMachine {
            fsm: true,
            custom,
            sequence,
            exit_rules,
        })
    }

    /// Whether `from -> to` is allowed, with the machine's semantics (see
    /// the module docs). Returns `Ok(())` when the machine is disabled or
    /// the transition is allowed.
    ///
    /// # Errors
    ///
    /// [`IssueError::InvalidStatusTransition`] with an `FSM: ...` message
    /// when the transition is not allowed. Rejected transitions to
    /// `closed` carry the close-wall guidance (which statuses may close
    /// and the escape hatch); every other rejection names the escape
    /// hatch.
    pub fn can_transition(&self, from: IssueStatus, to: IssueStatus) -> Result<(), IssueError> {
        if !self.fsm {
            return Ok(());
        }
        // Exit rules override the sequence.
        if let Some(rule) = self.exit_rules.get(&from) {
            return if rule.contains(&to) {
                Ok(())
            } else {
                let targets = rule
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                let guidance = self.fsm_guidance(to);
                let message = if to == IssueStatus::Closed {
                    format!("FSM: cannot close from {from}{guidance}; allowed targets: {targets}")
                } else {
                    format!(
                        "FSM: cannot transition from {from} to {to}; allowed targets: \
                         {targets}{guidance}"
                    )
                };
                Err(IssueError::Fsm(message))
            };
        }
        // No rule for the source: both-in-sequence is forward +1 only,
        // backward unrestricted; anything touching an off-sequence status
        // is an escape hatch.
        let from_idx = self.sequence.iter().position(|s| *s == from);
        let to_idx = self.sequence.iter().position(|s| *s == to);
        match (from_idx, to_idx) {
            (Some(from_idx), Some(to_idx)) => {
                if to_idx > from_idx && to_idx != from_idx + 1 {
                    let next = &self.sequence[from_idx + 1];
                    let guidance = self.fsm_guidance(to);
                    let message = if to == IssueStatus::Closed {
                        format!("FSM: cannot close from {from}{guidance}; next step is {next}")
                    } else {
                        // Every rejection names the escape
                        // hatch — the skip arm matches the rule'd arm.
                        format!(
                            "FSM: cannot skip from {from} to {to}; next step is {next}{guidance}"
                        )
                    };
                    return Err(IssueError::Fsm(message));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The guidance appended to FSM error messages:
    /// rejected transitions to `closed` name the close-only rule (the
    /// statuses whose exit rules list `closed`), and every rejection
    /// names the escape hatch — the rule-less off-sequence status
    /// (e.g. `deferred` under the default machine), enterable only from
    /// a status whose exit rule lists it or from a rule-less status.
    /// Empty when the machine has neither.
    fn fsm_guidance(&self, to: IssueStatus) -> String {
        let hatch = self.escape_hatches().first().copied().map(|status| {
            format!(
                "escape hatch: {status} — enterable only from a status whose exit rule lists \
                 it or from a rule-less status"
            )
        });
        if to != IssueStatus::Closed {
            return hatch.map_or_else(String::new, |hatch| format!(" ({hatch})"));
        }
        let closers = self.close_sources();
        let close_wall = if closers.is_empty() {
            "no configured status may close".to_string()
        } else {
            format!(
                "only {} may close",
                closers
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        match hatch {
            Some(hatch) => format!("; {close_wall} ({hatch})"),
            None => format!("; {close_wall}"),
        }
    }

    /// The statuses whose exit rules list `closed` — the direct close
    /// sources (e.g. `integrate` under the default machine), in layout
    /// order.
    #[must_use]
    pub fn close_sources(&self) -> Vec<IssueStatus> {
        ALL_STATUSES
            .iter()
            .copied()
            .filter(|status| {
                self.exit_rules
                    .get(status)
                    .is_some_and(|targets| targets.contains(&IssueStatus::Closed))
            })
            .collect()
    }

    /// The escape hatches: off-sequence statuses without an exit rule
    /// that are enterable from at least one non-terminal status which
    /// itself has no exit rule (the transition arm that allows any
    /// target), in layout order. A status only reachable through a
    /// configured rule is NOT a universal escape hatch (e.g. the simple
    /// workflow's `review`/`fix` statuses, which every active status
    /// rules out); `deferred` under the full FSM is the canonical
    /// escape hatch.
    #[must_use]
    pub fn escape_hatches(&self) -> Vec<IssueStatus> {
        ALL_STATUSES
            .iter()
            .copied()
            .filter(|status| {
                *status != IssueStatus::Closed
                    && !self.sequence.contains(status)
                    && !self.exit_rules.contains_key(status)
                    && self.enterable_from_a_rule_less_source(*status)
            })
            .collect()
    }

    /// Whether an off-sequence, rule-less `target` is enterable from some
    /// other non-terminal status this machine can hold that has no exit
    /// rule (`closed` is terminal — it can never be a source on the live
    /// transition path, because leaving `closed` goes through `reopen`).
    fn enterable_from_a_rule_less_source(&self, target: IssueStatus) -> bool {
        self.machine_statuses().iter().copied().any(|source| {
            source != IssueStatus::Closed
                && source != target
                && !self.exit_rules.contains_key(&source)
        })
    }

    /// The statuses this machine can hold: sequence members plus every
    /// exit-rule source and target. Statuses outside this set (e.g. the
    /// review-chain statuses under the simple workflow) are not live and
    /// must never appear in guidance.
    fn machine_statuses(&self) -> Vec<IssueStatus> {
        let mut statuses = self.sequence.clone();
        for (source, targets) in &self.exit_rules {
            if !statuses.contains(source) {
                statuses.push(*source);
            }
            for target in targets {
                if !statuses.contains(target) {
                    statuses.push(*target);
                }
            }
        }
        statuses
    }

    /// Whether `from` may close (the transition to `closed`), mirroring
    /// the gating of a close through the same transition check.
    ///
    /// # Errors
    ///
    /// [`IssueError::InvalidStatusTransition`] when closing is not allowed.
    pub fn can_close(&self, from: IssueStatus) -> Result<(), IssueError> {
        self.can_transition(from, IssueStatus::Closed)
    }

    /// The statuses this machine can reach — the per-machine status-dir
    /// scaffold set:
    /// `reachable = sequence ∪ custom ∪ {blocked, deferred, closed}`.
    ///
    /// A free-form machine (`status_fsm: false`) can hold every status,
    /// so its reachable set is the full status vocabulary. The result is
    /// in layout order ([`ALL_STATUSES`]) so scaffolding is
    /// deterministic; a status both in the sequence and in `custom`
    /// appears once.
    #[must_use]
    pub fn reachable_statuses(&self) -> Vec<IssueStatus> {
        if !self.fsm {
            return ALL_STATUSES.to_vec();
        }
        ALL_STATUSES
            .iter()
            .copied()
            .filter(|status| {
                self.sequence.contains(status)
                    || self.custom.contains(status)
                    || matches!(
                        status,
                        IssueStatus::Blocked | IssueStatus::Deferred | IssueStatus::Closed
                    )
            })
            .collect()
    }
}

/// The effective workflow of one vault — the status machine plus the
/// issue type map, derived once and shared by the `vault_info` resource
/// and the generated guide tables. The derivation is the single source:
/// consumers render or serialize this view, never re-derive the machine.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct EffectiveWorkflow {
    /// The effective status machine.
    pub status_machine: EffectiveStatusMachine,
    /// The issue type map, sorted by type name.
    pub issue_types: Vec<EffectiveIssueType>,
}

/// The effective status machine: the statuses it can hold, the
/// transition sequence, the exit rules, the close sources, and the
/// escape hatches.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct EffectiveStatusMachine {
    /// Whether the FSM enforces transitions (`status_fsm`).
    pub fsm: bool,
    /// The statuses this machine can hold, in layout order.
    pub statuses: Vec<String>,
    /// The transition sequence (forward rule-less moves take one step).
    pub sequence: Vec<String>,
    /// Off-sequence custom statuses.
    pub custom: Vec<String>,
    /// Allowed transition targets per source status, in layout order.
    pub exit_rules: Vec<EffectiveStatusRule>,
    /// The statuses whose exit rules list `closed` — they may close
    /// directly.
    pub close_sources: Vec<String>,
    /// The escape hatches: off-sequence, rule-less statuses enterable
    /// from any non-terminal rule-less status.
    pub escape_hatches: Vec<String>,
}

/// One `from -> targets` exit rule.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct EffectiveStatusRule {
    /// The rule's source status.
    pub from: String,
    /// The allowed targets, in configured order.
    pub to: Vec<String>,
}

/// One effective issue type: the statuses entry rule, its machine, and
/// the hierarchy flags.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct EffectiveIssueType {
    /// The configured type name.
    pub name: String,
    /// The status new issues of this type start in.
    pub initial: String,
    /// The type's effective transition sequence.
    pub sequence: Vec<String>,
    /// The type's effective exit rules, in layout order.
    pub exit_rules: Vec<EffectiveStatusRule>,
    /// Leaf types require a parent and may not parent.
    pub leaf: bool,
    /// Progress rolls up from children; closing is suggested once every
    /// child is closed.
    pub done_when_children_done: bool,
}

impl EffectiveWorkflow {
    /// Derive the effective workflow from a status machine and a type
    /// map — the one derivation the resource and the guide tables share.
    ///
    /// # Panics
    ///
    /// Never in practice: the type names come from the machine's own
    /// map, so the lookup cannot miss.
    #[must_use]
    pub fn derive(status: &StatusMachine, types: &TypeMachine) -> Self {
        let status_machine = EffectiveStatusMachine {
            fsm: status.fsm,
            statuses: status
                .reachable_statuses()
                .iter()
                .map(ToString::to_string)
                .collect(),
            sequence: status.sequence.iter().map(ToString::to_string).collect(),
            custom: status.custom.iter().map(ToString::to_string).collect(),
            exit_rules: rules_in_layout_order(&status.exit_rules),
            close_sources: status
                .close_sources()
                .iter()
                .map(ToString::to_string)
                .collect(),
            escape_hatches: status
                .escape_hatches()
                .iter()
                .map(ToString::to_string)
                .collect(),
        };
        let mut issue_types = Vec::new();
        for name in types.valid_types() {
            // `valid_types` lists the machine's own keys; the lookup
            // cannot miss.
            #[expect(
                clippy::expect_used,
                reason = "valid_types() enumerates the map's own keys; the lookup cannot miss"
            )]
            let config = types.machine_for(&name).expect("configured type");
            issue_types.push(EffectiveIssueType {
                name,
                initial: config.initial.to_string(),
                sequence: config.sequence.iter().map(ToString::to_string).collect(),
                exit_rules: rules_in_layout_order(&config.exit_rules),
                leaf: config.leaf,
                done_when_children_done: config.done_when_children_done,
            });
        }
        Self {
            status_machine,
            issue_types,
        }
    }

    /// The built-in simple default (a vault with no `status_*` keys)
    /// over the built-in default type map.
    ///
    /// # Panics
    ///
    /// Never in practice: both inputs are compile-time constants
    /// verified by `workflow_test`.
    #[must_use]
    pub fn built_in_simple() -> Self {
        Self::derive(&default_simple(), &TypeMachine::default())
    }

    /// The built-in full FSM (what `nask init --workflow fsm` writes)
    /// over the built-in default type map.
    ///
    /// # Panics
    ///
    /// Never in practice: the FSM config text is a compile-time constant
    /// verified by `workflow_test`.
    #[must_use]
    pub fn built_in_fsm() -> Self {
        #[expect(
            clippy::expect_used,
            reason = "compile-time constant FSM config verified by workflow_test; cannot fail to parse"
        )]
        let types = TypeMachine::load_from_config(&fsm_status_config_text())
            .expect("the built-in FSM config must parse");
        Self::derive(&default_fsm(), &types)
    }
}

/// Render a status-rule map in layout order ([`ALL_STATUSES`] order), so
/// serialized and rendered views are deterministic.
fn rules_in_layout_order(
    rules: &HashMap<IssueStatus, Vec<IssueStatus>>,
) -> Vec<EffectiveStatusRule> {
    ALL_STATUSES
        .iter()
        .filter_map(|source| {
            rules.get(source).map(|targets| EffectiveStatusRule {
                from: source.to_string(),
                to: targets.iter().map(ToString::to_string).collect(),
            })
        })
        .collect()
}

/// Parse a semicolon-separated exit-rules string
/// (`status:target1,target2;...`) into a source→targets map. Shared by the
/// flat machine ([`StatusMachine::load_from_config`]) and the per-type
/// machine ([`TypeMachine`]).
///
/// # Errors
///
/// [`IssueError::Parse`] when a rule is malformed or names an unknown
/// status.
fn parse_exit_rules(text: &str) -> Result<HashMap<IssueStatus, Vec<IssueStatus>>, IssueError> {
    let mut exit_rules = HashMap::new();
    for rule in text.split(';') {
        let rule = rule.trim();
        if rule.is_empty() {
            continue;
        }
        let (source, targets) = rule.split_once(':').ok_or_else(|| {
            IssueError::Parse(format!(
                "config error: malformed exit rule {rule:?} (expected status:target1,target2)"
            ))
        })?;
        let source_status = IssueStatus::from_str(source.trim()).map_err(|_| {
            IssueError::Parse(format!(
                "config error: unknown status {source:?} in exit rule"
            ))
        })?;
        let mut target_statuses = Vec::new();
        for target in targets.split(',') {
            let target = target.trim();
            if target.is_empty() {
                continue;
            }
            target_statuses.push(IssueStatus::from_str(target).map_err(|_| {
                IssueError::Parse(format!(
                    "config error: unknown status {target:?} in exit rule for {source}"
                ))
            })?);
        }
        exit_rules.insert(source_status, target_statuses);
    }
    Ok(exit_rules)
}

/// The built-in default `types:` map plus the default `archive:` policy
/// (`resources/misc/default-config.yaml`). A vault without a `types:`
/// key behaves as if this fragment were present; `nask init --write-full`
/// writes it, and `TypeMachine` parses it as the compiled-in default.
/// See the module docs for the map's hierarchy contract (task/bug/feature
/// flat, `sub-issue` leaf, `epic` rollup).
pub const DEFAULT_CONFIG_YAML: &str = include_str!("../resources/misc/default-config.yaml");

/// The default `types:` fragment plus the archive block DERIVED from
/// `machine` — what `nask init --write-full` writes (the
/// machine-derived set). The types half is the static built-in map
/// (workflow-independent); the archive half is derived from the active
/// machine, so a simple vault never writes the full-machine hydrate list.
/// The full-FSM output is byte-identical to the static fragment.
#[must_use]
pub fn default_config_fragment(machine: &StatusMachine) -> String {
    // The static fragment is the types block plus the archive
    // block; regenerate the archive half from the machine. The marker is
    // the archive comment's first line — the split keeps ONE source for
    // the types map.
    const ARCHIVE_MARKER: &str = "# Archive policy (config-driven):";
    let types = DEFAULT_CONFIG_YAML
        .split_once(ARCHIVE_MARKER)
        .map_or(DEFAULT_CONFIG_YAML, |(types, _)| types);
    let config = crate::archive::ArchiveConfig::for_machine(machine);
    let join = |list: &[IssueStatus]| {
        list.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut fragment = format!(
        "{types}# Archive policy (config-driven): archive_statuses compact on write;\n\
         # hydrate_statuses may materialize to markdown on edit.\n\
         archive:\n  format: {}\n  archive_statuses: [{}]\n  hydrate_statuses: [{}]\n",
        config.format,
        join(&config.archive_statuses),
        join(&config.hydrate_statuses),
    );
    let _ = std::fmt::Write::write_fmt(
        &mut fragment,
        format_args!(
            "{SEGMENT_COMMENT}  segment:\n    max_bytes: {}\n",
            config.segment_max_bytes
        ),
    );
    fragment
}

/// The `archive.segment:` comment of the written fragment. `default-config.yaml`
/// carries this text BYTE-FOR-BYTE — the full-config fragment's byte-equality
/// test is the contract, and a comment changed in one place only fails it.
const SEGMENT_COMMENT: &str = "  # The per-file byte bound of the closed logs: a write past it seals\n  \
     # ordered `closed-<YYYY>-<MM>-<NNN>.jsonl` segments first, so no file\n  \
     # breaches the bound unless one record alone does — that record is kept\n  \
     # whole and reported, never split. 0 disables rotation (one unbounded\n  \
     # log); any other value must be at least 4096.\n  \
     # Sized so an editor with syntax highlighting and a pull-request diff\n  \
     # still render it.\n";

/// The effective per-type machine of one configured issue type.
///
/// `sequence` / `exit_rules` are the *resolved* values: a type that omits
/// them inherits the vault's flat status machine (`status_*` keys), so
/// `can_transition` is exactly the existing engine ([`StatusMachine`])
/// with per-type configuration.
#[derive(Debug, Clone)]
pub struct TypeConfig {
    /// The configured type name (`task`, `bug`, `epic`, ...).
    pub name: String,
    /// The status new issues of this type start in (the type's `initial`
    /// or the first status of its effective sequence).
    pub initial: IssueStatus,
    /// The effective transition sequence.
    pub sequence: Vec<IssueStatus>,
    /// The effective exit rules.
    pub exit_rules: HashMap<IssueStatus, Vec<IssueStatus>>,
    /// Leaf types may not be parents (Jira's subtask rule).
    pub leaf: bool,
    /// When true, progress rolls up from children and doctor suggests
    /// closing once every child is closed (computed at read; never
    /// auto-transitioned).
    pub done_when_children_done: bool,
    /// The transition engine for this type (fsm flag + sequence + rules).
    machine: StatusMachine,
}

impl TypeConfig {
    /// Whether `from -> to` is allowed under this type's machine.
    ///
    /// # Errors
    ///
    /// [`IssueError::InvalidStatusTransition`] with an `FSM: ...` message
    /// when the transition is not allowed.
    pub fn can_transition(&self, from: IssueStatus, to: IssueStatus) -> Result<(), IssueError> {
        self.machine.can_transition(from, to)
    }

    /// Whether `from` may close under this type's machine.
    ///
    /// # Errors
    ///
    /// [`IssueError::InvalidStatusTransition`] when closing is not allowed.
    pub fn can_close(&self, from: IssueStatus) -> Result<(), IssueError> {
        self.machine.can_close(from)
    }

    /// Whether `status` is a status this type's machine can live in:
    /// the initial, any sequence member, or any status appearing in the
    /// exit rules (sources and targets — the escape hatches). Drives the
    /// type-change re-validation (Jira's "move" pattern): changing an
    /// issue's type to one whose machine cannot hold the current status
    /// is rejected.
    #[must_use]
    pub fn status_is_reachable(&self, status: IssueStatus) -> bool {
        status == self.initial
            || self.sequence.contains(&status)
            || self.exit_rules.contains_key(&status)
            || self
                .exit_rules
                .values()
                .any(|targets| targets.contains(&status))
    }

    /// The transition engine for this type (fsm flag + sequence + exit
    /// rules) — the `&StatusMachine` view for the existing
    /// `Issue::set_status_checked` / `close_checked` API.
    #[must_use]
    pub const fn status_machine(&self) -> &StatusMachine {
        &self.machine
    }
}

/// The per-type status machine registry: the `types:` map of
/// `nask.yaml` (or the built-in default map when absent) plus the
/// vault's flat `status_*` machine as the shared default that
/// unconfigured types inherit.
#[derive(Debug, Clone)]
pub struct TypeMachine {
    /// Whether the FSM enforces transitions (the flat `status_fsm` flag).
    pub fsm: bool,
    /// The configured types by name.
    pub types: HashMap<String, TypeConfig>,
    /// The default type for `issue create` without `--type`: `task` when
    /// present, else the first configured type.
    pub default_type: String,
}

impl Default for TypeMachine {
    /// The default machine: the built-in default type map over the
    /// simple workflow.
    fn default() -> Self {
        // The defaults are known-valid; unwrap is safe by construction.
        // Justified `expect`: same invariant as `default_simple` — a
        // compile-time-constant config that cannot fail to parse.
        #[expect(
            clippy::expect_used,
            reason = "compile-time constant config verified by workflow_test; cannot fail to parse"
        )]
        let machine = Self::load_from_config("").expect("default type machine must parse");
        machine
    }
}

impl TypeMachine {
    /// Parse the `types:` map (plus the flat `status_*` keys) from a
    /// vault's `nask.yaml` text. A missing `types:` key yields the
    /// built-in default map (task/bug/feature + leaf `sub-issue` +
    /// `epic` rollup) — the default for every vault. An explicit
    /// `status_fsm: false` keeps the type map (leaf / initial / rollup
    /// still apply) but leaves transitions free-form.
    ///
    /// # Errors
    ///
    /// [`IssueError::Parse`] when the flat status machine is malformed,
    /// when `types:` is not a mapping, when a type entry carries an
    /// unknown key or an unknown status, or when a type ends up with an
    /// empty sequence (no initial derivable).
    pub fn load_from_config(yaml: &str) -> Result<TypeMachine, IssueError> {
        let mapping: Mapping = serde_yaml::from_str(yaml)
            .map_err(|e| IssueError::Parse(format!("config error: {e}")))?;
        let default_machine = StatusMachine::load_from_config(yaml)?;

        let types_mapping = match mapping.get(Value::String("types".to_string())) {
            None => extract_types_mapping(DEFAULT_CONFIG_YAML)?,
            Some(Value::Mapping(types)) => types.clone(),
            Some(_) => {
                return Err(IssueError::Parse(
                    "config error: types must be a mapping of type name to config".to_string(),
                ));
            }
        };
        if types_mapping.is_empty() {
            return Err(IssueError::Parse(
                "config error: types must declare at least one type".to_string(),
            ));
        }

        let mut types = HashMap::new();
        let mut default_type: Option<String> = None;
        for (name_value, config_value) in &types_mapping {
            let name = name_value.as_str().ok_or_else(|| {
                IssueError::Parse("config error: type names must be strings".to_string())
            })?;
            let entry = config_value.as_mapping().ok_or_else(|| {
                IssueError::Parse(format!("config error: types.{name} must be a mapping"))
            })?;
            if default_type.is_none() && name == "task" {
                default_type = Some(name.to_string());
            }
            types.insert(
                name.to_string(),
                Self::resolve_type(name, entry, &default_machine)?,
            );
        }
        let default_type =
            default_type.unwrap_or_else(|| first_type_name(&types_mapping).to_string());

        Ok(TypeMachine {
            fsm: default_machine.fsm,
            types,
            default_type,
        })
    }

    /// Resolve one type entry against the flat default machine: missing
    /// `sequence` / `exit_rules` / `initial` inherit from it.
    fn resolve_type(
        name: &str,
        entry: &Mapping,
        default_machine: &StatusMachine,
    ) -> Result<TypeConfig, IssueError> {
        let mut initial: Option<IssueStatus> = None;
        let mut sequence: Option<Vec<IssueStatus>> = None;
        let mut exit_rules: Option<HashMap<IssueStatus, Vec<IssueStatus>>> = None;
        let mut leaf = false;
        let mut done_when_children_done = false;

        for (key_value, value) in entry {
            let key = key_value.as_str().ok_or_else(|| {
                IssueError::Parse(format!("config error: types.{name} keys must be strings"))
            })?;
            match key {
                "initial" => {
                    let text = value.as_str().ok_or_else(|| {
                        IssueError::Parse(format!(
                            "config error: types.{name}.initial must be a string"
                        ))
                    })?;
                    initial = Some(IssueStatus::from_str(text).map_err(|_| {
                        IssueError::Parse(format!(
                            "config error: unknown status {text:?} in types.{name}.initial"
                        ))
                    })?);
                }
                "sequence" => {
                    let text = value.as_str().ok_or_else(|| {
                        IssueError::Parse(format!(
                            "config error: types.{name}.sequence must be a string"
                        ))
                    })?;
                    sequence = Some(parse_status_list(text, &format!("types.{name}.sequence"))?);
                }
                "exit_rules" => {
                    let text = value.as_str().ok_or_else(|| {
                        IssueError::Parse(format!(
                            "config error: types.{name}.exit_rules must be a string"
                        ))
                    })?;
                    exit_rules = Some(parse_exit_rules(text)?);
                }
                "leaf" => {
                    leaf = value.as_bool().ok_or_else(|| {
                        IssueError::Parse(format!(
                            "config error: types.{name}.leaf must be a boolean"
                        ))
                    })?;
                }
                "done_when_children_done" => {
                    done_when_children_done = value.as_bool().ok_or_else(|| {
                        IssueError::Parse(format!(
                            "config error: types.{name}.done_when_children_done must be a boolean"
                        ))
                    })?;
                }
                other => {
                    return Err(IssueError::Parse(format!(
                        "config error: unknown key {other:?} in types.{name} (expected initial, sequence, exit_rules, leaf, done_when_children_done)"
                    )));
                }
            }
        }

        // Resolve the effective values. With the FSM disabled the types
        // keep their own initial (or open) but enforce nothing.
        let effective_sequence = if default_machine.fsm {
            sequence.unwrap_or_else(|| default_machine.sequence.clone())
        } else {
            sequence.unwrap_or_default()
        };
        if effective_sequence.is_empty() && default_machine.fsm {
            return Err(IssueError::Parse(format!(
                "config error: types.{name} has an empty sequence (no initial derivable)"
            )));
        }
        let effective_rules = if default_machine.fsm {
            exit_rules.unwrap_or_else(|| default_machine.exit_rules.clone())
        } else {
            exit_rules.unwrap_or_default()
        };
        let effective_initial = initial.unwrap_or_else(|| {
            if default_machine.fsm {
                effective_sequence[0]
            } else {
                IssueStatus::Open
            }
        });

        Ok(TypeConfig {
            name: name.to_string(),
            initial: effective_initial,
            sequence: effective_sequence.clone(),
            exit_rules: effective_rules.clone(),
            leaf,
            done_when_children_done,
            machine: StatusMachine {
                fsm: default_machine.fsm,
                custom: Vec::new(),
                sequence: effective_sequence,
                exit_rules: effective_rules,
            },
        })
    }

    /// The machine of `type_name`, or an error listing the valid types.
    ///
    /// # Errors
    ///
    /// [`IssueError::UnknownType`] when the type is not configured.
    pub fn machine_for(&self, type_name: &str) -> Result<&TypeConfig, IssueError> {
        self.types.get(type_name).ok_or_else(|| {
            IssueError::UnknownType(type_name.to_string(), self.valid_types().join(", "))
        })
    }

    /// The default type for `issue create` without `--type` (`task`
    /// when present, else the first configured type).
    #[must_use]
    pub fn default_type(&self) -> &str {
        &self.default_type
    }

    /// The configured type names, sorted.
    #[must_use]
    pub fn valid_types(&self) -> Vec<String> {
        let mut names: Vec<String> = self.types.keys().cloned().collect();
        names.sort();
        names
    }

    /// Resolve the issue type for a create request —
    /// the ONE rule every transport composes:
    ///
    /// 1. An explicit `type` (`--type`) WINS whenever given; diverging
    ///    combinations with a template name are allowed (the intent is
    ///    explicit).
    /// 2. Otherwise a `template` name that is a DECLARED type in this
    ///    machine infers that type (`--template epic` → `epic`, likewise
    ///    task/bug/feature/sub-issue and any custom declared type).
    /// 3. Otherwise (no template, or a non-type template such as
    ///    `chore`/`qa-review`/`security-review`) the machine's default
    ///    type stands — those templates stay body-only.
    ///
    /// Type-adjacent names the default map never declared (`story`,
    /// `subtask`) are rejected loudly with the declared types: they carry
    /// no bundled bodies, and a silent fallback to the default type is
    /// what this rule rejects.
    ///
    /// # Errors
    ///
    /// [`IssueError::TypeAdjacentTemplate`] when the template name is
    /// type-adjacent (see
    /// [`crate::template::TYPE_ADJACENT_ISSUE_TEMPLATE_NAMES`]) and is
    /// not a declared type.
    pub fn resolve_issue_type(
        &self,
        template: Option<&str>,
        explicit_type: Option<&str>,
    ) -> Result<String, IssueError> {
        if let Some(explicit) = explicit_type {
            return Ok(explicit.to_string());
        }
        let Some(name) = template else {
            return Ok(self.default_type().to_string());
        };
        if self.types.contains_key(name) {
            return Ok(name.to_string());
        }
        if crate::template::TYPE_ADJACENT_ISSUE_TEMPLATE_NAMES.contains(&name) {
            return Err(IssueError::TypeAdjacentTemplate {
                template: name.to_string(),
                valid: self.valid_types().join(", "),
            });
        }
        Ok(self.default_type().to_string())
    }
}

/// The first type name in mapping order (the fallback default type).
fn first_type_name(types_mapping: &Mapping) -> &str {
    for key in types_mapping.keys() {
        if let Some(name) = key.as_str() {
            return name;
        }
    }
    "task"
}

/// Parse a `types:` YAML fragment (as written by `nask init --write-full`,
/// e.g. [`DEFAULT_CONFIG_YAML`]) and return the inner type-name→config
/// mapping.
fn extract_types_mapping(yaml: &str) -> Result<Mapping, IssueError> {
    let mapping: Mapping =
        serde_yaml::from_str(yaml).map_err(|e| IssueError::Parse(format!("config error: {e}")))?;
    match mapping.get(Value::String("types".to_string())) {
        Some(Value::Mapping(types)) => Ok(types.clone()),
        _ => Err(IssueError::Parse(
            "config error: types must be a mapping of type name to config".to_string(),
        )),
    }
}

/// Read a string config value by key.
fn config_str<'a>(mapping: &'a Mapping, key: &str) -> Option<&'a str> {
    mapping
        .get(Value::String(key.to_string()))
        .and_then(Value::as_str)
}

/// Parse a comma-separated status list.
fn parse_status_list(text: &str, key: &str) -> Result<Vec<IssueStatus>, IssueError> {
    let mut out = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        out.push(IssueStatus::from_str(part).map_err(|_| {
            IssueError::Parse(format!("config error: unknown status {part:?} in {key}"))
        })?);
    }
    Ok(out)
}
