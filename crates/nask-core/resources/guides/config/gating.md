# Configuring tool gating

The `tools:` block decides which tools the MCP server and the CLI serve.
It is configured in `.nask/nask.yaml` and hot-reloads lazily: there is
no filesystem watcher; the MCP server checks the file mtime on the next
`tools/list` call, reloads the filter if the file changed, and only then
emits `notifications/tools/list_changed`.

## Shape

```yaml
tools:
  preset: safe            # all | safe | all-write
  deny: [edit]            # explicit disables, beat the preset
  enable: [doc_create]    # explicit enables, beat deny and preset
  clients:
    some-client-name:     # per-client block, keyed by MCP client name
      preset: all
      deny: [issue_archive]
```

Precedence: `enable` > `deny` > `preset`. Default preset: `all`.

| Preset | Effect |
| --- | --- |
| `all` | Every tool enabled (the default). |
| `safe` | Tools annotated destructive are denied; non-destructive writes (issue create/update, config set, restore) pass. |
| `all-write` | Every tool enabled, destructive included. |

## Enforcement

- **MCP:** `list_tools`, `get_tool`, and `call_tool` all enforce; a gated
  tool is absent from listings and rejected at call time.
- **CLI:** gated commands are hidden from `--help` AND rejected at parse
  time with a loud message naming the gate — both transports enforce.
- **Unknown names are fatal.** A typo in `deny`/`enable`, or a tool name
  retired by a surface change, errors loudly at startup rather than
  silently no-oping. `nask vault doctor fix` rewrites retired names to their
  current routes.
- **The always-enabled floor:** `config` (read), `vault_info`, and
  `validate` are never disabled, so a gating edit can always be
  inspected and repaired from the tool surface.
- **Doctor exemption:** the `nask vault doctor` root command is exempt from
  gating, so the repair path survives any gate.

## Write safety

`tools:` mutation is file-level: every `tools.*` key is file-only, so
`nask config set tools.preset safe --expect-version <token>` (and the
same form for the other `tools.*` keys) refuses with a file-edit
pointer. The reason is self-lockout cost: a programmatic write could
disable the very tool that would re-enable it. The file is the recovery
surface, and the floor plus the `vault doctor` exemption keep a bad edit
visible and repairable.

## See also

- [Configuration reference](nask://config/reference) — the `tools.*` rows.
- [Using nask as an MCP server](nask://guide/mcp) — client entries and
  the per-client names this block keys on.
- [Nask vault guide](nask://guide) — vault layout and tool usage.
