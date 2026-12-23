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
| `nask edit` | the unified versioned edit — coordinate splices plus the `search_replace` prose op (element ops ride the doc/issue porcelain or MCP `edit`) |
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

## See also

- [Notes for agents](nask://guide/agents) — the same surfaces on the MCP
  channel.
- [Getting started](nask://guide/getting-started) — the first-run
  commands in context.
- [Validation, lint, and doctor](nask://guide/validation) — the operator
  surfaces in depth.
