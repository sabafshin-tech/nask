# nask

<img src="./assets/brand/compact.svg#gh-light-mode-only" alt="nask wordmark" width="180">
<img src="./assets/brand/compact-dark.svg#gh-dark-mode-only" alt="nask wordmark" width="180">

[![Licence: MIT OR Apache-2.0](https://img.shields.io/badge/Licence-MIT%20OR%20Apache--2.0-blue)](#licence) [![Release](https://img.shields.io/github/v/release/sabafshin-tech/nask?include_prereleases)](https://github.com/sabafshin-tech/nask/releases) ![MSRV: 1.97](https://img.shields.io/badge/MSRV-1.97-blue)

A typed, schema-enforced Markdown knowledge base for your repository. Docs and
issues live as plain Markdown in one vault and one graph, and one binary reads
and writes both from the command line or over MCP.

> nask is in beta: the first public release is `v0.1.0-beta.1`.

## What nask is

Nask keeps durable knowledge and tracked work in one git-native vault. Typed
documents live under `docs/`, the issue queue under `issues/`, and a link graph
ties the two together. Both trees are ordinary Markdown, so they commit, diff,
and review like any other file. Integrity comes from git rather than from a
stored hash, so reformatting a file in another editor changes nothing but the
diff.

| Path | Holds |
| --- | --- |
| `docs/` | Typed documents, one file per document |
| `issues/` | The issue queue, one directory per status, and the archive of closed issues |
| `.nask/` | Configuration, templates, and the search index |

A document is frontmatter plus a body, and the type decides what both must
carry:

```markdown
---
id: "<generated>"
type: "doc"
title: "Retry policy for the ingest job"
status: "draft"
created: "2026-10-15T09:12:04Z"
updated: "2026-10-15T09:12:04Z"
---

# Retry policy for the ingest job

## Summary

Ingest retries three times with exponential backoff, then parks the batch
for review.
```

`nask vault validate` checks the file against the manifest for its type: the
frontmatter fields, the required body sections, and the links.

Repository knowledge and repository work usually live somewhere else: notes in a
wiki, the backlog in a hosted tracker, the code in git. Keeping them apart costs
a synchronisation step that drifts. Nask puts both trees in the repository as
Markdown, so they inherit the history, review, and backup story the code
already has.

Nask is a tool for people first: the command line carries the larger surface,
and the same vault is served to AI agents over MCP as a first-class second
channel.

## Why I built it

I built nask because I wanted one place for my notes and my work, and I wanted that place to be the project itself, not an account I log in to. I write in short lines, and I wanted those lines to sit next to the code rather than somewhere else.

You type a search and wait while a service answers. The index lives in the vault, so the answer comes from the disk in front of you.

You want to read the record on a train, or on a machine with no network at all. The vault is a directory you already have, so it opens and searches without a connection.

The documents open in one product and nowhere else. They are ordinary Markdown here, so they open in whatever editor you already use and they diff like code.

Your agent works on a copy, you work on another, and the two drift. It reads the same files you do, over the same vault, so a change either of you makes is a change the other can see.

I built nask because a project's record should be part of the project, and because I wanted an agent to read that record rather than a copy of it.

## Highlights

- Documents are typed and schema-enforced: each declares a type in its
  frontmatter and is checked against that type's manifest, with every finding
  reported by rule and line.
- Issues live in the repository with statuses, priorities, labels, and a
  parent/child hierarchy, and move through a status machine that names the
  allowed targets when a transition is rejected.
- Docs and issues form one graph. References resolve across both trees and are
  validated in both directions.
- Writes are versioned. Every edit carries a freshness token, and a stale token
  is rejected instead of overwriting a change that landed first.
- One binary carries both surfaces. `nask` is the command line, and `nask mcp`
  serves the same vault to an MCP client over stdio or streamable HTTP; every
  MCP tool has a CLI counterpart, and the CLI carries commands of its own.
- Search is a ranked query DSL over docs and issues, with field filters
  (`type:`, `status:`, `links:`) and scopes.
- Each doc type ships a template skeleton, and `nask vault doctor fix` backfills
  a required section that is missing.

## Quick start

Build the binary from a checkout (Rust 1.97 or newer):

```console
cargo install --path crates/nask-cli
```

Create a vault and put something in it:

```console
nask init --prefix NASK
nask issue create --title "First issue"
nask doc create --type doc --title "First document"
```

Validate the vault and search it:

```console
nask vault validate
nask search "first"
```

A clean vault reports `All 2 notes validated` and exits `0`; findings are
reported with their rule and line. `nask init` prints two notices about skipped
`.gitignore` files when the `docs/` and `issues/` trees do not exist yet: the
first write into each tree creates it, and `nask vault doctor fix` writes the
skipped files afterwards. The vault is usable without that step.

Serve the vault to an MCP client over stdio, the default:

```console
nask mcp
```

## Documentation

The guide ships with the repository under [`wiki/guide/`](wiki/guide/), and the
binary serves the same pages as `nask://guide`:

```console
nask resource get nask://guide
```

[Getting started](wiki/guide/getting-started.md) walks the first run end to end,
[Overview](wiki/guide/overview.md) explains the vault model, and [Using nask as
an MCP server](wiki/guide/mcp.md) covers client wiring. The reference pages
under `wiki/reference/` document the command tree, the query grammar, and the
edit surface, and `wiki/config/` documents every configuration key.

## Feedback and participation

Bug reports, ideas, and questions go through [GitHub Discussions](https://github.com/sabafshin-tech/nask/discussions), where the intake forms ask for what makes a report actionable. Issues and pull requests are restricted to collaborators by design, and [CONTRIBUTING](CONTRIBUTING.md) explains the reasoning and what to expect. Security problems never go in a public discussion: report them privately through [SECURITY.md](SECURITY.md).

## Status

nask is in beta: the first public release is `v0.1.0-beta.1`. It uses 0.x versioning, and no compatibility promise is made before 1.0: the command line, the vault format, and the MCP surface can all change. There is no published package yet, so the binary is built from a checkout.

## Licence

The workspace is Apache-2.0 ([`LICENSE`](LICENSE)); `crates/nask-core` is MIT
([`LICENSE-MIT`](LICENSE-MIT)).
