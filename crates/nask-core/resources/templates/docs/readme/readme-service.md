---
title: "{{ title }}"
type: readme-service
description: "One sentence: what this service does and who consumes it."
date: "{{ created_date }}"
owner: "<team> / <#channel> / <on-call rotation>"
base_url: "<https://api.example.com>"
related_issues: []
tags:
  - readme
  - service
---

# {{ title }}

<What the service does and who consumes it — one paragraph, written for
an engineer evaluating whether to call this API.>

- Owner: <team / #channel / on-call rotation>

## Quick Start

<Local run and the first authenticated call.>

```bash
<compose/dev command>
<first curl or client call>
```

## Endpoints

<Table of endpoints, or a link to the OpenAPI spec when one exists.>

| Method | Path | Summary | Auth |
| --- | --- | --- | --- |
| GET | <path> | <what it does> | <required scope> |

## Authentication

<How to obtain and use tokens; scopes.>

## Rate limits

<Limits, headers, and retry guidance.>

## Errors

<The error envelope and common codes.>

## Deployment

<Environments, pipeline, and rollback.>

## Operations

<Links to metrics, alerts, runbook, and configuration docs.>

- Metrics: <link>
- Alerts: <link>
- Runbook: <link>

## On-call

<Escalation path.>

## Related

<!-- - Related docs: [<related doc>](./<related-doc-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
