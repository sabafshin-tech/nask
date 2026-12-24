# nask

<p align="center">
  <img src="./assets/brand/compact.svg#gh-light-mode-only" alt="nask wordmark" width="180">
  <img src="./assets/brand/compact-dark.svg#gh-dark-mode-only" alt="nask wordmark" width="180">
</p>

[![Licence: Apache-2.0 / MIT](https://img.shields.io/badge/Licence-Apache--2.0%20%2F%20MIT-blue)](#licence) [![Release](https://img.shields.io/github/v/release/sabafshin-tech/nask?include_prereleases)](https://github.com/sabafshin-tech/nask/releases) ![MSRV: 1.98](https://img.shields.io/badge/MSRV-1.98-blue) [![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/sabafshin-tech/nask/badge)](https://scorecard.dev/viewer/?uri=github.com/sabafshin-tech/nask) [![OpenSSF Best Practices](https://www.bestpractices.dev/projects/18438/badge)](https://www.bestpractices.dev/projects/18438)

A typed, schema-enforced Markdown knowledge base for your repository. Docs and
issues live as plain Markdown in one vault and one graph, and one binary reads
and writes both from the command line or over MCP.

> nask is in beta: the latest public release is on the [releases page](https://github.com/sabafshin-tech/nask/releases).

## What nask is

### The name

nask is a Persian word, written نسک, and it comes from Middle Persian. It names a division of the Avesta, the Zoroastrian canon: one part of the whole, and a complete book in its own right. In modern Persian the everyday words for a folder or a notebook are پوشه (pooshe) and دفترچه (daftarche), the same kind of thing nask names: a whole record kept as one volume. The vault follows the same shape: a project's record, whole in itself, kept with the project.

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

A document is frontmatter plus a body, and the type decides what both must carry. The `id` carries the vault prefix — the quick start creates a `NASK` vault, and the collapsed example below uses the `DEMO` prefix:

<details>
<summary>Example document</summary>

```markdown
---
id: "DEMO-a1b2c3"
type: "doc"
title: "Retry policy for the ingest job"
status: "draft"
created: "2026-10-15T09:12:04Z"
updated: "2026-10-15T09:12:04Z"
---

# Retry policy for the ingest job

## Summary

Ingest retries three times with exponential backoff, then parks the batch for review.

## Context

The ingest job retries transient upstream errors; this note records the policy for the operators who watch the queue.

## Details

Each retry waits 2^n seconds, up to three attempts; after the third failure the batch is parked for review.

## Related

- [Queue operations runbook](./queue-operations-runbook.md) — the runbook the parked batch is handed to.
```

</details>

`nask vault validate` checks the file against the manifest for its type: the frontmatter fields, the required body sections, and the links.

Repository knowledge and repository work usually live somewhere else: notes in a
wiki, the backlog in a hosted tracker, the code in git. Keeping them apart costs
a synchronisation step that drifts. Nask puts both trees in the repository as
Markdown, so they inherit the history, review, and backup story the code
already has.

Nask is a tool for people first: the command line carries the larger surface,
and the same vault is served to AI agents over MCP as a first-class second
channel.

### Why I built it

I built nask because I wanted one place for my notes and my work, and I wanted that place to be the project itself rather than an account I log in to. The vault is a directory of Markdown in the repository: a search answers from the disk in front of you, the record opens with no network, the files diff like code, and an agent works from the same vault. The record belongs to the project, and the agent and I work on the same files.

## Highlights

- Documents are typed and schema-enforced: each declares a type in its
  frontmatter and is checked against that type's manifest, with findings
  reported by rule and line in scoped and `--json` runs (the whole-vault
  summary is a sample — see [Quick start](#quick-start)).
- Issues live in the repository with statuses, priorities, labels, and a
  parent/child hierarchy, and move through a status machine whose
  rejected transitions name the allowed targets for a rule-listed source
  or the next sequence step and close wall for a rule-less source.
- Docs and issues form one graph. References resolve across both trees and are
  validated in both directions.
- Writes are versioned. A stale token is rejected instead of overwriting a
  change that landed first; core edit classes require a freshness token, and
  the documented token-optional classes and anchor-only search-replace opt-out
  rely on the live bytes or a unique live anchor.
- One binary carries both surfaces. `nask` is the command line, and `nask mcp`
  serves the same vault to an MCP client over stdio or streamable HTTP; every
  MCP tool has a CLI counterpart, and the CLI carries commands of its own.
- Search is a ranked query DSL over docs and issues, with field filters
  (`type:`, `status:`, `links:`) and scopes.
- Each built-in doc type ships a template skeleton; a custom
  `doc_types:` type needs a user template (or a body override), and
  `nask vault doctor fix` backfills a required section that is missing.

## Quick start

Download the archive for your platform from the [releases page](https://github.com/sabafshin-tech/nask/releases) (`nask-<target>.tar.gz` or `nask-<target>.zip`), verify it against the matching `.sha256` checksum file, and put the `nask` binary on your `PATH`.

Install the release artifact with [mise](https://mise.jdx.dev/) instead:

```console
mise use -g "github:sabafshin-tech/nask[prerelease=true]@latest"
```

mise writes `version = "latest"` and `prerelease = "true"`, so it follows future releases; once a stable release exists, `latest` resolves to it. In a project `mise.toml`, the equivalent form is:

```toml
[tools]
"github:sabafshin-tech/nask" = { version = "latest", prerelease = true }
```

Then run `mise install` to install it.

Or install it with [ubi](https://github.com/houseabsolute/ubi):

```console
ubi --project sabafshin-tech/nask --exe nask
```

While only prerelease tags exist, pass `--tag <tag>` with the tag shown on the releases page instead: ubi's default latest lookup calls GitHub `/releases/latest`, which returns a 404 while only prereleases exist.

Build from a checkout instead (Rust 1.98 or newer):

```console
cargo build --release --locked -p nask
```

The binary is built at `target/release/nask`.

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

A clean vault reports `All 2 notes validated` and exits `0`; findings report their rule and line. The human whole-vault report prints at most 20 non-clean file reports plus the whole-set counts and an omission pointer, while a scoped call or `--json` is uncapped. `nask init` prints two notices about skipped `.gitignore` files when the `docs/` and `issues/` trees do not exist yet: the first write into each tree creates the tree, and `nask vault doctor fix` writes the skipped files afterwards. The vault is usable without that step.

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

Bug reports, ideas, and questions go through [GitHub Discussions](https://github.com/sabafshin-tech/nask/discussions), where the intake forms ask for what makes a report actionable. Reports are read in a weekly pass. Issues and pull requests are restricted to collaborators by design; forking is open, and [CONTRIBUTING](CONTRIBUTING.md) explains the reasoning and what to expect. Security problems never go in a public discussion: report them privately through [SECURITY.md](SECURITY.md).

## Status

nask is in beta. It uses 0.x versioning, and no compatibility promise is made before 1.0: the command line, the vault format, and the MCP surface can all change. There is no crates.io package yet, so the binary is built from a checkout or downloaded from the [releases page](https://github.com/sabafshin-tech/nask/releases); each release carries 12 assets: six platform archives and six matching `.sha256` checksum files.

## Support

You can support nask through [GitHub Sponsors](https://github.com/sponsors/sabafshin).

## Licence

The workspace is Apache-2.0 ([`LICENSE`](LICENSE)); `crates/nask-core` is MIT
([`LICENSE-MIT`](LICENSE-MIT)).
