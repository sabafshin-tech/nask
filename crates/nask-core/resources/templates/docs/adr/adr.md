---
title: "{{ title }}"
type: adr
adr: "{{ adr }}"
description: "One to three sentences summarizing the decision, its scope, and why it was made."
date: "{{ created_date }}"
status: "proposed"
deciders:
  - "<name>"
author: "<name>"
consulted: []   # teams or people whose input was sought
informed: []    # teams or people notified of the decision
scope: "<system or area this decision covers>"
category: "<category>"
supersedes: []
superseded_by: []   # fill with ADR numbers when status = superseded or deprecated
last_reviewed: "YYYY-MM-DD"
next_review_due: "YYYY-MM-DD"
related_issues: []
tags:
  - adr
  - <domain-tag>
---

## {{ title }}

> **In the context of** <situation>, **facing** <concern>, **we decided for** <option> **to achieve** <outcome>, **accepting** <downside>.
> **Status lifecycle**: proposed → accepted (team commits) or rejected (document why). Accepted → superseded (link the new ADR) or deprecated (no replacement). Once an ADR reaches accepted or rejected, do not edit its substance — supersede instead.

### Context

<3-5 paragraphs. What forced this decision? What problem are we solving? Include business and technical drivers. Be specific about constraints — budget, timeline, compatibility, headcount, compliance. Assume the reader knows nothing about the background: why now, what options were available, what constraints limited the choice, and who is affected.>

### Decision Drivers

<The criteria that matter most for this decision — the non-negotiable requirements any acceptable option must satisfy.>

- <driver 1>
- <driver 2>

### Considered Options

Include "do nothing" as an option — stating why it is insufficient clarifies why a decision was necessary at all.

#### Option 1: <name>

<One sentence on what it is.>

**Pros:**

- <pro>

**Cons:**

- <con>

**Verdict:** <accepted / rejected, with one-sentence reason>

#### Option 2: <name>

<One sentence on what it is.>

**Pros:**

- <pro>

**Cons:**

- <con>

**Verdict:** <rejected — one-sentence reason>

### Decision Outcome

**Chosen option:** <option name>

#### Rationale

<2-4 paragraphs explaining why this option won over the alternatives. Connect back to the Decision Drivers. Be honest about what was sacrificed.>

#### Consequences

A consequences section that only lists positives is broken. Every significant architectural decision creates negative and neutral effects too — document them.

**Positive:**

- <benefit>

**Negative:**

- <cost or trade-off — incurred for certain>

**Neutral:**

- <side effect — neither good nor bad, but worth knowing>

#### Risks

<Risks are uncertain future harms — distinct from the costs above, which are incurred for certain. Each risk gets a mitigation.>

| Risk | Likelihood | Impact | Mitigation |
| --- | --- | --- | --- |
| <uncertain future harm> | high / medium / low | <what it would break> | <how it is addressed> |

#### Confirmation

<Observable, verifiable checks that the decision was implemented as intended — pass/fail criteria, not beliefs.>

- [ ] <observable criterion — e.g., "All services use Postgres for persistence">
- [ ] <observable criterion — e.g., "P95 latency stays below 200ms under 2x forecast load">

### Metadata notes

- Naming: `docs/adr/ADR-NNNN-kebab-case-title.md`
- Numbering: sequential, never reused. First ADR is 0001.
- Y-statement: fill in last. If it cannot be written concisely, the decision is not yet crisp.

## Related

<!-- - Related docs: [<related ADR>](./<related-adr-slug>.md) — <relationship: depends on, extends> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
<!-- - Supersedes: [<superseded ADR>](./<superseded-adr-slug>.md) -->
<!-- - Superseded by: [<superseding ADR>](./<superseding-adr-slug>.md) -->
