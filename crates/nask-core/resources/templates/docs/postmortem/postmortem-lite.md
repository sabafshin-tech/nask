---
title: "{{ title }}"
type: postmortem-lite
description: "One or two sentences: the incident and its impact."
date: "{{ created_date }}"
incident_date: "YYYY-MM-DD"
severity: "<sev3 | sev4>"
duration: "<e.g., 45 minutes>"
related_issues: []
tags:
  - postmortem
  - lite
---

# {{ title }}

> **What this type is for**: the light postmortem for low-severity
> incidents (sev3/sev4). The full postmortem skeleton is for sev1/sev2;
> this variant keeps the essentials: what happened, the timeline, the
> actions, and the lessons. If the incident needs root-cause depth,
> write the full postmortem instead.

## Key information

| Field | Value |
| --- | --- |
| Incident date | YYYY-MM-DD |
| Severity | <sev3 or sev4> |
| Duration | <duration> |
| Impact | <users/services affected> |

## Summary

<What happened, why it matters, and the one-line root cause.>

## Timeline

<UTC timestamps, the essentials only.>

| Time (UTC) | Event |
| --- | --- |
| HH:MM | <event> |

## Action items

<Every action gets an owner and a due date.>

- [ ] <action> — <owner> — <due date>

## Lessons learned

<What the team learned, and what changes as a result.>

## Related

<!-- - Related docs: [<related doc>](./<incident-report-slug>.md) — <the live incident record> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
