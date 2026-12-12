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
| Malformed manifest | Loud config error naming the type: unknown `kind`, unknown manifest key, heading `level` outside 1–6, `min` > `max`, or an uncompilable `pattern`. |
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
        pattern: "^Summary$"   # optional regex
        min: 1                 # optional
        max: 1                 # optional
```

A shallow replacement means the declared type loses every built-in
field/section you do not restate. Run `nask vault validate` after an override:
SECTIONS findings show exactly what the new manifest expects.

## Title classification

A manifest whose `title` is `optional` (or absent) makes a doc valid
without a frontmatter title. Read-side titles fall back in order:
frontmatter `title` → first body H1 → file stem. `doc create --title`
stays mandatory; the title-less path is for hand-written docs
(`doc import`).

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
| `doc_types.<type>.sections` | The section skeleton shallow-replaced per type. |
| `doc_types.<type>.dir` | The type's base directory under the docs root; overrides the built-in family. |
| `disabled_templates` | Turns built-in templates off (shadows still win). |
| `doc_sections.<type>.<toggle>` | Auto-section toggles per type (see [conformance configuration](nask://config/conformance)). |

## See also

- [Nask doc types](nask://reference/doc-types) — the built-in type catalog.
- [Configuration reference](nask://config/reference) — every key with defaults and set-ability.
- `nask://schema` — the effective manifest for this vault.
