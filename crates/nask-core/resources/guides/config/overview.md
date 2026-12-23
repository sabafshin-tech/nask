# Configuration overview

`nask.yaml` lives at `.nask/nask.yaml` inside the vault and is the only
nask-owned configuration file. Lint and formatting also read a
vault-root `.rumdl.toml`, the third-party ruleset whose supported
override surface is described on the [conformance page](nask://config/conformance)
and in the [lint reference](nask://reference/lint). Everything else is
compiled into the binary as a default; `nask.yaml` is a delta on top of
those defaults.

## Mental model

| Layer | What it is |
| --- | --- |
| Defaults | Compiled in. A missing key means "use the default"; a key you delete resumes the default. |
| File | `.nask/nask.yaml` — tracked in git, comment-friendly, edited by hand or through `nask config`. |
| Environment | Three keys have env shadows that WIN over the file — `NASK_DOCS_DIR`, `NASK_ISSUES_DIR` (paths) and `NASK_ACTOR` (author); `NASK_VAULT` pins vault discovery before any configuration is read. |

Precedence, per key: environment > file > default. The
[Environment overrides](nask://config/environment) page carries the variable
inventory, the exact semantics, and the shell forms.

Unknown keys are rejected at the points that check them: `nask config
check`, `nask vault doctor`, and a `config set`/`unset` candidate fail
on an unknown key at the top level and inside every closed block
(`paths`, `archive`, `conformance`, `deps`, `index`, `lint`, `tools`,
`git_links`, `graph`), so a misspelled block name or a stray key cannot
leave a setting silently unapplied. Ordinary commands load the
recognised keys and proceed, and `nask config list` surfaces unknown
top-level keys as an informational `unrecognized` row (`nask config
check` reports the same key as a finding). The open-ended namespaces are
the exception: in `types`, `issue_fields`, `doc_types`, `doc_sections`,
`managed_paths`, and `tools.clients` the child *name* is yours to
choose — a type, field, toggle, client, or registered file path — so it
stays tolerated, and the entry *shape* underneath is closed, with one
exception: a `tools.clients.<id>` block tolerates an unknown sub-key, so
a typo inside a client block passes silently. `status_oslc_state` is
keyed by the core status names, not by a name you choose. The
`version:` marker records the config format and is reserved for a format
change.

## Inspecting the surface

| Command | What it answers |
| --- | --- |
| `nask config list` | Every known key with its resolved value and source (`default`/`file`/`env`), plus unknown top-level keys as an informational `unrecognized` row — `nask config check` reports the same key as a finding. |
| `nask config get <KEY>` | One key: the resolved value and source (or `(unset; default: …)`) plus the version token; `--json` carries the full typed row (`key`, `domain`, `kind`, `strictness`, `set_ability`, `default`, `effect`, `env`, `present`, `source`, `value`, `raw`, `dynamic`), with `version` added on the get envelope, and `--raw` prints the raw value. |
| `nask config effective` | What nask actually enforces: the resolved status machine, archive policy, gating set, index/graph policy, and the effective schema type lists. |
| `nask config where` | Discovery facts: vault root, config path, and the env overrides in effect. |
| `nask config check` | Runs every loader against the current file; never writes. Exit 1 when a loader finds something. |
| `nask config schema --print` | The editor JSON Schema (Draft 7) for `nask.yaml`, for `yaml-language-server`. |

The same information is served over MCP: the `config` tool carries the
`list`, `get`, `effective`, `where`, and `check` actions, and the
[Configuration reference](nask://config/reference) page carries the complete key
table.

## Changing configuration

Two paths, by key class:

- **Scalars** — `nask config set <KEY> <VALUE> --expect-version <token>`
  (and `unset`, plus `--add`/`--remove` for list-managed keys such as
  `disabled_templates`). `--expect-version` is mandatory, with the token
  a read returned (`nask config list`, `nask config get`, `nask config
  where`). Writes validate the RESULT with every loader, patch the YAML
  losslessly (comments and untouched bytes outside the edited region
  survive), and write atomically.
- **Structured or layout-affecting keys** — every key the
  [configuration reference](nask://config/reference) marks `file` in its `Set`
  column (including `managed_paths`, the archive status lists, and
  `status_oslc_state.<status>`). `config set` refuses these with the
  reason; edit `.nask/nask.yaml` directly (or `nask config edit`).

Write-safety properties, in order:

1. **Validate the result, not the value.** Cross-key invariants — a
   machine key (`status_custom` / `status_sequence` / `status_exit_rules`)
   without `status_fsm`, a machine without a sequence, an
   archive status outside the machine, an unknown tool name, an unknown
   top-level key — are caught before anything is written. A rejected
   write leaves zero bytes changed.
2. **Lossless patch.** Only the edited region is rewritten; comments,
   key order, and style elsewhere are preserved byte-for-byte. One
   corner: when an `--add` to a block sequence would fuse a comment
   directly after the sequence into the new item, the sequence is
   rewritten instead and that comment can be dropped — the sequence
   values themselves stay exact.
3. **Version-token CAS.** Every write takes the token a read served
   (`nask config list` prints it). A stale token rejects loudly with the
   current token; re-read and retry.
4. **Atomic write.** Same-directory temp file + rename, the shared
   writer every mutation uses.
5. **No-op byte stability.** Setting a value to its current value writes
   nothing and returns the same token.

## Refusal classes

| Verdict | Meaning | Recovery |
| --- | --- | --- |
| `set` | A scalar `config set` may write it. | — |
| `set-list` | A list key managed with `--add`/`--remove`. | — |
| `file` | File authoring only: structured manifests or layout-affecting values (a wrong `paths` value strands content roots; a wrong `tools` value can lock tools out). | Edit `.nask/nask.yaml` or `nask config edit`. |
| `read-only` | Init-owned (`version`, `prefix`) — `version` is the config-format marker with no runtime reader; changing `prefix` splits id identity. | Edit the file deliberately if you must. |
| `rejected` | The loaders reject the key (`id_length`). | Remove it. |

## Repair

`nask vault doctor` reports config problems and `nask vault doctor fix` repairs
what it can (including retired tool names in `tools:`). The `vault doctor`
command itself is exempt from tool gating, so a bad gating edit is always
repairable from the terminal, and the file remains the universal recovery
surface.

## See also

- [Configuration reference](nask://config/reference) — the complete key table
  (generated from the registry that also drives `config list`).
- [Environment overrides](nask://config/environment) — the variables that
  shadow the file, and their precedence.
- [Nask vault guide](nask://guide) — vault layout and tool usage.
