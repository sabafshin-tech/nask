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

## Rule catalogue

Rendered from the pinned `rumdl` library, version `0.4.2`.

| Rule | Alias | Meaning | Category | Fix | Library default | Config defaults |
| --- | --- | --- | --- | --- | --- | --- |
| [MD001](https://rumdl.dev/md001/) | `heading-increment` | Heading levels should only increment by one level at a time | heading | fully fixable | on | exdoc-headings = false; front-matter-title = true |
| [MD003](https://rumdl.dev/md003/) | `heading-style` | Heading style | heading | fully fixable | on | style = "consistent" |
| [MD004](https://rumdl.dev/md004/) | `ul-style` | Use consistent style for unordered list markers | list | fully fixable | on | style = "consistent" |
| [MD005](https://rumdl.dev/md005/) | `list-indent` | List indentation should be consistent | list | fully fixable | on | - |
| [MD007](https://rumdl.dev/md007/) | `ul-indent` | Unordered list indentation | list | fully fixable | on | indent = 2; start-indent = 2; start-indented = false; style = "text-aligned" |
| [MD009](https://rumdl.dev/md009/) | `no-trailing-spaces` | Trailing spaces should be removed | whitespace | fully fixable | on | br-spaces = 2; hard-break-style = "preserve"; list-item-empty-lines = false; strict = false |
| [MD010](https://rumdl.dev/md010/) | `no-hard-tabs` | No tabs | whitespace | fully fixable | on | code-blocks = false; ignore-code-languages = []; spaces-per-tab = 4 |
| [MD011](https://rumdl.dev/md011/) | `no-reversed-links` | Reversed link syntax | link | fully fixable | on | - |
| [MD012](https://rumdl.dev/md012/) | `no-multiple-blanks` | Multiple consecutive blank lines | whitespace | fully fixable | on | maximum = 1 |
| [MD013](https://rumdl.dev/md013/) | `line-length` | Line length should not be excessive | whitespace | conditionally fixable | on | abbreviations = []; atomic-spans = true; blockquotes = true; bracket-display-math = false; break-words = []; cjk-soft-break = "space"; code-blocks = true; code-spans = true; frontmatter = false; headings = true; ignore-link-urls = true; length-mode = "visual"; line-length = 80; link-text-punctuation = "ignore"; math-blocks = true; paragraphs = true; reflow = false; reflow-break-code-spans = true; reflow-break-link-text = false; reflow-length-exemptions = false; reflow-mode = "default"; reflow-sentence-double-space = false; require-sentence-capital = true; stern = false; strict = false; tables = false |
| [MD014](https://rumdl.dev/md014/) | `commands-show-output` | Commands in code blocks should show output | code block | fully fixable | on | show-output = true |
| [MD018](https://rumdl.dev/md018/) | `no-missing-space-atx` | No space after hash in heading | heading | fully fixable | on | magiclink = false |
| [MD019](https://rumdl.dev/md019/) | `no-multiple-space-atx` | Multiple spaces after hash in heading | heading | fully fixable | on | - |
| [MD020](https://rumdl.dev/md020/) | `no-missing-space-closed-atx` | No space inside hashes on closed heading | heading | fully fixable | on | - |
| [MD021](https://rumdl.dev/md021/) | `no-multiple-space-closed-atx` | Multiple spaces inside hashes on closed heading | heading | fully fixable | on | - |
| [MD022](https://rumdl.dev/md022/) | `blanks-around-headings` | Headings should be surrounded by blank lines | heading | fully fixable | on | allowed-at-start = true; lines-above = 1; lines-above-mode = "minimum"; lines-below = 1 |
| [MD023](https://rumdl.dev/md023/) | `heading-start-left` | Headings must start at the beginning of the line | heading | fully fixable | on | - |
| [MD024](https://rumdl.dev/md024/) | `no-duplicate-heading` | Multiple headings with the same content | heading | unfixable | on | allow-different-link-anchors = true; allow-different-nesting = false; siblings-only = true |
| [MD025](https://rumdl.dev/md025/) | `single-title` | Multiple top-level headings in the same document | heading | fully fixable | on | allow-document-sections = false; allow-with-separators = false; front-matter-title = "title"; level = 1 |
| [MD026](https://rumdl.dev/md026/) | `no-trailing-punctuation` | Trailing punctuation in heading | heading | fully fixable | on | punctuation = ".,;:!" |
| [MD027](https://rumdl.dev/md027/) | `no-multiple-space-blockquote` | Multiple spaces after quote marker (>) | blockquote | fully fixable | on | list-items = false |
| [MD028](https://rumdl.dev/md028/) | `no-blanks-blockquote` | Blank line inside blockquote | blockquote | fully fixable | on | fix = false |
| [MD029](https://rumdl.dev/md029/) | `ol-prefix` | Ordered list marker value | list | fully fixable | on | style = "one-or-ordered" |
| [MD030](https://rumdl.dev/md030/) | `list-marker-space` | Spaces after list markers should be consistent | list | conditionally fixable | on | ol-align-column = 0; ol-multi = 1; ol-single = 1; ul-multi = 1; ul-single = 1 |
| [MD031](https://rumdl.dev/md031/) | `blanks-around-fences` | Fenced code blocks should be surrounded by blank lines | code block | fully fixable | on | list-items = true |
| [MD032](https://rumdl.dev/md032/) | `blanks-around-lists` | Lists should be surrounded by blank lines | list | fully fixable | on | allow-lazy-continuation = true |
| [MD033](https://rumdl.dev/md033/) | `no-inline-html` | Inline HTML is not allowed | html | unfixable | on | allowed-elements = []; allowed-inside = []; br-style = "trailing-spaces"; disallowed-elements = []; drop-attributes = ["target", "rel", "width", "height", "align", "class", "id", "style"]; fix = false; fix-mode = "conservative"; strip-wrapper-elements = ["p"] |
| [MD034](https://rumdl.dev/md034/) | `no-bare-urls` | No bare URLs - wrap URLs in angle brackets | link | fully fixable | on | cjk-punctuation = false |
| [MD035](https://rumdl.dev/md035/) | `hr-style` | Horizontal rule style | whitespace | fully fixable | on | style = "consistent" |
| [MD036](https://rumdl.dev/md036/) | `no-emphasis-as-heading` | Emphasis should not be used instead of a heading | emphasis | fully fixable | on | fix = false; heading-level = 2; heading-style = "atx"; punctuation = ".,;:!?" |
| [MD037](https://rumdl.dev/md037/) | `no-space-in-emphasis` | Spaces inside emphasis markers | emphasis | unfixable | on | - |
| [MD038](https://rumdl.dev/md038/) | `no-space-in-code` | Spaces inside code span elements | other | fully fixable | on | - |
| [MD039](https://rumdl.dev/md039/) | `no-space-in-links` | Spaces inside link text | link | fully fixable | on | - |
| [MD040](https://rumdl.dev/md040/) | `fenced-code-language` | Code blocks should have a language specified | code block | fully fixable | on | allowed-languages = []; custom-languages = []; disallowed-languages = []; preferred-aliases = ; style = "disabled"; unknown-language-action = "ignore" |
| [MD041](https://rumdl.dev/md041/) | `first-line-heading` | First line in file should be a top level heading | other | unfixable | on | allow-preamble = false; fix = false; front-matter-title = "title"; level = 1 |
| [MD042](https://rumdl.dev/md042/) | `no-empty-links` | No empty links | link | fully fixable | on | - |
| [MD043](https://rumdl.dev/md043/) | `required-headings` | Required heading structure | other | unfixable | on | headings = []; match-case = false |
| [MD044](https://rumdl.dev/md044/) | `proper-names` | Proper names should have the correct capitalization | other | fully fixable | on | code-blocks = false; html-comments = true; html-elements = true; ignore-frontmatter-fields = []; names = []; whole-words = false |
| [MD045](https://rumdl.dev/md045/) | `no-alt-text` | Images should have alternate text (alt text) | image | unfixable | on | - |
| [MD046](https://rumdl.dev/md046/) | `code-block-style` | Code blocks should use a consistent style | code block | conditionally fixable | on | style = "consistent" |
| [MD047](https://rumdl.dev/md047/) | `single-trailing-newline` | Files should end with a single newline character | whitespace | fully fixable | on | - |
| [MD048](https://rumdl.dev/md048/) | `code-fence-style` | Code fence style should be consistent | code block | fully fixable | on | style = "consistent" |
| [MD049](https://rumdl.dev/md049/) | `emphasis-style` | Emphasis style should be consistent | emphasis | fully fixable | on | style = "consistent" |
| [MD050](https://rumdl.dev/md050/) | `strong-style` | Strong emphasis style should be consistent | emphasis | fully fixable | on | style = "consistent" |
| [MD051](https://rumdl.dev/md051/) | `link-fragments` | Link fragments should reference valid headings | link | unfixable | on | anchor-style = "github"; check-frontmatter = false; html-comments = false; ignore-case = true; ignore-frontmatter-fields = [] |
| [MD052](https://rumdl.dev/md052/) | `reference-links-images` | Reference links and images should use a reference that exists | link | unfixable | on | ignore = []; shortcut-syntax = false |
| [MD053](https://rumdl.dev/md053/) | `link-image-reference-definitions` | Link and image reference definitions should be needed | link | unfixable | on | ignored-definitions = [] |
| [MD054](https://rumdl.dev/md054/) | `link-image-style` | Link and image style should be consistent | link | conditionally fixable | on | autolink = true; collapsed = true; full = true; inline = true; preferred-style = "auto"; shortcut = true; url-inline = true |
| [MD055](https://rumdl.dev/md055/) | `table-pipe-style` | Table pipe style should be consistent | table | fully fixable | on | style = "consistent" |
| [MD056](https://rumdl.dev/md056/) | `table-column-count` | Table column count should be consistent | table | conditionally fixable | on | - |
| [MD057](https://rumdl.dev/md057/) | `existing-relative-links` | Relative links should point to existing files | link | unfixable | on | absolute-links = "ignore"; check-frontmatter = false; compact-paths = false; html-comments = false; ignore-frontmatter-fields = []; roots = []; search-paths = []; self-referential-links = false |
| [MD058](https://rumdl.dev/md058/) | `blanks-around-tables` | Tables should be surrounded by blank lines | table | fully fixable | on | list-items = true; minimum-after = 1; minimum-before = 1 |
| [MD059](https://rumdl.dev/md059/) | `descriptive-link-text` | Link text should be descriptive | link | unfixable | on | prohibited-texts = ["click here", "here", "link", "more"] |
| [MD060](https://rumdl.dev/md060/) | `table-format` | Table columns should be consistently aligned | table | fully fixable | opt-in | aligned-delimiter = false; column-align = "auto"; empty-cell = "single"; enabled = false; loose-last-column = false; max-width = 0; style = "any" |
| [MD061](https://rumdl.dev/md061/) | `forbidden-terms` | Forbidden terms | other | unfixable | on | case-sensitive = true; terms = [] |
| [MD062](https://rumdl.dev/md062/) | `link-destination-whitespace` | Link destination should not have leading or trailing whitespace | link | fully fixable | on | - |
| [MD063](https://rumdl.dev/md063/) | `heading-capitalization` | Heading capitalization | heading | fully fixable | opt-in | enabled = false; ignore-words = []; lowercase-words = ["a", "an", "and", "as", "at", "but", "by", "for", "from", "in", "into", "nor", "of", "off", "on", "or", "per", "so", "the", "to", "up", "via", "with", "yet"]; max-level = 6; min-level = 1; preserve-cased-words = true; sentence-case-restart-after = []; style = "title-case" |
| [MD064](https://rumdl.dev/md064/) | `no-multiple-consecutive-spaces` | Multiple consecutive spaces | whitespace | fully fixable | on | allow-sentence-double-space = false |
| [MD065](https://rumdl.dev/md065/) | `blanks-around-horizontal-rules` | Horizontal rules should be surrounded by blank lines | whitespace | fully fixable | on | - |
| [MD066](https://rumdl.dev/md066/) | `footnote-validation` | Footnote validation | other | unfixable | on | - |
| [MD067](https://rumdl.dev/md067/) | `footnote-definition-order` | Footnote definitions should appear in order of first reference | other | conditionally fixable | on | - |
| [MD068](https://rumdl.dev/md068/) | `empty-footnote-definition` | Footnote definitions should not be empty | other | unfixable | on | - |
| [MD069](https://rumdl.dev/md069/) | `no-duplicate-list-markers` | Duplicate list markers | list | fully fixable | on | - |
| [MD070](https://rumdl.dev/md070/) | `nested-code-fence` | Nested code fence collision - use longer fence to avoid premature closure | code block | fully fixable | opt-in | - |
| [MD071](https://rumdl.dev/md071/) | `blank-line-after-frontmatter` | Blank line after frontmatter | frontmatter | fully fixable | on | - |
| [MD072](https://rumdl.dev/md072/) | `frontmatter-key-sort` | Frontmatter keys should be sorted alphabetically | frontmatter | fully fixable | opt-in | enabled = false; required-keys = [] |
| [MD073](https://rumdl.dev/md073/) | `toc-validation` | Table of Contents should match document headings | other | fully fixable | opt-in | enabled = false; enforce-order = true; indent = 2; max-level = 4; min-level = 2 |
| [MD074](https://rumdl.dev/md074/) | `mkdocs-nav` | MkDocs nav entries should point to existing files | other | unfixable | opt-in | absolute-links = "ignore"; not-found = "warn"; omitted-files = "ignore" |
| [MD075](https://rumdl.dev/md075/) | `orphaned-table-rows` | Orphaned table rows or headerless pipe content | table | conditionally fixable | on | - |
| [MD076](https://rumdl.dev/md076/) | `list-item-spacing` | List item spacing should be consistent | list | fully fixable | on | allow-loose-continuation = false; style = "consistent" |
| [MD077](https://rumdl.dev/md077/) | `list-continuation-indent` | List continuation content indentation | list | fully fixable | on | style = "any" |
| [MD078](https://rumdl.dev/md078/) | `missing-chunk-labels` | Executable Quarto chunks should have a label | code block | unfixable | on | - |
| [MD079](https://rumdl.dev/md079/) | `chunk-label-spaces` | Quarto chunk labels must not contain whitespace | code block | unfixable | on | - |
| [MD080](https://rumdl.dev/md080/) | `heading-anchor-collision` | Heading anchors must be unique | heading | unfixable | opt-in | anchor-style = "github"; levels = [1, 2, 3, 4, 5, 6] |
| [MD081](https://rumdl.dev/md081/) | `no-excessive-emphasis` | Inline emphasis should not be excessive | emphasis | unfixable | on | targets = "strong" |
| [MD082](https://rumdl.dev/md082/) | `no-empty-sections` | Headings should have content before the next heading | heading | unfixable | opt-in | allow-parent-headings = false; level = 1 |
| [MD083](https://rumdl.dev/md083/) | `mojibake` | Detect mojibake due to encoding issues | other | unfixable | opt-in | ignore = []; ignore-code-blocks = true |
| [MD084](https://rumdl.dev/md084/) | `invisible-characters` | Invisible or discouraged Unicode characters should be intentional | whitespace | conditionally fixable | opt-in | allow = []; strict = false |
| [MD085](https://rumdl.dev/md085/) | `paragraph-continuation-indent` | Paragraph continuation lines should not be indented | whitespace | fully fixable | opt-in | - |
| [MD086](https://rumdl.dev/md086/) | `no-unclosed-comments` | Comments should be closed | other | unfixable | on | - |
| [MD087](https://rumdl.dev/md087/) | `unused-disable-comment` | Inline disable comments should suppress something | other | unfixable | opt-in | - |
| [MD088](https://rumdl.dev/md088/) | `quotes-dashes` | Quotes and dashes should be replaced with ASCII equivalents | whitespace | fully fixable | opt-in | allow = []; check-frontmatter = false; code-blocks = false; normalize-dashes = false; normalize-quotes = true; normalize-spaces = false |
| [MD089](https://rumdl.dev/md089/) | `cjk-spacing` | CJK letters and Latin letters or digits should be separated by a space | whitespace | fully fixable | opt-in | symbols-after-cjk = "-+'"([¥$"; symbols-before-cjk = "-+;:'"°%$)]" |
| [MD090](https://rumdl.dev/md090/) | `no-hr-before-heading` | Horizontal rules should not precede headings | heading | fully fixable | opt-in | - |
| [MD091](https://rumdl.dev/md091/) | `no-markdown-in-html` | Markdown inside an HTML block renders as literal text | html | unfixable | opt-in | - |
| [MD092](https://rumdl.dev/md092/) | `merge-conflict` | Unresolved merge conflict markers | other | unfixable | on | - |
| [MD093](https://rumdl.dev/md093/) | `no-formatting-in-headings` | Headings should not contain inline formatting | heading | unfixable | opt-in | code = true; emphasis = true; strong = true |
| [MD094](https://rumdl.dev/md094/) | `invalid-encoding` | File is not valid UTF-8 | other | unfixable | on | - |
| [MD095](https://rumdl.dev/md095/) | `link-confusables` | Link destinations should not contain confusable non-ASCII characters | link | unfixable | opt-in | - |
| [MD096](https://rumdl.dev/md096/) | `table-sort` | Table rows should be sorted by a named column | table | conditionally fixable | opt-in | enabled = false; order = "asc" |
| [MD097](https://rumdl.dev/md097/) | `no-formatting-in-table-headers` | Table headers should not contain inline formatting | table | unfixable | opt-in | code = true; emphasis = true; strong = true |
| [MD098](https://rumdl.dev/md098/) | `blanket-disable` | Disable comments should name explicit rules | other | unfixable | opt-in | - |
| [MD099](https://rumdl.dev/md099/) | `literal-unicode` | Prefer literal Unicode characters to character references | other | conditionally fixable | opt-in | allow = []; numeric = true |
| [MD100](https://rumdl.dev/md100/) | `unnecessary-escape` | Avoid likely unnecessary punctuation escapes in prose | other | unfixable | opt-in | - |

## See also

- [Validation, lint, and doctor](../guide/validation.md) — the validate loop, finding classes, and repairs.
- [Configuring conformance, sections, and lint](../config/conformance.md) — conformance severities, section toggles, and lint modes.
