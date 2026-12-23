# Environment overrides

Environment variables cover what a config file cannot: pinning a vault
before any configuration is read, redirecting the content trees for one
command, and setting the author identity without touching the
repository. Four variables are read; three shadow a config-file key and
win over it, and `NASK_VAULT` pins vault discovery before any
configuration is read.

## The variables nask reads

| Variable | Config counterpart | Effect |
| --- | --- | --- |
| `NASK_VAULT` | — | Pins where vault discovery starts, instead of the working directory. |
| `NASK_DOCS_DIR` | `paths.docs` | Points the docs tree at another directory. |
| `NASK_ISSUES_DIR` | `paths.issues` | Points the issues tree, and its archive, at another directory. |
| `NASK_ACTOR` | `author` | Sets the author recorded on history and comment entries. |

These four are the complete set of `NASK_*` variables the tool reads.
Two further variables affect host-side conveniences only: `EDITOR` for
the interactive edit commands, and `NO_COLOR` for colour output.
Neither changes how a vault loads.

## Precedence

Per shadowed key the order is environment > file > default: a set
variable wins over `.nask/nask.yaml`, and the file wins over the
compiled default. `NASK_VAULT` sits earlier still — it decides which
vault is opened before any configuration is read.

An empty or whitespace-only value counts as unset for each of the four `NASK_*` variables:
the file value or the default applies again, and vault discovery falls
back to the working directory. That is the deliberate CI shape — a
pipeline can export the variable unconditionally and still run
unpinned when the value is blank.

| Tree | Wins over | Falls back to |
| --- | --- | --- |
| Docs | `NASK_DOCS_DIR` | `paths.docs:` → `<root>/docs` |
| Issues | `NASK_ISSUES_DIR` | `paths.issues:` → `<root>/issues` |

## Vault discovery: `NASK_VAULT`

When the variable is set, discovery starts at that path instead of the
working directory and walks upward as usual, so it may name the vault
root or any directory inside it. An absolute value is taken as is; a
relative value resolves against the working directory. The pin is
strict — a path with no vault at or above it fails loudly rather than
falling back to the working directory:

```console
NASK_VAULT=/tmp/no-such-vault nask config where
Error: NASK_VAULT is set, but no nask vault was found at or above /tmp/no-such-vault
```

When the variable is unset, empty, or whitespace, discovery walks up
from the working directory and stops at the first directory that
contains `.nask/`.

## Content roots: `NASK_DOCS_DIR` and `NASK_ISSUES_DIR`

These shadow `paths.docs` and `paths.issues`. A relative value resolves
against the vault root (not the working directory); an absolute value
is taken as is. The archive follows the issues root, exactly as it does
for the configured equivalent.

The resolved pair is validated wherever the vault is opened: the two
trees must be distinct, must not nest, and neither may be the vault
root itself. A combination that breaks the rules fails with the
offending configuration named:

```console
NASK_DOCS_DIR=store NASK_ISSUES_DIR=store nask config where
Error: config error: paths.docs and paths.issues resolve to the same directory (/tmp/notes/store): they must be distinct trees
```

The two variables are read on each path resolution, so a change takes
effect without a restart.

## Author identity: `NASK_ACTOR`

`NASK_ACTOR` is the first stage of the author chain; resolution stops
at the first stage that yields a value:

1. `NASK_ACTOR`.
2. `author:` in `.nask/nask.yaml`.
3. The git identity at the vault root — `git config user.name`, with
   `user.email` appended as `<email>` when configured.

There is no fallback to the operating-system login name. When no stage
resolves, commands that record an author fail loudly:

```console
nask issue comment add <id> --body "Probe."
Error: no author identity: set NASK_ACTOR, add `author:` to .nask/nask.yaml, or configure git user.name (git config user.name)
```

The chain drives the actor on the history entries that record one and
on every comment entry. The command that records one reports the
resolved name, and `nask issue comment list` shows the author per
entry.

## Local edit telemetry

Edit-tool mutations emit one bounded `editToolOutcome` JSON line on
stderr per edit call, for example:

```json
{"event":"editToolOutcome","tool":"edit","match_kind":"exact","did_heal":false,"doc_type":"plain","class":"none"}
```

The event carries classification metadata only — the tool, the match
kind, the healing flag, the target-kind token, and the precondition
class — never document content or paths. It is local-only: nothing is
sent off-machine.

## Shell examples

Set a variable for one command only — the inline prefix:

```console
NASK_VAULT=/tmp/notes nask issue list
```

Export it for the whole shell session:

```console
export NASK_VAULT=/tmp/notes
nask issue list
nask vault info
```

An inline value wins over an export for that one command, and the same
forms apply to every variable:

```console
NASK_ACTOR=ci-bot nask issue update <id> --status in_progress --expect-version <token>
```

### Worked example: environment over configuration

A vault configures `paths.docs: config-docs`:

```yaml
paths:
  docs: config-docs
```

With no variable set, a document lands under the configured tree, and
the config surface reports the file as the source:

```console
nask doc create --type doc --title "From config paths"
/tmp/notes/config-docs/knowledge/from-config-paths.md
key: config-docs/knowledge/from-config-paths.md (route: frontmatter)
nask config get paths.docs
paths.docs = config-docs [file]
version: sha256:<token>
```

(`<token>` stands for the printed 64-hex digest.)

Set `NASK_DOCS_DIR` and the same command writes to the environment's
directory instead; the variable wins before the file is consulted:

```console
NASK_DOCS_DIR=env-docs nask doc create --type doc --title "From env override"
/tmp/notes/env-docs/knowledge/from-env-override.md
key: env-docs/knowledge/from-env-override.md (route: frontmatter)
NASK_DOCS_DIR=env-docs nask config get paths.docs
paths.docs = env-docs [env env]
version: sha256:<token>
```

The `env` source marker in the row signals an active override.

## Inspecting what is in effect

| Command | What it shows |
| --- | --- |
| `nask config where` | The resolved vault root and config path, plus the variables set among the four. |
| `nask config get <key>` | One key with its resolved source: `env` (shadowed), `file`, or `default`. `nask config list` reports every key the same way. |
| `nask config effective` | The values the tools enforce — workflow, archive, gating, and the schema lists. |

For example, a pinned run reports both variables in effect:

```console
NASK_VAULT=/tmp/notes NASK_ACTOR=ci-bot nask config where
root: /tmp/notes
config: /tmp/notes/.nask/nask.yaml (exists)
env: NASK_VAULT=/tmp/notes
env: NASK_ACTOR=ci-bot
version: sha256:<token>
```

The MCP `config` tool carries the same `where`, `list`, `get`,
`effective`, and `check` actions.

## See also

- [Configuration overview](nask://config/overview) — the configuration model
  this page extends.
- [Configuring paths and multi-board layout](nask://config/paths) — the content
  roots the two directory variables shadow.
- [Using nask as an MCP server](nask://guide/mcp) — the client entry
  that carries these variables into a spawned server.
