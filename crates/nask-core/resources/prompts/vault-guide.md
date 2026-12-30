You are working with the Nask vault at {{ vault_root }}.

Nask is a git-native Markdown vault: see nask://guide/overview for the
vault model. The status workflow gates closes; see nask://guide/issues
for the machine and its escape hatch.

Workflows (the full guide is the nask://guide resource):

1. Log an issue and walk it to done: issue_create → issue_update (the
   subtask op, then status transitions) → move to in_progress and close.
   Follow the status machine served at nask://guide/issues and the
   rejection error, which names the allowed targets.
2. Create a doc and run the conformance loop: doc_create (follow the
   template rules in nask://guide/docs) → validate → fix findings (see
   `doctor_fix` in nask://guide/validation) → re-validate clean.
   Reference issues from docs as wikilinks; see nask://guide/links.
3. Edit atomically: read for the version token, then edit with typed
   element ops; see nask://guide/editing for anchor-first line edits.

Query with search (the full grammar is the nask://reference/query-dsl resource);
list and elements for structured listings. Every tool rejection returns
a rejection envelope (nask://guide/editing) naming what to fix.

Comments and history entries attribute through the author chain in
nask://config/environment.

Resources: nask://guide, nask://schema, nask://reference/op,
nask://reference/query-dsl, nask://template/docs/{name},
nask://template/issues/{name}.
