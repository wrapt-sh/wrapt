<p align="center">
  <img src="apps/web/pwa/icon.svg" width="88" height="88" alt="The Wrapt logo">
</p>

<h1 align="center">Wrapt</h1>

<p align="center">
  <strong>The open-source workspace where your team and its AI agents share the same work</strong>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#agents-and-threads">Agents</a> ·
  <a href="#plugins">Plugins</a> ·
  <a href="docs/README.md">Docs</a> ·
  <a href="CONTRIBUTING.md">Contributing</a> ·
  <a href="LICENSE">Apache-2.0</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/home-dark.png">
    <img src="docs/images/home-light.png" width="100%" alt="Home: a field to ask a question or give an agent a job, and below it what waits for you">
  </picture>
</p>

Give a job to Claude Code, Codex or OpenCode in a thread. It works in its own copy of your repositories and asks you when it needs a decision. What has to happen again and again becomes a loop. You host it yourself.

> [!NOTE]
> **Early days.** Things still change between versions. A release has a server for Docker and the `wrapt` command line. There is no desktop app and there are no npm packages yet, and [our plugins](#plugins), such as tasks and notes, cannot be installed yet. As long as the [releases page](https://github.com/wrapt-sh/wrapt/releases) is empty, run Wrapt from source, as shown below.

## What you get

<table>
  <tr><td width="28%"><strong>Threads</strong></td><td>One piece of work with one agent. Chat with it, see the files it changed, and answer when it asks.</td></tr>
  <tr><td width="28%"><strong>Loops</strong></td><td>An agent that runs on a schedule or on demand. Every run is recorded, and its results can wait for your approval.</td></tr>
  <tr><td width="28%"><strong>Projects</strong></td><td>Keep the work of teams or clients apart: repositories, people and accounts for each.</td></tr>
  <tr><td width="28%"><strong>One place to look</strong></td><td>Everything has a short key, such as <code>TH-12</code> or <code>L-5</code>. Mention one in another and they are linked. Search finds them all, and the Inbox shows what waits for you.</td></tr>
  <tr><td width="28%"><strong>A person in charge</strong></td><td>Agents get scoped tokens and act with the rights of the person they work for. What they want to change can wait in a review queue, and an audit log records what they did.</td></tr>
</table>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/loop-dark.png">
    <img src="docs/images/loop-light.png" width="100%" alt="A loop: it writes posts about the changes of the week, and two of them wait for approval">
  </picture>
</p>

The people and companies in the pictures are invented.

## Quick start

### Look around first

The web app also runs on its own, with sample data. You need Node.js 24 and pnpm (`corepack enable` turns it on).

```sh
git clone https://github.com/wrapt-sh/wrapt.git
cd wrapt
pnpm install
pnpm dev:mock
```

Open <http://localhost:5173> and sign in as `maya@wrapt.example` with any password. There is no server behind it, so nothing you do is kept.

### Run a server

You need [Docker](https://docs.docker.com/get-started/get-docker/) on Linux or a Mac. On Windows, do this inside WSL 2. This works from the first release on.

```sh
curl -fsSL https://github.com/wrapt-sh/wrapt/releases/latest/download/install.sh | sh -s -- --cli
export PATH="$HOME/.local/bin:$PATH"
wrapt server up
```

The first line installs the `wrapt` command line, and the last one starts the server, which downloads its images the first time. It prints a one-time setup link. Open it and create the first admin. To serve a team, to update and to back up, see [docs/self-hosting.md](docs/self-hosting.md).

### Run it from source

You also need Docker and [Rust](https://rustup.rs). On Debian and Ubuntu, also `build-essential` and `libclang-dev`; on a Mac, the Xcode command line tools. Postgres, file storage and a mail catcher run in Docker; the server and the web app run on your machine.

**1. Make your settings.** This copies the example to `.env` and fills in random passwords and keys. Run it once: it replaces an existing `.env`.

```sh
sed -e "s|change-me-postgres|$(openssl rand -hex 16)|" \
    -e "s|GK0\{24\}|GK$(openssl rand -hex 12)|" \
    -e "s|change-me-s3-secret|$(openssl rand -hex 32)|" \
    -e "s|change-me-rpc-secret|$(openssl rand -hex 32)|" \
    -e "s|change-me-admin-token|$(openssl rand -hex 32)|" \
    .env.example > .env
```

**2. Start the server.** The first build takes several minutes.

```sh
rustup toolchain install    # the version this repository pins
dev/run-app.sh
```

**3. Start the web app** in a second terminal (stop `pnpm dev:mock` first; both use port 5173):

```sh
pnpm --filter web dev
```

The server prints a one-time setup link. Open it, create the first admin, and choose the plugins you want: a server from source has them all.

Stop the server with Ctrl-C and the containers with `docker compose --profile core down`; your data stays. [docs/dev-setup.md](docs/dev-setup.md) has the rest: other ports, demo data, ClickHouse for the analytics plugins, and the tests.

## Agents and threads

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/thread-dark.png">
    <img src="docs/images/thread-light.png" width="100%" alt="A thread: Claude Code fixed broken links and pushed a branch, and asks before it opens the pull request">
  </picture>
</p>

A **thread** is one piece of work with one agent. You choose Claude Code, Codex or OpenCode and connect your own account or API key.

- **It starts with the context.** Type `[[` to bring in another thread or a loop. The agent can look up the rest itself.
- **It works on a branch.** You see the changed files and the pull request at the top of the thread.
- **You choose how freely Claude Code works:** full access inside its machine, a check on risky actions, or your approval for every command. Codex and OpenCode always have full access inside theirs.
- **Chat or console.** Write to the agent, or open its real terminal and take over. On a server installed from a release there is only the chat; the terminal is not there yet.
- **It finds you.** When an agent waits for an answer or an approval, it lands in your Inbox.

### Where threads run

| Place                                                                             | Good for                                                                                                |
| --------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| [This computer](docs/dev-setup.md#local-runner-on-the-native-dev-server-ov2)      | Trying it alone. Each thread gets its own git worktree, but agents run as you and can reach your files. |
| [A virtual machine on your Mac](docs/dev-setup.md#run-a-thread-in-the-threads-vm) | Keeping agents away from your own files, on one computer. Uses Lima.                                    |
| [A Linux server](docs/dev-setup.md#threads-on-a-remote-host)                      | A team, or work that goes on when your laptop is closed.                                                |

The last two use the thread image, which you [build yourself](images/thread/README.md) for now. For other infrastructure, [write a runner](docs/runner-author-guide.md).

### The same work, three ways in

People and agents use the same data. Here are a few examples; the agent tools are shown as a thread uses them:

| To…               | In the app   | `wrapt` command line                       | Agent tool                               |
| ----------------- | ------------ | ------------------------------------------ | ---------------------------------------- |
| Find anything     | ⌘K or Ctrl K | `wrapt search "pricing"`                   | `search_query`                           |
| Look something up | `/r/TH-12`   | `wrapt get TH-12`                          | `wrapt_get`                              |
| Start a thread    | New thread   | `wrapt threads start -m "Fix sign-in"`     |                                          |
| Run a loop now    | Run now      | `wrapt loop run L-3`                       | `loops_run`                              |

From source, write `cargo run -p wrapt-cli --bin wrapt --` instead of `wrapt`. Sign in first:

```sh
cargo run -p wrapt-cli --bin wrapt -- login
```

The agent tools are an MCP server, so an agent outside Wrapt can use them too. It acts as you: with your own token its changes apply at once instead of waiting for your review, so give the token only the rights it needs. Create one under Settings → Tokens, then for Claude Code, for example:

```sh
WRAPT_TOKEN="paste the token here"
claude mcp add --transport http wrapt http://127.0.0.1:8080/mcp \
  --header "Authorization: Bearer $WRAPT_TOKEN"
```

## Plugins

Wrapt itself is threads and loops, with projects, search, the Inbox and administration around them. Everything else is a plugin.

**Our own plugins are not released yet.** Tasks, notes, boards, meetings, the CRM, contacts, mail, campaigns, revenue, web and product analytics, A/B tests and the connectors for ads are in this repository and work in a server [from source](#run-it-from-source). They move to a marketplace one after another, each with its own versions, and you will install the ones you want from Wrapt. No release of Wrapt contains them.

You can write your own today. There are three kinds:

| Kind        | What it can add                                                     | How it runs                                                          |
| ----------- | ------------------------------------------------------------------- | -------------------------------------------------------------------- |
| **Content** | Skills, agent instructions, hooks, MCP servers and loop templates   | Files in a git repository. Nothing to build.                         |
| **Service** | Agent tools, reactions to events, stored data and panels in the app | A program you run, in any language. Wrapt talks to it over HTTP.     |
| **Native**  | A whole module: tables, API, agent tools and screens                | Rust and React code that you add to the source and build into Wrapt. |

The smallest plugin is a manifest and one skill. Copy the template and check it:

```sh
cp -r marketplace/template ../my-plugins
cargo xtask marketplace-check ../my-plugins
```

[Its README](marketplace/template/README.md) shows how to publish it from a git repository of your own. Before anything is installed, an admin sees which permissions the plugin asks for and approves them. The [author guide](docs/module-author-guide.md) covers all three kinds.

## How it is built

- **Server:** Rust (Tokio, Axum, sqlx), one program made of separate modules. A module reaches another only through its public interface, and a check in CI enforces it.
- **Data:** Postgres 17. Files go to S3-compatible storage or a local disk. Only the analytics plugins need ClickHouse.
- **Web app:** React 19, Vite, TanStack Router and Query, Tailwind.
- **API:** REST with an OpenAPI description, a WebSocket for live updates, and MCP for agents.

[AGENTS.md](AGENTS.md) has the map of the repository and the rules for the code.

## Documentation

| Guide                                              | What it covers                                                     |
| -------------------------------------------------- | ------------------------------------------------------------------ |
| [Development setup](docs/dev-setup.md)             | Build, run, test and configure Wrapt from source                   |
| [Self-hosting](docs/self-hosting.md)               | A server for yourself or a team: sign-in, HTTPS, backups, upgrades |
| [Module author guide](docs/module-author-guide.md) | Write a plugin or a module                                         |
| [Runner author guide](docs/runner-author-guide.md) | Run threads on your own infrastructure                             |

## Contributing

Bug reports, ideas and pull requests are welcome. Send a small fix straight away; for a new feature, [open an issue](https://github.com/wrapt-sh/wrapt/issues) first. [CONTRIBUTING.md](CONTRIBUTING.md) explains the steps and the sign-off. Coding agents are welcome too, and [AGENTS.md](AGENTS.md) is written for them as well.

Found a security problem? Please report it privately: see [SECURITY.md](SECURITY.md).

## Licence

[Apache License 2.0](LICENSE), copyright 2026 The Wrapt Authors. Third-party parts keep their own licence; [LICENSES.md](LICENSES.md) lists them. The licence does not cover the name and the logo: see [TRADEMARKS.md](TRADEMARKS.md).
