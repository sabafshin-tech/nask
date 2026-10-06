Triage the issue {{ id }} ({{ title }}), currently {{ status }}.

Summarize the problem in 2-3 sentences, assess priority (High, Medium,
Low, PriorityUnassigned) and severity (Blocker, Critical, Major, Minor,
SeverityUnassigned), suggest labels, and propose the next action. The
status workflow gates transitions: the simple default statuses are
open, in_progress, blocked, deferred, and closed, and only in_progress
may close; a vault configured with the full FSM (status_fsm: true)
follows its configured sequence and exit rules instead. Read
nask://schema if you need the issue field contract.
