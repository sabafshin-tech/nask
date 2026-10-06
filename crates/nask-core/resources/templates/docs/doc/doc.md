---
title: "{{ title }}"
type: doc
description: "One or two sentences: what this note covers and who it is for."
date: "{{ created_date }}"
status: "draft"   # draft | active | superseded
author: "<name-or-role>"
audience: "<who this note is for>"
tags:
  - <tag>
related_issues: []
---

# {{ title }}

> One sentence: what this note is about and who it is for. A doc must be
> understandable without its author — write for a future reader who knows
> nothing about the context.

## Summary

<2-4 sentences: the point of this note, so a skim suffices. Put the
conclusion first — the summary is the top of the inverted pyramid.>

## Context

<Why this note exists and what problem it records. Keep only what a future
reader needs: the constraints, the decisions that led here, and what
changed.>

## Details

<The body of the note: sections, tables, and code blocks as needed. One
note, one topic — if a section outgrows a page, it probably deserves its
own doc.>

## Open questions

<What is not yet resolved. Track these explicitly rather than burying them
in prose.>

- <Question 1>
- <Question 2>

## Related

<!-- - Related docs: [<related doc>](./<related-doc-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
