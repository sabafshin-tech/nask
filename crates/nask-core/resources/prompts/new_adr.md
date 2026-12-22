Create an architecture decision record titled "{{ title }}" with status "{{ status }}".

Use the doc_create tool with doc_type "adr". If you need the full skeleton, read nask://template/docs/adr first.

ADRs are documents, not issues: the doc lands at docs/adr/ADR-NNNN-<kebab-case-title>.md with a sequential number. Link the deciding issue(s) in the ADR's ## Related section as wikilinks — Related issues: [[PREFIX-xxxx]] — <relationship> (issue refs use the wikilink form: graph-resolvable and archive-aware, so they survive compaction). Reference the ADR from the issue body as a wikilink — [[docs/adr/ADR-NNNN-kebab-case-title]] — so the graph resolves it. Doc refs in ## Related are standard links in the canonical source-relative form ([label](./name.md), [label](../family/page.md)); the link tools accept a vault-root-relative docs/... path as input and emit that form. The link tools validate both sides.
