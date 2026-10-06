---
title: "{{ title }}"
type: design
description: "Design system specification for {{ title }} — visual tokens, components, and rationale."
date: "{{ created_date }}"
status: "draft"
author: "<Name>"
reviewers:
  - "<Name>"
tags:
  - design
  - design-system
  - <project-tag>
template_source: "google-labs-code/design.md (https://github.com/google-labs-code/design.md, April 2026, 27K★, Apache-2.0)"
template_version: "2026-04 (initial release; spec v1.0)"
# Google DESIGN.md token frontmatter — their spec fields + nask mandatory fields
# in ONE block.
colors:
  primary: "#<hex>"
  secondary: "#<hex>"
  accent: "#<hex>"
  background: "#<hex>"
  surface: "#<hex>"
  error: "#<hex>"
  on_primary: "#<hex>"
  on_secondary: "#<hex>"
  on_background: "#<hex>"
  on_surface: "#<hex>"
  on_error: "#<hex>"
typography:
  heading_font: "<font name>"
  body_font: "<font name>"
  code_font: "<font name>"
spacing:
  unit: <number> # px or rem
rounded:
  default: "<CSS value or token>"
---

## {{ title }}

> **DESIGN.md** (Google, April 2026) is a visual-design-system spec for
> coding agents. It defines the design tokens (colors, typography, spacing)
> and rationale so that an agent can produce on-brand UI. YAML tokens live
> in the frontmatter above; the body is the design rationale. See the
> [spec](https://github.com/google-labs-code/design.md/blob/main/docs/spec.md)
> and [philosophy](https://github.com/google-labs-code/design.md/blob/main/PHILOSOPHY.md).

### Overview

<One paragraph describing the design system's purpose, audience, and
guiding principles. What feeling should the design evoke? What are the
hard constraints (e.g. accessibility level, platform targets)?>

### Colors

<The color palette and its semantic roles. Explain the rationale behind
each color choice — accessibility contrast ratios, brand alignment,
emotional tone.>

#### Primary

<When and how to use the primary color. What it communicates.>

#### Secondary

<When and how to use the secondary color. Its relationship to primary.>

#### Semantic colors

<Error, warning, success, info. What each signals and when it applies.>

#### Neutral palette

<Backgrounds, surfaces, borders, disabled states.>

### Typography

<The type system: font choices, scale, weights, and usage rules.>

#### Type scale

| Token | Size | Weight | Line height | Use |
| --- | --- | --- | --- | --- |
| `h1` | <size> | <weight> | <height> | Page titles |
| `h2` | <size> | <weight> | <height> | Section headings |
| `h3` | <size> | <weight> | <height> | Subsection headings |
| `body` | <size> | <weight> | <height> | Body text |
| `caption` | <size> | <weight> | <height> | Captions, metadata |

#### Font rationale

<Why these fonts were chosen. Readability, brand alignment, performance
(web fonts vs system fonts), licensing.>

### Layout

<The spatial system: grid, spacing scale, responsive breakpoints,
alignment rules.>

#### Grid

<Columns, gutters, margins. How the grid adapts across breakpoints.>

#### Spacing scale

<The spacing tokens and when to use each. Consistent rhythm.>

#### Breakpoints

<Responsive breakpoints and what changes at each.>

### Elevation and depth

<How elevation conveys hierarchy. Shadows, z-index layers, surface
treatments.>

| Level | Usage | Shadow / treatment |
| --- | --- | --- |
| 0 | Base surface | none |
| 1 | Cards, sheets | <shadow> |
| 2 | Dialogs, drawers | <shadow> |
| 3 | Modals, overlays | <shadow> |

### Shapes

<Border radius tokens and when to use each. Icon style (filled, outlined,
rounded).>

| Token | Value | Use |
| --- | --- | --- |
| `none` | 0 | Tables, code blocks |
| `small` | <value> | Buttons, inputs |
| `medium` | <value> | Cards, dialogs |
| `full` | <value> | Pills, avatars |

### Components

<Key reusable components and their variants, states, and behavior. This
is the component catalog — describe each component's purpose, anatomy,
and interaction states.>

#### <Component name>

- **Purpose**: <what it does>
- **States**: default, hover, active, focus, disabled, loading, error
- **Variants**: <size, style, or functional variants>
- **Accessibility**: <keyboard, screen reader, contrast>

### Do's and Don'ts

<Explicit guidance for using the design system correctly. Concrete examples
of correct and incorrect usage.>

#### Do

- <Guideline: what to do and why>
- <Guideline: what to do and why>

#### Don't

- <Anti-pattern: what to avoid and why>
- <Anti-pattern: what to avoid and why>

## Related

<!-- - Related docs: [<related doc>](./<design-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
