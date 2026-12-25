# Gated coder lane

How agent work reaches `nask`: what starts a run, where it writes, and what
the workflow checks before a pull request exists.

## Trigger

A run starts in one of two ways:

- an issue opened by its author with `### Model` and `### Tracker issue`
  sections;
- a comment starting with `/cp` or `/copilot` from an owner or a member.

Pull requests never start a work run, and a comment on one is ignored.

## Branch contract

- Work happens only on `copilot/issue-<n>/changes` in `nask`.
- A first run branches from `main`; a resumed run picks up the pushed branch.
- Checkpoints are pushed as they land, so an interrupted run loses at most
  one slice.
- Commits use conventional messages and carry `#<n>` in the footer.
- `nask-dev` receives vault writes only; no branch is created there.

## Tracker write

The plan, checkpoints and resume point go to the tracker issue named in
`### Tracker issue`, for example `NASK-abc123`. Vault writes stay under
`issues/`, `docs/` or `.nask/` and are committed to `nask-dev` `dev`.

## Pull request

The agent does not open a pull request. The workflow opens it only after the
owner or a member comments `/done`, the completion predicate passes, the
gate integrity check passes, and the gate reports `verdict=PASS` on the
branch tip.
