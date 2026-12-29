# Wrapt docs

## Using Wrapt

Short pages for people who use Wrapt or run it:

| Page | What it covers |
|---|---|
| [What Wrapt is](guide/index.md) | What is in it, and who may do what |
| [Install](guide/install.md) | Start Wrapt on your computer, upgrade it, remove it |
| [First setup](guide/setup.md) | The questions of the first start, and how to change the answers |
| [Threads](guide/threads.md) | Work with Claude Code, Codex or OpenCode |
| [Loops](guide/loops.md) | Work that repeats |
| [Plugins](guide/plugins.md) | What comes with Wrapt, and plugins from other people |
| [Connect your own agent](guide/connect-agents.md) | The command line, tokens and MCP |
| [A server for a team](guide/team-server.md) | HTTPS, people, mail, backups, upgrades |
| [Write a plugin](guide/write-a-plugin.md) | From the template to your own marketplace |

The website shows these pages too. It takes them from here with each release, so correct them here.

## Every detail

| Guide | For |
|---|---|
| [dev-setup.md](dev-setup.md) | Building, running, testing and configuring Wrapt from source |
| [self-hosting.md](self-hosting.md) | Running a server for yourself or a team |
| [module-author-guide.md](module-author-guide.md) | Writing a module: how it plugs into the platform |
| [runner-author-guide.md](runner-author-guide.md) | Running threads on your own infrastructure |
| [releasing.md](releasing.md) | How releases are built (for maintainers) |

`events/` holds the JSON schema of every event a module publishes. The files are generated from the code.

Numbers such as `ADR-0009`, `PRD-04` or `THR-FR-42` point to the maintainers' internal design records.
