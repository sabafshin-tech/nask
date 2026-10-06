---
title: "{{ title }}"
type: plan-release
description: "One or two sentences: the release scope and its milestones."
date: "{{ created_date }}"
release: "<e.g., v2.0>"
target_date: "YYYY-MM-DD"
related_issues: []
tags:
  - plan
  - release
---

# {{ title }}

## Release scope

<What ships in this release — and what explicitly does not. Scope is a
commitment; un-scoped releases slip.>

## Milestones

<The checkpoints between now and the release.>

| Milestone | Target date | Dependencies |
| --- | --- | --- |
| <milestone> | YYYY-MM-DD | <blockers> |

## Forecast

<The velocity-based forecast behind the scope and dates, with the
confidence level.>

## Feature freeze

<The freeze dates: what stops being accepted and when.>

## Risks and dependencies

| Risk / Dependency | Type | Mitigation |
| --- | --- | --- |
| <what could slip this release> | Risk | <how to address> |
| <what must land first> | Dependency | <tracking link> |

## Related

<!-- - Related docs: [<related doc>](./<plan-slug>.md) — <the roadmap this release serves> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
