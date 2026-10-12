---
id: TEST-iss001
title: 'Fix login race on retry'
type: task
status: open
priority: High
labels: []
created_at: 2026-08-21T09:00:00Z
updated_at: 2026-08-21T12:00:00Z
---

## Description

Concurrent retries can double-submit the login handshake. Fixture issue
for the surface-eval harness; deterministic bytes.

## Subtasks

- [x] Reproduce with two racing clients
- [ ] Serialize the retry path behind the mutation lock
- [ ] Add a regression test

<details>
<summary>History (2 entries) — auto-generated; use nask history tools, do not edit manually</summary>

## History

- 2026-08-21T09:00:00Z created by TEST
- 2026-08-21T12:00:00Z subtask done: Reproduce with two racing clients

</details>

<details>
<summary>Comments (2 entries) — auto-generated; use nask comment tools, do not edit manually</summary>

## Comments

### comment-c1

TEST, 2026-08-21T10:00:00Z

Reproduction script lives in the ticket attachment; race window is ~40ms.

### comment-c2

TEST, 2026-08-21T11:00:00Z

Lock-first approach confirmed as the fix direction.

</details>
