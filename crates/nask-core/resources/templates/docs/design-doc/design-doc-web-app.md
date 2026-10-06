---
title: "{{ title }}"
type: design-doc-web-app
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
  - web-app
  - <project-tag>
template_source: "nask (base: industrialempathy.com design-docs-at-google; web-app sections: docsio.co, enests.co, coding-cloud.com, Atlassian SDD)"
template_version: "1.0.0"
---

## {{ title }}

> **Size and fit**: a full design doc runs 10–20 pages; incremental work
> gets a 1–3 page mini design doc. Skip the doc entirely for obvious
> solutions and implementation manuals — the goal is a reviewed decision,
> not paperwork.
>
> **Platform variant**: this template extends the general `design-doc`
> with sections specific to web applications.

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
    A[Client] -->|HTTP| B[CDN / Edge]
    B --> C[API Gateway]
    C --> D[Application Server]
    D --> E[Database]
```

#### Key components

| Component | Responsibility | Notes |
| --- | --- | --- |
| <name> | <what it does> | <caveats> |

#### Data model

<Sketch the schema or data structures that matter. Link to full schema definitions rather than copy-pasting.>

#### API surface

<Sketch endpoints, events, or interfaces. Focus on what is relevant to trade-offs, not full formal definitions.>

### Browser compatibility

<Which browsers and versions are supported. Include the decision rationale and any polyfill strategy.>

#### Supported browsers and versions

| Browser | Minimum version | Notes |
| --- | --- | --- |
| Chrome | <version> | <notes> |
| Firefox | <version> | <notes> |
| Safari | <version> | <notes> |
| Edge | <version> | <notes> |

### Responsive design strategy

<How the application adapts across viewport sizes. Breakpoints, layout shifts, and progressive enhancement.>

#### Breakpoints

| Name | Min width | Max width | Target devices |
| --- | --- | --- | --- |
| Mobile | — | <px> | <phones> |
| Tablet | <px> | <px> | <tablets> |
| Desktop | <px> | — | <laptops/desktops> |

### Client-side vs server-side rendering

<Where rendering happens and why. CSR, SSR, SSG, or hybrid — state the decision and its trade-offs.>

#### Rendering decision with rationale

<What was chosen and why. Address SEO, performance, interactivity, and development complexity.>

### CDN and edge caching

<Content delivery and caching strategy. What is cached, where, and for how long. Cache invalidation approach.>

### SEO considerations

<How the application is indexed. Meta tags, sitemaps, structured data, canonical URLs, crawl budget.>

### Bundle size and performance budget

<Target bundle sizes per route or entry point. Tools and thresholds for monitoring.>

| Metric | Budget | Measurement |
| --- | --- | --- |
| Initial JS | <KB> | Lighthouse / Webpack analyzer |
| Total CSS | <KB> | Lighthouse |
| LCP | <seconds> | Core Web Vitals |

### Accessibility (WCAG target)

<The WCAG conformance level and how it is achieved. Semantic HTML, ARIA, keyboard navigation, screen reader support, color contrast.>

### Cookie and session management

<How sessions and cookies are handled. Secure, HttpOnly, SameSite attributes. Compliance with privacy regulations.>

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

<How the design handles auth, data protection, threat model. CSRF, XSS, CSP, CORS.>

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
