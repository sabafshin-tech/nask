---
title: "{{ title }}"
type: experiment-report
description: "One or two sentences: the hypothesis tested, the verdict, and the key evidence."
date: "{{ created_date }}"
status: "draft"
researcher: "<agent-handle-or-role>"
parent_research: "<research-note-or-brief-slug>"
confidence: "HIGH | MEDIUM | LOW"
related_issues: []
tags:
  - experiment-report
  - <tag>
---

## {{ title }}

### Hypothesis

<A clear, testable statement. An unfalsifiable hypothesis cannot produce a verdict.>

> **If** <we do X>
> **Then** <Y will happen>
> **Because** <rationale>

### Background

<What question from the research does this experiment answer? What prior knowledge or assumptions informed the hypothesis?>

### Method

<Detailed, reproducible steps. Someone else should be able to replicate this exactly — an under-specified environment invalidates the results.>

#### Environment

- **Type:** temp directory / container / sandbox / API playground
- **Tools used:** <versions, CLI commands, libraries>
- **Data/mocks:** <what was used as input>

#### Procedure

1. <Step 1>
2. <Step 2>
3. <Step 3>

### Results

<Raw results only — interpretation belongs in Analysis.>

#### Expected vs actual

| Expectation | Actual | Match? |
| --- | --- | --- |
| <expected outcome> | <observed outcome> | yes / no / partial |
| <expected outcome> | <observed outcome> | yes / no / partial |

#### Raw output

<Key logs, metrics, screenshots, or data samples. Trim to essential evidence. Redact secrets, API keys, tokens, PII, and internal hostnames — use <REDACTED> markers.>

```text
<relevant output>
```

#### Observations

<Qualitative notes: what was surprising, notable, or worth capturing that is not in the data above.>

- <Observation 1>
- <Observation 2>

### Analysis

<What do the results mean? Confirm or reject the hypothesis. Connect findings back to the research context.>

#### Hypothesis verdict

- [x] **Confirmed** — <explanation>
- [ ] **Rejected** — <explanation>
- [ ] **Inconclusive** — <what needs to change to get a clear signal>

#### Implications

<How do these results affect the parent research? Do they change recommendations or confidence levels?>

- <Implication 1>
- <Implication 2>

### Recommendations

<Based on this experiment, what should the parent research do next?>

- <Recommendation 1>
- <Recommendation 2>

### Open Issues

<What remains unresolved or warrants a follow-up experiment.>

- <Issue 1>
- <Issue 2>

### References

<Redact internal URLs — use <REDACTED> markers.>

- <research-note-slug> — parent investigation
- <Source code / prototype> — implementation used
- <External resource> — documentation consulted

## Related

<!-- - Related docs: [<research note>](./research/<category>/<research-note-slug>.md) — parent investigation -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
