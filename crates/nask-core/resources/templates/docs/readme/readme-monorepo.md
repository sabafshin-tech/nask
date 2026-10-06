---
title: "{{ title }}"
type: readme-monorepo
description: "One sentence: what this monorepo holds and why it is one."
date: "{{ created_date }}"
workspace_tooling: "<e.g., cargo workspace, turbo, nx>"
related_issues: []
tags:
  - readme
  - monorepo
---

# {{ title }}

<What the monorepo holds and why it is one: the shared conventions that
make multiple projects live in one repository.>

## Layout

<The workspace layout table: path | purpose.>

| Path | Purpose |
| --- | --- |
| <apps/> | <runable applications> |
| <packages/> or <libs/> | <shared libraries> |

## Workspace

<The package-manager workspace configuration and the root tooling
(turbo.json / nx.json / workspace manifest), with the commands that
drive them.>

## Common commands

<Build, test, and lint across the workspace, including affected/filter
flags.>

```bash
<build all>
<test affected>
<lint changed>
```

## Adding a package

<The conventions for adding a package: naming, entry points,
configuration, and CODEOWNERS.>

## Dependency rules

<Shared libraries, module boundaries, and version alignment: what may
depend on what, and how versions stay aligned.>

## Package index

<Per-package README pointers.>

| Package | Path | Description |
| --- | --- | --- |
| <name> | <path> | <one line> |

## Contributing

<Link to the contributing guide and code of conduct.>

## License

<SPDX identifier or UNLICENSED, with the LICENSE link.>

## Related

<!-- - Related docs: [<related doc>](./<related-doc-slug>.md) — <relationship> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
