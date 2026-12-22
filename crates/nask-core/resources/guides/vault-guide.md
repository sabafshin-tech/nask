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
  types](nask://guide/issues): the status machine, the close rule, the type map,
  and archive/reopen.
- **Learn the model** — [Overview: the vault, docs, and
  issues](nask://guide/overview) and [Getting started](nask://guide/getting-started).
- **Author a document** — [Docs: types, templates, and
  conformance](nask://guide/docs): create with `doc_create` and follow the
  template structure exactly: keep every frontmatter field and body
  section the skeleton defines. The catalog is [Nask doc
  types](nask://reference/doc-types), the override model is [Configuring
  doc types](nask://config/doc-types), and the conformance loop is
  [Configuring conformance, sections, and
  lint](nask://config/conformance).
- **Edit safely** — [Editing: batches, line surgery, and
  tokens](nask://guide/editing) and the [Unified edit — element-op
  reference](nask://reference/op), plus [The read surface: views and
  parameters](nask://reference/read) for the read side.
- **Connect things** — [Links and references](nask://guide/links) and
  [Search and listing](nask://guide/search) (grammar: [Query DSL
  reference](nask://reference/query-dsl)).
- **Keep the vault clean** — [Validation, lint, and
  doctor](nask://guide/validation), [Troubleshooting and recovery](nask://guide/troubleshooting),
  and [Lint rules: nask policy and the rumdl catalogue](nask://reference/lint).
- **Walk it end to end** — [Scenarios: end-to-end walks](nask://guide/scenarios).
- **Work through a client** — [Notes for agents](nask://guide/agents), [Using
  nask as an MCP server](nask://guide/mcp) for the client wiring, and the
  [CLI command index](nask://reference/cli).
- **Configure the vault** — [Configuration
  overview](nask://config/overview), [Environment
  overrides](nask://config/environment), and the [Configuration
  reference](nask://config/reference); one page per area follows from
  there.

## Page map

| Page | Served URI | Covers | Audience |
| --- | --- | --- | --- |
| This index | `nask://guide` | Identity, reading paths, page map | both |
| [Overview: the vault, docs, and issues](nask://guide/overview) | `nask://guide/overview` | The vault model and the issue-or-doc choice | both |
| [Getting started](nask://guide/getting-started) | `nask://guide/getting-started` | The first run, end to end | human |
| [Issues: statuses, transitions, and types](nask://guide/issues) | `nask://guide/issues` | Status machine, close rule, type map, hierarchy | both |
| [Docs: types, templates, and conformance](nask://guide/docs) | `nask://guide/docs` | Doc workflow and the conformance loop | both |
| [Editing: batches, line surgery, and tokens](nask://guide/editing) | `nask://guide/editing` | The versioned write contract | both |
| [Links and references](nask://guide/links) | `nask://guide/links` | Link forms, the graph, git-links | both |
| [Search and listing](nask://guide/search) | `nask://guide/search` | DSL scopes, listing, the index | both |
| [Validation, lint, and doctor](nask://guide/validation) | `nask://guide/validation` | Findings and repair | both |
| [Troubleshooting and recovery](nask://guide/troubleshooting) | `nask://guide/troubleshooting` | Failure → recovery map | both |
| [Scenarios: end-to-end walks](nask://guide/scenarios) | `nask://guide/scenarios` | Runnable walks | both |
| [Notes for agents](nask://guide/agents) | `nask://guide/agents` | Channels, result shapes, gating | agent |
| [Using nask as an MCP server](nask://guide/mcp) | `nask://guide/mcp` | Client setup, transports, vault selection | both |
| [Unified edit — element-op reference](nask://reference/op) | `nask://reference/op` | Element-op wire shapes and batch rules | both |
| [The read surface: views and parameters](nask://reference/read) | `nask://reference/read` | Views, parameters, version tokens | both |
| [Query DSL reference](nask://reference/query-dsl) | `nask://reference/query-dsl` | Search grammar, fields, scopes | both |
| [Nask doc types](nask://reference/doc-types) | `nask://reference/doc-types` | Built-in doc-type catalog and overrides | both |
| [CLI command index](nask://reference/cli) | `nask://reference/cli` | The command tree and exit codes | human |
| [Lint rules: nask policy and the rumdl catalogue](nask://reference/lint) | `nask://reference/lint` | Lint policy and the rule catalogue | both |
| [Configuration reference](nask://config/reference) | `nask://config/reference` | Every `nask.yaml` key | both |
| [Configuration overview](nask://config/overview) | `nask://config/overview` | The configuration mental model | both |
| [Configuring doc types](nask://config/doc-types) | `nask://config/doc-types` | The `doc_types:` override model | both |
| [Configuring issue types and fields](nask://config/issue-types) | `nask://config/issue-types` | The `types:` and `issue_fields:` maps | both |
| [Configuring workflows](nask://config/workflows) | `nask://config/workflows` | The `status_*` machine keys | both |
| [Configuring templates](nask://config/templates) | `nask://config/templates` | Template layout and shadows | both |
| [Configuring conformance, sections, and lint](nask://config/conformance) | `nask://config/conformance` | Conformance, section toggles, lint modes | both |
| [Configuring paths and multi-board layout](nask://config/paths) | `nask://config/paths` | Content roots and project scoping | both |
| [Configuring tool gating](nask://config/gating) | `nask://config/gating` | The `tools:` block | both |
| [Environment overrides](nask://config/environment) | `nask://config/environment` | Environment variables and precedence | both |

## See also

- `nask://schema` — the effective doc-type schema of this vault.
- `nask://template/docs/{name}` — a rendered doc template skeleton.
- `nask://template/issues/{name}` — a rendered issue-body template skeleton.
- `resource_get` — fetch any served resource by URI; the CLI face is
  `nask resource get <uri>`.
