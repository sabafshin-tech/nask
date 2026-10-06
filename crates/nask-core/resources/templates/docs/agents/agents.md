---
title: "{{ title }}"
type: agents
description: "Agent instructions for {{ title }} — build commands, conventions, gotchas, and don'ts."
date: "{{ created_date }}"
status: "draft"
author: "<Name>"
reviewers:
  - "<Name>"
tags:
  - agents
  - agent-instructions
  - <project-tag>
template_source: "agents.md Linux Foundation standard (https://agents.md, https://agentsstandard.com, 2026)"
template_version: "2026 (agentsstandard.com stable)"
---

## {{ title }}

> **AGENTS.md** is an agent instruction file — it tells coding agents how
> to work in this project. It covers build commands, code conventions,
> gotchas, and explicit don'ts. The Linux Foundation standard defines this
> as a cross-tool format; supported by Claude Code, Copilot, Cursor,
> Codex, and other agents. Place a copy at `./AGENTS.md` in the repo root
> for agents to discover automatically. See
> [agentsstandard.com](https://agentsstandard.com/).

### Project overview

One paragraph: what this project is, its tech stack, and its status.

### Build and test commands

Exact commands for building, testing, linting, and running the project.
Agents will execute these verbatim — make them copy-pasteable.

```bash
# Build
<build command>

# Test
<test command>

# Lint
<lint command>

# Run
<run command>
```

### Code conventions

Style guide, naming conventions, architectural patterns, and tooling
expectations. Be specific — agents follow conventions literally.

- **Language / framework**: e.g. Rust edition 2024, React 19, Python 3.12
- **Formatting**: formatter and config
- **Linting**: linter and rules
- **Naming**: conventions for files, functions, types, variables
- **Architecture**: layering, module boundaries, dependency rules
- **Error handling**: conventions
- **Testing**: framework, naming, coverage expectations

### Gotchas and edge cases

Things that have tripped up contributors in the past. Platform-specific
quirks, toolchain issues, known footguns.

- Gotcha 1: what happens, why, and how to avoid it
- Gotcha 2: what happens, why, and how to avoid it

### External dependencies

Key external services, APIs, or systems the project depends on.
How to set them up for local development.

- Dependency 1: purpose, setup instructions or link
- Dependency 2: purpose, setup instructions or link

### Don'ts

Things agents must never do. This is as important as the "do" guidance.

- **Don't** anti-pattern or forbidden action — why
- **Don't** anti-pattern or forbidden action — why

### Related files

Other agent-facing files in the repo ecosystem.

- `DESIGN.md` — visual design system (Google DESIGN.md spec)
- `specs/` — behavioral requirements (OpenSpec delta specs)
- `docs/` — engineering design docs and ADRs

## Related

<!-- - Related docs: [<related doc>](./<agents-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
