# Editing: batches, line surgery, and tokens

Writes go through the versioned edit surface: read a target, hold its
`version` token, and send one validated batch. This page covers the read
surface's role, the token rules, batch shapes, line surgery, prose
revisions, and the op token rules.

## Read before you write

`read` is the one read surface for any target — doc id/stem/path, issue
id, archived issue id, or a plain Markdown path — switched by its
`view` parameter. `full` is the numbered read: 1-based lines in
full-document coordinates with the SHA-256 `version` token for the next
edit. Text is byte-exact except for capped long lines: the default read
stops at 2,048 lines (`truncated` and `lines_shown` report it;
`--range` or a section slice lifts the cap), a line over 2,000
characters is cut and flagged `text_truncated: true` (`[truncated]` in
the full view), and a document over ~1 MiB carries a soft-size note.
`--mode markdown` returns the uncapped text. `map` is the cheap token
path — the same token in a fraction of the payload (the section map
only, no body lines).
Version-returning target views (`full`, `map`, `slice`, `markdown`, `version`, `meta`, `section`, `table`, `toc`, `links`, `integrity`) serve the target's current token; the mutation's own result carries the new token, so an edit→edit chain needs no forced re-read. The full view matrix is [The read surface:
views and parameters](nask://reference/read).

Read payloads omit defaults: the full read carries no `metrics` object
and no constant `mode` field, an absent `range` is omitted, and each
section-map entry omits `protected` when false and `links` when empty.
Absent means default; the numbered-line contract (`number`, `text`,
`text_truncated`, `terminator`, `section`, `protected`) is unchanged.
The full read shape is documented in [the read surface](nask://reference/read).

## Version tokens

The write boundary compares your `expect_version` token against the
target's current content: a stale token rejects loudly naming the
current one, and any current token works — the token is a freshness
proof, not a capability. When managed content is hidden (a
History/Comments tail or managed frontmatter fields), the payload's
`hidden` manifest names each hidden span and `hidden_hint` points at
the two ways to get it: re-read with `all: true`, or use the comments
tool for the comment thread and the `elements` tool for the other
structured inventories (`view: related`, `view: subtask`).

## Edit batches

`edit` applies a versioned batch of operations to any target:
coordinate splices (insert/update/replace/delete by 1-based line range
or root-anchored section path) and typed element ops — frontmatter,
category, links, wikilinks, sections, tables, items, callouts,
codeblocks, details, lines, related, supersedes, deps.
Ops
validate before any write; a rejected batch is one JSON envelope
(`{"applied": false, "error": ..., "ops": [<per-op verdicts>],
"version": ...}`) naming each failing op by index, token, field, and
expected shape — diagnose, do not retry blind. `dry_run: true`
validates and reports without writing: a changed batch returns the
post-prepare candidate text and the same delta warnings as an apply
(under `conformance.writes: block` a newly introduced finding refuses
the simulation as it refuses the write) under the pre-edit snapshot
version. Delegated ops (`category_set`, the supersedes and deps pairs,
the line trio) are not simulated — each emits one structured
`NOT-SIMULATED` warning (severity `warning`, line/column `0`, fix
`manual`), its `elements` report keeps `op` and `changed: false` with no
details note, and no `ops` verdict is synthesised — and `search_replace`
rejects `dry_run` loudly with the op-0 rejection envelope carrying the
target's current version.

On the CLI, `edit --json` omits the resulting document text by default
and reports `text_omitted: true`; pass `--include-text` to include it,
and the human rendering always prints the resulting text. Under
`--dry-run --json` the candidate text is opt-in through
`--include-text`; without it the result carries the verdicts, warnings,
and pre-edit version. The same policy applies to `--kind
search_replace`. Default-valued result fields are omitted (absent means
default); the full field list is [Result shape](nask://reference/op#result-shape).

The guard is per-op-class: each operation belongs to one class, and the
class fixes the rule. Coordinate splices, index-addressed ops
(`link_edit`/`link_remove`, the codeblock/details edit/remove pair,
`table_insert_column`, index-mode adds), the set/remove family,
`line_replace`, `line_remove`, `section_move`, `section_delete`,
`delete`/`rename`, `supersedes_*`, `deps_add`/`deps_remove`, and
`search_replace` are token-mandatory (an absent token rejects with the
typed `precondition_required` outcome). The append/insert classes
(`item_add`, `callout_add`, `related_add`, `link_add`,
`wikilink_add`, `table_insert_row`, `section_add`, append-mode
`codeblock_add`/`details_add`, and anchored `line_insert`) are
token-optional — without a token the write proceeds safely on its own
bytes, and a supplied token is still enforced, so a stale one rejects
loudly. A line-number-only `line_insert` is token-mandatory. Create
paths, `restore`, `doc import`'s fresh conversion, and the bulk-repair
surfaces (doctor repair, archive compaction, index rebuild) are exempt:
no token applies.

`search_replace` alone carries an explicit anchor-only opt-out:
`anchor_only: true` drops the `expect_version` requirement for that call
— the live unique anchor is the only freshness carrier. Whole-file
freshness is knowingly given up (only the matched region is replaced;
unrelated drift is invisible to the call), a supplied token is still
enforced, and an ambiguous or missing anchor still rejects loudly. The
default stays token-bound; `anchor_only` remains an explicit per-call
opt-in, never an applied mode.

## Line surgery

For single-line changes, prefer the anchor-first pattern: the edit
tool's `line_insert` / `line_replace` / `line_remove` ops address one
line by a unique anchor substring (robust to line drift) or a 1-based
line number. Resolution is loud by design: an anchor matching nothing
errors; an anchor matching several lines errors listing the candidates
(line number plus content) — narrow the anchor or use the line number.
That loud resolution is the recovery path, not a failure mode.

## Prose revisions

Prose revisions use the same edit surface, no special block op:

- **Paragraph rewrite** — a coordinate splice over a 1-based line
  `range` (or an anchor-first `line_replace` when the paragraph is one
  line). `kind: update` (the default) preserves the range's trailing
  line termination; `kind: replace` writes the payload exactly as
  supplied, so a payload that drops or adds the range's trailing
  newline (or changes its line count) changes the following line
  structure — the result carries a warning naming the class and the
  real line-number shift.
- **Section rewrite** — a splice with a `section` selector
  (root-anchored heading path, exactly as the numbered read prints it).
  The selected range starts at the section heading and runs through the
  section end, and the payload is written exactly, so include the
  section's heading and end it with the blank separator that follows
  the section.
- **Whole issue description** — `nask issue update <id> --body-file <file> --allow-replace --expect-version <token>`
  replaces the full `## Description` and records the body update in
  history.

Protected surfaces reject all of them: the managed frontmatter fields (identity, auto, and schema-declared fields — custom fields are ordinary editable frontmatter), `## History`, `## Comments`, `## Related`, and an issue's `## Subtasks` — mutate managed content through the element ops instead. An issue's `## Description` is unprotected prose; once a History entry folds into the `<details>` tail, a section splice there rejects — use a range splice or `--body-file --allow-replace` for issue prose. (On a freshly created issue the bare `## History` heading is not yet guarded: a section splice into it succeeds until the first history entry folds.)

The payload key is per op family, identical on both transports: coordinate splices carry `text` (the `{"kind", "range"|"section", "text"}` elements on the CLI `--batch` flag and the MCP `operations` array), while each element op names its own typed fields (for example `content` on `section_add`, `value`/`string` on `frontmatter_set`, `item` on `item_add`; the wire shape of every op is in the reference).

## Comments

Comments are threaded, append-only records in a managed `## Comments`
section (a doc body section or an issue's struct-threaded comments).
The comments tool is the one surface for them on both entities: `op:
list` enumerates the thread, `op: show` with a `comment_id` returns one
comment verbatim (a top-level comment with its reply subtree, or a
reply on its own — reach this path directly instead of enumerating to
find one), `op: add` appends a comment (with `reply_to` for a reply
nested one level deep), and `op: update` with a `comment_id` and a new
`body` replaces an existing comment's text. Ids are `c1`, `c2`, ...;
replies are `c1-r1`, `c1-r2`, .... The CLI keeps `nask doc comment` /
`nask issue comment` porcelain for `list`, `show`, and `add` over the
same core seam; `update` is wire-only. The comments tool is the family's
only door: `edit` carries no comment-write element ops.

## Rename or move a document

`doc_rename` moves a doc to a new destination and updates every inbound
wikilink and markdown link it can relocate. Pass exactly one of
`new_stem` / `--new-stem` or `path` / `--path`. With `new_stem` the
document keeps its place: a docs-tree document lands in its type's
directory, preserving the sub-path it already occupies beneath that
directory, and a document outside its type's directory moves into it. A
research-note that moves into its type's directory lands under the
`category` its frontmatter names; with no `category` it lands at the
directory root and the result carries a warning suggesting the field. An
ADR's name is `ADR-NNNN-<stem>` — the stem supplies the slug and the
number is the document's own, or the next free one when it claims none.
A registered file with `new_stem` stays in its current parent and its
register key is rewritten.

With `path` the destination is the named vault-root-relative `.md` file,
verbatim and never silently re-homed. A destination may not cross the
content-root boundary: a registered file cannot be moved into the docs
tree and a docs-tree document cannot be moved onto a register key. The
refusal names both routes and the three remedies: `doc unmanage`, `git mv`,
or `doc import`. A registered destination must satisfy the register entry
rules: the leaf is absent, its ancestors are real directories, it is not a
symlink, gitignored, in storage or the issues tree, has no case-variant
leaf, its key is not declared, and the move is not case-only. For a
registered file explicit `path` is the only way to move it to another
directory; the same transaction replaces the register key. An explicit
ADR path must carry the document's own `ADR-NNNN-` marker; a new marker
becomes the claim and another document's marker is refused by name.

The caller's version is validated before any change, and each inbound
file is version-checked independently: a stale inbound-link file blocks
the rename with no inbound file written, and the doc stays at its original
path. The new stem must be a safe slug (lowercase alphanumerics and
hyphens, no leading dot, no path separators, no ADR number prefix); a
destination equal to the document's current path is a no-op
(`changed: false`). Resolution is by exact path, so an unrelated sibling
with the same stem is untouched.

Result paths reported by the edit, rename, import, archive, delete, and
restore surfaces are vault-relative `/` paths; see
[Target paths](nask://reference/cli#target-paths) for the exceptions.

Every reference keeps the identity it already uses: a wikilink naming the
document by its id is left byte-identical, one naming it by path is
re-qualified to the new path, and one naming it by stem takes the new
stem — the choice is made from how the reference resolves, never from how
it is spelled. The moved document's own references are rewritten with it.

Before its first write the rename accounts for every file the move must
update, and proves every reference it rewrites resolves after the move. A
file it cannot complete — moved or edited while the rename was preparing,
carrying no reference it can find, or holding one that would land
ambiguous or dangling — stops the rename before any byte is written and
names the file. The moving document's own body is proved the same way: a
markdown destination that resolves to nothing before the move but would
resolve to a file after it stops the move before its first write.

The multi-file operation is not atomic. It rewrites the inbound files and
then moves the document, so an I/O failure or a crash between the two
leaves the document at its previous path with its references already
pointing at the new one; re-running the same rename completes it. For a
registered file the register rewrite follows the move and takes the config
lock last: the new key is set first and the old key removed second, so a
crash leaves a stale entry that `nask vault doctor` reports rather than a
file with no entry. A move that fails after its first write reports that
state as a partial move — both paths, the phases that completed
(including `register_set` and `register_removed` at their commit points),
and the version token to retry with — and never as a rejection that claims
nothing was written. A reference inside a managed `## History` or
`## Comments` span is never rewritten. If the move would have changed it —
a rename, or a path-spelled reference in a category move — it is left as
written and the report names the file. A reference the move leaves valid
is not reported.

## Repair links after a manual move

If a file was moved outside nask (with `git mv` or a shell move), its old
path is gone while inbound links still name it. `nask doc repair-links
--moved-from <OLD> --moved-to <NEW>` plans and applies those repairs: it
matches dead Markdown and wikilink references naming the vanished old path
against the shared link grammar without requiring the old file to exist.
It prints the plan before applying, writes nothing with `--dry-run`,
preserves id-form wikilinks, never re-anchors forward links, skips
archived records and leaves protected `## History`/`## Comments` spans as
written. The verb is CLI-only (there is no MCP tool) and runs without an
expect-version token; each rewritten source is CAS-checked against its own
current bytes before the write.

## Delete and restore

`delete` soft-deletes a doc or issue into trash: a doc moves to the vault's trash directory (`docs/.trash/`), an issue compacts into the trash archive (`issues/.archive/trash.jsonl`), and `restore` returns the content unchanged. An issue restores to its recorded status directory; a doc restores to the docs-tree root (`docs/<stem>.md`) — restore takes the id or original stem, not a path — so a document deleted from a subdirectory keeps its bytes but loses its original placement and may carry a PLACEMENT warning. Plain Markdown and
already-archived targets are rejected loudly; only docs and issues can
be soft-deleted. Delete is token-mandatory (an omitted `expect_version`
is the typed `precondition_required` outcome); restore takes no token
because it reverses an already-tokened delete and trash records are
immutable snapshots.

## See also

- [The read surface: views and parameters](nask://reference/read) — the
  read side of the contract.
- [Unified edit — element-op reference](nask://reference/op) — every op's
  wire shape.
- [Docs: types, templates, and conformance](nask://guide/docs) — the document
  workflow around edits.
- [Troubleshooting and recovery](nask://guide/troubleshooting) — stale tokens and
  anchors.
