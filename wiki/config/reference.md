# Configuration reference

Every key `nask.yaml` can carry, generated from the same registry that drives
`nask config list`. **Set** is the
writeability verdict: `set` (scalar writes), `set-list` (`--add`/`--remove`),
`file` (file authoring only), `read-only` (init-owned), or `rejected`.
Unknown keys are rejected at the points that check them: `nask config check`,
`nask vault doctor`, and config writes fail on an unknown key at the top
level or inside every closed block (`paths`, `archive`, `conformance`,
`deps`, `index`, `lint`, `tools`, `git_links`, `graph`). Ordinary commands
load the recognised keys and proceed; `nask config list` reports
unrecognised keys. The
open-ended namespaces (`types`, `issue_fields`, `doc_types`,
`doc_sections`, `managed_paths`, `status_oslc_state`,
`tools.clients`) keep a tolerant child level — the child name is the
user's to choose, except in `status_oslc_state`, which is keyed by the
core status names — with their entry shapes closed, except a
`tools.clients.<id>` entry, whose shape is open: an unknown sub-key is
tolerated there. The `version:` marker is reserved for a format
change.

## archive

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `archive.format` | enum: jsonl | jsonl | set | fatal | Append-log format (only jsonl implemented) |
| `archive.archive_statuses` | list | [closed] | file | fatal | Statuses that compact on write |
| `archive.hydrate_statuses` | list | every status the machine can hold | file | fatal | Statuses that may materialize on edit |
| `archive.compact_dirty_ratio` | number | unset (auto compaction off) | set | fatal | Tidy-up pass trigger in (0, 1]: gates on the log's non-canonical shape (deltas and superseded snapshots), not on reclaimable bytes |
| `archive.segment.max_bytes` | int | 5242880 | set | fatal | Maximum bytes per closed-log file, sized so an editor and a pull-request diff still render it; a write past it seals ordered segments first, 0 disables rotation (non-zero floor 4096) |

### Retired keys

- `archive.protected_statuses` is retired — it existed only to shield statuses from the markdown-count cap, and eviction is withdrawn. Nothing was deleted by this upgrade, and no record is ever evicted for its size or age: the archive's on-disk size is bounded per file by archive.segment.max_bytes (default 5242880 bytes; set it to 0 to keep one unbounded log). Remove the key with nask vault doctor fix --only archive.
- `archive.hard_limit` is retired — the markdown-count cap evicted issues from the working tree, and eviction is withdrawn. Nothing was deleted by this upgrade, and no record is ever evicted for its size or age: the archive's on-disk size is bounded per file by archive.segment.max_bytes (default 5242880 bytes; set it to 0 to keep one unbounded log). Remove the key with nask vault doctor fix --only archive.
- `archive.retention` is retired — retention is deferred, and no configuration can delete an archived record. Nothing was deleted by this upgrade, and no record is ever evicted for its size or age: the archive's on-disk size is bounded per file by archive.segment.max_bytes (default 5242880 bytes; set it to 0 to keep one unbounded log). Records already removed by an earlier retention run are recoverable from version control: git log -p -- issues/.archive/closed.jsonl. Remove the key with nask vault doctor fix --only archive.

