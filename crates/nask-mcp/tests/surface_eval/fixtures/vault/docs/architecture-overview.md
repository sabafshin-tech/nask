---
id: TEST-doc001
title: 'Architecture overview'
type: design-doc
created: 2026-08-20T09:00:00Z
updated: 2026-08-21T09:00:00Z
---

# Architecture overview

Nask keeps one vault of Markdown notes and issues behind a typed,
schema-enforced surface. This overview is committed fixture content for
the surface-eval harness — deterministic bytes, no RNG.

## Components

The three crates and their responsibilities:

| Crate | Responsibility | Notes |
| --- | --- | --- |
| nask-core | domain logic, single source of truth | 34 modules |
| nask-cli | thin clap frontend | stdin/`--file` transport |
| nask-mcp | thin rmcp frontend | 1:1 CLI parity |

## Data flow

Every write follows parse -> mutate AST -> canonical serialize -> validate:

```rust
fn mutate(doc: &mut Document) {
    doc.set_field("status", "reviewed");
}
```

> [!NOTE]
> The mutation pipeline guarantees byte-stable round-trips when nothing
> changed.

See [[design-notes]] for the editor-experience decisions and [[runbook]]
for operational sequences.

## Details

<details>
<summary>Locking model</summary>

Cross-process concurrency serializes via file locks under `.nask/locks/`;
in-process mutations hold the per-vault mutation lock across the whole
read-modify-write cycle.
</details>
