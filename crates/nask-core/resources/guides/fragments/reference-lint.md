# Lint rules: nask policy and the rumdl catalogue

Nask lints in-process with the pinned `rumdl` library's Markdown rules
plus its own native rules, and it curates the default set: rules that
conflict with the canonical document format are disabled, and a small
set of opt-in rules ships enabled. This page covers the policy, the
override mechanics, and the native rule ids; the generated section
closes with the full rule catalogue.

## The default rule set

Six Markdown rules are disabled by default because they conflict with
nask's canonical output:

| Rule | Why it is disabled |
| --- | --- |
| `MD012` | an empty `## Description` renders consecutive blank lines in the canonical issue format |
| `MD013` | line length: URLs, tables, and code samples exceed any reasonable limit |
| `MD025` | the frontmatter `title:` counts as an implicit H1, so the canonical body heading always duplicates it |
| `MD033` | the canonical `<details>`/`<summary>` blocks are inline HTML; the native `DETAILS` rule validates their structure |
| `MD072` | the canonical output writes `type` before `title` |
| `MD082` | template skeletons are `# Title` followed directly by `## Section` headings |

Everything else the library ships default-on runs. The canonical writer
emits the line and spacing rules clean, so hand edits surface them:
blank lines around fences and lists (`MD031`, `MD032`), bare URLs
(`MD034`), fenced-code languages (`MD040`), and blank lines around
tables (`MD058`). `MD024` runs with its default same-parent semantics —
the same text at a different level or under a different parent stays
allowed. `MD001`, `MD014`, and `MD064` are never disabled by the
default curation; a vault `.rumdl.toml` can still disable them.

## Curated opt-ins

These rules are off in the library's default set and enabled by nask's
curation:

| Rule | Curation |
| --- | --- |
| `MD060` | table format with the `compact` style and `aligned-delimiter = false` — the shape the table writer emits |
| `MD070` | nested fence collisions |
| `MD073` | hand-written `<!-- toc -->` blocks; the auto table of contents is marker-free, so tool output stays inert |
| `MD080` | heading-anchor collisions at H1 and H2 (`levels = [1, 2]`), so repeatable `###` subsections never collide |
| `MD083` | mojibake |
| `MD084` | invisible characters |
| `MD085` | paragraph continuation indent |
| `MD088` | look-alike Unicode quotes |

`MD063` (heading capitalization) and `MD087` (unused disable comments)
stay off: the first would impose a case style on authored headings, and
the second's findings arrive through a report path the lint run does not
use.

## Vault overrides

A vault `.rumdl.toml` overrides the curation through the same surface
the library defines: the `[global]` rule lists — `enable`, `disable`,
`extend-enable`, `extend-disable`, and the `all` keyword — decide rule
inclusion, with the optional `flavor` setting, and the `[MD060]` section
overrides that rule's configuration (`enabled = false` turns it off
authoritatively; `style = "any"` relaxes the format check). Every other
per-rule section and key is ignored: the rule lists and the `MD060`
section are the supported override surface. `respect-gitignore` is not
honoured by `nask vault lint` (the `nask vault fmt` walk does honour
it). An `exclude` glob gates Markdown rule findings for matching
files only; native checks and embedded-block validation still run.
Unknown rule ids in a `[global]` list are ignored, while `nask vault fmt
--rules` refuses an unknown id loudly.

## Native rules

Nask's own checks report these rule ids; the full catalogue of Markdown
rules follows in the generated section.

| Id | Reports |
| --- | --- |
| `PARSE` | a document that does not parse |
| `SCHEMA` | a frontmatter that fails the type's schema |
| `VALUE` | an issue `status` or `priority` value outside its allowed set |
| `WIKILINK` | a wikilink that does not resolve |
| `MARKDOWN-LINK` | a Markdown link that does not resolve or uses a non-canonical form |
| `SELF-LINK` | a body link resolving to its own source node |
| `LAYOUT` | a managed file outside the expected layout |
| `PLACEMENT` | a typed document outside its type's directory (a group below it is conformant) or a register-type document outside its consumer-fixed legal set |
| `TYPE` | an issue with a missing or unconfigured type |
| `SUBTASKS` | an issue closed with unchecked subtask items |
| `HIERARCHY` | an issue closed with open children |
| `DETAILS` | a malformed `<details>` block or one without a `<summary>` |
| `TABLE-SEPARATOR` | over-long GFM table delimiters |
| `SLUG-MISMATCH` | an issue filename slug that does not match its title |
| `MISSING-PROJECT` | a missing `project` field while `projects:` is configured |
| `UNKNOWN-PROJECT` | a `project` value not in the configured list |
| `AMBIGUOUS-WIKILINK` | a stem that matches several nodes |
| `RELATED` | a `## Related` section with no links |
| `RELISSUE` | an `issues/...` path reference that must use a wikilink |
| `RELTARGET` | a `## Related` target that is unresolved or not canonical source-relative |
| `HISTORY` | a section after `## History` other than `## Comments` |
| `COMMENTS` | a malformed comments block, or a section after `## Comments` |
| `SUPERSEDE-CYCLE` | a supersede graph cycle |
| `SUPERSEDE-SELF` | a self-referencing supersede edge |
| `SUPERSEDE-ORPHAN` | a supersede edge whose id does not resolve |
| `SUPERSEDE-SYMMETRY` | a missing or inverted `superseded_by` entry |
| `SUPERSEDE-ADR` | an ADR superseding a lower-numbered ADR |
| `ADR-IDENTITY` | an `adr` document whose file name carries no `ADR-NNNN` marker, whose file-name number and `adr` field disagree, or a number claimed by more than one document |
| `BLOCKED-CYCLE` | a dependency cycle across `blocked_by`/`blocks` |
| `BLOCKED-SELF` | a self-referencing dependency edge |
| `BLOCKED-ORPHAN` | a dependency edge whose id does not resolve |
| `ARCHIVE` | an archive record that fails its integrity checks |
| `SECTIONS` | a required body section is missing or empty, an extra section appears under `strict`, or a templated section name cannot be resolved |
| `FRONTMATTER` | a frontmatter field fails its declared type, closed value set, or mandatory presence, or the frontmatter carries duplicate/style findings |

Whole-vault `nask vault lint` and `nask vault validate` also merge the
managed-path register findings, whose rule ids are `MANAGED-STALE`,
`MANAGED-GITIGNORED`, `MANAGED-INSPECT`, `MANAGED-SYMLINK`,
`MANAGED-DIRECTORY`, `MANAGED-ANCESTOR`, `MANAGED-FRONTMATTER`,
`MANAGED-CASE`, and `MANAGED-UNKNOWN-TYPE`.
