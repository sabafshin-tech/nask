# The read surface: views and parameters

`read` is the single read surface for any target — a doc id, stem, or
path, an issue id, an archived issue id, or a plain Markdown path —
switched by its `view` parameter. This page is the full view matrix and
the parameter contract; the write side is [Editing: batches, line
surgery, and tokens](nask://guide/editing).

## Views

| View | Serves | Accepted parameters |
| --- | --- | --- |
| `full` | the numbered read: 1-based lines in full-document coordinates, text byte-exact except lines capped at 2,000 characters (`text_truncated`), leading with the canonical section map | `range`, `all`, `refresh`, `map_free` |
| `map` | the section map only — bounded structure, no body lines | none |
| `slice` | the section map plus one targeted slice | exactly one of `section` / `range`, plus `all`, `refresh`, `map_free` |
| `markdown` | the cooked read: the canonical document text (the version preimage) — frontmatter and folds included, no map, line numbers, caps, or markers | none |
| `version` | the bare version-token fetch: `{view, id?, version}` at constant cost, no body (the `id` key is omitted when the target has no id — plain Markdown and register entries) — live docs and issues, archived ids, and plain Markdown | none |
| `meta` | doc or live-issue metadata, every frontmatter field in source order, and the research category | none |
| `section` | one section's Markdown by heading path (children included) over the target's canonical text — docs, live and archived issues, plain Markdown | `section` (optional; an empty path reads the whole body) |
| `table` | the first GFM table of a section: header cells plus data rows — docs, live and archived issues, plain Markdown | `section` (required), `rows` |
| `toc` | the auto `## Table of Contents` entries and their presence — doc targets only (a non-doc target has no auto-TOC subject) | none |
| `links` | the link neighborhood of one graph node: forward links, backlinks, orphans, dangling — imported docs (including register entries), live issues, and archived issues | none |
| `integrity` | every wikilink and internal link classified resolved, self, archived, unresolved, or trash | none |
| `neighbors` | the typed N-hop neighborhood, depth-, edge-, and direction-filtered | `depth`, `edge`, `direction` |
| `path` | the shortest typed path to another target | `to` (required), `edge` |
| `overview` | the whole-vault summary: counts, archive/orphan/dangling totals, clusters, link-integrity summary; previews, clusters, and cluster members are each capped at 10 with truncation flags (`preview_truncated`, `members_truncated`) | none |
| `commits` | the git commits linked to an issue by commit-message references, newest first, bounded by `git_links.max_commits` (default 5000) with the walk's truncation flag | none |

`full` and `slice` lead with the canonical section map unless
`map_free` drops it for a smaller payload. `section` and `table` serve
docs, live and archived issues, and plain Markdown — the heading path
addresses the target's canonical text (the parsed body for a doc, the
rendered issue for a live or archived issue, the raw text for plain
Markdown). A path naming the managed `## Comments` span and continuing
refuses before not-found resolution, with the boundary and one door
(`comments` op `show` with `comment_id`); the span heading itself stays
served. `links` serves the graph's node kinds — imported docs (docs-tree
documents and resolvable `managed_paths:` register entries), live
issues, and archived issues. Plain Markdown is refused as not a graph
node, even though the graph scan treats it as a node; a target outside
that node space is refused with that reason. `toc` serves doc targets
only: the auto `## Table of Contents` facility is doc-type machinery,
so a non-doc target has no auto-TOC subject. `meta` serves docs and live issues.
`commits` is issue-scoped: the target is an issue id, live or archived.

The frontmatter edges have two read shapes: `meta` serves the edge
lists (`supersedes`/`superseded_by`, `blocked_by`/`blocks`) among
every frontmatter field on docs and live issues, while `neighbors` and
`path` serve the typed edges (`edge: supersedes`, `blocked_by`,
`blocks`) on every target kind, archived issues included. For an
archived target, `full` with `all: true` is the substitute for the
frontmatter inventory, never the edge path.

## Parameters

- `target` names the entity; it accepts the forms above. A bare
  vault-root filename such as `NOTES.md` is not path-shaped and fails
  resolution; write `./NOTES.md` (or any form containing `/`, or an
  absolute path) to address a plain Markdown file by path.
- The opt-in flags are `map_free: true` (drop the section map),
  `full_payload: true` (return the full serialized result in `content`
  as well), `all: true` (include hidden protected lines, each flagged),
  and `refresh: true` (serve the body even when this session already
  received the same version and span).
- `range` is a 1-based inclusive `[lo, hi]` line range in
  full-document coordinates; it lifts the 2,048-line cap only, while
  the 2,000-character per-line cap remains. The numbered read caps at
  2,048 lines by default (`truncated`; `lines_shown` reports the lines
  served), caps each line at 2,000 characters (`text_truncated` per
  capped line), and adds a note when the document exceeds the 1 MiB soft
  size guard (the guard warns, never fails). A slice's `section`
  selector lifts the line cap only as well. The recovery path is the `markdown`
  view (CLI `--mode markdown`), which returns the full canonical text
  with no caps — narrowing a numbered window does not lift the
  per-line cap; the human read marks each capped line `[truncated]`.
