# Overview: the vault, docs, and issues

Nask keeps durable knowledge and tracked work in one git-native vault:
typed Markdown documents under `docs/`, a tracked issue queue under
`issues/`, and a link graph that ties both together. This page is the
mental model — what each tree holds, how the vault is discovered, and
how to decide between an issue and a doc.

## What nask is

Nask is a git-native, schema-enforced Markdown knowledge base: `docs/`
holds typed documents (YAML frontmatter plus a Markdown body, one type
each), `issues/` holds a tracked issue queue, and a link graph connects
them. Integrity is git-native — no per-file content hash is stored, so
external editors and formatters can reformat files freely and `git diff`
is the modification signal. The effective doc-type schema is always
`nask://schema`.

## Vault layout

- `docs/` — typed documents, including research notes under
  `docs/research/<category>/`.
- `issues/` — the queue, one subdirectory per machine-reachable status
  (`issues/open/`, `issues/in_progress/`, ...); closed issues compact
  into the `issues/.archive/` log set — the current `closed.jsonl` plus
  its sealed `closed-<YYYY>-<MM>-<NNN>.jsonl` segments.
- `.nask/` — configuration (`nask.yaml`), templates, and the derived
  search index.

The vault is discovered from the working directory at server start; the
resolved root is reported by `vault_info`.

## Issue or doc?

Decide by what the artifact IS:

- Work with a status, priority, and lifecycle — an **issue**; create it
  with `issue_create`.
- Durable knowledge with a schema — a **doc**; create it with
  `doc_create` and a doc type.
- An architecture decision — a doc of type `adr`.
- Research output — a doc of type `research-note`.
- A task that produces a document — both: file the issue, link the doc
  from the issue, and reference the issue from the doc's `## Related`
  section so the graph resolves in both directions.

## See also

- [Getting started](nask://guide/getting-started) — the first run, end to end.
- [Issues: statuses, transitions, and types](nask://guide/issues) — the queue's
  status machine and type map.
- [Docs: types, templates, and conformance](nask://guide/docs) — authoring
  documents.
- [Nask doc types](nask://reference/doc-types) — the built-in catalog.
- [Configuration overview](nask://config/overview) — where each
  configuration area lives.
