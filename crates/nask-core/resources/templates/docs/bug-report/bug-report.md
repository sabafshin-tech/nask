---
title: "{{ title }}"
type: bug-report
description: "One or two sentences: the bug, its impact, and the affected component."
date: "{{ created_date }}"
status: "open"   # open | triaged | fixed | verified | closed
severity: "<Blocker | Critical | Major | Minor | SeverityUnassigned>"
environment: "<OS, runtime, versions — as much detail as possible>"
related_issues: []
tags:
  - bug-report
  - <component-tag>
---

# {{ title }}

## Summary

<One or two sentences: what is broken, where, and why it matters.>

## Steps to reproduce

1. <Step 1>
2. <Step 2>
3. <Step 3>

## Minimal reproduction

<The smallest possible way to trigger the bug — a trimmed input, a single
command, a minimal fixture. A maintainer must be able to reproduce it
without reverse-engineering your setup; if you cannot trim it, say what you
tried.>

```<language>
<minimal repro>
```

## Expected behavior

<What should happen.>

## Actual behavior

<What happens instead, including error messages verbatim.>

## Environment

| Field | Value |
| --- | --- |
| OS | <e.g. Ubuntu 24.04> |
| Runtime | <e.g. Rust 1.97.1> |
| Version | <affected version or commit> |

## Logs and evidence

<Log excerpts, screenshots, and stack traces. Redact credentials, tokens,
and personal data before publishing.>

## Regression assessment

<Was this working before? If so, which change likely introduced it? Mark
unknown when you do not know.>

- [ ] Regression: <yes / no / unknown> — <evidence or N/A>

## Frequency and workarounds

<How often the bug triggers, and any workaround users can apply while it is
unfixed.>

| Frequency | Workaround |
| --- | --- |
| <always / often / rare> | <workaround or none> |

## Related

<!-- - Related docs: [<related doc>](./knowledge/<related-doc-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <the tracker issue, if one exists> -->
