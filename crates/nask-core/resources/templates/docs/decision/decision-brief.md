---
title: "{{ title }}"
type: decision-brief
description: "One or two sentences: the decision requested, the recommendation, and when a decision is needed."
date: "{{ created_date }}"
status: "draft"
researcher: "<agent-handle-or-role>"
confidence: "HIGH | MEDIUM | LOW"
parent_research: "<research-note-slug>"
decision_required_by: "YYYY-MM-DD"
supersedes: []
superseded_by: []   # fill with ADR numbers or doc slugs when status = superseded
related_issues: []
tags:
  - decision-brief
  - <domain-tag>
---

> **Redaction**: redact credentials, tokens, internal URLs, and personal data before sharing this brief. Executive-facing briefs frequently leak internal details into the wrong channels.

## Summary

<One-sentence recommendation with the decision and its deadline up front (BLUF). The full argument builds up to it in the body.>

> **Recommendation:** choose <option> by <date>, because <one-sentence reason>.

## Problem

<The specific decision to be made, in one or two sentences. State what the decider is being asked to approve.>

## Options Assessed

<2-4 options that were actually investigated — including "do nothing" / status quo. Never present options you cannot defend.>

### Option A: <Title>

**Evidence score:** HIGH / MEDIUM / LOW
**Based on findings:** <research note finding references>

| Criterion | Assessment | Source |
| --- | --- | --- |
| <criterion> | <assessment> | <finding reference> |

**Risks:**

- <Risk 1>
- <Risk 2>

### Option B: <Title>

**Evidence score:** HIGH / MEDIUM / LOW
**Based on findings:** <research note finding references>

| Criterion | Assessment | Source |
| --- | --- | --- |
| <criterion> | <assessment> | <finding reference> |

**Risks:**

- <Risk 1>
- <Risk 2>

## Comparison criteria

<The explicit criteria the options are compared on (e.g., cost, effectiveness, time, risk, difficulty). Stated criteria let the decider audit the reasoning — without them, the comparison cannot be evaluated.>

| Criterion | Weight | Why it matters |
| --- | --- | --- |
| <criterion> | <high / medium / low> | <reason> |
| <criterion> | <high / medium / low> | <reason> |

## Recommendation

**Chosen:** <Option A / Option B / None — see open questions>

**Rationale:** <Why this option over the alternatives, referencing the comparison criteria and specific evidence.>

**Confidence:** HIGH / MEDIUM / LOW
<Why this confidence level given the evidence quality discovered.>

## Trade-offs

<Key trade-offs exposed by the research. Helps the decider weigh the choice.>

| Dimension | Gain | Cost |
| --- | --- | --- |
| <aspect> | <benefit of chosen option> | <what is sacrificed> |
| <aspect> | <benefit> | <cost> |

## Decision Requested

<What decision is needed, who decides, and by when. Decisions without a deadline drift.>

- **Decision:** <what the decider is being asked to approve>
- **Decider:** <name or role>
- **By:** <date>
- **If no decision by then:** <consequence or fallback>

## Action Items

<Next steps that follow from the decision.>

- [ ] <Action> — <owner> — <due date>
- [ ] <Action> — <owner> — <due date>

## When to Escalate to a Full ADR

<This brief is lightweight. Use the ADR template when:>

- The decision has lasting architectural impact
- Multiple teams are affected
- Regulatory or compliance sign-off is required
- The decision needs to be immutable and supersedeable

## Sources

<!-- - [[<research-note-slug>]] — <supporting research> -->
<!-- - [[<experiment-report-slug>]] — <supporting evidence> -->
- <Other sources consulted>

## Related

<!-- - Related docs: [<related doc>](./<related-doc-slug>.md) -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
<!-- - Supersedes: [<superseded decision brief>](./<superseded-decision-brief-slug>.md) -->
<!-- - Superseded by: [<superseding decision brief>](./<superseding-adr-or-brief-slug>.md) -->
