---
title: "{{ title }}"
type: postmortem
description: "Two to three sentences summarizing what happened, impact, and key actions taken."
date: "{{ created_date }}"
status: "draft"
incident_id: "<INC-NNN>"
severity: "sev1 | sev2 | sev3 | sev4"
duration: "<HH:MM>"
author: "<Name>"
reviewers:
  - "<Name>"
related_issues: []
tags:
  - postmortem
  - <service-or-team>
---

> **Blameless postmortem notice**: This document follows blameless postmortem principles. We focus on what happened, why our systems allowed it, and how to prevent recurrence — not on who caused it. Names appear only to establish timeline context, not to assign blame.
> **Redaction**: redact credentials, tokens, internal URLs, and personal data before publishing this postmortem. Incident logs and screenshots commonly contain secrets.

## Postmortem: <Incident title>

### Key information

| Field | Value |
| --- | --- |
| Incident ID | <INC-NNN> |
| Severity | <sev1-sev4> |
| Duration | <HH:MM> |
| Incident commander | <name> |
| Detection | <when and how it was detected> |
| Resolution | <when and how it was resolved> |

### Summary

<2-3 plain-language sentences: what broke, when, for how long, what was affected, how it was resolved. Write for someone who has not read the rest of the doc.>

### Impact

<Quantified customer and business effects. Be specific.>

| Metric | Value |
| --- | --- |
| Duration | <HH:MM> |
| Users affected | <count or percentage> |
| Error rate | <percentage> |
| SLO budget consumed | <percentage> |
| Revenue impact | <amount or N/A> |
| Support tickets | <count> |

### Timeline (UTC)

<Chronological record from detection to resolution. Every entry should have a timestamp and link to evidence (alert, deploy, log, dashboard). For public postmortems, replace internal dashboard URLs with redacted references.>

| Time (UTC) | Event |
| --- | --- |
| HH:MM | <first alert fired in [tool]> |
| HH:MM | <on-call paged> |
| HH:MM | <incident channel created, [name] assigned as IC> |
| HH:MM | <key diagnostic action> |
| HH:MM | <root cause identified> |
| HH:MM | <fix deployed / mitigation applied> |
| HH:MM | <incident resolved, verified recovery> |

### Root cause

<The deepest systemic condition. Use the 5 whys to dig past the proximate cause. Focus on systems, not individuals.>

### Contributing factors

<Other weaknesses that lined up. Each should be a system/process gap, not a person.>

1. <Factor 1 — e.g., "Deployment pipeline did not enforce review for config changes">
2. <Factor 2 — e.g., "Alert threshold was set too high, delaying detection">
3. <Factor 3 — e.g., "Runbook for this scenario did not exist">

### Mitigators

<What reduced the impact — the opposite of contributors. Explicitly noting mitigators preserves good practices for the next incident.>

- <Mitigator 1 — e.g., "Feature flag allowed instant rollback">
- <Mitigator 2 — e.g., "Caching absorbed the load spike">

### What went well

<Explicitly note what worked well during the response. Reinforces good practices.>

- <Fast detection due to [specific monitor]>
- <Clear communication via [channel]>
- <Rollback completed in N minutes>

### What went poorly

<Specific gaps, friction, or confusion during response. Be concrete.>

- <Missing runbook for [scenario]>
- <Unclear ownership for [action]>
- <Broken alert/dashboard>

### Action items

<The output of this postmortem. Each item needs a specific deliverable, a single owner, a due date, a priority, and a classification. Action items also live in the real tracker — the doc is not the tracker.>

| Action | Owner | Classification | Priority | Due date | Status |
| --- | --- | --- | --- | --- | --- |
| <Specific fix or improvement> | @name | Prevention / Detection / Mitigation | P0/P1/P2 | YYYY-MM-DD | Open |
| <Specific fix or improvement> | @name | Prevention / Detection / Mitigation | P0/P1/P2 | YYYY-MM-DD | Open |

**Classification guide**:

- **Prevention** — stops this class of incident from occurring (highest leverage)
- **Detection** — catches it faster next time
- **Mitigation** — reduces impact when it does occur

### Lessons learned

<Broader, transferable takeaways for the organization.>

- <Takeaway 1>
- <Takeaway 2>

## Related

<!-- - Related docs: [<related doc>](./YYYY-MM-DD-<incident-slug>.md) — <similar or related incident> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
