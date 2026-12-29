---
title: Connect your own agent
description: Use Wrapt from a terminal, a script, or an agent that runs outside it, such as Claude Code on your laptop.
---

You do not have to work in the browser. The `wrapt` command line and any agent that speaks MCP reach the same tasks, notes and meetings.

## Sign in from a terminal

```sh
wrapt login
```

This opens the browser, signs you in and keeps the token in the keychain of your computer. It talks to `http://127.0.0.1:8080` unless you name another server:

```sh
export WRAPT_URL=https://wrapt.acme.example
wrapt login
wrapt whoami
```

To install only the command line on another computer, use the first command of [Install](./install.md#install-and-start).

## What you can do

| To | Command |
|---|---|
| Find anything | `wrapt search "pricing"` |
| Look something up | `wrapt get T-12` |
| Add a task | `wrapt tasks create --title "Fix sign-in"` |
| Start a thread | `wrapt threads start --task T-12` |
| Run a loop | `wrapt loop run L-3` |
| See your Inbox | `wrapt inbox ls` |

`wrapt help` lists everything, and `wrapt tasks --help` explains one command. In a script, add `--format json`.

## Make a token

A script or an agent outside Wrapt needs a token of its own.

1. Open **Settings › Tokens** and create one.
2. Give it a name that says where you use it.
3. Switch on **Limit scopes** and choose what it may read and what it may change. Without this it may do in every plugin what you may do.
4. Copy it. Wrapt shows it once.

A token works for 90 days unless you choose another date, up to a year. You can revoke it in the same place at any time.

> **A token acts as you.** What an agent changes with it applies at once, without waiting for your review. Give it only the rights it needs. To review an agent's changes first, let it work in a [thread](./threads.md) instead.

For the command line, put the token into `WRAPT_TOKEN`:

```sh
WRAPT_TOKEN="paste the token here" wrapt search "pricing"
```

## Connect Claude Code

Wrapt is an MCP server. Its address is the address of your Wrapt with `/mcp` at the end:

```sh
WRAPT_TOKEN="paste the token here"
claude mcp add --transport http wrapt http://127.0.0.1:8080/mcp \
  --header "Authorization: Bearer $WRAPT_TOKEN"
```

Then ask it something it can only know from Wrapt: "What is on my list in Wrapt today?"

## Connect another agent

Any agent that supports MCP over HTTP can connect. It needs two values:

- **Address:** your Wrapt, plus `/mcp`
- **Header:** `Authorization: Bearer` and the token

`wrapt tools list` prints the tools the agent will see. They depend on the plugins you use and on the rights of the token.

## If it does not work

| You see | What it means |
|---|---|
| `unauthenticated`, exit code 3 | The token is wrong, expired or revoked. Make a new one |
| `forbidden`, exit code 5 | The token is fine but may not do this. Make one with more rights |
| `network_error`, exit code 1 | The address is wrong, or this computer cannot reach the server. Open the address in a browser |
