---
title: "{{ title }}"
type: design-doc-mobile-app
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
  - mobile-app
  - <project-tag>
template_source: "nask (base: industrialempathy.com design-docs-at-google; mobile-app sections: Mind Studios, IdeaPlan, Appfyl, mediaplusdigital, Aaron Mallen, Google design guide)"
template_version: "1.0.0"
---

## {{ title }}

> **Size and fit**: a full design doc runs 10–20 pages; incremental work
> gets a 1–3 page mini design doc. Skip the doc entirely for obvious
> solutions and implementation manuals — the goal is a reviewed decision,
> not paperwork.
>
> **Platform variant**: this template extends the general `design-doc`
> with sections specific to mobile applications.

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
    A[Mobile Client] -->|REST/GraphQL| B[API Gateway]
    B --> C[Application Server]
    C --> D[Database]
    A -->|Push| E[Push Notification Service]
```

#### Key components

| Component | Responsibility | Notes |
| --- | --- | --- |
| <name> | <what it does> | <caveats> |

#### Data model

<Sketch the schema or data structures that matter. Link to full schema definitions rather than copy-pasting.>

#### API surface

<Sketch endpoints, events, or interfaces. Focus on what is relevant to trade-offs, not full formal definitions.>

### Platform decision

<Which platforms to support and why. iOS only, Android only, or both.>

#### iOS / Android / Both

<Decision and rationale. Market share data, user demographics, team expertise.>

#### Native vs cross-platform rationale

<Whether to use native SDKs (Swift/Kotlin) or a cross-platform framework (React Native, Flutter, Kotlin Multiplatform). Trade-offs in performance, development speed, code sharing, and platform-specific features.>

### Minimum OS versions

<The minimum OS version each platform supports, with adoption data to justify the cutoff.>

#### Version table with adoption data

| Platform | Min version | Adoption % | Rationale |
| --- | --- | --- | --- |
| iOS | <version> | <%> | <why> |
| Android | <API level> | <%> | <why> |

### Device capabilities

<Required and optional hardware/software capabilities.>

#### Required hardware

| Capability | Required? | iOS | Android | Notes |
| --- | --- | --- | --- | --- |
| Camera | <yes/no> | <availability> | <availability> | <notes> |
| GPS | <yes/no> | <availability> | <availability> | <notes> |
| Biometrics | <yes/no> | <availability> | <availability> | <notes> |
| <other> | <yes/no> | <availability> | <availability> | <notes> |

### Offline behavior

<How the app behaves when there is no network connectivity. What data is available offline, and how conflicts are resolved.>

#### Data sync strategy

<Approach for synchronizing local and server state. Conflict resolution, merge strategy, last-write-wins vs CRDT.>

### Push notifications

<Push notification architecture and use cases.>

#### Notification architecture

<Provider (APNs / FCM), payload structure, handling in foreground/background, deep linking.>

### App store compliance

<How the app meets store review guidelines.>

#### iOS HIG / Material Design adherence

<Specific design guideline compliance. Apple Human Interface Guidelines for iOS, Material Design for Android.>

### Permissions model

<What permissions the app requests and why. How permission denial is handled gracefully.>

| Permission | Platform | Purpose | Fallback on denial |
| --- | --- | --- | --- |
| <permission> | iOS/Android | <why needed> | <what happens> |

### Screen support (size, orientation)

<How the app handles different screen sizes, orientations, and form factors (phone, tablet, foldable).>

### Accessibility (Dynamic Type, screen readers)

<How the app supports Dynamic Type / font scaling, VoiceOver / TalkBack, and other accessibility services.>

### Battery and data usage

<Expected impact on battery life and cellular data. Strategies for minimizing both.>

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

<How the design handles auth, data protection, threat model. Keychain/Keystore usage, certificate pinning, app attestation.>

#### Privacy

<What personal data is collected, processed, or retained, and how it is
protected. Privacy nutrition labels, data minimization.>

#### Performance

<Expected performance characteristics, bottlenecks, scrolling/animation targets (60fps).>

#### Reliability

<Fault tolerance, graceful degradation, crash reporting.>

#### Observability

<Logging, metrics, tracing, crash reporting, analytics.>

#### Cost

<Infrastructure cost, operational overhead, app store fees.>

### Testing strategy

<What tests are needed at each level.>

- **Unit tests**: <scope>
- **Integration tests**: <scope>
- **UI tests**: <scope (XCUITest / Espresso)>
- **E2E tests**: <scope>

### Rollout plan

<Phased approach for deploying the change. Feature flags, staged rollouts, app store review timeline.>

| Phase | Description | Success criteria |
| --- | --- | --- |
| 1 | <first step> | <signal that it is safe> |
| 2 | <next step> | <signal> |

#### Rollback

<How to revert if things go wrong. App store rollback considerations.>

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
