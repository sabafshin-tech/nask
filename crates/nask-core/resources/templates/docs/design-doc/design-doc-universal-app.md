---
title: "{{ title }}"
type: design-doc-universal-app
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
  - universal-app
  - cross-platform
  - <project-tag>
template_source: "nask (base: industrialempathy.com design-docs-at-google; universal-app sections: Apple WWDC multiplatform, Hebe starter, HIGDesign, Google cross-platform design)"
template_version: "1.0.0"
---

## {{ title }}

> **Size and fit**: a full design doc runs 10–20 pages; incremental work
> gets a 1–3 page mini design doc. Skip the doc entirely for obvious
> solutions and implementation manuals — the goal is a reviewed decision,
> not paperwork.
>
> **Platform variant**: this template extends the general `design-doc`
> with sections specific to universal / cross-platform applications
> that share code across multiple targets.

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
    A[Shared Core] --> B[iOS Adapter]
    A --> C[Android Adapter]
    A --> D[Desktop Adapter]
    A --> E[Web Adapter]
    B --> F[iOS App]
    C --> G[Android App]
    D --> H[Desktop App]
    E --> I[Web App]
```

#### Key components

| Component | Responsibility | Notes |
| --- | --- | --- |
| <name> | <what it does> | <caveats> |

#### Data model

<Sketch the schema or data structures that matter. Link to full schema definitions rather than copy-pasting.>

#### API surface

<Sketch endpoints, events, or interfaces. Focus on what is relevant to trade-offs, not full formal definitions.>

### Platform matrix

<All target platforms and their characteristics.>

#### Target platforms table

| Platform | Priority | Shared code % | Native code % | Notes |
| --- | --- | --- | --- | --- |
| iOS | <P0/P1/P2> | <%> | <%> | <notes> |
| Android | <P0/P1/P2> | <%> | <%> | <notes> |
| Desktop (macOS) | <P0/P1/P2> | <%> | <%> | <notes> |
| Desktop (Windows) | <P0/P1/P2> | <%> | <%> | <notes> |
| Web | <P0/P1/P2> | <%> | <%> | <notes> |

### Shared vs platform-specific code

<What code is shared across platforms and what is platform-specific.>

#### Code-sharing strategy and boundaries

<The layering: shared business logic, shared UI (if applicable), per-platform adapters. KMP, SwiftUI multiplatform, Flutter, React Native, or custom architecture.>

### Adaptive layout strategy

<How the UI adapts across screen sizes, platforms, and form factors.>

#### Size classes, split views, responsive breakpoints

<Size class usage (compact/regular), split view controllers, responsive grid systems, platform-idiomatic navigation patterns.>

### Platform-conditional API decisions

<APIs that differ by platform and how the differences are abstracted.>

#### What is shared, what is per-platform

| Concern | Shared? | Approach |
| --- | --- | --- |
| Networking | <yes/no> | <approach> |
| Persistence | <yes/no> | <approach> |
| UI rendering | <yes/no> | <approach> |
| Notifications | <yes/no> | <approach> |
| Payments | <yes/no> | <approach> |

### UI adaptation strategy

<How the UI adapts to each platform's conventions while maximizing code reuse.>

#### Native controls vs custom rendering

<Trade-off between using platform-native controls (UIKit, Jetpack Compose, SwiftUI) vs a custom rendering engine (Flutter, Skia).>

### Shared business logic boundaries

<What business logic is shared, where it lives, and how it is tested across platforms.>

### Testing matrix

<How testing is organized across the platform matrix.>

#### Per-platform test coverage

| Platform | Unit tests | Integration tests | UI tests | Device lab |
| --- | --- | --- | --- | --- |
| iOS | <coverage> | <coverage> | <coverage> | <devices> |
| Android | <coverage> | <coverage> | <coverage> | <devices> |
| Desktop | <coverage> | <coverage> | <coverage> | <devices> |
| Web | <coverage> | <coverage> | <coverage> | <browsers> |

### Build and CI pipeline

<How the multi-platform build and CI pipeline is structured.>

#### Multi-platform build strategy

<Monorepo vs multi-repo, shared build scripts, platform-specific CI runners, artifact signing and distribution.>

### Alternatives considered

<2-3 real alternatives, each with an honest trade-off statement.>

#### Alternative 1: <name>

<Description. Why it was not chosen.>

**Trade-off**: <benefit vs cost>

#### Alternative 2: <name>

<Description. Why it was not chosen.>

**Trade-off**: <benefit vs cost>

### Cross-cutting concerns

<Address each concern that applies. If a concern does not apply, state why.>

#### Security

<How the design handles auth, data protection, threat model across platforms.>

#### Privacy

<What personal data is collected, processed, or retained, and how it is
protected across platforms.>

#### Performance

<Expected performance characteristics per platform, shared-code overhead.>

#### Reliability

<Fault tolerance, graceful degradation, per-platform crash reporting.>

#### Observability

<Logging, metrics, tracing across platforms. Unified telemetry vs per-platform.>

#### Cost

<Infrastructure cost, CI cost, operational overhead across platforms.>

### Testing strategy

<What tests are needed at each level.>

- **Shared unit tests**: <scope>
- **Per-platform unit tests**: <scope>
- **Integration tests**: <scope>
- **E2E tests**: <scope (per-platform)>

### Rollout plan

<Phased approach for deploying across platforms.>

| Phase | Platforms | Description | Success criteria |
| --- | --- | --- | --- |
| 1 | <platform(s)> | <first step> | <signal> |
| 2 | <platform(s)> | <next step> | <signal> |

#### Rollback

<How to revert per platform if things go wrong.>

### Open questions

<Questions that need answers before the design is final.>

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
