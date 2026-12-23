# Configuring issue types and fields

Issue behaviour is configured by two blocks: `types:` (per-type status
machines) and `issue_fields:` (additive user fields).

## `types:` — per-type machines

When a `types:` entry is absent for an issue type, the type inherits the
flat `status_*` machine. A declared entry overrides it:

| Key | Default | Effect |
| --- | --- | --- |
| `types.<name>.initial` | first of the effective sequence | Create status for the type. |
| `types.<name>.sequence` | flat machine's sequence | Per-type forward path. |
| `types.<name>.exit_rules` | flat machine's rules | Per-type allowed targets. |
| `types.<name>.leaf` | `false` | Leaf types require a parent and may not parent. |
| `types.<name>.done_when_children_done` | `false` | Rollup display + `vault doctor` close suggestion; never auto-transitions. |

```yaml
types:
  epic:
    leaf: false
  sub-issue:
    leaf: true
    initial: open
```

A malformed `types:` entry errors loudly (unknown keys, an invalid
status, a `leaf` value that is not a boolean).

## `issue_fields:` — additive user fields

`issue_fields.<name>` declares a NEW issue frontmatter field over the
fixed issue core. The reserved core names — `id`, `title`, `type`, `parent`,
`project`, `status`, `priority`, `labels`, `created_at`, `updated_at`,
`related_issues`, `supersedes`, `superseded_by`, `blocked_by`, `blocks`,
`linked_commits`, `subtasks`, `history`, `comments`, `slug`, `body`,
`content_hash`, `word_count`, and `kind` — are not overridable:
declaring one errors loudly, with one exception: `priority` may be
restated as `kind: optional` with `enum_values: [High, Medium, Low,
PriorityUnassigned]` (any other shape is refused), and the declaration
then drives the conformance check, sort, and index rank. The built-in
query-DSL field names are not overridable either: a declared name
colliding with a built-in operator — canonical spelling or any alias in
the [query DSL reference](nask://reference/query-dsl) fields table —
would shadow that operator in queries, so declaring one errors loudly as
well.

| Key | Required | Values |
| --- | --- | --- |
| `issue_fields.<name>.kind` | yes | `mandatory` \| `optional` \| `custom` (`auto` rejected). |
| `issue_fields.<name>.field_type` | no | `string` \| `int` \| `bool` \| `list` \| `map`. |
| `issue_fields.<name>.enum_values` | no | non-empty ordered list of strings (implies `field_type: string`; an explicit non-string type is rejected) — a closed value set, indexed as a rank in declaration order (first = highest), filterable in the query DSL, and sortable by field name; `priority` accepts only the fixed core set. |

```yaml
issue_fields:
  sprint:
    kind: mandatory
    field_type: int
  triage_notes:
    kind: custom
```

Enforcement: a declared `mandatory` field must be present at
`issue create` / `issue update` (a missing one errors loudly listing
every missing field; nothing is written) and in validate/lint. A declared
`field_type` is enforced at set time and by the FRONTMATTER rule. Values
are set with `--field KEY=VALUE` (CLI) or the `fields` map (MCP); unknown
undeclared fields remain allowed.
Custom fields are included in archive records and restored on reopen.

## Multi-board projects

`projects:` (a list of project names) switches the issue tree to
`issues/<project>/<status>/`; `project` then becomes mandatory at create
and is checked by the `missing_project` / `unknown_project` conformance
rules. The key is file-only: a wrong value relocates the issue trees.

## See also

- [Configuring workflows](nask://config/workflows) — the status machine keys and grammar.
- [Configuration reference](nask://config/reference) — every key with defaults and set-ability.
