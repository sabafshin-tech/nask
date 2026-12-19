# Configuring workflows

Issue status behaviour comes from the flat machine keys (`status_fsm`,
`status_custom`, `status_sequence`, `status_exit_rules`). A vault with
none of them runs the built-in simple workflow; a vault that sets them
pins the machine explicitly.

## Three modes

| Mode | How it is selected | Behaviour |
| --- | --- | --- |
| `simple` (default) | No `status_fsm` / `status_custom` / `status_sequence` / `status_exit_rules` keys | `open`/`in_progress`/`closed` forward path plus `blocked`/`deferred` escape hatches; free movement, close from `in_progress`. |
| `fsm` | `status_fsm: true` | Transition enforcement on; requires `status_sequence` and `status_exit_rules`. |
| `free` | `status_fsm: false` | Transitions not enforced (free-form statuses). |

Activation rule: setting `status_custom`, `status_sequence`, or
`status_exit_rules` WITHOUT `status_fsm` is a loud config error — those
keys only take effect with an explicit flag. `status_oslc_state` is not a
machine-selection key: it is validated independently and may be declared
alone.

## Keys

| Key | Type | Effect |
| --- | --- | --- |
| `status_fsm` | bool | Enables/disables transition enforcement. |
| `status_custom` | csv | Extra statuses beyond the base set. |
| `status_sequence` | csv | Forward path for rule-less statuses. |
| `status_exit_rules` | rules string | Allowed targets per status; overrides the sequence. |
| `status_oslc_state.<status>` | map entry | The OSLC-CM `oslc_cm:State` individual each status refines (fixed by the core; see below). |
| `types.<name>.sequence` etc. | — | Per-type overrides (see [Configuring issue types and fields](nask://config/issue-types)). |

## Exit-rule grammar

`status:target1,target2;status2:target3`

Semicolon-separated rules; each names one source status and the comma-
separated targets it may move to. Rules dominate the sequence: a
transition is allowed only when the source's rule lists the target.
Statuses without a rule fall back to the sequence: a backward in-
sequence move is always allowed, a forward one takes exactly one step,
and a rule-less status that is off-sequence is an escape hatch that can
move anywhere. `closed` only allows `open` (reopen).

```yaml
status_fsm: true
status_custom: review,needs_changes,fix,re_review,integrate
status_sequence: open,in_progress,review,fix,re_review,integrate,closed
status_exit_rules: >-
  review:fix,needs_changes,integrate,blocked,deferred;
  needs_changes:fix,in_progress,blocked;
  fix:review,re_review,blocked;
  re_review:integrate,needs_changes,blocked;
  integrate:closed,open,blocked;
  blocked:open,in_progress,review,deferred
```

Semantics worth knowing:

- For a rule-less status, forward moves take exactly one step along the
  sequence; skipping is rejected with the next step named.
- A no-op transition is rejected when the source's exit rule does not list itself (the default FSM rules); a rule that lists its own source (as the simple rules do) or a rule-less source makes it a quiet no-op.
- `close` maps to the FSM: closing is gated on the transition to
  `closed` (`integrate` for the review machine, with the `deferred`
  escape hatch also able to close); reopen is the clean `closed → open`
  path.
- `blocked` is a rule'd status reachable as a target from several states,
  not an escape hatch; `deferred` is the off-sequence rule-less escape
  hatch — enterable where a rule lists it or from a rule-less status, and
  free to exit anywhere, including `closed`.

## The `oslc_cm:State` mapping

nask's statuses are a declared extension of the standard's
`oslc_cm:State` individuals. `status_oslc_state` restates the core
mapping — the standard individual each status refines:

| status | `oslc_cm:State` |
| --- | --- |
| `in_progress` | `Inprogress` |
| `fix` | `Fixed` |
| `integrate` | `Approved` |
| `closed` | `Closed` |
| `review`, `re_review`, `needs_changes` | `Reviewed` (refined) |

The mapping is **fixed by the core**: a declared block must mirror it in
full — a divergent value, an unknown status, a no-super-state status, or
a missing entry is a loud config error. `open`, `blocked` and `deferred`
carry no standard super-state and stay undeclared; `oslc_cm:Verified`
has no nask counterpart. The standard's six derived state predicates
(`closed`, `inProgress`, `fixed`, `reviewed`, `verified`, `approved`)
are computed read-only from the status and queryable on the query DSL —
see [Query DSL reference](nask://reference/query-dsl).

## Editing the machine safely

`status_oslc_state.<status>` is file-only: edit `.nask/nask.yaml` (or
`nask config edit`). The machine keys (`status_fsm`, `status_custom`,
`status_sequence`, `status_exit_rules`) are accepted by `nask config
set` only when the result stays loadable — validate-the-result rejects
an intermediate state (for example `status_fsm: true` before
`status_sequence` / `status_exit_rules` exist, or a sequence without the
explicit flag). To author or replace a machine atomically from a keyless
vault, edit the file (or `nask config edit`); a single-key `config set`
works when the resulting file is already a valid machine, and the
version token is re-read after each accepted write.

## Archive derivation

The archive policy's `archive.hydrate_statuses` default derives from the
active machine when its key is absent: every status the machine can hold
(its reachable set — `[open, in_progress, blocked, deferred, closed]`
under the simple default, all ten statuses under the default FSM).
`archive.archive_statuses` defaults to `[closed]` regardless of the
machine. Changing the machine changes the hydration default — pin the
archive lists explicitly if you want them stable across machine edits.

## See also

- [Configuring issue types and fields](nask://config/issue-types) — per-type machines and fields.
- [Configuration reference](nask://config/reference) — the full key table.
