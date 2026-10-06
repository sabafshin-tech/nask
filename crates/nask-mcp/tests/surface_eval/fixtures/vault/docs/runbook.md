---
id: TEST-doc003
title: 'Runbook: release sequence'
type: doc
created: 2026-08-20T11:00:00Z
updated: 2026-08-22T11:00:00Z
---

# Runbook: release sequence

Deterministic fixture content; the section structure below gives the
surface-eval harness stable section-surgery targets.

## Preflight

Run the quality gates in order and stop at the first red gate.

## Release steps

1. Tag the release commit.
2. Build the artifacts.
3. Verify attestations before shipping.

## Rollback

Revert to the previous tag and re-run preflight. Details live in a folded
block:

<details>
<summary>Rollback checklist</summary>

- Confirm the bad release is quarantined.
- Re-point consumers at the previous tag.

</details>
