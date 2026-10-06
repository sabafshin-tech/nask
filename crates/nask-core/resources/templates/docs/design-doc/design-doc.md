---
title: "{{ title }}"
type: design-doc
description: "One to three sentences describing the proposed design, scope, and key trade-off."
date: "{{ created_date }}"
status: "draft"
author: "<Name>"
reviewers:
  - "<Name>"
approvers:
  - "<Name>"
designers:
  - "<Name>"
links: []   # e.g. [Epic, Related issue]
related_issues: []
tags:
  - design-doc
  - <project-tag>
---

## {{ title }}

> **Size and fit**: a full design doc runs 10–20 pages; incremental work
> gets a 1–3 page mini design doc. Skip the doc entirely for obvious
> solutions and implementation manuals — the goal is a reviewed decision,
> not paperwork.

### TL;DR

<Single paragraph: what problem, what approach, what changes. Someone should understand the essence in 30 seconds.>

### Context and background

<Current state of affairs. What problem are we solving? Why now? What prior attempts exist? Assume a smart but unfamiliar reader.>

### Goals and non-goals

#### Goals

<What this design must achieve. Measurable, testable outcomes.>

- <Goal 1>
- <Goal 2>

#### Non-goals

<Explicitly what is out of scope. This prevents scope creep and focuses review.>

- <Non-goal 1>
- <Non-goal 2>

### Proposed solution

<The core design. Describe architecture, data model, key components, and system flows.>

#### Architecture overview

<Use a Mermaid diagram or concise prose. Focus on components and data flow.>

```mermaid
graph TD
    A[Component A] -->|data flow| B[Component B]
    B --> C[Component C]
```

#### Key components

| Component | Responsibility | Notes |
| --- | --- | --- |
| <name> | <what it does> | <caveats> |

#### Data model

<Sketch the schema or data structures that matter. Link to full schema definitions rather than copy-pasting.>

#### API surface

<Sketch endpoints, events, or interfaces. Focus on what is relevant to trade-offs, not full formal definitions.>

### Alternatives considered

<2-3 real alternatives, each with an honest trade-off statement. This
section is the most useful for reviewers. Alternatives must be real — a
strawman alternative flatters the chosen design and erodes reviewer
trust.>

#### Alternative 1: <name>

<Description. Why it was not chosen.>

**Trade-off**: <benefit vs cost>

#### Alternative 2: <name>

<Description. Why it was not chosen.>

**Trade-off**: <benefit vs cost>

### Cross-cutting concerns

<Address each concern that applies. If a concern does not apply, state why.>

#### Security

<How the design handles auth, data protection, threat model.>

#### Privacy

<What personal data is collected, processed, or retained, and how it is
protected. Privacy is a first-class review concern — if the design touches
user data at all, state the data flows and the protections explicitly.>

#### Performance

<Expected performance characteristics, bottlenecks, scaling behavior.>

#### Reliability

<Fault tolerance, graceful degradation, backup/recovery.>

#### Observability

<Logging, metrics, tracing, alerting.>

#### Cost

<Infrastructure cost, operational overhead, maintenance burden.>

### Testing strategy

<What tests are needed at each level. How will correctness be verified before and after rollout.>

- **Unit tests**: <scope>
- **Integration tests**: <scope>
- **E2E tests**: <scope>

### Rollout plan

<Phased approach for deploying the change. Feature flags, canary, blue-green, etc.>

| Phase | Description | Success criteria |
| --- | --- | --- |
| 1 | <first step> | <signal that it is safe> |
| 2 | <next step> | <signal> |

#### Rollback

<How to revert if things go wrong.>

### Open questions

<Questions that need answers before the design is final. Track these explicitly rather than burying them in prose.>

- <Question 1>
- <Question 2>

### Timeline

| Milestone | Target date | Dependencies |
| --- | --- | --- |
| <milestone> | YYYY-MM-DD | <blockers> |
| <milestone> | YYYY-MM-DD | <blockers> |

## Related

<!-- - Related docs: [<related doc>](./<design-doc-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
