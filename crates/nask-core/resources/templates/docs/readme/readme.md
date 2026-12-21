---
title: "{{ title }}"
type: readme
description: "One sentence: what this project does, who it is for, and why it exists. Answers the 'what, who, why' for a developer evaluating this project."
date: "{{ created_date }}"
status: "draft"
author: "<name-or-role>"
audience: "Developers and contributors who need to understand, use, or modify this project"
version: "0.1.0"
badges: []   # optional: shields.io badge URLs consumed by repo tooling
last_reviewed: "YYYY-MM-DD"
next_review_due: "YYYY-MM-DD"
related_issues: []
tags:
  - readme
  - <domain-tag>
---

# {{ title }}

<One paragraph: what this project does, who it is for, and why it exists. The reader decides in 30 seconds whether this project is relevant to them.>

> The YAML frontmatter above is required for a nask-managed `readme` document: it carries the document's type and identity and drives search indexing and Foam graph display. GitHub renders it as a metadata table at the top of the rendered document; GitLab strips it. For a frontmatter-free repository README, use the `raw` caliber or a managed-path import instead.

## What {{ title }} is

<Vault model in plain words: the kind of knowledge this project keeps, how its documents relate, and who benefits.>

## Highlights

- <Checkable capability: what it does and why it matters>
- <Checkable capability: what it does and why it matters>

## Quick start

<Fastest path for the primary reader: a copy-paste command that works on a fresh machine.>

```bash
<install or run command>
```

## Documentation

<Where the depth lives: link the guides, reference pages, or docs directory that cover the rest.>

## Feedback and participation

<Where bug reports, ideas, and questions go (issues, discussions, or a mailing list). Security reports go through the private channel named in SECURITY.md, never a public issue.>

## Status

<Release posture and compatibility promise: what is stable, what may change, and where releases are announced.>

## Support

<Where readers can support the project, such as sponsorship or funding.>

## Licence

<Licence name (SPDX identifier) and links to the LICENSE file.>
