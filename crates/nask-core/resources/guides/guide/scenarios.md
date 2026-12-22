# Scenarios: end-to-end walks

Three runnable walks, each exercising one part of the system. Run each
walk in a fresh scratch vault (`nask init --prefix NASK`). Every
command below is the CLI transport (`nask`); replace `<id>`,
`<doc-id>`, `<issue-id>`, and `<token>` with the values printed by the
preceding steps, and refresh `<token>` with
`nask read <target> --mode version` after a write.

## Scenario 1: log a bug and walk it to done

This walk teaches the default statuses, the close rule, and
archive/reopen ([Issues: statuses, transitions, and types](nask://guide/issues)).

1. Create the issue from the task template — its `## Subtasks` starter
   items carry their text; the `subtask` op only toggles an item.

   ```console
   nask issue create --title "Log a bug" --template task
   ```

   Expected: `<id> Log a bug`, exit `0`. The issue lands in
   `issues/open/` as `<id>-log-a-bug.md`.

2. Attempt a close from `open` and read the loud close-wall error
   naming the allowed targets.

   ```console
   nask issue update <id> --close "done" --expect-version <token>
   ```

   Expected: `Error: FSM: cannot close from open; only in_progress may
   close; allowed targets: open, in_progress, blocked, deferred`; exit
   `2`.

3. Move it to `blocked` and back to `in_progress` — the active statuses
   move freely.

   ```console
   nask issue update <id> --status blocked --expect-version <token>
   nask issue update <id> --status in_progress --expect-version <token>
   ```

   Expected: `<id> Log a bug` and a new `version:` line after each;
   exit `0`.

4. Raise the subtask guard, then check every subtask off with the
   `subtask` op — an unchecked item blocks a `--close` (the refusal
   names the unchecked count and `--force`); note that `--status closed`
   bypasses that guard.

   ```console
   nask issue update <id> --close "done" --expect-version <token>
   nask issue subtask set <id> 1 --expect-version <token>
   nask issue subtask set <id> 2 --expect-version <token>
   ```

   Expected: the close is refused with `Error: cannot close: 2
   subtask(s) unchecked (use --force to close anyway)` and exit `2`;
   each toggle prints `<id> subtask N done: "<Sub-step N>"` and a new
   `version:` line and exits `0`.

5. Close with a reason, then search the issues scope and confirm the
   archived record is found.

   ```console
   nask issue update <id> --close "done" --expect-version <token>
   nask issue query "Log a bug"
   ```

   Expected: the close prints `<id> Log a bug` and a new `version:` line
   (exit `0`); the query prints a row with
   `issues/.archive/closed.jsonl#<id> (archived)` in the `PATH` column
   (exit `0`).

6. Reopen with `--reopen` and the current `--expect-version` token, and
   confirm the live file wins over the retained archive record.

   ```console
   nask issue update <id> --reopen --expect-version <token>
   nask issue query "Log a bug"
   ```

   Expected: the reopen prints `<id> Log a bug` and a new `version:` line
   (exit `0`); the query prints the live path
   `issues/open/<id>-log-a-bug.md` (exit `0`).

## Scenario 2: write a research note and clear conformance

This walk teaches template-following, the conformance loop, and link
forms ([Docs: types, templates, and conformance](nask://guide/docs)).

1. Create a doc with `doc_type: research-note`; the template skeleton
   is rendered.

   ```console
   nask doc create --type research-note --title "Transport research"
   ```

   Expected: the created path followed by
   `key: docs/research/projects/transport-research.md (route: frontmatter)`;
   exit `0`. `nask doc list` shows the assigned `<doc-id>`.

2. Fill the placeholders in the created file and keep every section.

3. Validate; then drop a required section and observe the SECTIONS
   finding.

   ```console
   nask vault validate
   nask doc section delete <doc-id> --expect-version <token> Sources
   nask vault validate
   ```

   Expected: `All 1 notes validated` (exit `0`); `deleted section
   ["Sources"]` and a new `version:` line (exit `0`); then
   `docs/research/projects/transport-research.md  SECTIONS  error  0:0  missing required section: \`Sources\``
   and exit `1`.

4. Fix it: `nask vault doctor fix` backfills the missing section as a
   bare heading — the `empty_section` rule reports it as a warning until
   it has content — then fill that heading and re-validate clean.

   ```console
   nask vault doctor fix --only sections
   nask doc line insert <doc-id> $'\nNo sources yet.' --anchor "### Sources" --expect-version <token>
   nask vault validate
   ```

   Expected: the doctor backfills `### Sources`, reports the empty
   `Sources` warning, and exits `1`; the line insert prints `inserted
   line(s) after` and a new `version:` line (exit `0`); validation
   prints `All 1 notes validated` and exits `0`. The leading newline
   keeps the blank line MD022 expects below the heading.

5. Link the deciding issue from `## Related` as a wikilink and confirm
   with the `--mode slice --section` read view.

   ```console
   nask issue create --title "Pick the transport"
   nask doc related add <doc-id> --issue <issue-id>
   nask read <doc-id> --mode slice --section "Related" --all
   ```

   Expected: issue creation prints `<issue-id> Pick the transport`
   (exit `0`); the related add prints `added issue entry: -
   [[<issue-id>]]` and a new `version:` line (exit `0`); the slice
   prints the section map and the `--- slice ---` lines containing
   `- [[<issue-id>]]` (exit `0`).

## Scenario 3: surgical edit with anchor-first line surgery

This walk teaches the atomic-edit pattern and loud resolution as
recovery ([Editing: batches, line surgery, and tokens](nask://guide/editing)).

1. Create a target doc and read it (full view) to locate the line.

   ```console
   nask doc create --type doc --title "Line edit practice"
   nask doc list
   nask read <doc-id> --mode full
   ```

   Expected: the create prints the created path and key (exit `0`);
   `nask doc list` shows `<doc-id>` as the `ID`; the read prints the
   numbered lines with their `section:` paths and the `version:` token
   (exit `0`).

2. Send a `line_replace` op whose anchor appears twice; observe the
   error listing candidate lines.

   ```console
   nask doc line replace <doc-id> --anchor '<Question' --expect-version <token> -- "- A resolved question."
   ```

   Expected: `Error: anchor "<Question" is ambiguous: matches 2
   line(s)` listing the `<Question 1>` and `<Question 2>` lines; exit
   `2`.

3. Retry with a unique anchor.

   ```console
   nask doc line replace <doc-id> --anchor '<Question 1>' --expect-version <token> -- "- Which transport is fastest? — it decides the rollout."
   ```

   Expected: `replaced line` and a new `version:` line; exit `0`.

4. Validate.

   ```console
   nask vault validate
   ```

   Expected: `All 1 notes validated`; exit `0`.

## See also

- [Getting started](nask://guide/getting-started) — the base setup these walks
  assume.
- [Issues: statuses, transitions, and types](nask://guide/issues) — the machine
  behind scenario 1.
- [Docs: types, templates, and conformance](nask://guide/docs) — the loop behind
  scenario 2.
- [Editing: batches, line surgery, and tokens](nask://guide/editing) — the
  mechanics behind scenario 3.
