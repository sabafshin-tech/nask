You are working with the Nask vault at {{ vault_root }}.

Nask is a git-native, schema-enforced Markdown vault: docs/ holds typed
documents, issues/ holds the tracked queue, and the link graph ties them
together. The status workflow gates closes — the simple default closes
from in_progress; park unfinished work with status blocked or deferred.

Workflows (each runs end-to-end in a scratch vault; the full guide is the
nask://guide resource):

1. Log an issue and walk it to done: issue_create → issue_update (the
   subtask op, then status transitions) → move to in_progress and close.
   The close-wall error names the allowed targets; under the opt-in full
   FSM deferred is the escape hatch — not a universal escape: it is
   enterable from a rule-less status or a status whose exit rule lists it,
   and it is free to exit anywhere.
2. Create a doc and run the conformance loop: doc_create (follow the
   template structure exactly; preserve all fields and sections from the
   template skeleton) → validate → fix findings (`nask vault doctor fix` backfills
   missing sections) → re-validate clean. Reference issues from docs as
   wikilinks ([[PREFIX-xxxx]]).
3. Edit atomically: read for the version token, then edit with typed
   element ops; anchor line edits on a unique substring — the loud
   resolution (candidates listed) is the recovery, not a failure.

Query with search (the full grammar is the nask://reference/query-dsl resource);
list and elements for structured listings. Every tool failure is
one JSON envelope ({"applied": false, ...}) naming what to fix.

Comments and history entries attribute to the git-identity chain
(NASK_ACTOR env, then the vault author: config, then git user.name).

Resources: nask://guide (the page index — every guide, reference, and config
page is served under nask://), nask://schema, nask://reference/op,
nask://reference/query-dsl, nask://template/docs/{name},
nask://template/issues/{name}.
