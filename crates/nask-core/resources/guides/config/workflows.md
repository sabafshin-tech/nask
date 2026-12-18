# Configuring workflows

Issue status behaviour comes from the flat `status_*` keys. A vault with
none of them runs the built-in simple workflow; a vault that sets them
pins the machine explicitly.

## Three modes

| Mode | How it is selected | Behaviour |
| --- | --- | --- |
| `simple` (default) | No `status_*` keys at all | `open`/`in_progress`/`closed` forward path plus `blocked`/`deferred` escape hatches; free movement, close from `in_progress`. |
| `fsm` | `status_fsm: true` | Transition enforcement on; requires `status_sequence` and `status_exit_rules`. |
| `free` | `status_fsm: false` | Transitions not enforced (free-form statuses). |

Activation rule: setting any other `status_*` key WITHOUT `status_fsm`
is a loud config error — the keys only take effect with an explicit
flag.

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

- Forward moves take exactly one step; skipping is rejected with the
  next step named.
- No-op transitions fail when the source has an exit rule.
- `close` maps to the FSM: closing is gated on the final
  step (`integrate` for the review machine); reopen is the clean
  `closed → open` path.
- `blocked`/`deferred` stay reachable from most states as escape
  hatches.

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

`status_*` keys are settable through `nask config set` — with
validate-the-result, so a machine you could not load is rejected before
anything is written. Multi-key changes need one token per write: read
after each write (the token changes), or edit the file for a
multi-key atomic change.

## Archive derivation

The archive policy derives from the machine when its keys are absent:
`archive.archive_statuses` defaults to the machine's terminal status
(`[closed]`) and `archive.hydrate_statuses` to every status. Changing the
machine changes those defaults — pin the archive lists explicitly if you
want them stable across machine edits.

## See also

- [Configuring issue types and fields](nask://config/issue-types) — per-type machines and fields.
- [Configuration reference](nask://config/reference) — the full key table.
