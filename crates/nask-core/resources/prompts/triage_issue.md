Triage the issue {{ id }} ({{ title }}), currently {{ status }}.

Read the issue first with the read tool (full view, all: true) so the
summary reflects its body, subtasks, comments, and history.

Summarize the problem in 2-3 sentences, assess priority (High, Medium,
Low, PriorityUnassigned) and severity (Blocker, Critical, Major, Minor,
SeverityUnassigned), suggest labels, and propose the next action. The
status workflow gates transitions: the simple default statuses are
open, in_progress, blocked, deferred, and closed, and only in_progress
may close; a vault configured with the full FSM (status_fsm: true)
follows its configured sequence and exit rules instead. The effective
doc-type manifest and any declared issue_fields: overrides are served
at nask://schema.
