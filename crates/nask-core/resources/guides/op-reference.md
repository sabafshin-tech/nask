# Unified edit — element-op reference

The `edit` tool applies versioned batches of typed element operations
(`{"op": "<name>", ...}`) to a resolved target. The target's entity (a
doc or an issue) comes from the batch's `target` reference; every op
below runs on docs EXCEPT the issue-only dependency pair (`deps_add`,
`deps_remove`), and on issues the relationships ops (`related_add`,
`related_remove`, `supersedes_add`, `supersedes_remove`),
the line ops (`line_insert`, `line_replace`, `line_remove`), the link
ops (`link_add`, `link_edit`, `link_remove`, `wikilink_add`,
`wikilink_edit`, `wikilink_remove`), and the body-content ops
(`section_add`, `section_move`, `section_delete`, `table_insert_row`,
`table_insert_column`, `item_add`, `callout_add`, `codeblock_add`/
`edit`/`remove`, `details_add`/`edit`/`remove`) also run — the link and
body-content ops on live issues only. Frontmatter and category stay
doc-only; `## Related` stays with `related_add`, `## Subtasks` with
issue_update's `subtask` op, and the History/Comments tail stays
protected. This document is the full per-op reference: wire shape,
validation rules, and effective defaults. Mechanics such as the version
gate, per-op verdict shape, and the mixed-batch rule live in the tool's
input schema (`target` / `version` / `operations` / `dry_run` property
descriptions).

Batch rules (shared by every op):

- One vocabulary per batch: coordinate splices and element ops cannot mix.
- A coordinate splice's payload is written exactly as supplied by
  `replace`, and a section selector's range carries its trailing blank
  separator — so a payload that would merge the following heading into
  its last line (the separator is not re-supplied) is refused as a
  structural error naming the separator contract.
- Ops are classified before anything writes; a rejected batch writes zero
  bytes and carries one structured verdict per input op.
- One output lint gate for every seam: the edit output is
  lint-checked against the INPUT's pre-existing findings — pre-existing
  rumdl findings pass through (a lint-dirty doc is not a locked door),
  and only findings the batch INTRODUCES are reported, naming the rule.
  Under the default `conformance.writes: report`, newly introduced
  markdown and conformance findings are demoted to structured `warnings`
  on the successful result (the write lands); under
  `conformance.writes: block`, they reject the whole batch, loudly,
  naming the rule, with zero bytes written. Element ops enforce the same
  rule as coordinate splices (equal footing), and the block/link
  transforms self-canonicalize the seams they write (blank lines around
  inserted sections and lists). Creates run no lint gate.
- Solo ops — `category_set`, `supersedes_add`, `supersedes_remove`,
  `deps_add`, `deps_remove`, `line_insert`, `line_replace`,
  `line_remove`, and `search_replace` — must be the sole op of their
  batch: each writes outside the ordinary text chain (a file move, a
  two-entity write, a fresh-snapshot line resolution, or a re-read of
  the target for the prose anchor). Under `dry_run` a changed batch
  finalises the candidate (target-kind preparation included) and reports
  the same artifact delta warnings as an apply, refusing a newly
  introduced finding under `conformance.writes: block`; the returned
  text (when requested) is the post-prepare candidate and `version` stays
  the pre-edit snapshot token. The delegated ops (`category_set`, the
  supersedes and deps pairs, the line trio) are not simulated — each
  emits one structured `NOT-SIMULATED` warning (`rule: "NOT-SIMULATED"`,
  `severity: "warning"`, `line: 0`, `column: 0`, `fix: "manual"`, and
  the op tag in `message`; `path` is omitted for a target-self warning),
  its `elements` report keeps `op` and `changed: false` with no details
  note, and no `ops` verdict is synthesised; `search_replace` rejects
  `dry_run` loudly with the op-0 rejection envelope carrying the
  target's current version (it applies through the single-op line seam).
- `related_add` and the link/wikilink adds validate written targets
  against the vault-wide link-target context, resolved once per batch.

## Frontmatter & category (docs)

