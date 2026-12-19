# Configuring paths and multi-board layout

`paths:` sets where the vault's docs and issues trees live — the default `<root>/docs` and `<root>/issues`, an external issues store, or a monorepo layout — `projects:` switches the issue tree to per-project boards, and `managed_paths:` registers Markdown files managed in place outside those trees. All three keys are file-only, and `nask vault doctor` vets the layout they describe.

## `paths:` — content roots

By default docs live at `<root>/docs` and issues at `<root>/issues`.
Override them for a monorepo layout, or point `issues` at an external
store outside the vault root:

```yaml
paths:
  docs: config-docs
  issues: store/issues
```

| Aspect | Behaviour |
| --- | --- |
| Precedence | `NASK_DOCS_DIR` / `NASK_ISSUES_DIR` env > `paths.docs` / `paths.issues` > default. |
| Relative paths | Resolve against the vault root. A relative path containing `..` warns that it escapes the vault root and falls back to the default directory; `nask config check` still exits `0`. |
| Absolute paths | `paths.issues` may point outside the vault root: an external issues store is an explicit opt-in. `paths.docs` must resolve inside the vault root; an external document store is refused by `doc create` and `doc import`. `nask vault doctor` checks the configured directory exists. |
| Set-ability | File-only (`config set paths.docs` refuses): a wrong value redirects every content root and can strand the issue tree. |
| Overlap rules | The resolved roots must be distinct and must not nest, and neither may be the vault root itself — otherwise one file would be scanned twice or keys would go malformed. Discovery rejects such a vault loudly. |

Run `nask config where` to see which layer supplies each root, and
`nask config effective` for the resolved values the tools actually use.

## `managed_paths:` — the in-place register

`managed_paths:` names repository Markdown files that nask manages where they
already live, outside the content roots: a `README.md` at the repository root,
a `CONTRIBUTING.md`, a `.github/PULL_REQUEST_TEMPLATE.md`. Each key is the
file's vault-root-relative path; each value is the doc type declared for it.
The register is written by `nask doc import` for a file that already exists
and by `nask doc create --path` for a new one. `doc create --path` refuses a
destination the register already declares; both routes refuse a new key that
differs only by ASCII case from an existing one. Re-importing a registered
path is a no-op when the declared type matches or updates the entry's
declared type when `--type` names another, leaving the file untouched.

```yaml
managed_paths:
  README.md: raw
  .github/PULL_REQUEST_TEMPLATE.md: raw
```

| Aspect | Behaviour |
| --- | --- |
| Key shape | Vault-root-relative, `/`-separated, and ending in `.md` exactly. No `./` prefix, no `..`, and no absolute form: a key that is not already relative to the vault root is a config error, not a path to normalise. |
| Declared type | Any doc type the schema declares — a built-in or a `doc_types:` registration. The value must be one non-empty string: a non-string or empty value is a config error naming the key. A frontmatter-free file validates its fields against exactly `{type, title}` (the title is the first body heading, then the file stem) and its sections against the type's section manifest; a type whose manifest requires a mandatory field outside `{type, title}` is reported at validation (`missing mandatory field: <field>`), and `nask doc create --path` refuses it before writing. An unknown declared type is a finding naming the type: the vault opens, the file keeps rendering, and validation reports the unknown type rather than a fallback. Re-importing the path with another `--type` updates the entry's declared type and leaves the file untouched. |
| Missing or moved file | A finding, not a load error. The vault opens, and whole-vault `nask vault validate` and `nask vault lint` report the entry by path (a scoped run stays scoped), as does `nask vault doctor`, so the repair surface stays available. `nask vault doctor fix` removes the entry and reports the removal by path; nothing recreates the file. The entry is never counted as a document. For a moved file the finding names the declared type and the remedy, `nask doc import <new-path> --type <type>` at its new path. |
| Gitignored path | A `warn` finding naming the path and the reason (the register is committed, the file is not), never fatal: a local ignore change does not brick the vault. `nask vault doctor fix` removes the entry and leaves the file untouched. |
| Case mismatch | A `warn` finding when the key's on-disk spelling differs only by ASCII case. Where the key's exact path exists, the names are one file and `nask vault doctor fix` rewrites the key to the full on-disk spelling; where the exact path does not exist and only a case variant does, the entry is stale, the key is not rewritten, and the finding offers the variant. |
| Frontmatter block | A registered file carrying its own frontmatter block at byte 0 has two identities: a report-only finding, and `nask vault doctor fix` leaves both the entry and the file byte-identical. A fenced example containing `---` is body content and is not reported. |
| Path type | A key naming a directory, an ancestor that is not a directory, a symlinked component, or a path that cannot be inspected is a report-only finding naming the path. |
| Set-ability | File-only (`config set managed_paths` refuses): the register is a mapping, hand-edited in `nask.yaml`. |
| Duplicate keys | A config error, never last-wins: a path appears at most once, and two keys that differ only by ASCII case are rejected on every platform. |
| Content-root overlap | A config error: a registered path inside `paths.docs` or `paths.issues` would give one file two identities. The vault does not open, so the repair is a config decision: remove the entry or move the file out. |

A register that fails a key-shape, duplicate, case, content-root or
declared-type value-shape check stops the vault from loading: `nask config
check` and every vault command report the offending key. The declared-type
check is a value-shape check only: a non-string or empty value is fatal, while
a non-empty string with no matching schema type is a report-only finding
(`MANAGED-UNKNOWN-TYPE`), so the vault opens. The filesystem-state checks
report findings on a vault that opens, so a deleted file never blocks the
vault from opening.

The `managed` doctor area carries these findings and repairs the register by
editing `.nask/nask.yaml` only — it never writes a registered file.
`nask vault doctor fix --only managed` runs the register repair alone; the
area sits before `index` in the catalogue, so a full fix run observes a
register write and rebuilds the index when the write moved its fingerprint.

## Multi-board (`projects:`)

`projects:` switches the issue tree to `issues/<project>/<status>/`:

```yaml
projects:
  - core
  - docs
```

- `project` becomes mandatory at `issue create` and is enforced by the
  `missing_project` / `unknown_project` conformance rules.
- Archives become per-project (each project tree carries its own
  `.archive/`).
- The key is file-only: it relocates issue trees wholesale.
- `nask vault doctor` validates the issue status-directory layout; missing or unknown `project` values are reported by `nask vault lint` and `nask vault validate` (`MISSING-PROJECT` / `UNKNOWN-PROJECT`).

## Interaction with archive and VCS

- The archive (`.archive/`) lives under the issues root; scoped
  `.gitignore` files are written per managed tree (the repository root
  is never touched).
- Doc trash lives under `<docs>/.trash/` and issue trash is
  `<issues>/.archive/trash.jsonl`; the scoped `.gitignore` files ignore
  both.
- Moving a vault's roots after content exists moves files outside git's
  view — commit the change deliberately.

## See also

- [Configuration reference](nask://config/reference) — the `paths`, `projects` and `managed_paths` rows.
- [Environment overrides](nask://config/environment) — `NASK_DOCS_DIR` and
  `NASK_ISSUES_DIR`, the layer above these keys.
- [Nask vault guide](nask://guide) — vault layout and discovery rules.
