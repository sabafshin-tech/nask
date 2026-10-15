# Contributing to nask

nask is in beta, maintained by one person, and it welcomes bug reports, ideas, and questions. This page explains where a report goes, what happens after it arrives, and why the issue tracker and pull requests are reserved for collaborators.

## Where reports go

The public intake for nask is [GitHub Discussions](https://github.com/sabafshin-tech/nask/discussions), where bug reports and ideas have structured forms:

- A bug report — [open a discussion](https://github.com/sabafshin-tech/nask/discussions/new?category=bug-report) in the bug reports category.
- An idea or feature request — [open a discussion](https://github.com/sabafshin-tech/nask/discussions/new?category=ideas) in the ideas category.
- A question — open a discussion in the Q&A category.
- A security problem — do not use Discussions; follow [SECURITY.md](SECURITY.md).

Each form asks for the details that make a report actionable, and the discussion can be edited afterwards like any other post.

## What happens to a report

The maintainer reads every report. A report that is actionable is promoted into the project's tracked work, and the discussion gets a link when that happens. A report that needs more detail gets a comment asking for it, and a report the project will not act on gets a short reason.

## What makes a good report

The more of this a report carries, the faster it can be acted on:

- What you did: the exact command, input, or file contents involved.
- What you expected to happen.
- What happened instead: the full output or error message, verbatim.
- The version: the output of `nask --version`, or the commit you built from.
- The environment: your operating system and how nask was installed.

The best reports are small: reduce the problem to the smallest input that still shows it.

## Issues and pull requests

Creating issues and pull requests in this repository is limited to collaborators. Discussions are the public side of the project, and anything promoted from a discussion is visible to everyone.

The restriction is deliberate, and it is about capacity rather than merit: nask is a beta project with a full roadmap, and it would rather read every report carefully and act on what matters than open a queue it cannot staff. The posture may change as the project grows.

## Security

Do not report a vulnerability in a discussion, an issue, or a pull request. [SECURITY.md](SECURITY.md) explains the private reporting route and what to include.

## Conduct

Participation in Discussions, comments, and every other nask space is covered by the [Code of Conduct](CODE_OF_CONDUCT.md), which also describes how a conduct concern is reported privately.

## Licensing

You will never be asked for a contributor licence agreement (CLA) or a sign-off (DCO) here. Under the current model nothing external is merged into the code, and anything intentionally submitted to the project is licensed to it by default: section 5 of the Apache-2.0 licence grants that for a contribution, and GitHub's terms of service extend the same grant to content added to the repository ("inbound=outbound"). If external code is ever accepted, this note is revisited with that decision.