- `frontmatter_set` — `{field, value, string?}`. `value` parses as YAML
  (flow scalars, lists, maps); `string: true` stores it verbatim.
  Reserved keys (`id`, `type`, `title`, auto fields) are rejected; a
  malformed `id` value is rejected loudly.
- `frontmatter_set_json` — `{json}`. A JSON object merged into the
  frontmatter (converted via serde — nested objects become nested
  mappings). Every merged key passes the same reserved-key guard.
- `frontmatter_remove` — `{field}`. Reserved keys (`id`, `type`,
  `title`, auto fields) and fields declared by the target's effective
  schema (such as `status`) are refused with the reserved-field
  suggestion; custom fields stay removable, and removing an absent
  custom field is a no-op with an unchanged note.
- `category_set` — `{category}`. Relocates a research-note doc into
  `docs/research/<category>/` (frontmatter + directory placement,
  atomic). Delegated: runs alone; under `dry_run` emits one
  `NOT-SIMULATED` warning on `warnings` (the `elements` report keeps
  `changed: false`, no `ops` verdict).

## Links & wikilinks (docs AND issues)

- On issues these ops edit the issue body through the same constructors
  as on docs, on live issues only. The managed `## Related` section
  stays with the relationships ops and the `## Subtasks` checklist with
  issue_update's `subtask` op: on an issue, a link op refuses the
  `related: true` placement and a `## Related` or `## Subtasks` heading
  path, pointing at the dedicated op. A changed batch records one
  `body: updated` History entry.
- `link_add` — `{label, uri, related?, path?}`. `related: true` writes
  into the managed `## Related` section and rejects a non-empty `path`
  (THE placement rule, one site); otherwise the link lands in the
  heading-path-named section. `uri` must be an external `http(s)://`
  URL, a path that resolves — vault-root-relative (`docs/...`) or
  source-relative (`./foo.md`, `../family/foo.md`) — or a live
  frontmatter doc id (written unchanged; issue ids require the wikilink
  form); a path is written in the canonical source-relative form;
  self-links are rejected.
- `link_edit` — `{index, label?, uri?, path}`. Replaces label and/or uri
  of the 1-based indexed link; a new uri validates like `link_add`
  (including a live frontmatter doc id) and a path is written in the
  canonical source-relative form.
- `link_remove` — `{index, path}`. Removing an absent index is a no-op.
- `wikilink_add` — `{target, alias?, path?}`. `target` must resolve
  (exact path or stem), be a live frontmatter doc id, or be a
  closed-archived issue id; refs to deleted issues error loudly;
  self-links are rejected.
- `wikilink_edit` — `{index, target?, alias?, path}`. An empty alias
  clears it; a new target validates like `wikilink_add`, including a
  live frontmatter doc id.
- `wikilink_remove` — `{index, path}`.

## Block elements (docs AND issues)

- On issues these ops address the issue body — the `## Description`
  container's content — through the same constructors as on docs, and a
  changed batch records one `body: updated` History entry. Live issues
  only: an archived record rejects the family.
- `section_add` — `{content, position?, path?}`. `position` accepts
  `after` (default; inserts after the section named by `path`, as its
  child) or `end` (`path` ignored; the new section is a sibling of the
  last H2+ content section — its first heading's level matches that
  section, falling back to level 2 when the document has no H2+ section —
  and it lands before the managed `## History` / `## Comments` tail). The
  content must carry a heading; its first heading's level normalizes to
  the derived level.
- `section_move` — `{from, to}`. Moves a section with its children.
  Moving a section after itself is a no-op.