## conformance

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `conformance.sections` | enum: error / warn / silent | error | set | lenient | Missing required section / strict extra severity |
| `conformance.frontmatter` | enum: error / warn / silent | error | set | lenient | Field-type / out-of-set mismatch severity |
| `conformance.empty_section` | enum: error / warn / silent | warn | set | lenient | Empty required section severity |
| `conformance.frontmatter_duplicate` | enum: error / warn / silent | error | set | lenient | Duplicate frontmatter key severity |
| `conformance.frontmatter_style` | enum: error / warn / silent | warn | set | lenient | Ambiguous bare scalar / non-string key severity |
| `conformance.relissue` | enum: error / warn / silent | error | set | lenient | issues/... Related link severity |
| `conformance.reltarget` | enum: error / warn / silent | error | set | lenient | Unresolvable Related target severity |
| `conformance.supersede_cycle` | enum: error / warn / silent | error | set | lenient | Supersedes cycle severity |
| `conformance.supersede_orphan` | enum: error / warn / silent | error | set | lenient | Supersedes orphan target severity |
| `conformance.supersede_self` | enum: error / warn / silent | error | set | lenient | Supersedes self-link severity |
| `conformance.supersede_symmetry` | enum: error / warn / silent | warn | set | lenient | Asymmetric supersedes pair severity |
| `conformance.supersede_adr` | enum: error / warn / silent | error | set | lenient | Non-monotonic ADR chain severity |
| `conformance.adr_identity` | enum: error / warn / silent | warn | set | lenient | ADR identity: unnumbered file name, file-name/field disagreement, or duplicate number severity |
| `conformance.blocked_cycle` | enum: error / warn / silent | error | set | lenient | Dependency cycle severity |
| `conformance.blocked_orphan` | enum: error / warn / silent | error | set | lenient | Dependency orphan target severity |
| `conformance.blocked_self` | enum: error / warn / silent | error | set | lenient | Dependency self-edge severity |
| `conformance.details_summary` | enum: error / warn / silent | warn | set | lenient | <details> without <summary> severity |
| `conformance.table_separator` | enum: error / warn / silent | error | set | lenient | Over-long table delimiter severity |
| `conformance.stem_ambiguity` | enum: error / warn / silent | warn | set | lenient | Ambiguous wikilink stem severity |
| `conformance.slug_mismatch` | enum: error / warn / silent | warn | set | lenient | Filename slug drift severity |
| `conformance.writes` | enum: report / block | report | set | lenient | Write-time artifact policy: report demotes findings to warnings, block rejects newly introduced markdown and conformance findings |
| `conformance.missing_project` | enum: error / warn / silent | error | set | lenient | Multi-board missing project severity |
| `conformance.unknown_project` | enum: error / warn / silent | error | set | lenient | Multi-board unknown project severity |
| `conformance.link_self` | enum: error / warn / silent | silent | set | lenient | Self-link finding severity (opt-in) |
| `conformance.strict` | bool | false | set | lenient | Undeclared headings become findings |

## deps

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `deps.close_gating` | enum: off / report / block | off | set | fatal | Explicit-close dependency guard: block refuses while an open blocker exists, report closes with a warning naming the blockers, off (the default) keeps the unguarded behaviour |

## doc-types

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `doc_types.<name>.fields.<field>.kind` | enum: mandatory / optional / custom | — | file | fatal | Per-type frontmatter manifest field kind |
| `doc_types.<name>.fields.<field>.field_type` | enum: string / int / bool / list / map | — | file | fatal | FRONTMATTER value-type enforcement |
| `doc_types.<name>.fields.<field>.enum_values` | list | — | file | fatal | FRONTMATTER closed value set (implies a string field) |
| `doc_types.<name>.sections` | list | — | file | fatal | SECTIONS skeleton (shallow-replace per type) |
| `doc_types.<name>.dir` | string | — | file | fatal | Declared placement directory under the docs root (overrides the built-in family for the placement families; portable relative path only, no register type, and `research-note` only at `research`) |

## git-links

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `git_links.prefixes` | list | [<prefix>-[a-z0-9]+] | file | fatal | Commit-message issue-key patterns |
| `git_links.case_insensitive` | bool | true | set | lenient | Case-insensitive issue-key matching |
| `git_links.max_commits` | int | 5000 | set | lenient | Commit walk bound (truncation warned) |

## graph

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `graph.stale_policy` | enum: rebuild / notify / off | rebuild | set | fatal | Graph cache staleness policy |

## index

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `index.auto` | bool | true | set | fatal | Auto-refresh the FTS index before searches |

