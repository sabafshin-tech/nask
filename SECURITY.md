# Security policy

## Reporting a vulnerability

Report vulnerabilities privately through this repository's **Report a vulnerability** form: open the [Security tab](https://github.com/sabafshin-tech/nask/security) and select it, or go straight to the [report form](https://github.com/sabafshin-tech/nask/security/advisories/new). The report reaches the maintainer privately and stays private until a fix is ready.

Do not report a vulnerability in a public issue, discussion, or pull request, and please do not disclose it publicly before a fix is available.

## What to include

- The version or commit affected, and how nask was installed or built.
- What the vulnerability is, and what an attacker could do with it.
- The smallest input or the exact steps that trigger it.
- Any fix or mitigation you have in mind.

## Scope

In scope: the code in this repository — the `nask` binary, its command line, the MCP server, and the crates under `crates/`, including vault parsing, editing, validation, and the archive.

Out of scope: vulnerabilities in third-party dependencies (report those to the dependency's own project; a note here is welcome if fixing one needs a version bump in nask), and issues in GitHub itself (report those to GitHub).

## What happens next

The maintainer reads the report and replies on it. If the report is confirmed, a fix is prepared privately and published with the report; credit is given unless you ask otherwise.

## If a vulnerability is posted publicly

If a security problem is posted in a discussion, an issue, or a pull request, do not add detail to the public thread. The maintainer hides or deletes the post and locks the thread, and asks the reporter to use the private form above. A publicly posted report is treated as disclosed: the fix is prepared in the open, and the report may be closed as a duplicate of the private one.