- `section_delete` — `{path}`. Children included.
- `table_insert_row` — `{row, path}`. `path` is required and names the section containing the table. One cell per column; the row appends after the last data row. An identical trailing row is a no-op.
- `table_insert_column` — `{header, values?, path}`. `path` is required and names the section containing the table. `values` defaults to `[]` (a 0-row table); otherwise exactly one cell per existing data row is required, and the transform enforces the count loudly.
- `item_add` — `{item, bullet?, path}`. `path` is required and names the target section. `bullet` defaults to `-` (on the wire the field is nullable; the constructor supplies the default). Single-line, non-empty item text.
- `callout_add` — `{kind, text, path}`. `path` is required and names the target section. `kind` is case-insensitive (NOTE, TIP, WARNING, DANGER); the detail line reports the uppercased kind.
- `codeblock_add` — `{lang, content, index?, path?}`. `lang` is REQUIRED
  (the MD040 rule is enforced here at the constructor, not schema-level):
  the fence must carry an info string from the curated language list —
  `rust`, `python`, `sh`, `bash`, `yaml`, `json`, `toml`, `markdown`,
  `text`, `mermaid`, `katex`, `math`, `plantuml`, `gantt`, `sql`, `go`,
  `typescript`, `javascript`, `html`, `css`, `dockerfile`, `makefile`.
  `text` is the default for plain code. `index` inserts before that
  1-based block; omitted (with no `path`) appends at the document end.
  `path` targets a section instead: the block lands at the end of that
  section, clamped before the managed `## History` / `## Comments` tail;
  `path` and `index` are mutually exclusive.
- `codeblock_edit` — `{index, lang?, content?}`. New language/content
  for the block; `lang` validates against the curated list above (when
  omitted, guessed from the new content).
- `codeblock_remove` — `{index}`. 1-based.
- `details_add` — `{summary, content, index?}`. Single-line non-empty
  summary; content may be empty.
- `details_edit` — `{index, summary?, content?}`. An empty summary
  removes it; omitted fields keep the current values.
- `details_remove` — `{index}`. 1-based.

## Line surgery (docs AND issues)

- `line_insert` — `{anchor?, line?, content, before?}`. Inserts `content`
  after the target line (or before it with `before: true`), addressed by
  a unique anchor substring, a 1-based line number, or both (they must
  resolve to the same line). The anchor resolves through the
  deterministic tolerant cascade (exact, then whitespace-normalized,
  then bounded similarity) — approximate matches surface their match
  class, similarity score, and a `verify the edit` hint on the result;
  suggestions are advisory only, nothing fuzzy is applied. Multi-line
  content allowed; a trailing newline is not doubled. Delegated: runs
  alone; under `dry_run` emits one `NOT-SIMULATED` warning on `warnings`
  (the `elements` report keeps `changed: false`, no `ops` verdict).
- `line_replace` — `{anchor?, line?, content}`. Replaces the target
  line's full content; the line's termination is preserved. Same
  address resolution, protection rules, and delegated dry-run warning
  as `line_insert`.
- `line_remove` — `{anchor?, line?}`. Removes the target line entirely;
  delegated like the rest of the line trio (one `NOT-SIMULATED` warning
  under `dry_run`).
- Every line op routes through the protected-range-aware machinery: a
  line inside the managed History/Comments sections or a managed
  frontmatter field is rejected loudly. An anchor miss or ambiguity
  fails the op's verdict with the scored closest lines and the recovery
  action (re-read, or pass a line number).

## Prose replacement (docs AND issues)

- `search_replace` — `{op: "search_replace", anchor, content, anchor_only?}`.
  Replaces the ONE line the unique `anchor` string identifies with
  `content`, atomically, through the versioned snapshot. `anchor` resolves
  exact-first, then through the whitespace/similarity tolerant tier —
  an ambiguous or missing anchor is a loud rejection with the scored
  closest-line suggestions, and approximate matches surface their match
  class (`match_kind`), the `similarity` score, and a `verify the edit`
  hint on the result. The result carries the same verification report as
  every other op (`reparse_ok`, `new_lint_findings`, link counts,
  `version`); default-valued verification fields are omitted as
  described under Result shape below. Runs ALONE in its batch;
  `dry_run` is not supported for it
  — a `dry_run: true` call rejects loudly with the op-0 rejection
  envelope (`{applied: false, ops: [{op: 0, kind: "Update", ok: false,
  reason, suggestion}], version}` carrying the target's current
  version) before anchor resolution and token checks. Protected-range
  guards apply: an anchor inside a
  managed History/Comments section or managed frontmatter is rejected,
  never edited.

  By default the op is token-bound: the call needs a matching
  `expect_version` (an absent token is the typed
  `precondition_required` rejection). The opt-out `anchor_only: true`
  makes the live unique anchor the only freshness carrier when no token
  is supplied — whole-file freshness is knowingly given up for that call
  (only the matched region is replaced), while a SUPPLIED token is still
  enforced and an ambiguous or missing anchor still rejects loudly. The
  anchor-only default stays token-bound; the opt-out applies only when
  the call sets `anchor_only: true`.

