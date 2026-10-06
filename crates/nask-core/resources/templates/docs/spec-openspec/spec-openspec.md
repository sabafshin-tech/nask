---
title: "{{ title }}"
type: spec-openspec
description: "Behavioral requirements for {{ title }} using the OpenSpec delta-spec format."
date: "{{ created_date }}"
status: "draft"
author: "<Name>"
reviewers:
  - "<Name>"
tags:
  - spec
  - openspec
  - <project-tag>
template_source: "Fission-AI/OpenSpec (https://github.com/Fission-AI/OpenSpec, 63K★, MIT)"
template_version: "2026 (openspec.dev stable docs)"
---

## {{ title }}

> **OpenSpec workflow**: this spec uses the OpenSpec delta-spec format —
> requirements are stated as "The system SHALL" with GIVEN/WHEN/THEN
> scenarios. Specs live in a permanent `specs/` source of truth; changes
> are proposed via `/opsx:propose` and describe ADDED / MODIFIED /
> REMOVED deltas. See [openspec.dev](https://openspec.dev/docs/overview)
> for the full concepts.

### Context

<Background: what domain does this spec cover? What is the current behavior?>

### Requirements

<Each requirement states what the system SHALL do, with scenarios that
exercise the behavior.>

#### REQ-001: <requirement name>

**The system SHALL** <requirement statement>.

##### Scenario: <scenario name>

- **GIVEN** <precondition>
- **WHEN** <trigger>
- **THEN** <expected outcome>

##### Scenario: <scenario name with AND steps>

- **GIVEN** <precondition>
- **AND** <additional precondition>
- **WHEN** <trigger>
- **THEN** <expected outcome>
- **AND** <additional expected outcome>

#### REQ-002: <requirement name>

**The system SHALL** <requirement statement>.

##### Scenario: <scenario name with variations>

- **GIVEN** <precondition>
- **WHEN** <trigger>
- **THEN** <expected outcome>

### Delta (for change proposals)

<When this spec is a change proposal, declare what changed against the
permanent `specs/` source of truth. Remove this section for a baseline spec.>

#### ADDED

- **REQ-XXX**: <summary of new requirement>

#### MODIFIED

- **REQ-001**: <what changed and why>

#### REMOVED

- **REQ-YYY**: <why it was removed, where it moved if applicable>

### Non-functional requirements

- **Performance**: <requirement>
- **Security**: <requirement>
- **Reliability**: <requirement>

### Out of scope

<What is explicitly not covered by this spec.>

- <Item 1>
- <Item 2>

### Dependencies

<What other specs, systems, or teams does this depend on?>

- <Dependency 1>

### Open questions

<Questions that need answers before the spec is final.>

- <Question 1>

## Related

<!-- - Related docs: [<related doc>](./<spec-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
