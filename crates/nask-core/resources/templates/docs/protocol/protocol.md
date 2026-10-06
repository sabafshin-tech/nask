---
title: "{{ title }}"
type: protocol
description: "One to three sentences describing the outcome of following this protocol."
date: "{{ created_date }}"
status: "draft"
version: "1.0"
owner: "<team-or-role>"
severity: "low | medium | high | critical"
supersedes: []
superseded_by: []   # fill with doc slugs when status = superseded
last_reviewed: "YYYY-MM-DD"
next_review_due: "YYYY-MM-DD"
related_issues: []
tags:
  - protocol
  - <domain-tag>
---

<One sentence on the outcome of following this doc.>

## Purpose

<What problem this protocol solves and what success looks like. One to three sentences.>

## When to use this

- <specific trigger condition, e.g. alert name, event, or request type>
- <multiple triggers if needed>

## Before you start

- <prerequisite — tool, access, permission, or prior step>
- <expected inputs or context needed>
- <safety notes or actions to avoid>

## Steps

Steps are sequential. If a step depends on the previous one succeeding, say so.

1. <actionable step — what to do>
   - <expected output or signal that this step worked>
2. <next step>
   - <expected output or signal>
3. <next step>

## Verify the result

- [ ] <observable check — specific metric, status, or behavior>
- [ ] <observable check>

## If something goes wrong

| Symptom | Likely cause | What to do |
| --- | --- | --- |
| <symptom> | <cause> | <fix> |
| <symptom> | <cause> | <fix> |

## Escalation path

Include contact info only if this protocol is stored in a private or internal location.

| Condition | Escalate to | Contact |
| --- | --- | --- |
| <when to escalate> | <team-or-role> | <channel-or-handle> |
| <when to escalate> | <team-or-role> | <channel-or-handle> |

## Revision history

| Version | Date | Author | Change |
| --- | --- | --- | --- |
| 1.0 | YYYY-MM-DD | <name> | Initial version |

## Related

<!-- - Related docs: [<related protocol>](./<related-protocol-slug>.md) -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
<!-- - Supersedes: [<superseded protocol>](./<superseded-protocol-slug>.md) -->
<!-- - Superseded by: [<superseding protocol>](./<superseding-protocol-slug>.md) -->
