---
title: "{{ title }}"
type: decision-log
description: "One sentence: the index of decision records and ADRs for this project."
date: "{{ created_date }}"
related_issues: []
tags:
  - decision-log
---

# {{ title }}

> **What this type is for**: the index of decision records. Maintain
> the table by hand; nask does not generate or update it. The linked
> `adr` and `decision` docs are the source of truth for each row, so
> add or update a row whenever a record is created, accepted,
> superseded, or revisited.

## Decisions

| ID | Title | Status | Owner | Date | Revisit trigger | Link |
| --- | --- | --- | --- | --- | --- | --- |
| <ADR-0001> | <title> | <proposed/accepted/superseded> | <owner> | YYYY-MM-DD | <trigger> | <!-- [[<slug>]] --> |
| <decision-id> | <title> | <proposed/decided/superseded> | <owner> | YYYY-MM-DD | <trigger> | <!-- [[<slug>]] --> |

## How this index is maintained

Maintain the table by hand from the linked `adr` and `decision` docs,
which are the source of truth. Each row summarises one record — status,
owner, date, revisit trigger — and links to the record. If a row and
its record disagree, correct the row to match the record. Leave cells
blank when a record has no value yet so gaps stay visible.

## Related

<!-- - Related docs: [<related ADR>](../adr/<adr-slug>.md) — <decision records> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
