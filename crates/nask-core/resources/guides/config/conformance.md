# Configuring conformance, sections, and lint

Three blocks control how nask checks and shapes documents:
`conformance:` (finding severities), `doc_sections:` (auto sections),
and `lint.blocks` (embedded-block parsing).

## `conformance:` — finding severities

### Severity rules

The conformance severity rules take `error`, `warn`, or `silent`
(`warning` is accepted as an alias of `warn`). A missing value uses the
default; a malformed value falls back to the default at runtime, while
`nask config check` (and a `config set` candidate) reports it loudly.

| Key | Default | Flags |
| --- | --- | --- |
| `conformance.sections` | `error` | Missing required section; strict-mode extra sections. |
| `conformance.frontmatter` | `error` | Field-type mismatch. |
| `conformance.empty_section` | `warn` | Empty required section. |
| `conformance.frontmatter_duplicate` | `error` | Duplicate frontmatter keys. |
| `conformance.frontmatter_style` | `warn` | Ambiguous bare scalars, non-string keys. |
| `conformance.relissue` | `error` | `issues/...` links in Related. |
| `conformance.reltarget` | `error` | Unresolvable Related targets. |
| `conformance.supersede_cycle` | `error` | Supersedes cycles. |
| `conformance.supersede_orphan` | `error` | Supersedes targets that resolve to nothing. |
| `conformance.supersede_self` | `error` | Self-links in supersedes. |
| `conformance.supersede_symmetry` | `warn` | Asymmetric supersedes pairs. |
| `conformance.supersede_adr` | `error` | Non-monotonic ADR chains. |
| `conformance.adr_identity` | `warn` | ADR identity: an unnumbered file name, a file-name/`adr`-field disagreement, or a duplicate number. |
| `conformance.blocked_cycle` | `error` | Dependency cycles. |
| `conformance.blocked_orphan` | `error` | Dependency targets that resolve to nothing. |
| `conformance.blocked_self` | `error` | Self-edges in dependencies. |
| `conformance.details_summary` | `warn` | `<details>` without `<summary>`. |
| `conformance.table_separator` | `error` | Over-long table delimiters. |
| `conformance.stem_ambiguity` | `warn` | Wikilink stems matching several files. |
| `conformance.slug_mismatch` | `warn` | Filename slug drift from the title. |
| `conformance.missing_project` | `error` | Missing `project` in multi-board mode. |
| `conformance.unknown_project` | `error` | `project` outside the configured list. |
| `conformance.link_self` | `silent` | Self-link findings (opt-in). |

### Non-severity keys

Two keys in the block are not severity rules:

| Key | Default | Values |
| --- | --- | --- |
| `conformance.strict` | `false` | Boolean: undeclared headings become findings. |
| `conformance.writes` | `report` | `report` demotes findings to warnings; `block` rejects newly introduced markdown and conformance findings. |

All of these keys are settable through
`nask config set conformance.<rule> <value> --expect-version <token>`.
The structural failures — parse errors, unclosed code fences, malformed
blocks — are fixed errors and are not severity-configurable.

## `doc_sections:` — auto sections

Per doc type, which managed sections the tool maintains:

| Toggle | Default | Effect |
| --- | --- | --- |
| `history` | on | Append-only `## History` entries on writes. |
| `comments` | on | Accept and lint the threaded `## Comments` section. |
| `related` | on | Manage and lint `## Related`. |
| `toc` | off | Insert/refresh the auto `## Table of Contents` on writes. |
| `numbering` | off | Renumber headings in decimal outline form on writes. |

`doc_sections.default` applies to every type not listed. Two built-in
per-type exceptions carry `history: false` by default — `protocol` and
`research-brief` — sparsely, so their other toggles inherit the resolved
default. A configured per-type block overrides individual toggles over
the resolved layers (built-in defaults, then `default`, then the built-in
exceptions). Unknown toggle names and non-boolean values error loudly.

```yaml
doc_sections:
  default: {}
  research-brief:
    history: false
```

## `lint.blocks`

| Value | Effect |
| --- | --- |
| `heuristic` (default) | Lenient embedded-block scanning. |
| `strict` | Strict parsing; malformed mermaid/katex/math blocks become findings. |

An unknown value errors loudly — a typo must never silently fall back.

## The `.rumdl.toml` boundary

The markdown ruleset (rumdl `MD0xx` enable/disable, `MD060` table style,
excludes) lives in a vault-root `.rumdl.toml`, not in `nask.yaml`. nask
reads that file for the supported subset (`[global]` rule lists and
`flavor`, the `[MD060]` section, and `exclude` globs; `respect-gitignore`
is not honoured by `nask vault lint`, while the `nask vault fmt` walk
does honour it); `config` deliberately does not model it — it is a
foreign tool's file. See [the lint reference](nask://reference/lint) for
the supported override surface.

## See also

- [Configuration reference](nask://config/reference) — defaults and set-ability for every key.
- `nask://schema` — the effective doc-type manifest.
