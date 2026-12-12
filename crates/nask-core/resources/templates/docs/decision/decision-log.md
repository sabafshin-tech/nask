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

> **What this type is for**: the index of decision records. The tool
> generates this doc from the `adr` and `decision` frontmatter of the
> vault's docs — one row per record. Do not maintain the table by hand;
> regenerate it whenever records change.

## Decisions

| ID | Title | Status | Owner | Date | Revisit trigger | Link |
| --- | --- | --- | --- | --- | --- | --- |
| <ADR-0001> | <title> | <proposed/accepted/superseded> | <owner> | YYYY-MM-DD | <trigger> | <!-- [[<slug>]] --> |
| <decision-id> | <title> | <proposed/decided/superseded> | <owner> | YYYY-MM-DD | <trigger> | <!-- [[<slug>]] --> |

## How this index is generated

<Generated from the `adr`/`decision` frontmatter fields of all docs of
those types: `status`, `owner`/`decider`, `date`, and
`trigger_to_revisit`. Records without a status or owner appear with
blanks so gaps are visible.>

## Related

<!-- - Related docs: [<related ADR>](../adr/<adr-slug>.md) — <decision records> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
