# CLI command index

The CLI mirrors the MCP tool surface and adds host-side leaves such as
`nask init`, `nask mcp`, and `nask completion`. This page is the
command index: the top-level tree, the vault family, and the exit-code
contract. Every command's full grammar, flags, and defaults are one
`nask <command> --help` away.

## Command tree

| Command | What it does |
| --- | --- |
| `nask init` | initialise a vault in the current repository |
| `nask config` | inspect and change `.nask/nask.yaml` |
| `nask read` | the unified numbered read (`--mode map` for the cheap path) |
| `nask edit` | the unified versioned edit — coordinate splices plus the `search_replace` prose op (element ops ride the doc/issue porcelain or MCP `edit`); `--json` omits the resulting text unless `--include-text` is passed |
| `nask delete` / `nask restore` | soft-delete into trash and undo it |
| `nask doc` | document operations (create, show, read, list, query, toc, import, rename, and the doc-scoped edit families) |
| `nask issue` | issue operations (create, show, read, list, ready, update, archive, links, and the issue-scoped edit families) |
| `nask search` | the ranked query DSL over docs and issues |
| `nask vault` | vault-scoped operator commands (below) |
| `nask resource get` | fetch any served resource by URI |
| `nask mcp` | run the MCP server (stdio default; `--http` for streamable HTTP) |
| `nask completion` | generate a shell completion script |

The `vault` family groups the operator surfaces:

| Command | What it does |
| --- | --- |
| `nask vault info` | vault facts and the effective workflow |
| `nask vault overview` | the deterministic vault summary |
| `nask vault index` | report or rebuild the derived search index |
| `nask vault archive` | hydrate, list, inspect, and verify archived issues |
| `nask vault fmt` | the fix-based formatter (`--check` to preview) |
| `nask vault lint` | the Markdown and native lint run |
| `nask vault validate` | schema and conformance validation; the unscoped human report shows at most 20 non-clean file reports plus an omission pointer, while a path-scoped call and `--json` are uncapped |
| `nask vault doctor` | health checks and the repair catalogue |
| `nask vault resources list` | list the served resources (pages, schema, templates) |

## Exit codes

The rg-style contract, documented per command where it differs:

- `0` — success.
- `1` — a check negative outcome, specific to each command: no matches
  (queries and searches), findings (`vault lint`, `vault validate`,
  `config check`, `vault doctor`), pending changes (`vault fmt
  --check`), the archive checks, and a links command's no-links or
  no-such-doc outcome where documented.
- `2` — any error (usage, parse, validation, stale-version rejection,
  and command errors).
- `141` — stdout closed early by a broken pipe (128 + SIGPIPE).

`--json` prints the full serialized result on the shared typed DTOs —
the same field names the MCP tools return.

## Target paths

Target paths in results are vault-relative and `/`-separated — for
example `docs/x.md`, `issues/open/PREFIX-xxxx-slug.md`, or
`issues/.archive/closed.jsonl#<id>` — on both the CLI `--json` and MCP
`structuredContent` surfaces, and in the human CLI output. The
exceptions are:

- Vault-root fields stay absolute: `VaultInfoResult.root`,
  `ConfigListResult.root`, and `ConfigWhereResult.root`.
- External or out-of-vault paths are emitted as given (for example an
  import error row echoing an unresolved input path, or an environment
  value in `ConfigWhereResult.env`).
- Infrastructure paths inside the vault follow the same vault-relative
  rule: the config file is `.nask/nask.yaml`, and archive logs are
  `issues/.archive/closed.jsonl` (or a sealed segment) and
  `issues/.archive/trash.jsonl`.
- Error and precondition messages name resolved vault targets
  vault-relative, including a precondition failure's `recovery.target`.
  A text-only snapshot built without a vault (`Snapshot::from_text`)
  echoes the path given as its parse-error context.

Only the spelling changes: the reported set, order, input path handling,
and behaviour are unchanged.

## Result fields: absent means default

