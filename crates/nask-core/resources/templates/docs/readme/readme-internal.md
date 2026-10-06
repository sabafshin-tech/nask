---
title: "{{ title }}"
type: readme-internal
description: "One sentence: this project's role in the organization and who maintains it."
date: "{{ created_date }}"
owner: "<team> / <#channel> / <on-call rotation>"
audience: "Internal engineers who need to run, modify, or on-call this system"
related_issues: []
tags:
  - readme
  - internal
---

# {{ title }}

<One paragraph: this project's role in the organization — what it does,
who consumes it, and who owns it.>

- Owner: <team / #channel / on-call rotation>

## Quick Start

<The essential setup with the fewest possible commands. Internal
engineers skim this before anything else.>

```bash
<setup commands>
```

## Prerequisites

<Tools, versions, and access grants — with links to where each is
provisioned.>

## Installation

<Detailed setup, including the environment variables table with
defaults.>

| Variable | Default | Description |
| --- | --- | --- |
| <VAR> | <default> | <what it controls> |

## Usage / Core features

<The main workflows, with the commands that drive them.>

## Architecture

<How this fits the system: components, data flows, and a link to the
architecture doc if one exists.>

## Docs

<Link only what exists: runbook, metrics, alerts, configuration,
development, deployment, troubleshooting.>

- Runbook: <link>
- Metrics: <link>
- Alerts: <link>

## Common operations

<Deploy, rollback, debug — the operations every maintainer performs.>

## On-call

<Alert → first-5-minute steps → escalation path.>

## Known gotchas

<The traps that have already cost someone time.>

## Related

<!-- - Related docs: [<related doc>](./<related-doc-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
