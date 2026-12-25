# Search and listing

Search is the ranked query DSL over the whole vault; listing is the structured inventory of docs, issues, and their elements. Search answers from the derived full-text index (with a `limit` but no `offset`); listing reads the files directly and paginates with `limit` and `offset`.

## Search scopes

`search` runs one query over the vault; the MCP tool's `scope`
parameter narrows the corpus. The CLI `nask search` searches docs and
issues together and takes the positional `QUERY` plus `--limit`,
`--quiet`, `--json`, and `--explain`; `nask doc query` and
`nask issue query` are its scoped counterparts — the MCP `scope` has no
CLI `search` flag:

- `all` — docs and issues together (the default).
- `docs` — documents only.
- `issues` — the issue queue only.

## The query DSL

The DSL combines free-text terms with field filters (`type:`,
`status:`, `id:`, `links:`, `code:`, quoted phrases). An empty query
matches everything in scope. The full grammar, every field, and the
scope semantics are in [Query DSL reference](nask://reference/query-dsl).

## Results

Results are ranked hits (`path`, `title`, `doc_type`, `status`, `archived`, and `score`); each hit names the file and its score — there is no match or line context — and `limit` (default 20) caps the hit count; there is no `offset`. Hit and listing `path` fields are vault-relative `/` paths (`docs/...`, `issues/open/...`, or `issues/.archive/closed.jsonl#<id>`); see [Target paths](nask://reference/cli#target-paths) for the exceptions.

## Listing

`list` is the one listing surface: `kind: doc` with the `doc_type`
filter, `kind: issue` with status, issue type, sort, label, and
reverse, or `kind: ready` — the derived ready queue, the issues with no
open blockers (see [Links and references](nask://guide/links)); the issue filters
compose with the ready listing. The listings paginate with `limit` and
`offset`. `list` with `parent`
set enumerates the live children of one issue — the hierarchy read.
The `kind: doc` listing is per-file resilient: unparseable files ride
an `errors` list instead of failing the call, and not-yet-imported
docs are reported separately as `unimported`. The `kind: issue` and
`kind: ready` listings carry no such annexes; a malformed issue fails
the call.

`elements` reads one view of any doc or issue target: `map` lists the
views the resolved target serves and is windowless (it reports no
`total`); `codeblock`, `details`, `link`, `wikilink`, `related`, and
`subtask` return the durable inventory with the indexes the edit ops
address. Those item views take a `limit`/`offset` window (default 20;
`limit: 0` rejects loudly) and report the pre-window `total`.

## Index staleness

The full-text index is derived state under `.nask/`. With `index.auto:
true` (the default) searches refresh it before answering; with
`index.auto: false` searches use the last build and warn when it is
stale. `nask vault index rebuild` rebuilds explicitly — forced,
idempotent, and writing only the derived index, never vault content;
concurrent rebuilds and search-path refreshes serialise on the
index-build lock. `vault_info` reports the staleness classification
plus the rebuild hint.

## See also

- [Query DSL reference](nask://reference/query-dsl) — the grammar and
  fields.
- [Links and references](nask://guide/links) — how hits resolve.
- [Validation, lint, and doctor](nask://guide/validation) — repairing stale state.
- [Troubleshooting and recovery](nask://guide/troubleshooting) — stale-index
  recovery.