## issue-fields

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `issue_fields.<name>.kind` | enum: mandatory / optional / custom | — | file | fatal | Additive issue field over the frozen core |
| `issue_fields.<name>.field_type` | enum: string / int / bool / list / map | — | file | fatal | Issue field type enforcement |
| `issue_fields.<name>.enum_values` | list | — | file | fatal | Issue field closed value set (implies a string field) |

## lint

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `lint.blocks` | enum: strict / heuristic | heuristic | set | fatal | Embedded-block parser mode |

## paths

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `paths.docs` | string | <root>/docs | file | lenient | Docs content root |
| `paths.issues` | string | <root>/issues | file | lenient | Issues content root (archive follows) |
| `managed_paths` | map | — | file | fatal | Declared register of repository Markdown files managed in place: a vault-root-relative path key to its declared doc type |

## sections

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `doc_sections.default.<toggle>` | bool | history/comments/related on; toc/numbering off | set | fatal | Auto-section and format toggles for unlisted types |
| `doc_sections.<type>.<toggle>` | bool | inherits default | set | fatal | Per-type override over resolved default (built-in history: false for protocol/research-brief; type must be a known doc type) |

## templates

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `disabled_templates` | list | — | set-list | fatal | Disables built-in doc/issue templates (shadows still win) |

## tools

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `tools.preset` | enum: all / safe / all-write | all | file | fatal | Baseline gating (safe denies destructive tools) |
| `tools.deny` | list | — | file | fatal | Explicit disabled tool names (beats the preset) |
| `tools.enable` | list | — | file | fatal | Explicit enabled tool names (beats deny/preset) |
| `tools.clients.<id>` | map | inherits the default | file | fatal | Per-client preset/deny/enable block keyed by MCP client name |

## types

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `types.<name>.initial` | string | first of the effective sequence | file | fatal | Create status for the issue type |
| `types.<name>.sequence` | csv | flat machine's sequence | file | fatal | Per-type forward path |
| `types.<name>.exit_rules` | rules | flat machine's rules | file | fatal | Per-type allowed targets |
| `types.<name>.leaf` | bool | false | file | fatal | Leaf types require a parent and may not parent |
| `types.<name>.done_when_children_done` | bool | false | file | fatal | Rollup display + doctor close suggestion (never auto-transition) |

## vault

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `version` | string | "1" | read-only | lenient | Config-format marker; init-owned, no runtime reader |
| `prefix` | string | NASK | read-only | lenient | Id prefix for new docs/issues; changing it splits id identity |
| `author` | string | — | set | lenient | Author chain stage 2 (NASK_ACTOR -> author -> git identity) |
| `projects` | list | — | file | lenient | Multi-board mode: issues/<project>/<status>/, project required at create |
| `id_length` | int | — | rejected | fatal | Rejected: ids are always 6 chars; remove the key |

## workflow

| Key | Kind | Default | Set | Strictness | Effect |
| --- | --- | --- | --- | --- | --- |
| `status_fsm` | bool | absent = simple machine (enforced); explicit false = free-form | set | mixed | Transition-enforcement switch: absent runs the simple machine; true activates the configured machine (requires status_sequence and status_exit_rules); false is free-form |
| `status_custom` | csv | — | set | fatal | Extra statuses beyond the base set |
| `status_sequence` | csv | — | set | fatal | Forward path for rule-less statuses |
| `status_exit_rules` | rules | — | set | fatal | Allowed targets per status (overrides the sequence) |
| `status_oslc_state.<status>` | string | the core mapping | file | fatal | OSLC-CM State individual each nask status refines (fixed by the core) |

Env shadows (`NASK_VAULT` / `NASK_DOCS_DIR` / `NASK_ISSUES_DIR` / `NASK_ACTOR`)
win over the file; `nask config where` lists the ones in effect.

## See also

- [Configuration overview](./overview.md) — where each configuration area lives and how the config pages fit together.
- [Environment overrides](./environment.md) — the environment variables that shadow the file, and their precedence.
