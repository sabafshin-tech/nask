# Nask doc types

The doc-type manifest is the conformance contract for docs: every doc
declares a `type`, and the manifest declares which frontmatter fields
and body sections that type requires. This document is the static
reference to the built-in manifest and the override model, so agents
and humans can look the vocabulary up without re-reading tool
descriptions. The EFFECTIVE manifest of a vault (built-in plus any
`nask.yaml` `doc_types:` overrides applied) is `nask://schema` — the
resource computed from the config; this page is the static reference.

## Shape of a doc type

Each doc type declares:

- **Fields** — frontmatter keys with a kind: `mandatory` (create and
  validate reject the doc without it), `optional`, or `custom` (free
  form). A `field_type` (`string` | `int` | `bool` | `list` | `map`)
  optionally constrains the value (the FRONTMATTER lint rule enforces
  it).
- **Sections** — the body skeleton: `name`, `level`, and
  `kind` (`required` | `optional` | `repeatable`), with an optional
  `pattern` for repeatable blocks. `min`/`max` bound repeatables.
- **Auto fields** — `id`, `created`, and `updated` are injected and
  maintained by the tool on every declared type; they are reserved and
  never declared in the manifest. `title` is mandatory for the built-in
  types (override-able to `optional` for hand-written docs).

A type may declare NO sections (the shape-free caliber): the SECTIONS
rule then has nothing to check and `vault doctor fix` has nothing to
backfill. See the `raw` type below.

Every bundled doc format ships a matching template: `doc create --type
<type>` renders `.nask`-bundled template skeletons (or a user shadow)
so conformant docs are one command away.

## Built-in types

### Knowledge base

`doc` (the general default), `decision`, `decision-log`,
`decision-brief`, `meeting`, `journal`, `glossary`, `faq`, `tutorial`,
`onboarding`, `runbook`, `readme`, `readme-internal`, `readme-library`,
`readme-cli`, `readme-service`, `readme-monorepo`, `session-note`.

### Architecture and engineering

`adr` (architecture decision records, auto-numbered
`docs/adr/ADR-NNNN-*`), `architecture`, `design-doc`,
`design-doc-web-app`, `design-doc-mobile-app`, `design-doc-desktop-app`,
`design-doc-universal-app`, `api-reference`, `spec-spec-kit`,
`spec-openspec`, `design`, `migration-guide`.

### Research

`research-brief`, `research-note` (category-scoped: research-notes live
at `docs/research/<category>/` with a `category` frontmatter matching
the subdir — `projects` by default), `experiment-report`,
`protocol`.

### Planning

`plan`, `plan-sprint`, `plan-release`, `prd`, `postmortem`,
`postmortem-lite`, `incident-report`.

### Community and governance

`changelog`, `contributing-guide`, `code-of-conduct`,
`security-policy`, `vulnerability-advisory`, `bug-report`,
`agents`.

### Shape-free caliber

`raw` — the lightweight management path for arbitrary documents that
are NOT template-shaped (a repo's README class of files): no required
sections, `title` optional, no backfill, no invented structure. Import
with `nask doc import --raw <path>`; a declared `type` of another name
is preserved verbatim as `original_type`. The invariant layer still
applies (`type` + the auto fields), so the doc validates — it is simply
not judged against a body skeleton.

The `issue` type is deliberately NOT a doc type: the tracker owns
issues, and issue files validate against the built-in issue spec
(`issue_fields:` extends it; see `nask config schema --print`).

## Placement

The five groups above are the docs-tree placement taxonomy: every
template-shaped type belongs to one family, and a type's directory
under `docs/` follows its family. (`raw`, the shape-free caliber, sits
outside the families.)

Two types keep their established homes:

- `adr` — `docs/adr/`, with `ADR-NNNN` numbering welded.
- `research-note` — `docs/research/<category>/`, the welded category
  mechanism: the frontmatter `category` matches the subdirectory.

Templates are a separate tree with their own layout: templates group by
shape/variant proximity (`templates/docs/<type>/<type>.md`), while docs
group by reader job. The two layouts are deliberately not unified.

## Overrides (`nask.yaml`)

The effective manifest is the built-in manifest with the `nask.yaml`
overrides applied — shallow replacement by identity:

- `doc_types.<type>` REPLACES the built-in entry for that type
  wholesale (fields AND sections — no deep merge). A name the built-in
  manifest does not declare REGISTERS A NEW DOC TYPE; creating docs of
  it then requires a matching template at
  `.nask/templates/docs/<type>/<type>.md` (or an explicit
  `--body-file`).
- `disabled_templates:` turns off named built-in templates (a user
  shadow of the same name still wins — the shadow is a separate,
  user-owned file).
- `kind: auto` is rejected loudly on user-declared fields: nothing
  maintains user-declared auto fields. The reserved auto names
  (`id`/`created`/`updated`) are exempt — they ARE tool-maintained.

Malformed manifests error loudly at config load, naming the type and
the problem (unknown `kind` or manifest key, heading level outside
1-6, `min` > `max`, an uncompilable `pattern`).

## Where the manifest is enforced

`doc create`, `doc import`, `validate`, `lint` (SECTIONS/FRONTMATTER),
`vault doctor`, and the `nask://schema` resource all read the same effective
manifest — there is one conformance contract, and `nask config schema
--print` emits the editor schema for the `nask.yaml` config surface
itself.

## Import and repair semantics (no template prose)

`doc import` preserves the body byte-for-byte by default;
`--skeleton-only` backfills the missing required sections as bare
HEADINGS — never the template's placeholder prose. `nask vault doctor fix`
backfills the same skeleton-only shape, and `nask vault doctor fix
--skeleton-only` additionally normalizes existing sections to
skeleton-only: template-verbatim placeholder content is stripped
(heading kept, any user content below it untouched), while the managed
sections (`## Related`, `## History`, `## Comments`) are never touched.
Blank-type creates (`doc create`) still render the full template,
unchanged.

## See also

- [Configuring doc types](../config/doc-types.md) — the override model.
- [Nask vault guide](../guide/README.md) — the doc workflow and conformance loop.
- `nask://schema` — the effective manifest for this vault.
