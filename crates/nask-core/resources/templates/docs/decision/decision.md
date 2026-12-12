---
title: "{{ title }}"
type: decision
description: "One or two sentences: the commitment being made, and why now."
date: "{{ created_date }}"
status: "proposed"   # proposed | decided | superseded
decider: "<name-or-role>"
owner: "<name-or-role>"   # accountable for implementation
trigger_to_revisit: "<what would reopen this decision>"
related_issues: []
tags:
  - decision
  - <domain-tag>
---

# {{ title }}

> **What this type is for**: a lightweight record of a *significant* but
> non-architectural decision — one record per decision, owner-accountable,
> reopenable. Use `adr` instead for architecturally significant decisions
> (numbered, immutable, supersede-chain). If this decision becomes
> architecturally significant, promote it to an ADR and link both ways.

- **Status**: {{ status }}
- **Date**: {{ created_date }}
- **Decider**: {{ decider }}
- **Owner**: {{ owner }}

## Decision

<The commitment, in one or two sentences, starting with "We will …" or "We
have agreed to …". A decision that cannot be stated crisply is not decided
yet.>

## Context

<Why now: the forces, the constraints, and what changes if nothing is
decided. State the situation value-neutrally.>

## Alternatives considered

<One line each, with why it lost. Never skip this — a decision record
without alternatives cannot be reviewed.>

- <Alternative 1> — <why it was not chosen>
- <Alternative 2> — <why it was not chosen>

## Consequences

<Expected positives AND negatives, with mitigations for the negative ones.>

**Positive:**

- <benefit>

**Negative:**

- <cost or risk>
- <mitigation for each>

## Revisit trigger

<What would reopen this decision: a condition, a date, or "stands until the
project ends". A decision without a revisit trigger ossifies.>

## Related

<!-- - Related docs: [<related ADR>](../adr/<adr-slug>.md) — <link the ADR if this decision was promoted> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
