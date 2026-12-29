File a finding titled "{{ title }}" with severity {{ severity }}.

Preflight: read the affected file or component with the read tool and gather concrete evidence — paths with line numbers, command output, or the observed behaviour; search existing issues with the search tool so the finding is not a duplicate. Read nask://schema for the vault's issue types and declared issue fields, and nask://guide/issues for the status workflow.

Create the finding with the issue_create tool as a bug issue using the bug template, with the finding label and the severity field set to {{ severity }}. When the severity is unspecified, assess it from the evidence using Blocker, Critical, Major, Minor, or SeverityUnassigned before creating. Cite the evidence in the body's evidence section, and when the finding was discovered during work, link the source issue through the parent argument or a discovered_from field.

Output contract: report the created issue's id, title, type, severity, labels, parent link, and one paragraph restating the evidence and the fix. Recovery: if issue_create returns an applied:false envelope, read the field it names, correct the value, and retry; if a declared severity field rejects the value, pass one of the values it lists; if the issue already exists, comment on that issue instead of filing a duplicate.
