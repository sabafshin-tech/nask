# Validation, lint, and doctor

Validation checks every doc and issue against the schema and the
conformance rules, and lints the files for Markdown and native findings.
Doctor repairs the derived and structural state it can; lint reports.

## The validate loop

```console
nask vault validate
```

A clean vault exits `0`; findings report their rule, severity, and line
and exit `1`; a failure to run at all exits `2`. The human whole-vault
form (no paths) prints at most 20 non-clean file reports plus the
whole-set counts, with an omission pointer when the sample is cut; a
scoped call naming paths prints every row, and `--json` is the uncapped
canonical report. The scoped form takes paths, and `--findings-only`
hides clean files. The vault-wide form covers the docs tree, the issues
tree, and every resolvable registered file, and reports a stale register
entry as a finding; a scoped form stays scoped to the paths it names.
The loop is create → fill → validate → fix findings → re-validate clean.

## Finding classes

- **SECTIONS** — a required section is missing (or, under `strict`, an
  undeclared heading appears at a declared level). A templated section
  declaration that cannot resolve against the document's frontmatter
  `title` (no title, an empty title, an empty render) produces exactly
  one SECTIONS finding at the configured `sections` severity naming the
  declaration and the reason, never an additional missing-section
  finding; strict extra-section findings at that declaration's level are
  suppressed.
- **FRONTMATTER** — a frontmatter value has the wrong type, or the raw
  YAML has duplicate keys (`frontmatter_duplicate`).
- **Schema** — the document fails the type's schema check.
- **Link rules** — `RELATED` (a `## Related` section with no links;
  comment-only placeholder scaffolds are exempt), `RELISSUE` (an
  `issues/...` path reference that must use a wikilink), and `RELTARGET`
  (a `## Related` Markdown link target that is unresolved or not
  canonical source-relative; `http(s)://` and `#anchor` URIs are
  skipped).
- **Supersede graph** — cycles, orphans, self-references, asymmetric
  `supersedes`/`superseded_by` pairs, and `SUPERSEDE-ADR` (a
  superseding ADR must carry a higher number than the ADR it
  supersedes).
- **Dependency edges** — cycles, orphans, and self-edges in
  `blocked_by`/`blocks` frontmatter (`BLOCKED-*`).
- **Native rules** — nask's own checks over the document, from parsing
  through layout, hierarchy, tables, and archive integrity. Their ids
  and the full lint policy are in [Lint rules: nask policy and the rumdl
  catalogue](nask://reference/lint).

Severities are configured per rule under `conformance:` — `error`,
`warn`, or `silent` — for the rules that carry a conformance key; the
config page [Configuring conformance, sections, and lint](nask://config/conformance)
documents every key. Fixed-severity native rules (`RELATED` and
`PLACEMENT`) always report `Warning` and have no key, and structural
failures are fixed errors.

## Embedded block validation

Fenced blocks that render as content — mermaid, katex, math, plantuml,
gantt — are validated by lint and `validate`. The mode is config-gated:

```yaml
lint:
  blocks: heuristic   # strict | heuristic (default heuristic)
```

`heuristic` (the default) runs fast structural checks: known mermaid
diagram types and directions, even `$` counts and brace balance for
katex and math, and `@startuml`/`@enduml` framing for plantuml.
`strict` runs the official parsers instead, reporting rule ids,
severities, and source spans; plantuml stays structural. Comment-only
mermaid diagrams are valid in both modes, and an unknown `lint.blocks`
value is a loud error, never a silent fallback.

## Doctor repair

`nask vault doctor` reports; `nask vault doctor fix` repairs the
catalogued areas — section backfill, workflow pinning, gating (stale
retired tool-name rewrite in `tools:`, selectable with
`--only gating`), slug and layout normalisation, template and archive
hygiene, register repair, index rebuild — and never touches content it
cannot repair safely. A document
with an unresolved templated section declaration is not fixable: the fix
writes nothing and reports the resolution reason. `COLLISION` (two managed
files differing only by case) and `READONLY` (a managed file without write
bits) stay report-only by design and name the manual repair.

The `managed` area vets the `managed_paths:` register against the tree
and repairs it by editing `.nask/nask.yaml` only — it never writes,
moves, or recreates a registered file. A stale entry (a deleted or moved
file) and a gitignored path lose their entry on `nask vault doctor fix`,
reported by path; a stale entry's finding names the declared type and the
remedy for a moved file, `nask doc import <new-path> --type <type>`. A key
whose on-disk spelling differs only by ASCII case is rewritten to that
spelling where the key's exact path exists; where the exact path does not
exist and only a case variant does, the entry is stale, the key is not
rewritten, and the finding offers the variant. A registered file carrying
its own frontmatter block at byte 0, a key whose last component is a
directory or whose ancestor is not a directory, a symlinked component, a
path that cannot be inspected, and a declared type the schema does not
know stay report-only findings; an unknown declared type also surfaces in
validation as `unknown doc type: <type> (valid types: …)` while the file
keeps rendering. A registered path inside a content root is a fatal
configuration error and the vault does not open. `nask vault doctor fix
--only managed` runs the register area alone. Because a register repair
can move the index fingerprint, `managed` runs before `index`, and a fix
run rebuilds the index in the same pass when a repair changed a resolvable
entry.

Registered files are validated like any doc: field conformance against the
derived `{type, title}` set and section conformance against the declared
type's manifest. Section and template backfill never touches a registered
file — the `sections` and `templates` areas skip it — because its headings
are repository-authored prose.

## Formatting

`vault_fmt` formats Markdown with the fix-based engine: every available
fix — the Markdown rules and the rumdl `MD0xx` set — is applied over
the vault or the named files, and only what a fix changes is rewritten
(untouched bytes stay byte-identical). On managed targets the
`## Comments` span is masked from the Markdown rules, as lint masks it,
and restored verbatim after the fix pass: generated element headings and
verbatim comment bodies never trigger or receive fixes. A user
`## Comments` region in plain Markdown stays ordinary content. A file
whose protected ranges (managed sections, folded tails, managed
frontmatter) would change is refused and reported as a conflict, as are
non-converged or newly-failing fixes. The CLI writes by default and
previews with `--check`; the tool previews by default (`check: true`;
pass `check: false` to write), and its `rules` scope names the rule ids
to apply.

## Lint

`nask vault lint` runs the Markdown rules plus the native rules over the
vault or specific paths; a vault `.rumdl.toml` overrides the rule lists.
The vault-wide form covers the docs tree, the issues tree, and every
resolvable registered file, and reports a stale register entry as a
finding; a scoped form stays scoped. Lint is the report-only half of the
same engine `validate` uses.

## See also

- [Lint rules: nask policy and the rumdl catalogue](nask://reference/lint)
  — every native rule id and the rumdl rule catalogue.
- [Configuring conformance, sections, and lint](nask://config/conformance)
  — severities and the block-parser mode.
- [Troubleshooting and recovery](nask://guide/troubleshooting) — reading failures.
- [Docs: types, templates, and conformance](nask://guide/docs) — the authoring
  loop.
