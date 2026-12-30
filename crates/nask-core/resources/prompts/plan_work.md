Plan work for issue {{ id }} ({{ title }}), type {{ type }}, currently {{ status }}.

Preflight: read the issue first with the read tool (full view, all: true) so the plan reflects its body, subtasks, comments, and history. List its live children with the list tool (kind issue, parent {{ id }}). Call vault_info for the vault's status workflow and issue type map. Read nask://schema for the declared issue_fields and doc types. Read nask://guide/issues for the workflow and type prose.

Produce a numbered slice plan: for each slice give a short title, a one-sentence goal, explicit scope in and out, acceptance criteria, an effort estimate (XS, S, M, L, or XL), and its dependencies on earlier slices. Keep every slice independent, session-sized, and reviewable in one change, and record out-of-scope work as explicit exclusions rather than silent omissions.

Then file each slice with the issue_create tool, passing parent {{ id }} and the matching bundled template (the bundled template names are served at nask://guide/issues), so the children roll up under this issue. {{ project_note }} {{ parent_clause }} If the request is planning only, stop after presenting the plan and say the slices are not filed yet.

Output contract: present the numbered slice plan and the created child issue ids in order, then state the parent's child rollup and the first slice to start. Recovery: if issue_create refuses a child, read the rejection envelope (see nask://guide/editing), fix the named field, and retry.
