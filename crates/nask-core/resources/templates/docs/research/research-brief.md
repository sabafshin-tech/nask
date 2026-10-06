---
title: "{{ title }}"
type: research-brief
description: "One or two sentences: the research trigger, the primary question, and the timebox."
date: "{{ created_date }}"
status: "draft"
requested_by: "<agent-handle-or-role>"
trigger: "ambiguous_decision | unknown_technology | unclear_best_practice | evidence_review | <other>"
timebox: "<hours or days>"
related_issues: []
tags:
  - research-brief
  - <tag>
---

## {{ title }}

### Trigger

<What prompted this research. Link to the originating task, issue, or question.>

- **Source:** <link to issue / task / conversation>
- **Trigger type:** ambiguous_decision / unknown_technology / unclear_best_practice / evidence_review
- **Context:** <one to two sentences on the situation that created the need for research>

### Questions

#### Primary question

<The single question the research must answer. Everything else supports this. A question not answerable by evidence will waste the timebox.>

> <One clear, answerable question>

#### Secondary questions

<Sub-questions that help answer the primary. Each should be independently researchable.>

- <SQ1>
- <SQ2>
- <SQ3>

### Scope

#### In scope

<What the research WILL cover. Concrete boundaries.>

- <Area 1>
- <Area 2>

#### Out of scope

<Explicitly what the research will NOT cover. Prevents scope creep.>

- <Area 1>
- <Area 2>

### Search Plan

<Proposed channels and what to search in each. Refined during the gather phase.>

| Channel | Target | What to look for |
| --- | --- | --- |
| repo_internal | glob + grep keywords | Existing code patterns, configs, prior decisions |
| mcp_servers | documentation servers | API reference, usage patterns, version info |
| web_search | <search terms> | Vendor docs, articles, comparison posts |
| code_search | <patterns> | Real-world usage in public repos |
| local_r&d | <experiments> | Testable claims, prototypes |

### Confidence Targets

<Minimum confidence needed to make a decision. Research stops when targets are met.>

| Question | Minimum acceptable confidence | Rationale |
| --- | --- | --- |
| Primary | HIGH / MEDIUM | <why this threshold> |
| SQ1 | MEDIUM | <why this threshold> |
| SQ2 | LOW | <why this threshold> |

### Known Sources

<Any existing sources already identified before research begins. Redact internal URLs — use <REDACTED> markers.>

- [Title](https://example.com)
- [Title](https://example.com)

### Dependencies

<What blocks this research: access, credentials, reviews, or upstream decisions.>

- <Dependency 1>
- <Dependency 2>

### Output

<What will be produced. The research note is the primary deliverable.>

- [ ] Research note
- [ ] Experiment report(s)
- [ ] Decision brief
- [ ] Updated findings in the project's issue tracker

### Revision history

| Date | Change | Author |
| --- | --- | --- |
| YYYY-MM-DD | Initial draft | <handle> |

## Related

<!-- - Related docs: [<research note>](./research/<category>/<research-note-slug>.md) — the deliverable this brief scopes -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
