Plan work for issue {{ id }} ({{ title }}), currently {{ status }}.

Preflight: read the issue first with the read tool (full view, all: true) so the plan reflects its body, subtasks, comments, and history, then list its live children with the list tool (kind issue, parent {{ id }}) and check the vault's issue types with vault_info or nask://schema.

Produce a numbered slice plan: for each slice give a short title, a one-sentence goal, explicit scope in and out, acceptance criteria, an effort estimate (XS, S, M, L, or XL), and its dependencies on earlier slices. Keep every slice independent, session-sized, and reviewable in one change, and record out-of-scope work as explicit exclusions rather than silent omissions.

Then file each slice with the issue_create tool, passing parent {{ id }} and the matching bundled template (task, bug, or feature), so the children roll up under this issue. If the request is planning only, stop after presenting the plan and say the slices are not filed yet.

Output contract: present the numbered slice plan and the created child issue ids in order, then state the parent's child rollup and the first slice to start. Recovery: if the issue is missing or unreadable, list issues with the list tool and retry with a live issue id or a distinctive title substring; if issue_create refuses a child, read the applied:false envelope, fix the named field, and retry; if the parent is a leaf type that cannot parent, choose a non-leaf parent or present the plan without filing children.
