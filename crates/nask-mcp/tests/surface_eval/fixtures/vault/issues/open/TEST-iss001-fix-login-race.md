---
id: TEST-iss001
title: 'Fix login race on retry'
type: task
status: open
priority: 1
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

## Comments

### c1

Reproduction script lives in the ticket attachment; race window is ~40ms.

### c2

Lock-first approach confirmed as the fix direction.

## History

- 2026-08-21T09:00:00Z created by TEST
- 2026-08-21T12:00:00Z subtask done: Reproduce with two racing clients
