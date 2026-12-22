# Getting started

A first run through a scratch vault: initialise it, file an issue, create a document, validate the vault, and search it. The CLI forms are shown; every step but `nask init` has an MCP counterpart (vault creation is CLI-only), and no command writes outside the vault.

## Initialise a vault

Run the initialiser in the directory that should hold the vault:

```console
nask init --prefix NASK
```

It creates `.nask/nask.yaml` (the minimal config: `version` and
`prefix`), `.nask/.gitignore`, the empty `.nask/index/` directory, and
the empty `.nask/templates/docs/` and `.nask/templates/issues/`
directories; the built-in templates ship in the binary. It does not
create `docs/` or `issues/`: when either tree does not exist yet,
`nask init` prints a notice about the skipped `.gitignore` file, the
first write into the tree creates it, and `nask vault doctor fix`
writes the skipped file afterwards. The vault is usable without that
step. `--prefix` sets the id prefix for generated ids (default `NASK`).
`nask init --write-full` writes the full default config with explanatory
comments, and `nask init --workflow fsm` opts into the review-as-state
status machine.

## File the first issue

```console
nask issue create --title "First issue"
```

A template named after a declared type infers the type
(`--template epic` creates an `epic`); `--type` wins when both are
given. The issue lands in `issues/open/` with its id in the frontmatter; with `--template <name>` the body is rendered from that template (without a template the body carries no content beyond the empty `## History` section). Move it with `nask issue update <id> --status in_progress --expect-version <token>` (every update requires the current `version` token from a read), and close it through the close rule — see [Issues: statuses, transitions, and types](nask://guide/issues).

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
vault with findings exits `1` (the human whole-vault form prints at
most 20 non-clean file reports plus an omission pointer when the sample
is cut, while a scoped call or `--json` is uncapped). See [Validation,
lint, and doctor](nask://guide/validation) for finding classes and the repair
loop.

## Search

```console
nask search "first"
```

Search runs the ranked query DSL over docs and issues; the grammar is
[Query DSL reference](nask://reference/query-dsl). In the walkthrough
vault the query matches the two seeded records and exits `0`:

```console
PATH                                    TITLE           TYPE   SCORE
docs/knowledge/first-document.md        First document  doc    0.9395
issues/open/<issue-id>-first-issue.md   First issue     issue  0.1823
```

The issue id and score values depend on the generated id and index
state. `nask vault info` reports the vault's root, counts, and index
state at any point.

## See also

- [Overview: the vault, docs, and issues](nask://guide/overview) — the mental
  model behind these steps.
- [Issues: statuses, transitions, and types](nask://guide/issues) — the queue.
- [Docs: types, templates, and conformance](nask://guide/docs) — documents.
- [Validation, lint, and doctor](nask://guide/validation) — the clean loop.
