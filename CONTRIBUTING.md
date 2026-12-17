# Contributing to nask

nask is public and open source. It is not open to unsolicited contributions: issues and pull requests are created by the maintainer, collaborators, and the project's automation, and everyone else is welcome to report bugs, propose ideas, and ask questions in GitHub Discussions.

The restriction is about capacity, not merit. nask is a one-person beta with a full roadmap; it would rather record and read every report carefully and act on what matters than open a queue it cannot staff. The model is reviewed as the project grows.

## Where reports go

The public intake for nask is [GitHub Discussions](https://github.com/sabafshin-tech/nask/discussions), where bug reports and ideas have structured forms:

- A bug report — [open a discussion](https://github.com/sabafshin-tech/nask/discussions/new?category=bug-report) in the **Bug report** category.
- An idea or feature request — [open a discussion](https://github.com/sabafshin-tech/nask/discussions/new?category=ideas) in the **Ideas** category.
- A question — open a discussion in the Q&A category.
- A security problem — do not use Discussions; follow [SECURITY.md](SECURITY.md).

Each form asks for the details that make a report actionable, and the discussion can be edited afterwards like any other post.

## Before you post

Search existing discussions first, and keep one report per discussion. If a thread already covers it, add to that thread rather than opening a second one.

## What happens to a report

Reports are read in a weekly pass. Nothing is lost while they wait. No acknowledgement or record is automated.

## What is not promised

No response time, no fix date, and no commitment to act on every report. Acting on a report is a decision. Reports wait while the maintainer is away.

## What makes a good report

The more of this a report carries, the faster it can be acted on:

- What you did: the exact command, input, or file contents involved.
- What you expected to happen.
- What happened instead: the full output or error message, verbatim.
- The version: the output of `nask --version`, or the commit you built from.
- The environment: your operating system and how nask was installed.

The best reports are small: reduce the problem to the smallest input that still shows it.

If an AI assistant helped prepare the report, say so and check it yourself first: include a reproducer you have run, and keep the output you actually saw. Unreviewed machine output may be closed with a short reason.

## Issues and pull requests

Creating issues and pull requests is limited to collaborators: the tabs stay readable and commentable, and that is the whole public side of them.

Issues and pull requests from the maintainer, collaborators, and the project's automation are the normal path. Comments that add information are welcome. Off-topic, duplicate, or conduct-breaking comments may be hidden, and a closed thread may be locked.

The project's own work is partly agent-assisted: AI agents implement and review changes under the maintainer's direction, and the maintainer reviews every merge. Agent-written code is held to the same standard as any other.

## If a pull request arrives from outside

Pull requests from the maintainer, collaborators, and the project's automation are the normal path. A pull request from someone who is not a collaborator is closed without review: creation is restricted, so GitHub does not offer the form to anyone else, and one that arrives anyway — opened before this policy, through a misconfiguration, or by a former collaborator — is closed the same way. That is the policy applying, not a judgement on the work.

Forking is enabled. If you want to change the code, fork the repository and patch your own copy: the project will not merge the result, but a fork is a real way to use and test a change, and a discussion describing what you found is welcome.

## Security

Do not report a vulnerability in a discussion, an issue, or a pull request. [SECURITY.md](SECURITY.md) explains the private reporting route and what to include.

## Conduct

Participation in Discussions, comments, and every other nask space is covered by the [Code of Conduct](CODE_OF_CONDUCT.md), which also describes how a conduct concern is reported privately.

## Licensing

No CLA and no DCO are required, because no external code is accepted: issues and pull requests are created by the maintainer, collaborators, and the project's automation, and a discussion post is a report, not a code contribution.

The project is split-licensed. The workspace is Apache-2.0 ([`LICENSE`](LICENSE)); `crates/nask-core` is MIT ([`LICENSE-MIT`](LICENSE-MIT)). Posting in Discussions does not change the licence of anything in the repository, and a report or a suggestion is not a submission for inclusion in the code.

If external code is ever accepted, it lands under the licence of the crate it modifies, the contributor carries the sign-off their own commit needs, and this section is rewritten before the first such merge. Whether GitHub's terms of service supply a licence for a Discussion post that is later turned into code in the MIT-licensed crate is a question for counsel, and no external code is accepted before it is answered.
