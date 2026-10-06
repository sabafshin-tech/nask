---
title: "{{ title }}"
type: spec-spec-kit
description: "User stories and acceptance criteria for {{ title }}."
date: "{{ created_date }}"
status: "draft"
author: "<Name>"
reviewers:
  - "<Name>"
tags:
  - spec
  - spec-kit
  - <project-tag>
template_source: "github/spec-kit (https://github.com/github/spec-kit, 125K★, MIT)"
template_version: "2025-09-02 (initial release blog post)"
---

## {{ title }}

> **Spec Kit workflow**: this spec is the output of `/speckit.specify` —
> user stories and acceptance criteria describing **what** and **why**.
> The technical **how** lives in the downstream `plan.md`
> (`/speckit.plan`). See the [Spec Kit README](https://github.com/github/spec-kit)
> for the full workflow: constitution → specify → plan → tasks → implement.

### Context

<Background: what problem does this solve? Who are the users? What is the current state?>

### User stories

<Each story describes one user goal. Use the format: As a <role>, I want <goal> so that <benefit>.>

#### Story 1: <short name>

**As a** <role>,
**I want** <goal>,
**so that** <benefit>.

**Acceptance criteria**:

- [ ] <Criterion 1>
- [ ] <Criterion 2>
- [ ] <Criterion 3>

#### Story 2: <short name>

**As a** <role>,
**I want** <goal>,
**so that** <benefit>.

**Acceptance criteria**:

- [ ] <Criterion 1>
- [ ] <Criterion 2>

### Non-functional requirements

<Performance, security, accessibility, and other cross-cutting requirements.>

- **Performance**: <requirement>
- **Security**: <requirement>
- **Accessibility**: <requirement>

### Out of scope

<What is explicitly not covered by this spec.>

- <Item 1>
- <Item 2>

### Dependencies

<What other systems, teams, or specs does this depend on?>

- <Dependency 1>
- <Dependency 2>

### Open questions

<Questions that need answers before the spec is final.>

- <Question 1>
- <Question 2>

## Related

<!-- - Related docs: [<related doc>](./<spec-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
