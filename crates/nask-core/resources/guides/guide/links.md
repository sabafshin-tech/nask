# Links and references

Links connect docs, issues, and the graph around them. Two link forms
exist, each with one job, and the tooling validates both sides — never
hand-edit link text; mutate through the edit tool's link and wikilink
ops.

## Two link forms

- **Issue references are wikilinks** — `[[PREFIX-xxxx]]`. They are
  graph-resolvable and archive-aware: a closed issue compacted into the
  archive still resolves. Use them anywhere an issue is referenced,
  including doc `## Related` sections and issue bodies.
- **Doc references are standard Markdown links written in the canonical
  source-relative form** — `[label](./name.md)`,
  `[label](../family/page.md)` — the form editors and code hosts
  resolve from the containing file. Writers accept a vault-root-relative
  `docs/...` path as input and emit the source-relative form. External
  URLs (`https://`) are fine and are never reported dangling.
  `issues/...` paths are rejected in doc links — issue references must
  use wikilinks.

## Related sections, supersedes, and dependencies

A doc's `## Related` section carries its outbound entries; the
`related_add` / `related_remove` element ops edit them. Supersede edges
are frontmatter data: `supersedes` and its inverse `superseded_by` stay
symmetric, and the graph checks reject cycles, orphans, self-references, and an ADR superseding an equal- or higher-numbered ADR (a superseding ADR must have a higher number).

Dependency edges are frontmatter data too: `blocked_by` on the blocked
issue, mirrored by `blocks` on the blocker — the `deps_add` /
`deps_remove` element ops (`nask issue deps add|remove|list`) keep both
sides in sync. Edges are issue-to-issue: the target must resolve live or
closed-archived, self-edges are rejected, and other cycles are legal
writes. The `BLOCKED-*` lint rules report cycles, orphan ids, and
self-edges; `doctor` reports cycles. The `read` tool's `neighbors` and
`path` views traverse them with the `blocked_by` and `blocks` edge
filters; the edge lists themselves are the frontmatter inventory,
served by `read view=meta` on docs and live issues (an archived
target's inventory is `read view=full` with `all: true` — the
inventory substitute, never the edge path).

Readiness is derived from the edges, never stored: an issue is ready
when it has no open blocker, where a blocker is open when its target
resolves (live or closed-archived) to a non-closed issue. Closed,
deleted, and unresolvable targets never block. `nask issue ready` and
the `list` tool's `kind: ready` return the same derived ready queue; the
issue filters compose with it.

## Reading the graph

`elements` (views `link` and `wikilink`) returns a section's links and
wikilinks in source order with the 1-based indexes the edit ops
address. A wikilink target
resolves by exact relative path first, then by file-stem fallback, plus
closed-archived issue ids. When a stem matches several nodes, the
ambiguity finding fires and no candidate is bound — the link is dangling
too, so use a path-qualified target to disambiguate. Links inside fenced or indented
code blocks are not extracted. A managed `## Comments` span's links are
comment content and stay out of the graph, while a plain file's user
`## Comments` section keeps its links.

`read`'s `neighbors` view traverses the typed graph with `depth`,
`edge`, and `direction`; `path` takes `to` (and an optional `edge`) and
returns the shortest typed path. Doc backlinks come from the same
neighborhood read.

## git-links

A commit message that references an issue id links that commit to the
issue: the walk reads the repository's history and caches per HEAD. The
capture runs on issue close (best-effort, silent when there is no
repository or no matching commits) and stores the commits in the
issue's `linked_commits` frontmatter; they ride the archive record and
survive reopen. Read the commits with `read` and `view: commits`
(the target is an issue id): the payload lists the commits whose
messages reference the issue, newest first, with a `truncated` flag
when the walk cap is hit (`git_links.max_commits`, default 5000 — raise
the configured bound if commits are missing). The CLI keeps `nask issue
links` as the human-facing porcelain over the same resolver and cache.

## See also

- [Unified edit — element-op reference](nask://reference/op) — the link
  and wikilink ops.
- [Docs: types, templates, and conformance](nask://guide/docs) — `## Related` in
  the document workflow.
- [Search and listing](nask://guide/search) — finding targets.
- [Issues: statuses, transitions, and types](nask://guide/issues) — the archive
  and reopen lifecycle behind issue links.
