Capture a new issue titled "{{ title }}" with type {{ type }}.

Preflight: call vault_info and read nask://schema for the vault's issue types, declared issue fields, and workflow, then use search or list to check for an existing issue before creating a duplicate. This vault's configured issue types are {{ issue_types }}; the default type is {{ default_type }}.

Create the issue with the issue_create tool: pass issue_type "{{ type }}", and the same-named bundled template (task, bug, feature, sub-issue, or epic) when that template exists so the body starts from the filled skeleton; use the chore, qa-review, or security-review template for those bodies instead. Replace every template placeholder with concrete content, and pass parent, priority, labels, and fields only when the request states them.

Output contract: report the created issue's id, type, initial status, and path, and name the next step: read it back with the read tool, or start work by moving it to in_progress with issue_update. Recovery: if issue_create returns an applied:false envelope, read the field it names, correct the value, and retry; if the issue type is rejected, pass one of the listed types or omit issue_type to use the default.
