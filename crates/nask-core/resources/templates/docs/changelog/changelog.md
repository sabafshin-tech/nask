---
title: "{{ title }}"
type: changelog
description: "One sentence: what project this changelog covers and its versioning scheme."
date: "{{ created_date }}"
versioning_scheme: "semver | calver | none"
related_issues: []
tags:
  - changelog
---

# {{ title }}

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/2.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

> **What belongs here**: curated, notable changes for humans — not a git log.
> Tooling can generate raw entries from commit history; this file is the
> reviewed record. Latest first; ISO-8601 dates; six change types and
> nothing else. Deprecations are announced one release before removal.
> Release notes are derived from this file at release time, never
> maintained separately.

## [Unreleased]

### Added

- **Breaking:** <what breaks + which interface changes> (mark breaking changes inline)
- <notable addition>

### Changed

- <notable change>

### Deprecated

- <feature slated for removal — announced at least one release ahead>

### Removed

- <feature removed>

### Fixed

- <bug fixed — reference the issue>

### Security

- CVE-YYYY-NNNNN: <entry> (Security entries lead with the CVE identifier)

## [x.y.z] - YYYY-MM-DD

### Added

- <notable addition>

### Fixed

- <bug fixed>

## [0.0.5] - YYYY-MM-DD [YANKED]

<Yanked releases are marked [YANKED], never hidden: a yanked version had a
problem and must not be used.>

[Unreleased]: https://example.com/compare/v0.0.5...HEAD
[x.y.z]: https://example.com/compare/v0.0.4...v0.0.5

## Related

<!-- - Related docs: [<related ADR>](./adr/<adr-slug>.md) — <decisions affecting this project> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
