---
title: "{{ title }}"
type: incident-report
description: "One or two sentences: the ongoing incident and its current status."
date: "{{ created_date }}"
incident_id: "<e.g., INC-2026-001>"
severity: "<sev1 | sev2 | sev3 | sev4>"
status: "active"   # active | resolved
incident_commander: "<name-or-role>"
related_issues: []
tags:
  - incident
---

# {{ title }}

> **What this type is for**: the LIVE incident record — updated as the
> incident unfolds. It is explicitly not a postmortem: no root-cause
> analysis here. When the incident is resolved, the postmortem (full or
> lite) is written from this record.

## Summary

<What is happening, in two or three sentences, updated as the picture
changes.>

## Current status

<Where the response stands right now: active response, mitigation in
place, resolved.>

- Status: <active | resolved>
- Impact: <what is degraded>

## Timeline

<UTC timestamps, appended as events happen. Do not rewrite history —
append.>

| Time (UTC) | Event |
| --- | --- |
| HH:MM | <event — detection, mitigation, updates> |

## Open actions

<Who is doing what, right now.>

- [ ] <action> — <owner>

## Communications log

<What was communicated to whom, and when — status updates, escalations,
and external notices.>

| Time (UTC) | Audience | Message |
| --- | --- | --- |
| HH:MM | <audience> | <summary> |

## Related

<!-- - Related docs: [<related doc>](./<postmortem-slug>.md) — <the postmortem written after resolution> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
