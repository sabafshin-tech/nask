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
[Configuring doc types](nask://config/doc-types). Each type has a
template skeleton under `.nask/templates/docs/<type>/<type>.md`; user
templates shadow the built-ins at the same path.

## Create from a template

`doc_create` renders the type's template skeleton. When a template
exists, follow the template structure exactly: keep every frontmatter
field and body section the skeleton defines, fill the placeholders
instead of deleting them, and keep `## Related` as the final section.
The created document is checked against the type's manifest, and
conformance findings come back in the create result.

## The conformance loop

Create → fill → `validate` → fix findings → re-validate clean.

Findings classes: a missing required section (SECTIONS), a frontmatter
type mismatch (FRONTMATTER and the schema check), link rules (RELATED —
`issues/...` path refs and non-http(s) doc links), and the supersede
graph checks. `vault doctor fix` backfills missing required sections
from the template skeleton — the recovery when a document is created
dirty or edited by hand. The conformance severities and the section
toggles are configured on [Configuring conformance, sections, and
lint](nask://config/conformance).

## Auto-managed sections

`## History` (append-only RFC3339 bullets on create and update),
`## Related` (the related-links grammar), and `## Comments` (threaded:
one heading per comment with a visible attribution line and a verbatim
markdown body) are tool-managed and protected: editing or removing
managed content, or the managed frontmatter fields (`id`, `type`,
`title`, `created`, `updated`), rejects loudly. Mutate them through the
element ops (`related_add`, ...) or the `comments` tool for the
`## Comments` thread. The auto
`## Table of Contents` and decimal heading numbering are per-type
opt-in toggles under `doc_sections:`.

## Research notes and categories

A research-note's `category` frontmatter matches its
`docs/research/<category>/` subdirectory; changing the category is the
`category_set` element op, which moves the file and runs as a solo op.

## Import

`doc_import` converts foreign Markdown under `docs/` into nask docs in
place: the auto fields are added, every existing frontmatter key is
preserved, and the body stays byte-for-byte — no section backfill by
default. `skeleton_only: true` backfills the missing required sections
as bare headings (never template placeholder prose; the added sections
are listed in `sections_added`), and `raw: true` imports the file as
the shape-free `raw` caliber instead — no required sections, title
optional, no backfill; a declared type of another name is preserved
verbatim as `original_type`.

Partial or unknown frontmatter falls back gracefully: a file with no
type (or an unknown type) imports as the schema's default type, and an
unknown declared type is preserved in `original_type`. A research-note
with a type but no category lands in the default category (`projects`)
without moving the file — relocate it with the `category_set` element
op. Imported docs validate clean (FRONTMATTER and schema) but may
carry SECTIONS findings until the sections are backfilled or added.
Each path is independent: a failing file reports `outcome: error` in
its own result while the other paths still convert, and re-importing a
conformant doc is a no-op (`outcome: already_doc`).

### Files that stay where they are

A path outside the docs tree and outside the issues tree is not copied
and not rewritten: `doc_import` records it in `managed_paths:` in
`.nask/nask.yaml` and leaves every byte of the file as it is. The
result reports the route the file took — `frontmatter` inside the docs
tree, `register` outside it, with the declared type. A hidden path such
as `.github/SECURITY.md` is allowed: it is named, never walked, so no
default walk starts managing it.

This release manages in-place files as `raw` only. Asking for another
type is refused, naming both remedies: declare `raw`, or keep the
document in the docs tree. Re-importing the same path as `raw` is a
no-op (`already_managed`).

An in-place file is a document like any other afterwards: `read`,
`list`, body edits, and validating or linting it by explicit path serve
it — `nask vault validate README.md` checks `README.md`. The whole-vault
`validate` and `lint` runs cover the docs tree and the issues tree, and
never a registered path: they walk those two trees and no other. A
`search` does not reach the file at all — the index covers the docs and
issues trees, so neither a text query nor a `path:` filter can name it.
An explicit `validate` or `lint` path is the one way to ask the tooling
about the file.

The writes that would give it nask metadata are refused, because the
register entry is its identity: frontmatter edits, delete and restore,
comment writes, rename and category moves. Its `## History`,
`## Comments` and `## Related` headings are ordinary authored prose.

An entry whose file name (without `.md`) matches a docs-tree document
at any depth, another register entry, an issue id, or a docs-tree
document's frontmatter id is admitted, and the result names the
consequence: the bare name is ambiguous, or it resolves the issue
citation. Every candidate is listed with the path spelling that names
it alone — `./README.md` for the in-place file, `docs/guides/README.md`
for the docs-tree document, the id for an issue, and the document's own
path for a frontmatter id. `nask doc unmanage <path>` removes the entry
and leaves the file as it is.

## See also

- [Overview: the vault, docs, and issues](nask://guide/overview) — where docs sit.
- [Editing: batches, line surgery, and tokens](nask://guide/editing) — writing
  safely.
- [Nask doc types](nask://reference/doc-types) — the built-in catalog.
- [Validation, lint, and doctor](nask://guide/validation) — the finding loop.
- [Configuring conformance, sections, and lint](nask://config/conformance)
  — severities and toggles.
