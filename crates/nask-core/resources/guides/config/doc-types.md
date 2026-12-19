# Configuring doc types

The doc-type manifest is built-in: it is compiled into the binary.
Per-vault customisation lives in `nask.yaml` under `doc_types:`; no
user-written schema file is read.

## Override model

| Aspect | Behaviour |
| --- | --- |
| Semantics | `doc_types.<type>` REPLACES the built-in manifest for that type wholesale — fields AND sections. There is no deep merge. |
| New types | A type name the built-ins do not declare REGISTERS A NEW DOC TYPE. Creating a doc of that type then requires a matching template at `.nask/templates/docs/<type>/<type>.md`; `--body-file` on `doc create` is the escape hatch. |
| Auto fields | `id`, `created`, `updated` stay implicit and reserved on every type. Declaring them matches the injection; declaring any other field `kind: auto` is rejected. |
| Malformed manifest | Loud config error naming the type: unknown `kind`, unknown manifest key, heading `level` outside 1–6, `min` > `max`, an uncompilable `pattern`, a section-name template that does not parse or uses a variable outside `{title}`, a `pattern` beside a templated `name`, or a static `name` that is empty or whitespace-only. |
| `issue` | Not overridable — the tracker owns issue shape. |

## The entry shape

```yaml
doc_types:
  doc:
    fields:
      title:
        kind: mandatory        # mandatory | optional | custom
        field_type: string     # string | int | bool | list | map (optional)
    sections:
      - name: "Summary"
        level: 2               # 1-6 (optional)
        kind: required         # required | optional | repeatable
        pattern: "^Summary$"   # optional regex, any section kind
        min: 1                 # optional
        max: 1                 # optional
      - name: "What {{ title }} is"  # minijinja template; only `title` is legal
        kind: required
```

A shallow replacement means the declared type loses every built-in
field/section you do not restate. Run `nask vault validate` after an override:
SECTIONS findings show exactly what the new manifest expects.

A section `name` may be a minijinja template whose only legal variable is
`title`; a name without template syntax renders to itself byte for byte.
`pattern` is never interpolated and cannot sit beside a templated name.
The declaration resolves per document from the frontmatter `title` (a
docs-tree document); unresolved templated declarations are reported as a
`SECTIONS` finding at the configured `sections` severity, never resolved
from a display-title fallback.

A `dir` may be declared beside `fields` and `sections`, but it does not
shape the manifest: it is a placement key, and a manifest override needs
`fields` to pass the manifest parser (`sections` is optional beside
it). A `dir`-only entry is accepted only as a placement override of a
built-in type; for a new type the dir loader refuses it as naming no
doc type.

## Placement directories

`doc_types.<type>.dir` declares a type's base directory under the docs
root. By default, placed types follow their built-in family — knowledge
base → `knowledge/`, architecture and engineering → `engineering/`,
research → `research/`, planning → `planning/` — except `adr`, which
keeps `adr/`, and `research-note`, which keeps `research/<category>/`.
`dir` overrides that base directory for any placed type; the seven
register types (`changelog`, `contributing-guide`, `code-of-conduct`,
`security-policy`, `vulnerability-advisory`, `bug-report`, `agents`)
carry no placement and a `dir` declared for one is refused.
`research-note` may declare only `research`, because its category is its
subdirectory.

The value is a portable relative path: one or more `/`-separated
segments, each with no leading or trailing dot, no backslash, no colon,
no Windows-reserved character (`<` `>` `"` `|` `?` `*`), no control
character, no U+FEFF, no whitespace, and no reserved device name (`CON`,
`PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, their superscript
variants, `CONIN$`, `CONOUT$`, `CLOCK$`). The rule is platform-independent
so a committed config means the same thing on every clone; the editor
schema accepts the device names as a documented superset, and every write
refuses them.

`dir` is a file-only key: `nask config set` does not accept it. Edit
`.nask/nask.yaml` and run `nask config check`: a value the resolver cannot
honour is refused there and again at every create/import that resolves
placement.

## Title classification

A manifest whose `title` is `optional` (or absent) makes a doc valid
without a frontmatter title. Read-side titles fall back in order:
frontmatter `title` → first body H1 → file stem. That fallback is for
presentation only: a templated section declaration resolves from the
frontmatter `title` alone, so a title-less document reports an unresolved
declaration. `doc create --title` stays mandatory; the title-less path is
for hand-written docs (`doc import`).

## Editor support

`nask config schema --print` describes the `doc_types:` entry shape for
`yaml-language-server`, including the field/section enums. It is static:
it never enumerates your concrete types. The EFFECTIVE manifest —
built-ins plus your overrides, exactly what conformance enforces — is
`nask://schema`.

## Related keys

| Key | Role |
| --- | --- |
| `doc_types.<type>.fields.<field>.kind` | Field requirement kind. |
| `doc_types.<type>.fields.<field>.field_type` | Frontmatter value-type enforcement (FRONTMATTER rule). |
| `doc_types.<type>.fields.<field>.enum_values` | Closed value set for a field (implies a string field; FRONTMATTER rule). |
| `doc_types.<type>.sections` | The section skeleton shallow-replaced per type. |
| `doc_types.<type>.dir` | The type's base directory under the docs root; overrides the built-in placement directory for a placed type. File-only, portable-value rule, refused for the register types. |
| `disabled_templates` | Turns built-in templates off (shadows still win). |
| `doc_sections.<type>.<toggle>` | Auto-section toggles per type (see [conformance configuration](nask://config/conformance)). |

## See also

- [Nask doc types](nask://reference/doc-types) — the built-in type catalog.
- [Configuration reference](nask://config/reference) — every key with defaults and set-ability.
- `nask://schema` — the effective manifest for this vault.
