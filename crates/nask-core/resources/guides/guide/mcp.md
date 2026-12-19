# Using nask as an MCP server

The `nask` binary carries the MCP server: `nask mcp` serves the vault
over stdio, the default, or over streamable HTTP with `--http`. This
page covers the client configuration, how the server selects a vault,
the transport options, and the failures that surface at startup.

## Client configuration

MCP clients read a JSON configuration naming the server command. The
canonical stdio entry:

```json
{
  "mcpServers": {
    "nask": {
      "command": "nask",
      "args": ["mcp"],
      "env": {
        "NASK_VAULT": "/home/you/notes-vault"
      }
    }
  }
}
```

- `command` names the executable and `args` runs the MCP subcommand:
  the server is one more subcommand of the single `nask` binary, not a
  separate executable.
- `env` carries the variables for the spawned process. `NASK_VAULT`
  pins the vault, so the entry works whatever directory the client
  starts the server from.
- An entry without `env` falls back to discovery from the server's
  working directory — see the next section.

The `env` key is a common trap. Client formats differ in the name of
the variable block; an entry written for a different format either
fails validation or spawns the server without the variables, and the
vault then fails to load. When that happens, check this key first.

## How the server finds the vault

The client spawns the server process, so the server starts with
whatever working directory the client gives it — commonly the
directory the client configuration or workspace lives in. Selection
runs in one order:

1. `NASK_VAULT`, when the entry's `env` block sets it. A relative
   value resolves against the spawn directory; the pin then walks
   upward from there, and a value naming no vault fails loudly instead
   of falling back.
2. Otherwise, discovery walks up from the spawn directory and stops at
   the first directory containing `.nask/`.

The found vault's `.nask/nask.yaml` then supplies everything else —
content roots, author, gating — exactly as for the CLI. Prefer an
absolute `NASK_VAULT` when the client's spawn directory is not under
your control.

## Transports

**stdio** (the default) carries newline-delimited JSON-RPC frames on
stdout, and logs go to stderr, so stdout stays protocol-pure for the
client.

**Streamable HTTP** starts with `--http`; the server binds the address
and serves the endpoint at `http://<bind>:<port>/mcp`:

```console
nask mcp --http
nask mcp: serving MCP over HTTP on http://127.0.0.1:8300/mcp
```

| Flag | Effect |
| --- | --- |
| `--bind <ADDR>` | Address to bind; default `127.0.0.1` (loopback). |
| `--port <N>` | Port to bind; default `8300`. |
| `--allowed-hosts <LIST>` | Additional Host values, comma-separated; the loopback defaults stay allowed. |
| `--allowed-origins <LIST>` | Allowed browser Origin values, comma-separated; setting any enables Origin validation for requests that carry one. |

A non-loopback bind without both allowlists is refused before the
socket opens:

```console
nask mcp --http --bind 0.0.0.0
Error: serve MCP over HTTP

Caused by:
    refusing to bind 0.0.0.0: a non-loopback address needs an explicit allowlist — pass --allowed-hosts <host[:port],...> and --allowed-origins <scheme://host[:port],...> (for example --allowed-hosts myhost:8300 --allowed-origins http://myhost:8300), or keep the loopback default and put a reverse proxy in front
```

A client that speaks HTTP carries the endpoint URL in its server entry
in place of `command` and `args`; the field names follow the client's
format. The loopback default is the safe posture — exposing the port
to a network is a reverse-proxy decision.

## Discovery and gating

Clients learn the server's surface through the handshake their
protocol revision defines: `server/discover` on the 2026-07-28
protocol, `initialize` on earlier revisions. The server advertises
tools, resources, prompts, completions, and its instruction text;
resource list entries carry a title, and page entries carry audience annotations for list UIs.

The vault's `tools:` block gates tool surfaces per client, keyed by the
client's name; a gated tool is reported as disabled rather than
unknown. Resources and prompts are not gated. The block is documented
on [Configuring tool gating](nask://config/gating).

## Troubleshooting

| Symptom | Meaning | Recovery |
| --- | --- | --- |
| `no nask vault found at or above <dir>` | the spawn directory is not inside a vault and `NASK_VAULT` is unset | add an absolute `NASK_VAULT` to the `env` block, or start the client from the vault |
| `NASK_VAULT is set to <path>, but no nask vault was found at or above it` | the pinned path names no vault | correct the path or unset the variable |
| the client cannot start the server | `nask` is not on the client's PATH | point `command` at the absolute binary path |
| the vault does not load although the entry carries `NASK_VAULT` | the `env` key spelling was not recognised | check the key against the client's format |
| some tools are missing from the client | the vault's `tools:` block gates them | inspect with `nask config effective`; see the gating page |

## See also

- [Notes for agents](nask://guide/agents) — the tool, resource, and prompt
  channels.
- [Configuring tool gating](nask://config/gating) — the `tools:` block
  and its per-client keys.
- [Environment overrides](nask://config/environment) — every variable
  the server entry can carry.
- [Troubleshooting and recovery](nask://guide/troubleshooting) — the wider
  failure map.
