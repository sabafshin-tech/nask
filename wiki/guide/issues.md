# Issues: statuses, transitions, and types

Issues are the tracked work queue: one Markdown file per issue, filed
under its status directory, with frontmatter facts (type, status,
priority, labels, parent) and a body. This page explains how an issue
moves through its status machine, what each status allows, and how the
issue type map shapes creation, hierarchy, and closure.

## How issue statuses work

An issue lives at `issues/<status>/<ID>-<slug>.md`; its directory
matches its `status` field. The status set, the allowed transitions,
and the close rule come from the vault's status machine. `vault_info`
reports the effective machine for the vault you are working in; the
generated `Status machine` section renders the two built-in machines.

A vault with no `status_*` keys runs the built-in simple machine:
`open`, `in_progress`, `blocked`, and `deferred` move freely among
themselves (forward, backward, sideways), and only `in_progress` — the
done-adjacent status — may close. A close from `open`, `blocked`, or
`deferred` rejects with a message naming the allowed targets; move to
`in_progress` first. Closing through the close operation (`--close
<reason>` on the CLI, `close` on `issue_update`) requires a non-empty
single-line reason and rejects unchecked `## Subtasks` items unless
forced; a raw status write to `closed` (`--status closed` / `status:
"closed"`) passes the same transition and dependency close guard but
does not apply the reason or subtask guard.

A transition that violates the machine rejects loudly. From a
rule-listed source the message names the allowed targets, the
close-only rule when the target is `closed`, and the escape hatch when
one exists; from a rule-less source (such as `open` or `in_progress`
under the full FSM) it names the next sequence step and the close wall
instead. Read the error — it carries the way out. Moving an issue is
always `issue_update` with a `status` value; the dedicated close input
(`--close <reason>` / `close`) carries the reason and subtask
guard-rails, a raw status write to `closed` carries neither, and
`--reopen` returns a closed issue to `open`.

The full review-as-state machine is opt-in: `nask init --workflow fsm`
writes the `status_*` keys, or add them to `.nask/nask.yaml`. Its
sequence runs `open` → `in_progress` → `review` → `fix` → `re_review` →
`integrate` → `closed`; a rule'd status may only move to its listed
targets. The close wall gates the transition to `closed`: under the FSM
only `integrate` may close directly (the `deferred` escape hatch closes
too). `deferred` is the escape hatch — not a universal escape:
off-sequence and rule-less, enterable from a status whose exit rule
lists it or from a rule-less status. It is free to exit anywhere,
including `closed` (so it closes too). A vault with
`status_fsm: false` leaves transitions free-form. Status
directories are created for the machine's reachable statuses; `nask
vault doctor fix` materialises any missing ones.

## Issue types and hierarchy

Every issue carries a type from the vault's type map — the built-in
default map is `task`, `bug`, `feature`, `sub-issue`, and `epic`.
Validation and roll-up follow the map: a `leaf: true` type is
child-only — it requires a parent and may never be a parent itself
(`sub-issue` in the default map); a `done_when_children_done: true`
type rolls progress up from its children and doctor suggests closing it
once every child is closed (`epic` in the default map). Every other
type may parent and be parented.

Parent edges are managed with `parent` on `issue_update` and
`issue_create`: the parent must exist, must not be a leaf type or a
trashed issue, and the edge may not form a cycle. Setting `parent` to
an empty value clears the edge — rejected for a leaf-type issue, which
requires a parent. Id aliases (a path, the file stem, `<id>.md`)
resolve, and the edge stores the canonical id. Enumerating the live
children of an issue is `list` with `parent` set to its id.

Per-type `initial`, `sequence`, and `exit_rules` override the flat
machine for that type; they are configured in the `types:` map of
`.nask/nask.yaml`.

## Creating and updating issues

`issue_create` takes the type, a birth-state priority and labels, and
an optional parent. Type and template are independent: `--type` sets the
issue's type and `--template` renders its body. A template named after a
declared type infers that type when `--type` is omitted (`--template epic`
creates an `epic`); an explicit `--type` overrides the inferred type
while the template still renders (`--type bug --template epic` creates
type `bug` with the epic body); a template not named after a declared
type shapes only the body and leaves the type at the vault default.
Without `--template` the body is empty unless `--body-file` is given:
`--type epic` alone creates a bare epic, `--type epic --template epic`
creates an epic with its filled body, and `--template epic` creates the
same filled epic in one flag. Unlike `doc create --type adr`, which
renders the `adr` type's template skeleton, `issue create --type epic`
does not select a template. The bundled issue templates are `task`,
`bug`, `feature`, `sub-issue`, `epic`, `chore`, `qa-review`, and
`security-review`.

`issue_update` changes type, status, priority, labels, parent, close,
and reopen, and it carries the `subtask` op for `## Subtasks`
checklists (toggling an item's state; the item text comes from the
template or the body). Every update takes the `expect_version` token
from your last read, so a concurrent edit lands as a stale-version
error instead of a silent overwrite. Reading an issue in full is the
`read` tool's `full` view; pass `all: true` to include the managed
`## Comments` and `## History` lines, read just the comments with the
`comments` tool, or list the subtask checklist with `elements`
(`view: subtask`).

The body is whole-container: `issue_update`'s body replaces the entire
`## Description` content container — a leading `## Description` heading
is normalised away and any sibling section inside the container (for
example `## Context` or `## Subtasks`) is destroyed — so it is refused
unless `allow_replace` is set. For a targeted change use a
section-scoped edit or a relationships op instead. The managed sections (`## History`, `## Comments`, and `## Related` on docs and issues, plus `## Subtasks` on issues) and frontmatter fields (identity, auto, and schema-declared — custom fields stay editable) are protected, and a type change re-validates the current status against the new type's machine.

