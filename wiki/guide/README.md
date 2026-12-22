# Nask vault guide

This guide is the handbook for working in a nask vault: what the vault
is, how to read and write it safely, and where each topic is documented
in full. Start with the reading path that matches your task, then follow
the cross-references into the reference and config pages.

## What nask is

Nask is a git-native, schema-enforced Markdown vault: `docs/` holds
typed documents (YAML frontmatter plus a Markdown body, one type each),
`issues/` holds a tracked issue queue, and a link graph ties both
together. Integrity is git-native — no per-file content hash is stored,
so external editors and formatters can reformat files freely and
`git diff` is the modification signal. The effective doc-type schema is
always `nask://schema`.

Vault layout: `docs/` (typed docs), `issues/` (the queue, one
subdirectory per machine-reachable status, plus the archive of closed
issues), `.nask/` (config, templates, derived index). The vault is
discovered from the working directory at server start.

## Reading paths

- **Run the issue queue** — [Issues: statuses, transitions, and
  types](issues.md): the status machine, the close rule, the type map,
  and archive/reopen.
- **Learn the model** — [Overview: the vault, docs, and
  issues](overview.md) and [Getting started](getting-started.md).
- **Author a document** — [Docs: types, templates, and
  conformance](docs.md): create with `doc_create` and follow the
  template structure exactly: keep every frontmatter field and body
  section the skeleton defines. The catalog is [Nask doc
  types](../reference/doc-types.md), the override model is [Configuring
  doc types](../config/doc-types.md), and the conformance loop is
  [Configuring conformance, sections, and
  lint](../config/conformance.md).
- **Edit safely** — [Editing: batches, line surgery, and
  tokens](editing.md) and the [Unified edit — element-op
  reference](../reference/op.md), plus [The read surface: views and
  parameters](../reference/read.md) for the read side.
- **Connect things** — [Links and references](links.md) and
  [Search and listing](search.md) (grammar: [Query DSL
  reference](../reference/query-dsl.md)).
- **Keep the vault clean** — [Validation, lint, and
  doctor](validation.md), [Troubleshooting and recovery](troubleshooting.md),
  and [Lint rules: nask policy and the rumdl catalogue](../reference/lint.md).
- **Walk it end to end** — [Scenarios: end-to-end walks](scenarios.md).
- **Work through a client** — [Notes for agents](agents.md), [Using
  nask as an MCP server](mcp.md) for the client wiring, and the
  [CLI command index](../reference/cli.md).
- **Configure the vault** — [Configuration
  overview](../config/overview.md), [Environment
  overrides](../config/environment.md), and the [Configuration
  reference](../config/reference.md); one page per area follows from
  there.

## Page map

| Page | Served URI | Covers | Audience |
| --- | --- | --- | --- |
| This index | `nask://guide` | Identity, reading paths, page map | both |
| [Overview: the vault, docs, and issues](overview.md) | `nask://guide/overview` | The vault model and the issue-or-doc choice | both |
| [Getting started](getting-started.md) | `nask://guide/getting-started` | The first run, end to end | human |
| [Issues: statuses, transitions, and types](issues.md) | `nask://guide/issues` | Status machine, close rule, type map, hierarchy | both |
| [Docs: types, templates, and conformance](docs.md) | `nask://guide/docs` | Doc workflow and the conformance loop | both |
| [Editing: batches, line surgery, and tokens](editing.md) | `nask://guide/editing` | The versioned write contract | both |
| [Links and references](links.md) | `nask://guide/links` | Link forms, the graph, git-links | both |
| [Search and listing](search.md) | `nask://guide/search` | DSL scopes, listing, the index | both |
| [Validation, lint, and doctor](validation.md) | `nask://guide/validation` | Findings and repair | both |
| [Troubleshooting and recovery](troubleshooting.md) | `nask://guide/troubleshooting` | Failure → recovery map | both |
| [Scenarios: end-to-end walks](scenarios.md) | `nask://guide/scenarios` | Runnable walks | both |
| [Notes for agents](agents.md) | `nask://guide/agents` | Channels, result shapes, gating | agent |
| [Using nask as an MCP server](mcp.md) | `nask://guide/mcp` | Client setup, transports, vault selection | both |
| [Unified edit — element-op reference](../reference/op.md) | `nask://reference/op` | Element-op wire shapes and batch rules | both |
| [The read surface: views and parameters](../reference/read.md) | `nask://reference/read` | Views, parameters, version tokens | both |
| [Query DSL reference](../reference/query-dsl.md) | `nask://reference/query-dsl` | Search grammar, fields, scopes | both |
| [Nask doc types](../reference/doc-types.md) | `nask://reference/doc-types` | Built-in doc-type catalog and overrides | both |
| [CLI command index](../reference/cli.md) | `nask://reference/cli` | The command tree and exit codes | human |
| [Lint rules: nask policy and the rumdl catalogue](../reference/lint.md) | `nask://reference/lint` | Lint policy and the rule catalogue | both |
| [Configuration reference](../config/reference.md) | `nask://config/reference` | Every `nask.yaml` key | both |
| [Configuration overview](../config/overview.md) | `nask://config/overview` | The configuration mental model | both |
| [Configuring doc types](../config/doc-types.md) | `nask://config/doc-types` | The `doc_types:` override model | both |
| [Configuring issue types and fields](../config/issue-types.md) | `nask://config/issue-types` | The `types:` and `issue_fields:` maps | both |
| [Configuring workflows](../config/workflows.md) | `nask://config/workflows` | The `status_*` machine keys | both |
| [Configuring templates](../config/templates.md) | `nask://config/templates` | Template layout and shadows | both |
| [Configuring conformance, sections, and lint](../config/conformance.md) | `nask://config/conformance` | Conformance, section toggles, lint modes | both |
| [Configuring paths and multi-board layout](../config/paths.md) | `nask://config/paths` | Content roots and project scoping | both |
| [Configuring tool gating](../config/gating.md) | `nask://config/gating` | The `tools:` block | both |
| [Environment overrides](../config/environment.md) | `nask://config/environment` | Environment variables and precedence | both |

## See also

- `nask://schema` — the effective doc-type schema of this vault.
- `nask://template/docs/{name}` — a rendered doc template skeleton.
- `nask://template/issues/{name}` — a rendered issue-body template skeleton.
- `resource_get` — fetch any served resource by URI; the CLI face is
  `nask resource get <uri>`.
