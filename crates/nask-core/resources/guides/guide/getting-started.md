# Getting started

A first run through a scratch vault: initialise it, file an issue,
create a document, validate the vault, and search it. The CLI forms are
shown; every step has the same MCP counterpart, and no command writes
outside the vault.

## Initialise a vault

Run the initialiser in the directory that should hold the vault:

```console
nask init --prefix NASK
```

It creates `docs/`, `issues/`, `.nask/nask.yaml`, and the default
templates. `--prefix` sets the id prefix for generated ids (default
`NASK`). `nask init --write-full` writes a fully commented config
skeleton, and `nask init --workflow fsm` opts into the review-as-state
status machine.

## File the first issue

```console
nask issue create --title "First issue"
```

A template named after a declared type infers the type
(`--template epic` creates an `epic`); `--type` wins when both are
given. The issue lands in `issues/open/` with its id in the frontmatter
and the body rendered from the template. Move it with
`nask issue update <id> --status in_progress`, and close it through the
close rule — see [Issues: statuses, transitions, and types](nask://guide/issues).

## Create the first document

```console
nask doc create --type doc --title "First document"
```

The command renders the type's template skeleton; fill in the
placeholders and keep the section structure the skeleton defines. See
[Docs: types, templates, and conformance](nask://guide/docs) for the full loop.

## Validate

```console
nask vault validate
```

Validation checks every doc and issue against the schema and the
conformance rules, and lints the files. A clean vault exits `0`; a
vault with findings reports each one with its rule and line and exits
`1`. See [Validation, lint, and doctor](nask://guide/validation) for finding
classes and the repair loop.

## Search

```console
nask search "issues scope terms"
```

Search runs the ranked query DSL over docs and issues; the grammar is
[Query DSL reference](nask://reference/query-dsl). `nask vault info`
reports the vault's root, counts, and index state at any point.

## See also

- [Overview: the vault, docs, and issues](nask://guide/overview) — the mental
  model behind these steps.
- [Issues: statuses, transitions, and types](nask://guide/issues) — the queue.
- [Docs: types, templates, and conformance](nask://guide/docs) — documents.
- [Validation, lint, and doctor](nask://guide/validation) — the clean loop.