## Archive and reopen

Closing compacts the issue straight into the JSONL archive (the status
is in the default `archive.archive_statuses` of `[closed]`) and removes
the markdown file; the archive record is the durable history. `vault
archive hydrate` materialises an archived record back to markdown with
its slug, comments, history, linked commits, and
hand-added fields intact, and leaves both the status and the record
unchanged — the live file shadows the record. Reopening
(`issue_update` with `--reopen`) is the status transition back to
`open` and implies hydration. The read-only archive reports are
`vault archive list`, `vault archive inspect`, and `vault archive
verify`. Compaction touches only closed issues (naming a non-closed one
is refused); `dry_run` lists what would compact without writing, and a
re-run over an already-archived set is a no-op. Hydration's
`if_missing` turns a live-file collision into a no-op and `force`
overwrites the live file, bypassing the `archive.hydrate_statuses`
gate; the whole request is classified before any write.

The archive is a set of JSONL logs: the current `closed.jsonl` plus the
sealed segments `closed-<YYYY>-<MM>-<NNN>.jsonl` that precede it in
fold order (segments sort by month and ordinal, then the current
file); `trash.jsonl` holds deleted issues. `archive.segment.max_bytes`
bounds each closed-log file (default 5 MiB; `0` disables rotation): a
write that would pass the bound seals whole lines out of the current
file into new segments and replaces the current file — a seal never
rewrites an existing segment — while a compaction may drop superseded
lines from any file of the log. Nothing is evicted and no record
expires: the bound limits each file's size, never the archive's
contents. `vault info` reports the closed archive's block — markdown issue
count, archived records by stored status, per-log bytes, per-segment
bytes against the bound, rotation state, seal count, and residue — and
`vault archive list --summary` reports per-file statistics alongside
the same closed-archive block, which `--scope` does not narrow.
`vault archive list --scope closed|trash|all` selects the logs it
reads (default `all`, matching `vault archive verify`). A closed-log
row's stored status is the status the record was archived with:
`closed` means it arrived through a close, while any other stored
status in a closed log is residue — a record archived under a status
outside the current `archive.archive_statuses` and kept as stored;
`vault archive hydrate <id>` materialises it back to markdown so a
status transition can follow. Beside `vault archive hydrate`, the
second recovery path is version control: a record an earlier retention
run deleted is recovered with `git log -p -- issues/.archive/closed.jsonl`.
A trash-log row arrived by deletion and carries the status the issue
held at deletion; recover it with `vault restore <id>`.

Three `archive:` keys are retired and refused at config load:
`archive.protected_statuses`, `archive.hard_limit`, and
`archive.retention` (with its `max_lines` and `max_age_days`
children). Each is replaced by `archive.segment.max_bytes` — default
5242880 bytes, and `0` keeps one unbounded log. Nothing was deleted by
the upgrade; the repair is `nask vault doctor fix --only archive`,
which removes the retired keys from `nask.yaml`.

## Live data and tuning

`vault_info` reports this vault's effective status machine and issue
type map — the values the tools enforce, including any configured
overrides. The `status_*` keys tune the machine and the `types:` map
tunes the type map: `nask://config/workflows` and
`nask://config/issue-types` document both.

## Status machine

A vault with no `status_*` keys runs the built-in simple machine.

- Sequence: ``open`, `in_progress`, `closed``
- May close: `in_progress`

| Status | Allowed targets |
| --- | --- |
| `open` | `open`, `in_progress`, `blocked`, `deferred` |
| `in_progress` | `open`, `in_progress`, `blocked`, `deferred`, `closed` |
| `blocked` | `open`, `in_progress`, `blocked`, `deferred` |
| `deferred` | `open`, `in_progress`, `blocked`, `deferred` |

`nask init --workflow fsm` writes the full review-as-state machine instead.

- Sequence: ``open`, `in_progress`, `review`, `fix`, `re_review`, `integrate`, `closed``
- May close: `integrate`
- Escape hatch: `deferred`

| Status | Allowed targets |
| --- | --- |
| `review` | `fix`, `needs_changes`, `integrate`, `blocked`, `deferred` |
| `needs_changes` | `fix`, `in_progress`, `blocked` |
| `fix` | `review`, `re_review`, `blocked` |
| `re_review` | `integrate`, `needs_changes`, `blocked` |
| `integrate` | `closed`, `open`, `blocked` |
| `blocked` | `open`, `in_progress`, `review`, `deferred` |

## Issue types

The built-in default issue type map; every type inherits the machine above unless the vault configures its own.

| Type | Starts in | Leaf | Roll-up |
| --- | --- | --- | --- |
| `bug` | `open` | no | no |
| `epic` | `open` | no | yes |
| `feature` | `open` | no | no |
| `sub-issue` | `open` | yes | no |
| `task` | `open` | no | no |

## See also

- [Configuring workflows](../config/workflows.md) — the `status_*` machine keys.
- [Configuring issue types and fields](../config/issue-types.md) — the `types:` and `issue_fields:` maps.
- [Configuring templates](../config/templates.md) — template layout, user shadows, and the `disabled_templates:` filter.
- [Scenarios: end-to-end walks](./scenarios.md) — runnable walks, starting with the issue lifecycle.
