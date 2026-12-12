---
title: "{{ title }}"
type: research-note
description: "Two to three sentences summarizing the research scope, primary finding, and recommendation."
date: "{{ created_date }}"
status: "draft"
category: "{{ category }}"   # the docs/research/<category>/ subdir (projects by default)
researcher: "<agent-handle-or-role>"
confidence: "HIGH | MEDIUM | LOW"
methods:
  - repo_internal
  - mcp_servers
  - web_search
  - code_search
  - local_r&d
supersedes: []
superseded_by: []   # fill with doc slugs when status = superseded
related_issues: []
tags:
  - research-note
  - <tag-1>
---

## {{ title }}

### Summary

<One paragraph: what was investigated, what was found, what is recommended. Someone should understand the essence in 30 seconds without reading further.>

### Research Questions

<State the original scope from the research brief. Separate primary from secondary.>

- **Primary:** <The main question the research was designed to answer>
- **Secondary:**
  - <Supporting question 1>
  - <Supporting question 2>

### Methodology

#### Channels used

| Channel | What was searched | What was found |
| --- | --- | --- |
| repo_internal | glob + grep for X | Relevant files at path |
| mcp_servers | documentation servers | API docs, references |
| web_search | search terms used | N results, top sources |
| code_search | public repo patterns | N examples |
| local_r&d | experiments run | Confirmed / disproven |

#### Validation

<What claims were tested, and results. If nothing was testable, state why.>

| Claim | Test method | Result | Evidence |
| --- | --- | --- | --- |
| <claim> | <what was done> | confirmed / rejected / inconclusive | <logs, output, or reason> |

#### Confidence breakdown

| Area | Confidence | Reason |
| --- | --- | --- |
| <topic> | HIGH / MEDIUM / LOW | <why this confidence level> |
| <topic> | HIGH / MEDIUM / LOW | <why this confidence level> |

### Findings

<Each finding is a specific, evidence-backed claim. One sentence per finding. Distinguish confirmed facts from inferences — interpretation does not belong in findings.>

#### Confirmed

| # | Finding | Source | Channel | Confidence tier |
| -- | --- | --- | --- | --- |
| 1 | <concrete claim> | [source] | web_search | observed(tested) |
| 2 | <concrete claim> | [source] | repo_internal | documented |
| 3 | <concrete claim> | [source] | code_search | observed(tested) |

#### Inferred

| # | Inference | Basis | Confidence tier |
| -- | --- | --- | --- |
| 1 | <logical derivation> | <from which findings> | inferred |
| 2 | <logical derivation> | <from which findings> | inferred |

#### Untested / Requires approval

| # | Claim | Why untested | Confidence tier |
| -- | --- | --- | --- |
| 1 | <claim depending on external system> | needs live credentials | approval_gated |
| 2 | <claim> | unable to reproduce environment | approval_gated |

### Recommendations

<Each recommendation must tie to specific findings above. Separate facts from recommendations.>

| # | Recommendation | Based on finding(s) | Priority |
| -- | --- | --- | --- |
| 1 | <actionable recommendation> | Finding 1, Finding 2 | P0/P1/P2 |
| 2 | <actionable recommendation> | Finding 3 | P1/P2 |

### Trade-offs

<Key trade-offs discovered during research. These inform downstream decision-making.>

| Trade-off | Pro | Con |
| --- | --- | --- |
| <dimension 1> | <benefit> | <cost> |
| <dimension 2> | <benefit> | <cost> |

### Open Questions

<What remains unknown, unresolved, or needs deeper investigation.>

- <Question 1> — <why it matters>
- <Question 2> — <why it matters>

### Sources

<All sources consulted. Format: descriptive title > URL > access date. Redact internal URLs — use <REDACTED> markers.>

| # | Source | Type | Freshness |
| -- | --- | --- | --- |
| 1 | [Title](https://example.com) | official docs / article / code / experiment | <date or "undated"> |
| 2 | [Title](https://example.com) | official docs / article / code / experiment | <date or "undated"> |

## Related

<!-- - Related docs: [<research brief>](../<research-brief-slug>.md) — original scope for this work -->
<!-- - Related docs: [<experiment report>](../<experiment-report-slug>.md) — detailed prototype results -->
<!-- - Related docs: [<decision brief>](../../knowledge/<decision-brief-slug>.md) — research-informed decision -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
<!-- - Supersedes: [<superseded research note>](./<superseded-research-note-slug>.md) -->
<!-- - Superseded by: [<superseding research note>](./<superseding-research-note-slug>.md) -->
