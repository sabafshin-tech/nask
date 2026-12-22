# Troubleshooting and recovery

Failures are loud by design: each message names the finding or the
violated rule, and most carry the recovery path. This page maps the
common symptoms to their meaning and the action that clears them.

| Symptom | Meaning | Recovery |
| --- | --- | --- |
| SECTIONS finding (missing required section) | the document is incomplete | `nask vault doctor fix` backfills, or add the section with the `section_add` op |
| close-wall or transition error | the close or transition was attempted outside the machine's rules | a rule-listed source names the allowed targets; a rule-less source names the next sequence step and the close wall — walk the machine's sequence, or move through the escape hatch |
| stale version error on edit or update | the target changed under you | re-read for a fresh `version` token and retry with `expect_version` |
| `precondition_required` on edit | a guarded op class received no token | re-read (`map` is the cheap path) and send `expect_version` |
| anchor matched nothing | typo or drift | re-read the section; anchor on shorter, stable text |
| anchor matched several lines | the anchor is ambiguous | narrow the anchor, or use one of the listed line numbers |
| AMBIGUOUS-WIKILINK finding | a stem matches several nodes | path-qualify the target (a bare stem binds none of them, so the link is dangling too) |
| section selector matched no heading or several headings | wrong heading path, or an ambiguous leaf | a unique leaf heading resolves without its root; an ambiguous leaf lists the candidate paths to qualify; a leaf matching nothing names the top-level sections found |
| unknown doc type | a typo in the type | the error names the valid types |
| path-traversal rejection | a link or field escapes the vault | use vault-root-relative paths |
| stale index warning | `index.auto` is off and writes happened | run `nask vault index rebuild` (search still answers from the last build) |
| COLLISION finding | two managed files differ only by case | report-only: rename one file to a distinct name |
| READONLY finding | a managed file has no write bits | report-only: restore the file's write permission (for example `chmod +w`) before editing |

If a message names a rule or a key instead of an action, the rule's
home page carries the context: conformance keys on [Configuring
conformance, sections, and lint](nask://config/conformance), native rule
ids on [Lint rules: nask policy and the rumdl
catalogue](nask://reference/lint), and transition rules on [Issues:
statuses, transitions, and types](nask://guide/issues).

## See also

- [Validation, lint, and doctor](nask://guide/validation) — the finding loop.
- [Issues: statuses, transitions, and types](nask://guide/issues) — the close
  wall and escape hatches.
- [Editing: batches, line surgery, and tokens](nask://guide/editing) — tokens and
  anchors.
- [Search and listing](nask://guide/search) — the index staleness surface.
