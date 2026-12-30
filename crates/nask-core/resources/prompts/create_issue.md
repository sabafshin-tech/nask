Capture a new issue titled "{{ title }}" with type {{ type }}.

Preflight: call vault_info for the vault's status workflow and issue type map. Read nask://schema for the declared issue_fields and doc types. Read nask://guide/issues for the workflow and type prose. Use search or list to check for an existing issue before creating a duplicate. This vault's configured issue types are {{ issue_types }}; the default type is {{ default_type }}. {{ project_note }}

Create the issue with the issue_create tool: pass issue_type "{{ type }}", and the same-named bundled template when that template exists so the body starts from the filled skeleton; the bundled template names are served at nask://guide/issues and live at nask://template/issues/{name}. Replace every template placeholder with concrete content, and pass parent, priority, label, and fields only when the request states them.

Output contract: report the created issue's id, type, and initial status, and name the next step: read it back with the read tool (the read entry carries its path) or start work by moving it to in_progress with issue_update. Recovery: if issue_create returns a rejection envelope (see nask://guide/editing), read the field it names, correct the value, and retry; if the issue type is rejected, pass one of the listed types or omit issue_type to use the default.
