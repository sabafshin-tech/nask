# Query DSL reference

The nask query DSL is an Obsidian-aligned query language for ranked
search over the vault's docs and issues. This document is the full
static grammar reference: syntax, fields, operators, and scope
semantics — the reference agents and humans look the mechanics up in
without re-reading tool descriptions.

## Where the DSL applies

- The MCP `search` tool: one `query` string plus a `scope` parameter.
- The CLI: `nask search <query>` (whole vault), `nask doc query <query>`
  (docs only), `nask issue query <query>` (issues only) — the three CLI
  verbs share the same grammar and the same engine. Each verb takes
  `--explain`, which prints the parsed AST without searching.

## Scope (which corpus a search runs over)

The `search` tool takes a `scope` enum parameter:

| scope | corpus | CLI verb |
| --- | --- | --- |
| `all` (default) | docs + issues, the whole vault | `nask search` |
| `docs` | docs only (everything not indexed as an issue) | `nask doc query` |
| `issues` | issues only | `nask issue query` |

On the CLI the scope is the verb: `nask search` spans everything,
`nask doc query` restricts to docs, `nask issue query` restricts to
issues. An omitted `scope` on the MCP tool means `all`.

## Grammar

```text
query    := or_expr
or_expr  := and_expr ("OR" and_expr)*
and_expr := not_expr (not_expr)*            // implicit AND (space)
not_expr := "NOT"? atom | "-" atom
atom     := "(" or_expr ")"
          | field ":" value                  // type:adr, status:draft
          | section ":" quoted_str           // section:"Title"
          | links ":" ("[[" target "]]" | quoted_str)
          | code ":" term                    // code:rust
          | '"' phrase '"'                   // exact phrase
          | term                              // bare word → body+title
```

- Implicit space is AND; AND binds tighter than OR.
- `NOT` (or a leading `-`) excludes the atom that follows.
- Parentheses group; quoted strings are exact phrases.
- Bare terms search the body and title fields through the full-text
  engine (stemming and tokenization apply).
- An empty query matches everything in scope (filter-only search).

## Fields

`field:value` pairs are exact term matches unless noted:

| field | aliases | matches | notes |
| --- | --- | --- | --- |
| `type` | — | the frontmatter `type` | maps to BOTH the doc type and the issue type (OR): `type:bug` finds bug issues and docs typed `bug` |
| `doc_type` | — | the frontmatter `type` on documents only | matches docs only: `doc_type:bug` finds docs typed `bug`, never bug issues |
| `status` | — | the frontmatter `status` | exact match; unknown values match nothing rather than erroring |
| `tags` | `tag`, `label`, `labels` | the `tags` list on docs and the `labels` list on issues | exact member match |
| `priority` | — | the issue priority | exact term on the named value (`High`, `Medium`, `Low`, `PriorityUnassigned`); when the vault restates the fixed core `priority` declaration under `issue_fields`, the field is a declared enum (rank-indexed, an out-of-set value is a loud error), otherwise an out-of-set value matches nothing |
| `closed`, `inProgress`, `fixed`, `reviewed`, `verified`, `approved` | — | the OSLC-CM state predicates | boolean fields derived read-only from `status`: `closed:true` matches the statuses whose declared mapping carries the predicate (a refinement status carries its standard super-state — `reviewed:` matches the three `reviewed` statuses); `false` is the complement. The value must be `true` or `false`. `verified` has no nask counterpart and matches nothing on `true`. The names are reserved: an `issue_fields:` declaration cannot shadow them |
| `path` | `file` | the vault-relative path | exact match on the indexed path |
| `id` | — | the note/issue id | exact match, e.g. `id:ARCH-0001` |
| `title` | — | the title | full-text (stemmed) |
| `body` | `content` | the body | full-text (stemmed); the same corpus bare terms search |
| `heading` | `section` | a heading title | member match: any heading of the document equals the value (level-1 titles included); comma values OR — `heading:Context,Decision` finds documents with either heading |
| `links` | `link` | a link target | `links:[[target]]` (wikilink) or `links:"target"`; member match: any wikilink target of the document; comma values OR |
| `code` | `codeblock`, `lang`, `language` | a fenced code block's language | `code:rust` — structural; member match: any fenced block's language; comma values OR — `code:rust,python` finds documents with either language |
| a declared issue enum field | — | the field's declared value | an `issue_fields` entry declared with a closed value set (`enum_values`, e.g. `severity`) is queryable by its declared value: `severity:Major`. The value must be a member of the declared set — an out-of-set value is a loud error naming the set |

Member-match fields (`tags`, `heading`, `section`, `links`, `code`) are
multi-valued in the index: the document's values are indexed as
individual terms, so a query value matches when it equals ANY one of
them — a document with two code blocks is found by either language, a
document linking to three targets by any one of them. A code block
inside a comment body is indexed the same way: a document whose managed
`## Comments` thread carries a fenced `yaml` block is reachable via
`code:yaml`.

The managed `## Comments` span is scoped for the structural member
fields: a link inside the span is not indexed (`links:`), and the span's
headings — the element headings and any heading lines in comment bodies
— are not indexed (`heading:`/`section:`); the `## Comments` heading
itself stays. Comment text and fenced blocks inside comment bodies stay
indexed (bare terms, `body:`, `code:`).

A declared enum field is indexed as a **rank**, not as its text: the
declaration order is the rank order (the first declared value is the
highest), so the field is sortable as well as filterable. An issue that
omits the field, or carries a value outside the declared set, is
unassigned and matches no graded value.

On the comma-OR operators (`heading`/`section`, `links`, `code`), a
value containing a literal comma cannot be expressed: the comma always
splits into OR parts before matching, so `heading:"Risk, Assessment"`
searches for `Risk` OR `Assessment`, never the literal heading
`Risk, Assessment` (the same literal-comma corner applies to link
targets and code languages; there is no escape form).

An unknown field name is a loud parse error that lists the valid
fields (the declared enum fields included); an out-of-set value for a
declared enum field is also a loud error.

## Result shape and limits

Results are ranked by relevance, highest match first. Each hit carries
its vault-relative path, title, and type (`doc_type` in JSON); a hit
with a frontmatter status carries `status` (omitted when absent), and a
compacted closed-issue record in the JSONL archive carries
`archived: true` (omitted for markdown files). The result carries the
applied `limit`, `truncated` (true when more matches exist than the
returned hits), and `total` (the match count before the limit). The
default result limit is 20 (`limit` on the MCP tool, `--limit` on the
CLI); pass a larger `limit` to widen the page, and `limit: 0` is
rejected loudly. A zero-hit search is an empty result with `total: 0`
and `truncated: false`, not an error; on the CLI it reports exit code 1
(0 = matches, 1 = no matches, 2 = error).

Search runs on the vault index; `nask vault doctor fix` rebuilds it when
the index is stale.

## See also

- [Search and listing](nask://guide/search) — the search and listing walkthrough.
- [Nask doc types](nask://reference/doc-types) — the frontmatter fields the DSL filters.
