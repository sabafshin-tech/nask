# Configuring templates

Templates are rendered when creating docs and issues. Built-ins ship in
the binary; per-vault customisation is file-based under
`.nask/templates/`.

## Layout

```text
.nask/templates/
├── docs/
│   └── <type>/<type>.md     # one subdirectory per doc type
└── issues/
    └── <name>.md            # flat issue-body templates
```

A user template SHADOWS a built-in of the same name. A user template is
user-owned: it cannot be disabled through config — deletion is the
removal mechanism — and a shadow of a disabled built-in stays usable.

## `disabled_templates:`

A list of built-in template names (doc AND issue registries) to turn
off. Missing = all enabled.

```yaml
disabled_templates:
  - decision-log
  - plan-release
```

- Unknown names are a loud config error listing the valid built-in
  names, validated EAGERLY (before shadows are consulted) — a typo can
  never silently no-op.
- `doc create --type <t>` with a disabled template fails with
  template-not-found; the doc type itself still exists in the schema.
- The MCP resource list hides disabled built-ins; shadows stay listed.
- `nask config set disabled_templates --add <name> --expect-version <token>`
  and `nask config set disabled_templates --remove <name> --expect-version <token>`
  manage the list through the validated write pipeline.

## Template pairing

A registered doc type (a `doc_types:` entry the built-ins do not
declare) is template-createable only when
`.nask/templates/docs/<type>/<type>.md` exists. Without it, `doc create
--type <type>` fails loudly naming the file to create; `--body-file`
bypasses the template. `nask vault doctor` warns on every pairing gap (a
manifest without a template, an orphan template directory) and
`nask vault doctor fix` normalizes legacy flat templates into the split
layout.

## Issue templates and type

Issue templates are selected by name with `--template <name>` (MCP
`template`) and shape only the issue body: they are independent of the
issue `type`. A template named after a declared type infers that
type when `--type` is omitted (`--template epic` creates an `epic`); an
explicit `--type` overrides the inferred type while the template still
renders; a template not named after a declared type shapes only the body
and leaves the type at the vault default. Without `--template` the body
is empty unless `--body-file` is given: `--type epic` alone creates a
bare epic, and `--type epic --template epic` creates a filled typed body.

Doc templates are selected by type: `doc create --type <t>` renders the
template for type `<t>` at `.nask/templates/docs/<t>/<t>.md`; there is no
separate template-name flag on `doc create`.

The bundled issue templates are `task`, `bug`, `feature`, `sub-issue`,
`epic`, `chore`, `qa-review`, and `security-review`. Template resources
are side-scoped: issue templates use
`nask://template/issues/{name}` and doc templates use
`nask://template/docs/{name}`; the unqualified template leaf with no
side segment is retired. Keeping the two registries separate means a
user doc template and a bundled issue template can share a name without
one shadowing the other.

## Rendering

Templates are minijinja sources rendered with a context of `title`, `id`,
`created`, and `created_date` (the `YYYY-MM-DD` prefix of `created`);
docs-tree creates supply the new doc's `id`, while register-entry creates
and issue templates render `id` as the empty string. On docs, the body
render sees the template's frontmatter values before placeholder
stripping — the pre-strip values stay in the body context, since body
placeholders are the user-fillable scaffold — plus the mandatory-field
defaults (including a research-note's derived `category` and an ADR's
derived `adr`) and `--field`/`fields` values; placeholder stripping
applies only to the persisted frontmatter. Issue templates render from
the base context alone. Missing variables render as the empty string.
The rendered body then passes the same write pipeline as any other
content: parse, mutate, canonical serialize, validate.

## See also

- [Configuring doc types](nask://config/doc-types) — the manifest override model.
- [Configuration reference](nask://config/reference) — `disabled_templates` and every other key.
