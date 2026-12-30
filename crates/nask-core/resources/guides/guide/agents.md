# Notes for agents

An MCP client sees three channels — tools, resources, and prompts — plus
the server's instruction text. This page covers what lands on each
channel, how results are shaped, and where gating applies; for wiring a
client to the server, see [Using nask as an MCP server](nask://guide/mcp).

## Instructions and discovery

The server's instruction text is directive-shaped: the close wall, template-following, no hand-editing frontmatter or links, anchor uniqueness, validate-after-write, and a pointer to `nask://guide`. It does not list the tool inventory — the harness already lists the tools — though it names the `edit` operations and `nask vault doctor fix`. Clients discover the server's capabilities through the discovery handshake.

## Tools, resources, prompts

- **Tools** are the actions: `read`, `edit`, `doc_*`, `issue_*`,
  `search`, `list`, `elements`, `comments`, `delete`, `restore`,
  `validate`, `vault_info`, and the rest of the registry.
- **Resources** are read-only context by URI: the guide and reference
  pages, the effective schema (`nask://schema`), and rendered templates
  (`nask://template/docs/{name}` and `nask://template/issues/{name}`).
  `resource_get` fetches any served resource for clients that cannot read
  resources directly.
- **Prompts** are user-invoked templates: `create_issue`, `file_finding`,
  `import_docs`, `link_records`, `new_adr`, `plan_work`, `repair_vault`,
  `review_issue`, `search_vault`, `triage_issue`, and `vault_guide` (a
  vault orientation prompt).

The resource listing carries per-entry discovery metadata: a display title and MIME type (`text/markdown`; YAML for the effective schema), and page entries carry audience/priority annotations derived from the page registry, so tree and list UIs can order and label entries. The server declares the `completions` capability for resource and prompt references.
Each advertised template reference completes its `name` variable with this vault's live template names — doc-side names for `nask://template/docs/{name}` and issue-side names for `nask://template/issues/{name}` — and any other non-template `nask://` reference completes with the served resource URIs, page names included.
A prompt reference (`ref/prompt`) completes a known argument from its source. Live vault values serve the issue-id arguments (`triage_issue.issue_id`, `plan_work.issue_id`, `review_issue.issue_id`); live issue ids, doc paths, and doc frontmatter ids together with closed-archive issue ids for `link_records.source` and `link_records.target`; live issue ids, doc paths, and doc frontmatter ids for `repair_vault.path`; the vault's configured issue types for `create_issue.issue_type`; the effective schema's doc types for `import_docs.doc_type`; and the unimported Markdown files under the docs tree beside the unregistered Markdown files outside the content roots for `import_docs.path`. Fixed value sets serve `file_finding.severity`, `link_records.relation`, `search_vault.scope`, and `repair_vault.area`.
An unknown prompt name, an unknown argument name, or an argument with no source completes to empty rather than erroring. Both reference kinds filter the values by the typed prefix and cap them at the protocol's 100-value maximum.

## Tool results

Every tool call returns its full result as structured content
(`structuredContent` on the protocol wire; typed JSON from the CLI). A
result over 2 KiB ships a compact summary in the text `content` field
instead of a second copy of the serialized JSON — the summary names
where the payload lives, its byte size, its version token when it
carries one, and its top-level keys, and it names the recoveries: pass
`full_payload: true` on the call for the full serialized JSON in
`content` as well, or narrow the request (a read line range or section,
or a single comment by id). `structuredContent` always carries the
complete result. CLI output is never summarised: `--json` always prints
the full serialized result.

## Gating and configuration

A vault's `tools:` block gates tool surfaces per client; a gated tool is
reported as disabled with the configuration pointer, never as an
unknown tool. Resource URIs and prompts are not gated. The gating keys
are documented on [Configuring tool gating](nask://config/gating).

## See also

- [Overview: the vault, docs, and issues](nask://guide/overview) — the vault
  model.
- [Getting started](nask://guide/getting-started) — a first run with exact
  commands.
- [The read surface: views and parameters](nask://reference/read) — the
  read contract agents use most.
- [CLI command index](nask://reference/cli) — the human-facing mirror.
