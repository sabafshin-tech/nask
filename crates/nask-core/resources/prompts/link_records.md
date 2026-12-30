Relate the {{ source_kind }} {{ source }} and the {{ target_kind }} {{ target }} through the {{ relation }} relation.

Preflight: read both records first with the read tool (the map view for the version tokens, the links view for existing entries) so no duplicate relation is added. Read nask://guide/links for the two link forms and the relationship rules, and nask://reference/op for the element op shapes. Call vault_info for the vault's status workflow and issue type map. Read nask://schema for the declared issue_fields and doc types.

{{ op_clause }} Do not hand-edit frontmatter or link text: mutate through the element ops (nask://guide/links, nask://reference/op).

Output contract: report the relation applied, the op used, both records' resulting paths and ids, and the result's version token; then name the next step (read the updated record or link another record). Recovery: if the edit returns a rejection envelope or per-op verdict, read the named field and any candidate list, resolve an ambiguous reference with an exact id or path, and retry; a self-link is rejected, so choose another pair; a supersedes cycle or superseded ADR order rejection names the chain, so pick a valid target; a missing or stale token returns precondition_required or precondition_failed, so re-read the source and retry with its current version.
