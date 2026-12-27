# Wrapt

Wrapt is an open-source workspace where a team and its AI agents work side by side. Tasks, notes, meetings, boards, customers and numbers live in one place and reference each other, and agents see them with the rights of the person they work for.

> **Early days.** Wrapt is under heavy development. There is no packaged release yet, so for now you run it from source, and things still change between versions.

## What is in it

| | |
|---|---|
| **Threads** | Coding agents (Claude Code, Codex, OpenCode) working in their own sandbox with your repositories, skills and context, through a chat or a real console |
| **Loops** | Repeating work done by agents, with a person reviewing what they propose |
| **Tasks, Notes, Boards** | A tracker, a knowledge base and shared whiteboards, all linked to each other |
| **Meetings** | Recordings, transcripts, summaries and suggested tasks |
| **CRM, Campaigns, Mail** | Companies, people, deals and marketing campaigns, built on one shared directory of contacts |
| **Analytics** | Web, product and revenue analytics, feature flags and A/B tests |

Most of these are plugins: switch on what you need. Agents reach all of it through one gateway and the `wrapt` command line, with scoped tokens and an audit log. What they want to change can wait in a review queue until a person approves it.

## Run it from source

You need Docker, Rust, Node.js and pnpm; [docs/dev-setup.md](docs/dev-setup.md) has the versions and the one-time setup.

```sh
pnpm install
dev/run-app.sh            # Postgres and storage in Docker, the server on http://localhost:8080
pnpm --filter web dev     # in a second terminal: the web app on http://localhost:5173
```

[docs/self-hosting.md](docs/self-hosting.md) describes a server for a team.

## Extend it

Plugins add skills and agents, connectors to other services, panels and whole modules. Start with [docs/module-author-guide.md](docs/module-author-guide.md); [marketplace/template](marketplace/template) is a starting point for publishing your own. To run threads on your own infrastructure, see [docs/runner-author-guide.md](docs/runner-author-guide.md).

## Contribute

Bug reports, ideas and pull requests are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md). Please report security problems privately, as [SECURITY.md](SECURITY.md) explains.

## Licence

[Apache License 2.0](LICENSE), copyright 2026 The Wrapt Authors. Third-party parts keep their own licence: [LICENSES.md](LICENSES.md) lists them. The licence does not cover the name and the logo: see [TRADEMARKS.md](TRADEMARKS.md).