- `section` resolves per view. On `slice` it is a root-anchored heading
  path — each segment a heading title, matched exactly against the
  section map. It resolves exact-first, then by a unique leaf across
  all sections; an ambiguous leaf rejects naming its candidates. On the
  `section` and `table` views it uses the tolerant locator: a strict
  root-anchored walk first, then a leading title-segment strip, then
  doc-root-relative resolution from the first heading's children —
  first match wins, with no ambiguity error. `table` requires the path;
  an empty `section` path on the `section` view reads the whole body.
- `rows` slices one table's data rows by 1-based inclusive range.
- `depth` (1–3), `edge` (`all`, `wikilink`, `related`, `supersedes`,
  `blocked_by`, `blocks`),
  and `direction` (`both`, `in`, `out`) tune `neighbors`; `edge` also
  filters `path`.
- `to` names the other endpoint of a `path` read; a missing path is
  reported loudly.

## Result shape

`full` line objects carry the text byte-exact for uncapped lines;
`text_truncated: true` marks a line cut at the 2,000-character cap.
`terminator` rides only when the line does not end in LF, `protected`
only when the line is a hidden protected line, and `section` only when
it changes (absent keeps the previous value; the first line always
carries it). The full read carries no `metrics` object and no constant
`mode` field: its served and total line counts, truncation flag, and
version token are the numbered-read fields (`lines_shown`,
`total_lines`, `truncated`, `version`), and the `view` discriminator
identifies the surface. `range` is omitted when no range was requested
(absent means the whole document). In the section map, `protected` is
omitted when false and `links` is omitted when empty; `path`, `level`,
`start_line`, and `end_line` always ride. Target paths in the view
payloads — the top-level `path` and the paths carried in `links`,
`integrity`, `neighbors`, and `path` entries — are vault-relative `/`
paths; see [Target paths](nask://reference/cli#target-paths) for the exceptions.

Absent means default throughout the read payloads: an omitted boolean
is false, an omitted list is empty, and an omitted optional field has
no value (for example `status` on the full/map/slice payloads, `hidden`,
`hidden_hint`, `note`, and the view-specific optional fields omitted
when absent). The numbered, map, and slice `id`/`doc_type` fields stay
explicit `null` when the target carries none, as does `status` on the
meta view.

A repeated read of an unchanged body (same version, covered span)
serves a `file_unchanged` stub — `unchanged: true` plus the version and
the previous range — instead of re-emitting the body; `refresh: true`
serves the body anyway (the recovery after a long session). Instruction
docs (AGENTS.md, CLAUDE.md, README.md, SKILL.md) and the metadata views
never stub. The `toc` view serves the entries, the rendered block, and
whether the section is present; when the document carries no `## Table of
Contents` section it adds a loud actionable note. The doc porcelain verbs (`nask doc show`, `toc`,
`links`, `section read`, `table rows`, `frontmatter get`,
`frontmatter list`, `category get`) route through these same readers.

The `markdown` view serves the document verbatim in `content` with the
`version` token — the token is the SHA-256 of `content`, so the payload
is self-binding. It is never stubbed, and over the content gate the
result ships a compact summary in `content` with the payload in
`structuredContent`; `full_payload: true` restores the serialized
JSON. On the CLI, `--mode markdown` prints the document verbatim with
no `target:` / `version:` trailers.

The `version` view is the bare-token fetch — distinct from the other
version-RETURNING views, which serve their payloads alongside the
token: it returns `{view, id?, version}` only (the `id` key is omitted
when the target has no id — plain Markdown and register entries), at
constant cost, and is never stubbed. On the CLI, `--mode version`
prints the bare token line, so `nask read <target> --mode version |
nask edit <target> --expect-version -` composes.

## Version tokens

Every version-returning view serves the target's current version token:
`full`, `map`, `slice`, `markdown`, `meta`, `section`, `table`, `toc`,
`links`, and
`integrity` — plus the `version` view, which serves the token alone.
`neighbors`, `path`, and `commits` serve no version, and the
`overview` payload's `version` is a graph fingerprint, not the target's
content version. Take the token for the next write from a
version-returning view (or from a mutation's own result).

## See also

- [Editing: batches, line surgery, and tokens](nask://guide/editing) —
  the write side of the contract.
- [Search and listing](nask://guide/search) — finding targets to read.
- [Links and references](nask://guide/links) — the graph views in
  context.
- [Overview: the vault, docs, and issues](nask://guide/overview) — the
  vault model.