## Element listing (docs AND issues)

`elements` reads one view of any doc or issue target; plain Markdown is refused loudly. `map` lists the views the
resolved target serves, each with its section scoping: docs serve
`codeblock`, `details`, `link`, `wikilink`, and `related`; issues
(live or archived) serve `related` and `subtask`. The item views carry
the durable inventory; any other view×entity combination rejects
loudly. `section` (a root-anchored heading path) scopes the
`link`/`wikilink` views only; the other views cover the whole entity
and reject a non-empty section.

The listing takes a `limit`/`offset` window (default 20; `limit: 0`
rejects loudly on every view) and echoes both beside the pre-window
`total`. The window bounds the number of items returned, not the size
of an item: `codeblock` and `details` items carry full content. The
`map` catalogue is windowless: a positive `limit`/`offset` has no
effect on it.

The retired views reject loudly, naming their successor: `comment`
points at the `comments` tool, and `supersedes`/`deps` point at the
`read` tool (`view=meta` for the frontmatter inventory,
`view=neighbors`/`path` for the typed edges).

The single-comment read lives on the comments surface: `comments
{op: show, comment_id}` returns one comment by its id (`c1`, `c2`,
...; a reply is `c1-r1`, `c1-r2`, ...) — a top-level comment with its
reply subtree, or the reply itself. An unknown id rejects loudly
naming the target, the id, and the thread's comment count; selection
addresses the parsed comment list, so ids stay stable across the
stored comment format.

The listed indexes are the ones the write ops address: `codeblock` and
`details` items carry 1-based indexes, line ranges, and byte offsets;
`link`/`wikilink` items are in source order and carry the indexes the
`link_edit`/`link_remove` and `wikilink_edit`/`wikilink_remove` ops
use; `subtask` items carry the 1-based indexes that `issue_update`'s
`subtask` op addresses. Related entries are matched by target (via
`related_remove`), never by index. Every result carries the target's
SHA-256 `version` token — the same token the write boundary compares.

## Relationships (docs AND issues)

- `related_add` — `{issue? , doc?, uri?, label?}`. Exactly one of
  `issue` / `doc` / `uri` is required — the trio rule is enforced at the
  one shared resolver (the CLI grammar and this constructor are the same
  rule). `issue` targets resolve live or closed-archived; deleted issues
  are rejected; self-links (including an issue relating to itself) are
  rejected. `label` defaults to the target doc's title (`doc`) or the
  uri (`uri`). Entry lines: `[[PREFIX-xxxx]]` (issue, alias via
  `label`), `[label](path)` (doc, written in the canonical
  source-relative form — `docs/...` input is accepted and
  canonicalised), `[label](url)` (uri). On docs the `## Related`
  section honors the `doc_sections:` config gate; on issues a history
  entry (`related: <kind> <target>`) is recorded.
- `related_remove` — `{issue?, doc?, uri?}`. Exactly one of the trio;
  removes every matching entry (wikilink targets for `issue`, link uris
  for `doc`/`uri` — a path entry matches in either the vault-root or the
  source-relative form); no match is a no-op. A matching entry is its
  list item: the item's whole line is removed — every link the item
  carries and any trailing annotation go with it. Issues record
  `related: -<kind> <target>` when entries were removed.
- `supersedes_add` — `{target}`. Writes `supersedes: [target]` on the
  source and `superseded_by: [source]` on the target (both ID-based and
  kept in sync). Validated: the target resolves (archive-aware; deleted
  rejected), no self-links, no cycles (the error names the cycle path),
  and ADR chains stay monotonic. Re-adding an existing edge is a no-op.
  Delegated: runs alone; the links seam writes both entities; under
  `dry_run` emits one `NOT-SIMULATED` warning on `warnings`. On issues a
  `supersedes: <id>` history entry is recorded.
