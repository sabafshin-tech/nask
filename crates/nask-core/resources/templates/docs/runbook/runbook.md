---
title: "{{ title }}"
type: runbook
description: "Alert-triggered execution path: symptoms, diagnostics, and mitigation for <situation> in <service>."
date: "{{ created_date }}"
status: "draft"
service: "<service-or-component>"
severity: "P1 | P2 | P3 | P4"
owner: "<team-or-role>"
related_alerts: []   # alert names that should route here
last_tested: "YYYY-MM-DD"
last_reviewed: "YYYY-MM-DD"
next_review_due: "YYYY-MM-DD"
related_issues: []
tags:
  - runbook
  - <service-tag>
---

> **Redaction**: redact credentials, tokens, internal URLs, and personal data before publishing this runbook. If contact details or internal dashboards are included, keep this file in a private or internal location.

## At a glance

| Field | Value |
| --- | --- |
| Service | <service-or-component> |
| Severity | <P1-P4> |
| Owner | <team-or-role> |
| Last tested | <date the commands were verified> |
| Related alerts | <alert names> |

## Symptoms and signals

<How to recognize this situation: alert text, user-visible impact, key metrics that deviate, and where to look (dashboards, log queries). "Check the logs" is not a symptom — be specific.>

| Signal | Where to see it | What it indicates |
| --- | --- | --- |
| <alert text / metric> | <dashboard or query link> | <what is happening> |
| <alert text / metric> | <dashboard or query link> | <what is happening> |

## Initial response

<The first 5 minutes: acknowledge the alert, join the response channel, assign an incident commander for P1, confirm the symptom, and post a status update.>

1. <Acknowledge the alert in the alerting tool>
2. <Join the incident channel>
3. <Confirm the symptom matches the signals above>
4. <Post an initial status update>

## Diagnostics

<A decision tree: each step has an exact command, the expected output, and the branch to follow if the expectation fails.>

| Check | Command / query | Expected result | If not, go to |
| --- | --- | --- | --- |
| <health of service X> | <exact command> | <expected output> | <next check or mitigation option> |
| <upstream dependency> | <exact command> | <expected output> | <next check or mitigation option> |
| <recent deploys / config changes> | <exact command> | <expected output> | <next check or mitigation option> |
| <logs for error signature> | <exact command> | <expected output> | <next check or mitigation option> |

## Mitigation options

<One option per likely root cause, with the action, time to execute, impact, and how to verify it worked. Verify after every action before moving on.>

| Option | Action | Time | Impact | Verify with |
| --- | --- | --- | --- | --- |
| <restart / rollback / scale / escalate> | <exact command or steps> | <estimated time> | <what it affects> | <command or signal that confirms recovery> |
| <restart / rollback / scale / escalate> | <exact command or steps> | <estimated time> | <what it affects> | <command or signal that confirms recovery> |

## Escalation path

| Condition | Escalate to | Contact |
| --- | --- | --- |
| <when to escalate> | <team-or-role> | <channel or handle> |
| <when to escalate> | <team-or-role> | <channel or handle> |

## Post-incident

<After recovery: declare all-clear, update the status page, file the postmortem ticket, and update this runbook with anything that differed from what is written here.>

- [ ] Declare all-clear
- [ ] Update status page
- [ ] File postmortem ticket
- [ ] Update this runbook with corrections

## Related

<!-- - Related docs: [<related doc>](../research/<protocol-slug>.md) — <procedure this pairs with> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
