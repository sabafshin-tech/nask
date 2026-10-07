---
id: TEST-doc002
title: 'Design notes: editor experience'
type: doc
created: 2026-08-20T10:00:00Z
updated: 2026-08-22T10:00:00Z
---

# Design notes: editor experience

Fixture content for the surface-eval harness. Exercises code blocks,
callouts, details, and external links under one deterministic document.

## Decisions

The canonical blank line after the frontmatter fence is serializer-owned:

```text
---
<yaml>
---

<body>
```

> [!WARNING]
> External formatters must not reorder frontmatter keys; the reader is
> order-preserving by contract.

## References

- Upstream spec: [MCP 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28)
- Sibling overview: [[architecture-overview]]

## Comments

```yaml
- id: "c1"
  author: "TEST"
  at: "2026-08-21T13:00:00Z"
  body: "Round-trip checked against the fixture bytes — stable."
  replies:
    - id: "c1-r1"
      author: "TEST"
      at: "2026-08-21T13:15:00Z"
      body: "Agreed; the trailing newline is part of the contract too."
```
