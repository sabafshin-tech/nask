# Scenarios: end-to-end walks

Three runnable walks, each exercising one part of the system. Run them
in a scratch vault before relying on the patterns.

## Scenario 1: log a bug and walk it to done

This walk teaches the default statuses, the close rule, and
archive/reopen ([Issues: statuses, transitions, and types](nask://guide/issues)).

1. Create the issue from the task template — its `## Subtasks` starter
   items carry their text; the `subtask` op only toggles an item.
2. Move it to `blocked` and back to `in_progress` — the active statuses
   move freely.
3. Attempt a close from `open` and read the loud close-wall error
   naming the allowed targets.
4. Move to `in_progress`, then check every subtask off with the `subtask` op — an unchecked item blocks a `--close` (the refusal names the unchecked count and `--force`); note that `--status closed` bypasses that guard.
5. Close with a reason, then search the issues scope and confirm the
   archived record is found.
6. Reopen with `--reopen` and the current `--expect-version` token, and confirm the live file wins over the retained archive record.

## Scenario 2: write a research note and clear conformance

This walk teaches template-following, the conformance loop, and link
forms ([Docs: types, templates, and conformance](nask://guide/docs)).

1. Create a doc with `doc_type: research-note`; the template skeleton
   is rendered.
2. Fill the placeholders and keep every section.
3. Validate; then drop a required section and observe the SECTIONS
   finding.
4. Fix it with the `section_add` op carrying content (or run `vault doctor fix`, which backfills the missing section as a bare heading — then fill that heading, because the default `empty_section` rule reports it as a warning until it has content) and re-validate clean.
5. Link the deciding issue from `## Related` as a wikilink and confirm
   with the `section` read view.

## Scenario 3: surgical edit with anchor-first line surgery

This walk teaches the atomic-edit pattern and loud resolution as
recovery ([Editing: batches, line surgery, and tokens](nask://guide/editing)).

1. Read the target (full view) and locate the line.
2. Send a `line_replace` op whose anchor appears twice; observe the
   error listing candidate lines.
3. Retry with a unique anchor.
4. Validate.

## See also

- [Getting started](nask://guide/getting-started) — the base setup these walks
  assume.
- [Issues: statuses, transitions, and types](nask://guide/issues) — the machine
  behind scenario 1.
- [Docs: types, templates, and conformance](nask://guide/docs) — the loop behind
  scenario 2.
- [Editing: batches, line surgery, and tokens](nask://guide/editing) — the
  mechanics behind scenario 3.
