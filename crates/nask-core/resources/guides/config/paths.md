# Configuring paths and multi-board layout

`paths:` sets where the vault's docs and issues trees live — the default `<root>/docs` and `<root>/issues`, an external store, or a monorepo layout — and `projects:` switches the issue tree to per-project boards. Both keys relocate managed trees wholesale, so they are file-only and vetted by `nask vault doctor`.

## `paths:` — content roots

By default docs live at `<root>/docs` and issues at `<root>/issues`.
Override them for an external store or a monorepo layout:

```yaml
paths:
  docs: /absolute/or/relative/docs
  issues: store/issues
```

| Aspect | Behaviour |
| --- | --- |
| Precedence | `NASK_DOCS_DIR` / `NASK_ISSUES_DIR` env > `paths.docs` / `paths.issues` > default. |
| Relative paths | Resolve against the vault root. A relative path containing `..` is rejected with a warning (traversal above the root is not allowed); use an absolute path instead. |
| Absolute paths | Accepted: an external location is an explicit opt-in. `nask vault doctor` checks it exists. |
| Set-ability | File-only (`config set paths.docs` refuses): a wrong value redirects every content root and can strand the issue tree. |
| Overlap rules | The resolved roots must be distinct and must not nest, and neither may be the vault root itself — otherwise one file would be scanned twice or keys would go malformed. Discovery rejects such a vault loudly. |

Run `nask config where` to see which layer supplies each root, and
`nask config effective` for the resolved values the tools actually use.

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
- `nask vault doctor` validates the layout and the project directory set.

## Interaction with archive and VCS

- The archive (`.archive/`) lives under the issues root; scoped
  `.gitignore` files are written per managed tree (the repository root
  is never touched).
- Trash directories (`.trash/`) live under each content root and are
  git-ignored.
- Moving a vault's roots after content exists moves files outside git's
  view — commit the change deliberately.

## See also

- [Configuration reference](nask://config/reference) — the `paths` and `projects` rows.
- [Environment overrides](nask://config/environment) — `NASK_DOCS_DIR` and
  `NASK_ISSUES_DIR`, the layer above these keys.
- [Nask vault guide](nask://guide) — vault layout and discovery rules.
