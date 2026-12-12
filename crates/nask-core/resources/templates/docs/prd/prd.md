---
title: "{{ title }}"
type: prd
description: "One to three sentences describing what this product requirement covers and why it matters."
date: "{{ created_date }}"
status: "draft"
author: "<Name, role>"
reviewers:
  - "<Name, role>"
created: "YYYY-MM-DD"
updated: "YYYY-MM-DD"
target_release: "<Sprint, quarter, or date>"
tracking: []   # epic / issue tracker URLs
related_issues: []
tags:
  - prd
  - <project-tag>
---

## {{ title }}

### TL;DR

<2-4 sentences: what is this, who is it for, why now, what changes when it ships. An executive should understand the essence in 30 seconds.>

### Problem statement

<What problem are we solving? For whom? Why is this the right time? A problem without evidence can be argued with — support it with user research, data, or feedback.>

### Goals and non-goals

#### Goals

<Measurable outcomes this feature should achieve.>

- <Goal 1>
- <Goal 2>

#### Non-goals

<Explicitly what is out of scope for this iteration. This is critical for preventing scope creep.>

- <Non-goal 1>
- <Non-goal 2>

### Background and context

<Relevant history, prior attempts, market research, competitive analysis, links to supporting research. Help readers understand why this approach makes sense.>

### User personas / jobs-to-be-done

<Who are the target users? What job are they trying to accomplish? Include who it is explicitly NOT for.>

| Persona | Role | Key need |
| --- | --- | --- |
| <Persona name> | <description> | <what they need to do> |
| <Persona name> | <description> | <what they need to do> |

### Functional requirements

<Numbered, specific, testable requirements from the user's perspective — outcome-level capabilities, not UI prescriptions.>

- FR-1: <Description of what the system must do>
  - **Acceptance criteria**: <observable condition that proves this requirement is met>
- FR-2: <Description>
  - **Acceptance criteria**: <observable condition>

### Non-functional requirements

<Quality attributes and constraints.>

| Category | Requirement |
| --- | --- |
| Performance | <e.g., P95 page load < 2s> |
| Reliability | <e.g., 99.9% uptime target> |
| Security | <e.g., all data encrypted at rest> |
| Accessibility | <e.g., WCAG 2.1 AA compliance> |
| Localization | <e.g., support en-US, ja-JP> |

### Out of scope

<Explicitly list what will NOT be built. "What we're not doing" prevents scope creep.>

- <Excluded feature 1>
- <Excluded feature 2>

### Success metrics

<How will we know this was successful? Define before building. Name a primary metric with a threshold and a measurement window.>

| Metric | Current baseline | Target | Measurement window |
| --- | --- | --- | --- |
| Primary: <metric> | <value> | <value> | <e.g., 30 days post-GA> |
| Secondary: <metric> | <value> | <value> | <e.g., 30 days> |
| Guardrail: <metric> | <value> | <must not regress> | <ongoing> |

### Risks and dependencies

<What could go wrong and what else needs to happen first. Constraints and assumptions get owners.>

| Risk / Dependency | Type | Mitigation |
| --- | --- | --- |
| <What could block or harm this> | Risk | <How to address> |
| <What must happen first> | Dependency | <Tracking link> |

### Timeline and milestones

| Milestone | Target date | Deliverable |
| --- | --- | --- |
| <milestone> | YYYY-MM-DD | <what ships> |
| <milestone> | YYYY-MM-DD | <what ships> |

### Open questions

<Track uncertainties explicitly. Each item gets a named owner and a target resolution date — an empty section usually means hard questions were deferred.>

- <Question 1 — who decides, by when?>
- <Question 2 — what data do we need?>

## Related

<!-- - Related docs: [<research note>](../research/<category>/<research-note-slug>.md) — supporting user research -->
<!-- - Related docs: [<design doc>](../engineering/<design-doc-slug>.md) — technical implementation plan -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
