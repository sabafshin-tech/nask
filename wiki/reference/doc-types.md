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
  `pattern` for any section kind (a regex authoritative over `name` when
  set). `min`/`max` bound repeatables.
- **Auto fields** — `id`, `created`, and `updated` are injected and
  maintained by the tool on every declared type; they are reserved and
  never declared in the manifest. `title` is mandatory for the built-in
  types except `raw`, where it is optional (and override-able to `optional`
  for hand-written docs).

### Templated section names

A section `name` is a minijinja template interpolated per document at
the conformance boundary. Exactly one variable is legal: `title` — any
other variable is refused at load, naming `{title}` as the legal set.
A name with no template syntax renders to itself byte for byte, so one
schema carries both static and templated names with no flag or version.
`pattern` is never interpolated, and declaring a `pattern` beside a
templated `name` is refused at load: a section has one matching
mechanism.

The resolution source is the document's own title: the frontmatter
`title` field for a docs-tree document. The two sides of the comparison
are normalised as separate steps. The rendered declaration is Markdown
source: it is trimmed and its whitespace and newlines are collapsed to a
single line, then its inline Markdown is stripped for comparison. A
parsed heading title is already plain text (inline markup stripped by
the heading parser), so only its whitespace is collapsed; it is never
re-parsed as Markdown, which would corrupt literal Markdown from inline
code spans or escapes. The two results are then compared
case-insensitively. `title: "**acme**"` renders `What **acme** is` and
matches a heading parsed as `What acme is`; an inline-code title such as
``Using `__init__` method`` keeps `__init__` literally and matches the
heading ``## What Using `__init__` method is``; a title containing a
newline still yields a single-line heading.

An unresolved templated declaration — the document has no title, the
title is empty, the render is empty, or the template fails — is one
`SECTIONS` finding at the configured `sections` severity, naming the
declaration and the reason (for example `section "What {{ title }} is"
cannot be resolved: the document has no title`). It is never a fallback
to the literal declaration, and the declaration is not additionally
reported as a missing section. Under `strict`, extra-section findings at
that declaration's level are suppressed while resolved levels keep
normal strict checking. `nask vault doctor fix` and skeleton backfill
skip an unresolved document and state the reason; a resolvable templated
required section backfills its concrete single-line heading in
declaration order.

Document surfaces show the concrete heading: the section map and edit
addresses use the document's parsed headings, so a caller writes
`What acme is`, never the declaration. Schema surfaces — `nask://schema`
and this reference — show the declaration unresolved.

A type may declare NO sections (the shape-free caliber): the SECTIONS
rule then has nothing to check and `nask vault doctor fix` has nothing
to backfill. See the `raw` type below.

Every built-in doc format ships a matching template compiled into the
binary: `doc create --type <type>` renders the built-in skeleton (or a
user template at `.nask/templates/docs/<type>/<type>.md` that shadows
it), so conformant docs are one command away.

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
`security-policy`, `vulnerability-advisory`, `agents`.

### Shape-free caliber

`raw` — the lightweight management path for arbitrary documents that
are NOT template-shaped (a repo's README class of files): no required
sections, `title` optional, no backfill, no invented structure. Import
with `nask doc import --raw <path>`; a declared `type` of another name
is preserved verbatim as `original_type`. `validate` does not enforce
the invariant layer (`type` + the auto fields); the doc is simply not
judged against a body skeleton.

The `issue` type is deliberately NOT a doc type: the tracker owns
issues, and issue files validate against the built-in issue spec
(`issue_fields:` extends it; see `nask config schema --print`). In a
nask vault, bug reports are `bug` issues (there is no `bug-report` doc
type; the bundled issue template is `bug`).

## Placement

Four of the groups above are the docs-tree placement families:
knowledge base → `docs/knowledge/`, architecture and engineering →
`docs/engineering/`, research → `docs/research/`, and planning →
`docs/planning/`. `raw`, the shape-free caliber, sits outside the
families.

Two types keep their established homes:

- `adr` — `docs/adr/`, with `ADR-NNNN` numbering welded; the one
  architecture-and-engineering type outside `docs/engineering/`.
- `research-note` — `docs/research/<category>/`, the welded category
  mechanism: the frontmatter `category` matches the subdirectory.

The community and governance types (`changelog`, `contributing-guide`,
`code-of-conduct`, `security-policy`, `agents`,
`vulnerability-advisory`) are register types with no placement
directory of their own: a consumer fixes the location of `changelog`
(`CHANGELOG.md`), `contributing-guide` (`.github/CONTRIBUTING.md`,
`CONTRIBUTING.md`, or `<docs-root>/CONTRIBUTING.md`), `code-of-conduct`
(`.github/CODE_OF_CONDUCT.md`, `CODE_OF_CONDUCT.md`, or
`<docs-root>/CODE_OF_CONDUCT.md`), `security-policy`
(`.github/SECURITY.md`, `SECURITY.md`, or `<docs-root>/SECURITY.md`),
and `agents` (`AGENTS.md`); `vulnerability-advisory`
has no consumer-fixed location.

`doc_types.<type>.dir` overrides the built-in placement directory for
any placed (non-register) type and is refused for the register types.
`research-note` may declare only `research`.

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
1-6, `min` > `max`, an uncompilable `pattern`, a section-name template
that does not parse or uses a variable outside `{title}`, a `pattern`
beside a templated name, or a static name that is empty or
whitespace-only). The built-in manifest is validated by the same rules.

## Where the manifest is enforced

`doc create`, `doc import`, `validate`, `lint` (SECTIONS/FRONTMATTER),
`vault doctor`, and the `nask://schema` resource all read the same effective
manifest — there is one conformance contract, and `nask config schema
--print` emits the editor schema for the `nask.yaml` config surface
itself.

## Import and repair semantics (no template prose)

`doc import` preserves the body byte-for-byte by default;
`--skeleton-only` backfills the missing required sections as bare
HEADINGS — never the template's placeholder prose. A templated section
backfills its concrete single-line heading rendered from the
document's frontmatter title; an unresolved templated declaration skips
the backfill and leaves the document unchanged. `nask vault doctor fix`
backfills the same skeleton-only shape, and `nask vault doctor fix
--skeleton-only` additionally normalizes existing sections to
skeleton-only: template-verbatim placeholder content is stripped
(heading kept, any user content below it untouched), while the managed
sections (`## Related`, `## History`, `## Comments`) are never touched.
An unresolved templated declaration is not fixable: the fix writes
nothing and reports the resolution reason. Blank-type creates
(`doc create`) still render the full template, unchanged.

## See also

- [Configuring doc types](../config/doc-types.md) — the override model.
- [Nask vault guide](../guide/README.md) — the doc workflow and conformance loop.
- `nask://schema` — the effective manifest for this vault.
