# Docs: types, templates, and conformance

Documents are typed Markdown: YAML frontmatter plus a body, validated
against the type's manifest. This page covers creating documents from
templates, following the conformance loop to a clean state, the
auto-managed sections, research-note categories, and importing foreign
Markdown.

## Doc types and templates

A document declares its type in frontmatter (`doc`, `adr`,
`research-note`, ...). The built-in catalog and the `doc_types:`
override model are in [Nask doc types](nask://reference/doc-types) and
[Configuring doc types](nask://config/doc-types). Each built-in doc
type's template skeleton ships in the binary; a custom `doc_types:`
type has none until you supply
`.nask/templates/docs/<type>/<type>.md` or pass a body override
(`--body-file`). A user template at
`.nask/templates/docs/<type>/<type>.md` shadows the built-in of the
same name; [Configuring templates](nask://config/templates) documents
the layout and pairing rule.

## Create from a template

`doc_create` renders the type's template skeleton. When a template
exists, follow the template structure exactly: keep every frontmatter
field and body section the skeleton defines, fill the placeholders
instead of deleting them, and keep `## Related` as the final section.
The created document is checked against the type's manifest, and
conformance findings come back in the create result.

## Create at a destination

`doc create` takes an optional `--path` (the MCP `path`), read as one
vault-root-relative value — never relative to the current directory, never
absolute. A value ending in `.md` names the file; a value ending in `/`
names the directory, and the file name derives from the title as usual. `./`
names the vault root. The value is taken literally: nask does not trim it
and does not probe the filesystem to decide what the caller meant. Anything
else is refused — a value that is empty, absolute, carries `..`, a
backslash, a control character, a component ending in a dot or a space, an
ASCII drive prefix, or a component that differs only by ASCII case from an
existing one. Omitting the destination lands the document at the type's
place in the docs tree.

Where the destination sits decides how the document is stored, exactly as
import decides it for an existing file:

- **Inside the docs tree** — a nask doc: frontmatter, the type's template,
  and no register entry.
- **Outside both content roots** — a registered file: the body rendered
  from the type's template, no frontmatter, and a `managed_paths:` entry
  recording the path and the declared type. The file is written first and
  the entry second, so a failure between them leaves an unmanaged file —
  the harmless state, which `doc import` adopts on the next run — never an
  entry naming a file that does not exist. The type must be satisfiable
  by the derived `{type, title}` field set, so a type declaring a
  mandatory field outside it is refused before anything is written.

```sh
nask doc create --type raw --title "Agent guide" --path AGENTS.md
nask doc create --type raw --title "Pull request" --path .github/PULL_REQUEST_TEMPLATE.md
nask doc create --type doc --title "Plan" --path docs/guides/PLAN.md
```

A destination that already exists, is a symlink (a dangling one included),
is already registered, sits in the issues tree or nask's storage set, is
gitignored, or differs only by ASCII case from an existing entry — a
directory component, a file already at the leaf, or a registered key — is
refused before any byte is written. Both routes walk every component of the
destination — the selected one, not a spelling that resolves elsewhere: a
symlinked component, a storage-set component, and an ancestor that is not a
directory are refused by name instead of failing on the write. Inside the
docs tree a hidden component is refused as well: that tree's content walk
never lists a dot-name, so the document would exist without being content —
reachable only by typing its exact path. Outside both content roots a hidden
path is allowed, because a registered path is named explicitly and never
walked. A registered file is typed: the create declares the requested type,
and the type's mandatory fields must lie within the derived `{type, title}`
set. A registered file has no frontmatter for `--field` values to land in —
or for `--category`, which needs frontmatter too.

Two types carry their own identity rules. An ADR keeps one number space
across the docs tree: a named destination spells `ADR-NNNN` in its file name,
an optional `-slug` may follow, and the number is unique — by file name and
by frontmatter — wherever the file sits under `docs/`. A directory
destination, or none at all, derives the next free number and names the file
after the title. The default destination is `docs/adr/`; a named destination
elsewhere in the docs tree is allowed and its number still counts, because
placement is a conformance question and the create never gates on it.
An import differs on both counts: it takes the name from the file's own
stem and adopts the number the document already carries. A
research note's destination names the category by its directory:
`docs/research/<category>/`, which must agree with `--category` when both are
given.

The body is rendered from the type's template with the create's context.
The register route (outside both content roots) runs a preflight that
refuses before any byte: a type whose mandatory fields or required
sections cannot exist in a frontmatter-free file, naming the field or
section and both ways out, and a body carrying its own frontmatter
block, because the register route persists the body alone. The
docs-tree route does not apply that preflight: it accepts a body
carrying its own frontmatter block and reports conformance findings
through the normal loop.

A created file may share its stem with a docs-tree document at any depth, a
registered path, a live issue id, an archived issue id, or a document whose
frontmatter id is the stem. The create succeeds on both routes and its
result reports the consequence: the ambiguous bare spelling, every candidate
with its class, and the spelling that names each one alone — the same report
an import gives.

## The conformance loop

Create → fill → `validate` → fix findings → re-validate clean.

Findings classes: a missing required section (SECTIONS), a frontmatter
type mismatch (FRONTMATTER and the schema check), link rules (`RELATED`
for a `## Related` section with no links — comment-only placeholder
scaffolds are exempt; `RELISSUE` for `issues/...` path refs; `RELTARGET`
for non-canonical or unresolved Related Markdown links — `http(s)://`
and `#anchor` URIs are skipped, and the canonical source-relative form
is clean), and the supersede graph checks (including `SUPERSEDE-ADR`: a
superseding ADR must carry a higher number than the ADR it supersedes).
`nask vault doctor fix` backfills missing required sections from the
template skeleton — the recovery when a document is created dirty or
edited by hand. The conformance severities and the section toggles are
configured on [Configuring conformance, sections, and lint](nask://config/conformance).

## Auto-managed sections

`## History` (append-only RFC3339 bullets on create and update),
`## Related` (the related-links grammar), and `## Comments` (threaded:
one heading per comment with a visible attribution line and a verbatim
markdown body) are tool-managed and protected: editing managed content or the managed frontmatter fields (the auto/identity fields `id`, `created`, `updated`, plus schema-declared fields such as `type`, `title`, and `status`) rejects loudly. `doc frontmatter remove` rejects managed keys too — the reserved `id`, `type`, `title`, `created`, and `updated` names and schema-declared fields such as `status` — while custom fields stay removable. (A freshly created issue's still-empty `## History` heading can likewise be overwritten by a section splice until the first history entry folds.) Mutate them through the element ops (`related_add`, ...) or the `comments` tool for the `## Comments` thread. The auto
`## Table of Contents` and decimal heading numbering are per-type
opt-in toggles under `doc_sections:`.

## Research notes and categories

A research-note belongs under its category directory, `docs/research/<category>/`; create, rename, `category_set`, and the doctor placement repair place it there (import relocates only to `docs/research/`, and validation does not check the match). Changing the category is the `category_set` element op, which moves the file and runs as a solo op.

## Import

`doc_import` converts foreign Markdown under `docs/` into nask docs: the auto fields are added, every existing frontmatter key is preserved, and the body is preserved byte-for-byte except its trailing whitespace, which is normalised to a single newline — no section backfill by default. A source that declares a `type` but fails the fixed-field check —
non-empty `type`, `title` when the declared type requires it, or an
auto field (`id`, `created`, `updated`) — is treated as an existing
nask doc and needs `--expect-version <token>` for its current bytes,
`--dry-run` included. A file missing only a schema-declared mandatory
field classifies as `AlreadyNote` and needs no token, and a foreign
file with no `type` frontmatter needs no token. A converted doc whose type has a placement directory is
relocated under that directory, and its inbound links are rewritten; a
file already beneath its directory is converted in place.
`skeleton_only: true` backfills the missing required sections
as bare headings (never template placeholder prose; the added sections
are listed in `sections_added`), and `raw: true` imports the file as
the shape-free `raw` caliber instead — no required sections, title
optional, no backfill; a declared type of another name is preserved
verbatim as `original_type`.

Partial or unknown frontmatter falls back gracefully: a file with no
type (or an unknown type) imports as the schema's default type, and an
unknown declared type is preserved in `original_type`. A research-note with a type but no `category` gets the default category (`projects`) in its frontmatter, and the import moves the file to the type's placement directory (`docs/research/`); `nask vault doctor fix` or `category_set` then moves it under `docs/research/projects/`. Changing the category is the `category_set` element op. Imported docs validate clean (FRONTMATTER and schema) but may
carry SECTIONS findings until the sections are backfilled or added.

Every result reports the path the file lives at **after** the call: the
placement destination when the import moved the file, the unchanged path
when it did not. A move is reported too (`relocated_from`), and a
`--dry-run` reports the destination the move would use, without writing.
Each path is independent: a failing file reports `outcome: error` in its
own result while the other paths still convert.

An already-conformant doc is never converted again (`outcome:
already_doc`), but it is still placed: a conformant doc sitting outside
its type's placement directory is moved under it through the same locked
transaction, and a doc already beneath its directory is left byte-for-
byte. A destination already holding a file refuses the import before
anything is written, so a second run answers the same way until the
collision is resolved. An `already_doc` result also names the directory
the type belongs under (`expected_base`).

An ADR's number travels with the document. A source that names a number,
in its file name or in its `adr` field, keeps it, whether or not the
number follows the vault's own sequence; a source that names none takes
the next free number. The destination keeps the document's own stem and
gains the `ADR-NNNN-` prefix, so an import never renames a document
further than the number requires, and the number is written in the
document's frontmatter as well as in its address. A number another
document already claims refuses the import before anything is written:
give the incoming document a number no other document claims, then
import it again. Two claims in one source that disagree refuse the
import as well. Numbers are unique and never reused; they are not
necessarily consecutive.

### Files that stay where they are

A path outside the docs tree, outside the issues tree, and outside
nask's storage set is not copied and not rewritten: `doc_import`
records it in `managed_paths:` in `.nask/nask.yaml` and leaves every
byte of the file as it is. A storage path is refused, never registered.
`doc create --path` writes such a file too: the body comes from the
type's template and the entry records the path. The
result reports the route the file took — `frontmatter` inside the docs
tree, `register` outside it, with the declared type. A hidden path such
as `.github/SECURITY.md` is allowed: it is named, never walked, so no
default walk starts managing it.

The declared type is the document's type. It is any doc type the schema
declares — a built-in or a `doc_types:` registration — and it is validated
like any doc type: field conformance against exactly `{type, title}` (the
type from the register, the title from the first body heading and then the
file stem; never the file's own frontmatter) and section conformance
against the type's section manifest. A type whose manifest declares a
mandatory field outside `{type, title}` is an honest refusal at validation
(`missing mandatory field: owner`), and `doc create --path` refuses it
before writing anything, naming the field and both remedies: create the
document in the docs tree, or choose a type without that field. `raw`
remains the default when `--type` is omitted: no required sections, title
optional. Re-importing the same path with the same type is a no-op
(`already_managed`); re-importing with a different type updates the
register entry's declared type (`updated`) and leaves the file
byte-identical. A declared type absent from the schema is a finding naming
the type; the file keeps rendering, and validation reports the unknown type
rather than falling back. Templated section names — such as the `readme`
default's `What {{ title }} is` — resolve against the derived title.

An in-place file is a document like any other afterwards. `read`, `list`,
body edits, and graph and index views serve it; its register entry carries
the declared type, and the bare name, `.md` spelling, and path spelling
resolve to the same target. Whole-vault `validate` and `lint` cover the
docs tree, the issues tree, and every resolvable registered file, and
report a stale register entry whose file is missing as a finding; a scoped
call stays scoped to the paths it names. `vault info` counts a resolvable
registered file in its document total and reports the register share as
`managed_doc_count`. `vault overview` includes the file in its document
total and type counts and breaks the total out by source — `frontmatter`
for docs-tree documents and `register` for registered files; unimported
plain Markdown under the docs tree stays a separate count. A stale entry is
reported as a finding and never counted as a document.

The writes that would give it nask metadata are refused, because the
register entry is its identity: frontmatter edits, delete and restore,
comment writes and category moves. A registered file has no comment
thread of its own: the comment read operations return an empty thread, and
comment writes are refused, so a handwritten `## Comments` heading is
ordinary authored prose, as are `## History` and `## Related`. A rename is
served: the file moves and the register key is rewritten in one
transaction — the new key is set with the same declared type, then the old
key removed, under one config lock. An interrupted rewrite leaves a stale
key that `nask vault doctor` reports. A rename may not cross the
content-root boundary: a registered file's destination must stay on the
register route, and a docs-tree file's destination on the frontmatter
route. There is no `doc group set` command to relocate a registered
file. A registered file's displayed title prefers a `title` key in
whatever frontmatter the file already carries, then its first heading,
then the stem; a stale frontmatter `title` therefore wins over the
register entry stem. Whole-vault formatting walks the docs and issues
trees only, so formatting a registered file requires naming its path
explicitly.

An entry whose file name (without `.md`) matches a docs-tree document
at any depth, another register entry, an issue id, or a docs-tree
document's frontmatter id is admitted, and the result names the
consequence: the bare name is ambiguous, or it resolves the issue
citation. Every candidate is listed with the path spelling that names
it alone — `./README.md` for the in-place file, `docs/guides/README.md`
for the docs-tree document, the id for an issue, and the document's own
path for a frontmatter id. `nask doc unmanage <path>` removes the entry
and leaves the file as it is.

`nask vault doctor` reports the register against the tree in its
`managed` area and repairs it by rewriting `.nask/nask.yaml` only — a
doctor repair never changes a registered file's bytes. A stale entry (the
file was deleted or moved) and a gitignored path lose their entry on
`nask vault doctor fix`, reported by path; a moved file is re-imported
with `nask doc import <new-path> --type <type>` (the finding names the
declared type). A key whose spelling differs
from the on-disk name only by ASCII case is rewritten to the on-disk
spelling when the key's exact path exists, and is reported without a
rewrite when only a case variant exists — the entry is stale then. A
registered file carrying its own frontmatter block at byte 0, a directory
or non-directory ancestor at the key, a symlinked component, and a
declared type the schema does not know are report-only findings: the
unknown type is reported while the file keeps rendering and validation
reports the unknown type. A registered path inside a content root is a
fatal configuration error and the vault does not open.

## See also

- [Overview: the vault, docs, and issues](nask://guide/overview) — where docs sit.
- [Editing: batches, line surgery, and tokens](nask://guide/editing) — writing
  safely.
- [Nask doc types](nask://reference/doc-types) — the built-in catalog.
- [Validation, lint, and doctor](nask://guide/validation) — the finding loop.
- [Configuring conformance, sections, and lint](nask://config/conformance)
  — severities and toggles.
