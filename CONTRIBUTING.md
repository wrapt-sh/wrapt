# Contributing to Wrapt

Thank you for helping. This page says how to get a change in; [AGENTS.md](AGENTS.md) has the rules for the code itself, for people and coding agents alike.

## Before you start

- **A bug:** open an issue with what you did, what happened and what you expected. A failing test is even better.
- **A small fix:** send the pull request straight away.
- **A new feature or a larger change:** open an issue first and wait for an answer, so you do not spend time on something we cannot take. Many ideas work better as a plugin, which needs nobody's approval.
- **A security problem:** never in a public issue. See [SECURITY.md](SECURITY.md).

## Making a change

1. Fork the repository and create a branch.
2. Set up your machine with [docs/dev-setup.md](docs/dev-setup.md).
3. Make the change, with a test. A bug fix comes with a test that fails without it.
4. Run the checks for the parts you changed ([docs/dev-setup.md, "Checks"](docs/dev-setup.md#5-checks)).
5. Sign off your commits (below) and open the pull request. Say what changes, why, and how you checked it. For a change to a screen, add a light and a dark screenshot.

A maintainer has to approve the CI run of an outside contributor, so it may not start at once. A maintainer reviews and merges.

You may use AI tools. You are still the author: read and understand what you send, and test it.

Numbers such as `ADR-0009` or `THR-FR-42` in comments point to the maintainers' internal design records. You do not need them; if a comment is not clear without them, ask.

## Sign-off

There is no contributor agreement to sign. Instead, add a sign-off line to each commit:

```sh
git commit -s
```

This adds `Signed-off-by: Your Name <you@example.com>`. With it you confirm the Developer Certificate of Origin below: in short, that you wrote the change or may pass it on under the project's licence.

```
Developer Certificate of Origin
Version 1.1

Copyright (C) 2004, 2006 The Linux Foundation and its contributors.

Everyone is permitted to copy and distribute verbatim copies of this
license document, but changing it is not allowed.


Developer's Certificate of Origin 1.1

By making a contribution to this project, I certify that:

(a) The contribution was created in whole or in part by me and I
    have the right to submit it under the open source license
    indicated in the file; or

(b) The contribution is based upon previous work that, to the best
    of my knowledge, is covered under an appropriate open source
    license and I have the right under that license to submit that
    work with modifications, whether created in whole or in part
    by me, under the same open source license (unless I am
    permitted to submit under a different license), as indicated
    in the file; or

(c) The contribution was provided directly to me by some other
    person who certified (a), (b) or (c) and I have not modified
    it.

(d) I understand and agree that this project and the contribution
    are public and that a record of the contribution (including all
    personal information I submit with it, including my sign-off) is
    maintained indefinitely and may be redistributed consistent with
    this project or the open source license(s) involved.
```

Contributions are licensed under the [Apache License 2.0](LICENSE), like the rest of the project.
