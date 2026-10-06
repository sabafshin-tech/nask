---
title: "{{ title }}"
type: design-doc-desktop-app
description: "One to three sentences describing the proposed design, scope, and key trade-off."
date: "{{ created_date }}"
status: "draft"
author: "<Name>"
reviewers:
  - "<Name>"
approvers:
  - "<Name>"
designers:
  - "<Name>"
links: []   # e.g. [Epic, Related issue]
related_issues: []
tags:
  - design-doc
  - desktop-app
  - <project-tag>
template_source: "nask (base: industrialempathy.com design-docs-at-google; desktop-app sections: Speccrew desktop template, IEEE 1016, HP architecture template)"
template_version: "1.0.0"
---

## {{ title }}

> **Size and fit**: a full design doc runs 10–20 pages; incremental work
> gets a 1–3 page mini design doc. Skip the doc entirely for obvious
> solutions and implementation manuals — the goal is a reviewed decision,
> not paperwork.
>
> **Platform variant**: this template extends the general `design-doc`
> with sections specific to desktop applications.

### TL;DR

<Single paragraph: what problem, what approach, what changes. Someone should understand the essence in 30 seconds.>

### Context and background

<Current state of affairs. What problem are we solving? Why now? What prior attempts exist? Assume a smart but unfamiliar reader.>

### Goals and non-goals

#### Goals

<What this design must achieve. Measurable, testable outcomes.>

- <Goal 1>
- <Goal 2>

#### Non-goals

<Explicitly what is out of scope. This prevents scope creep and focuses review.>

- <Non-goal 1>
- <Non-goal 2>

### Proposed solution

<The core design. Describe architecture, data model, key components, and system flows.>

#### Architecture overview

<Use a Mermaid diagram or concise prose. Focus on components and data flow.>

```mermaid
graph TD
    A[Main Process] -->|IPC| B[Renderer Process]
    A --> C[Native Layer]
    C --> D[OS APIs]
```

#### Key components

| Component | Responsibility | Notes |
| --- | --- | --- |
| <name> | <what it does> | <caveats> |

#### Data model

<Sketch the schema or data structures that matter. Link to full schema definitions rather than copy-pasting.>

#### API surface

<Sketch endpoints, events, or interfaces. Focus on what is relevant to trade-offs, not full formal definitions.>

### Target OS matrix

<Which operating systems are supported and their minimum versions.>

#### Windows / macOS / Linux + min versions

| OS | Minimum version | Architecture | Notes |
| --- | --- | --- | --- |
| Windows | <version> | x64 / ARM64 | <notes> |
| macOS | <version> | x64 / ARM64 | <notes> |
| Linux | <kernel/glibc> | x64 / ARM64 | <notes> |

### Installation and packaging

<How the application is distributed and installed on each platform.>

#### Per-OS packaging format

| OS | Format | Tool | Notes |
| --- | --- | --- | --- |
| Windows | MSI / EXE / winget | <installer tool> | <notes> |
| macOS | DMG / PKG / Homebrew | <packaging tool> | <notes> |
| Linux | AppImage / snap / Flatpak / deb/rpm | <packaging tool> | <notes> |

### Auto-update mechanism

<How the application updates itself. Update server, differential updates, rollback support.>

### Process architecture

<How the application's processes are structured.>

#### Main/renderer (Electron) or single-process

<Decision and rationale. Electron's multi-process model vs a single native process. Implications for memory, security, and responsiveness.>

### IPC communication

<Inter-process communication patterns when applicable.>

#### IPC patterns and channel naming

<Request/response, event streaming, shared memory. Channel naming conventions and security boundaries.>

### Native dependencies

<Platform-specific native libraries or APIs the application depends on.>

#### Per-OS native API requirements

| Feature | Windows API | macOS API | Linux API |
| --- | --- | --- | --- |
| <feature> | <Win32/C++/CX> | <Cocoa/Foundation> | <GTK/Qt/XDG> |

### Window management

<How the application manages its windows.>

#### Multi-window support

<Whether the application opens multiple windows. Window lifecycle, state restoration, z-order.>

### System tray / menu bar

<System tray icon and menu integration. Background behavior when the window is closed.>

### File system access

<How the application reads and writes files. Sandbox restrictions, file pickers, recent files.>

### Offline-first strategy

<Whether the application works without a network connection and how local data is synchronized.>

### Hardware acceleration

<GPU requirements and fallback behavior. WebGL, Metal, DirectX, Vulkan usage.>

### Alternatives considered

<2-3 real alternatives, each with an honest trade-off statement.>

#### Alternative 1: <name>

<Description. Why it was not chosen.>

**Trade-off**: <benefit vs cost>

#### Alternative 2: <name>

<Description. Why it was not chosen.>

**Trade-off**: <benefit vs cost>

### Cross-cutting concerns

<Address each concern that applies. If a concern does not apply, state why.>

#### Security

<How the design handles auth, data protection, threat model. Code signing, sandboxing, hardened runtime.>

#### Privacy

<What personal data is collected, processed, or retained, and how it is
protected. Telemetry opt-in/opt-out.>

#### Performance

<Expected performance characteristics, startup time, memory footprint, CPU usage.>

#### Reliability

<Fault tolerance, graceful degradation, crash reporting and recovery.>

#### Observability

<Logging, metrics, tracing, crash dumps, telemetry.>

#### Cost

<Infrastructure cost, code signing certificates, store fees.>

### Testing strategy

<What tests are needed at each level.>

- **Unit tests**: <scope>
- **Integration tests**: <scope>
- **E2E tests**: <scope (per-platform)>
- **Installation tests**: <scope>

### Rollout plan

<Phased approach for deploying the change.>

| Phase | Description | Success criteria |
| --- | --- | --- |
| 1 | <first step> | <signal that it is safe> |
| 2 | <next step> | <signal> |

#### Rollback

<How to revert if things go wrong.>

### Open questions

<Questions that need answers before the design is final.>

- <Question 1>
- <Question 2>

### Timeline

| Milestone | Target date | Dependencies |
| --- | --- | --- |
| <milestone> | YYYY-MM-DD | <blockers> |
| <milestone> | YYYY-MM-DD | <blockers> |

## Related

<!-- - Related docs: [<related doc>](./<design-doc-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
