---
title: "{{ title }}"
type: migration-guide
description: "One to three sentences: what migrates from what to what, and the effort involved."
date: "{{ created_date }}"
from_version: "<old version or product>"
to_version: "<new version or product>"
status: "draft"
owner: "<team-or-role>"
related_issues: []
tags:
  - migration-guide
---

# {{ title }}

## Overview

<What migrates, from → to, and the effort summary. A reader decides in 30
seconds whether this migration applies to them and how much it costs.>

## Feature differences

<The old-vs-new comparison table — the single most useful section for
migration planning.>

| Feature | Old | New | Impact |
| --- | --- | --- | --- |
| <feature> | <old behavior> | <new behavior> | <what breaks or changes> |
| <feature> | <old behavior> | <new behavior> | <what breaks or changes> |

## Migration paths

<The available paths and when each fits: automated, partial, manual.>

- **Automated**: <what is covered, what is not>
- **Partial**: <hybrid approach, cutover points>
- **Manual**: <when hand-migration is the right call>

## Prerequisites and readiness checklist

<Work through this before starting: dependency checks, existence-in-target
checks, duplication cleanup, differences, limitations and known issues,
and support options.>

- [ ] <prerequisite — e.g., all dependencies exist in the target>
- [ ] <prerequisite — e.g., no duplicate content between source and target>
- [ ] <prerequisite — e.g., known limitations are understood>

## Migration steps

<Numbered, with a test-before-migrate step. Each step states its expected
result.>

1. <Step 1 — with expected result>
2. <Step 2 — with expected result>
3. <Verify before continuing>

## Timeline

<Phases, dates, and milestones.>

| Phase | Date | Milestone |
| --- | --- | --- |
| <phase> | YYYY-MM-DD | <milestone> |

## Rollback

<How to revert at each phase. A migration without a rollback plan is a
change without a safety net.>

## Post-migration tasks

<Verification, cleanup, decommissioning the old system, and updating
documentation.>

## Support

<Where to get help during and after the migration.>

## Related

<!-- - Related docs: [<related doc>](../knowledge/<related-doc-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