- `supersedes_remove` — `{target}`. The target leaves the source's
  `supersedes` and, when it still resolves, the source leaves the
  target's `superseded_by`. No-op when the edge is absent. Delegated:
  runs alone; under `dry_run` emits one `NOT-SIMULATED` warning on
  `warnings`.
- `deps_add` — `{target}`. Writes `blocked_by: [target]` on the source
  and `blocks: [source]` on the target (both ID-based and kept in
  sync). Validated: the target resolves to a live or closed-archived
  issue — docs and deleted issues are rejected loudly (dependency edges
  are issue-to-issue) — and self-edges are rejected; other cycles are
  legal writes (`doctor` flags them). Re-adding an existing edge is a
  no-op. Delegated: runs alone; the links seam writes both entities; under
  `dry_run` emits one `NOT-SIMULATED` warning on `warnings`. On
  issues a `blocked_by: <id>` history entry is recorded (and
  `blocks: <id>` on the target).
- `deps_remove` — `{target}`. The target leaves the source's
  `blocked_by` and, when it still resolves, the source leaves the
  target's `blocks`. No-op when the edge is absent. Delegated: runs
  alone; under `dry_run` emits one `NOT-SIMULATED` warning on
  `warnings`.
- Comment writes are NOT element ops on this tool: append, reply, and
  body replacement travel through the MCP `comments` tool (`op: add` with
  `reply_to?`, `op: update` with a `comment_id` and a new `body`); the CLI
  exposes append/reply as the `doc comment add` / `issue comment add`
  porcelain (body update is MCP-only). The managed `## Comments` span
  stays protected here — a write refusal names the `comments` route.

## Result shape

An edit result omits every field that equals its documented default;
absence means the default. Target paths in element reports (`from`,
`to`, and `details`) and edit warnings are vault-relative `/` paths; see
[Target paths](nask://reference/cli#target-paths) for the exceptions. The fields
that always ride are `target`, `version`, `changed`, the per-op verdicts
(`ops`, omitted only when empty), and the non-default signals below.
Default-valued fields are omitted:

- `text_omitted` when false; `text` is absent when the caller did not
  opt into the resulting document (`text_omitted: true` then reports
  the omission).
- `dry_run` when false; a dry run carries `dry_run: true` and the
  pre-edit snapshot `version`.
- `reparse_ok` when true; `reparse_ok: false` is the anomaly signal.
- `match_kind` when `exact`; tolerant matches emit their class
  (`whitespace` or `similarity`) with `similarity`/`verify_hint`/`verify`
  where applicable.
- `new_lint_findings`, `links_resolved`, and `links_broken` when zero;
  `links_verified` when true (`links_verified: false` is the
  graph-build-failure signal).
- `history_entry` when no history entry was recorded; `ops` and
  `elements` when empty (the two shapes stay distinct: delegated ops
  skip verdict synthesis and carry only `elements`).
- `operation_count` and `kinds` only when they duplicate a non-empty
  `ops` verdict array; both stay emitted for element and delegated
  batches whose `ops` is empty.
- `warnings` when empty, and `warnings[].path` for a warning on the
  edited target itself (a warning on another file stays vault-relative).
  `warnings_truncated` when false; `warnings_count` only when the list
  was truncated (absent means equal to `warnings.len()`).
- `verify`, `elements`, and `advisories` when empty; `similarity` and
  `verify_hint` when absent; `did_heal` when false.

On the CLI, `--json` omits the resulting document text by default and
reports `text_omitted: true`; pass `--include-text` to include it. The
human rendering always prints the resulting text. Under `--dry-run
--json`, the candidate text is opt-in through `--include-text`;
without it the result carries the verdicts, warnings, and version. The
`search_replace` path follows the same `--json` / `--include-text`
policy.

## See also

- [Editing: batches, line surgery, and tokens](nask://guide/editing) — the atomic-edit walkthrough.
- [Nask doc types](nask://reference/doc-types) — the doc model the doc-side ops edit.
- `nask://schema` — the effective doc-type manifest.
