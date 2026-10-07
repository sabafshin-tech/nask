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

```yaml
- id: "c1"
  author: "TEST"
  at: "2026-08-21T10:00:00Z"
  body: "Reproduction script lives in the ticket attachment; race window is ~40ms."
- id: "c2"
  author: "TEST"
  at: "2026-08-21T11:00:00Z"
  body: "Lock-first approach confirmed as the fix direction."
```

## History

- 2026-08-21T09:00:00Z created by TEST
- 2026-08-21T12:00:00Z subtask done: Reproduce with two racing clients
