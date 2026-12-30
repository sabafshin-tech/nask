Create an architecture decision record titled "{{ title }}" with status "{{ status }}".

Use the doc_create tool with doc_type "adr" and fields {"status": "{{ status }}"} so the created doc carries the requested status. If you need the full skeleton, read nask://template/docs/adr first.

ADRs are documents, not issues: follow the placement and numbering rules in nask://guide/docs. Link the deciding issue(s) in the ADR's ## Related section as wikilinks — Related issues: [[PREFIX-xxxx]] — <relationship>; reference the ADR from the issue body as a wikilink to its doc path. Follow the link conventions in nask://guide/links and the element op shapes in nask://reference/op: doc refs in ## Related are standard links in the canonical source-relative form ([label](./name.md), [label](../family/page.md)).