Result DTOs omit fields that equal their documented default on the
JSON surfaces (CLI `--json` and MCP `structuredContent`). Absent means
default: an omitted boolean is false, an omitted list or map is empty,
and an omitted optional field carries no value. The edit and read
result omissions are documented in [the element-op reference](nask://reference/op)
and [the read surface](nask://reference/read); the remaining result shapes omit:

- **List rows.** `IssueSummary` omits `parent`, `progress`, and
  `subtasks` when absent, `labels` when empty, and `priority` when it
  is `PriorityUnassigned`; `DocSummary` omits `status` when absent.
  `version` always rides on a row.
- **Search hits.** `QueryHit` omits `status` when absent and `archived`
  when false; the result always carries the applied `limit`, `truncated`
  (true when more matches exist than the returned hits), and `total`
  (the match count before the limit).
- **Listings.** `DocListResult`, `IssueListResult`, and the MCP `list`
  result carry `limit`, `offset`, and `total` — the applied window and
  the pre-window row count. The CLI list faces have no `--offset` flag
  (`offset` is 0) and default to unbounded, so `limit` is the effective
  window size (equal to `total` when no limit is applied).
- **Doc import and listing.** `DocImportFileResult` omits `added` and
  `sections_added` when empty (and its optional fields — `relocated_from`,
  `expected_base`, `route`, `doc_type`, `error`, `collision`,
  `collision_error` — when absent); `DocListResult` omits `unimported`
  and `errors` when empty; `DocDetail` omits `status` when absent.
- **Issue archive.** `IssueArchiveResult` omits `dry_run` when false and
  `already_archived` when empty.
- **Archive hydrate.** `ArchiveHydrateResult` omits `dry_run` when false
  and `already_live` when empty; `ArchiveHydratedIssue` omits `version`
  when empty (a dry run).
- **Archive reports.** `ArchiveListRow` omits `project` when absent,
  `snapshots`/`deltas` when zero, and `shadowed` when false;
  `ArchiveLogStatsResult` omits `v2_snapshots`, `deltas`, `invalid`,
  `shadowed`, and `dirty_ratio` when zero; `ArchiveInspectResult` omits
  `shadowed` when false, `live_path` when absent, and `linked_commits`
  when empty; `ArchiveVerifyResult` omits `findings`, `duplicate_ids`,
  and `cross_log_ids` when empty.
- **Configuration.** `ConfigEntryDto` omits `default`, `env`, `value`,
  and `raw` when absent, and `present`/`dynamic` when false;
  `ConfigListResult` omits `unrecognized` when empty;
  `ConfigWhereResult` omits `env` when empty; `ConfigCheckResult` omits
  `findings` when empty; `ConfigArchiveDto` omits `compact_dirty_ratio`
  when absent; `ConfigToolsDto` omits `preset` when absent;
  `ConfigSetResult` omits `dry_run` and `changed` when false and `old`
  and `new` when absent.
- **Formatting and index.** `FmtResult` omits `check` when false and
  `conflicts` when empty; `FmtFileResult` omits `fixed_rules` when
  empty and `version` when absent; `ReindexResult` omits `skipped` when
  empty.
- **Validation and vault facts.** `ValidateResult` omits `violations`
  and `findings` when empty (a clean vault) while keeping `violations`
  populated when non-empty, and omits `findings_count` when zero and
  `findings_truncated` when false; `VaultInfoResult` omits `index_hint`
  when fresh and keeps the full effective `workflow` and the absolute
  `root`.
- **Doctor.** `DoctorResult` omits `repairs` when empty; `DoctorCheckDto`
  omits `fixable` when false.
- **Protocol nulls stay null.** `ResourceGetResult.ttl_ms` and
  `cache_scope` remain `null` (never omitted) below a 2026-07-28
  protocol negotiation; they are protocol values, not defaults.

## See also

- [Notes for agents](nask://guide/agents) — the same surfaces on the MCP
  channel.
- [Getting started](nask://guide/getting-started) — the first-run
  commands in context.
- [Validation, lint, and doctor](nask://guide/validation) — the operator
  surfaces in depth.
