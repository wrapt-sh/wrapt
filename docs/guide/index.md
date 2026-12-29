---
title: What Wrapt is
description: One place where people and AI agents work together, on your own server, with plugins for the work you do.
---

Wrapt is a workspace that you run yourself. Your tasks, notes, meetings and numbers live in it, and AI agents work in it next to you, with the same information.

It is open source under the Apache License 2.0. Wrapt keeps your data on your own computer or server. What an agent reads also goes to the AI provider that you connect, such as Anthropic or OpenAI.

## What is in it

- **Threads.** A thread is one piece of work with one agent: Claude Code, Codex or OpenCode. You talk to it, watch what it does and take over when you want.
- **Loops.** A loop is work that repeats, such as a weekly digest. An agent does it on a schedule, and you decide whether its results apply at once or wait for you.
- **Inbox.** Everything that waits for you: an agent's question, a result to review, a task you were given.
- **Links and search.** Every item has a short key, such as `T-12` for a task. Type `[[` in a text to link anything to anything. Press ⌘K, or Ctrl K, to find it again.
- **Plugins.** Everything else: Tasks, Notes, Boards, Meetings, CRM, Campaigns, analytics and more. Switch on what you need, or write your own.

## What people build with it

| | An example |
|---|---|
| **A software factory** | A customer's complaint becomes a task. An agent takes it, works on a branch and opens a pull request. You review it. |
| **A marketing factory** | A campaign has one goal and tracked links. A loop drafts the weekly report from the real numbers. |
| **A company brain** | Meetings, decisions and notes are linked. You, or an agent, ask why something was decided and get the source. |

These are the same Wrapt with different plugins switched on.

## Who does what

People and agents use the same data, but not with the same rights:

- An agent in a thread works for the person who started it. It never sees more than that person may see.
- In tasks, notes, boards and campaigns, an agent in a thread changes things at once. Its changes in other plugins, such as the CRM or a mail draft, wait for your approval.
- For a loop you choose: its results apply at once, or they wait for you.
- An admin sees what a plugin asks for before installing it. How far that limits the plugin [depends on its kind](./plugins.md#three-kinds-of-plugin).

## Where to go next

1. [Install Wrapt](./install.md) on your computer or a server.
2. [Go through the first setup](./setup.md).
3. [Start a thread](./threads.md).

You can also look around first. The web app runs on its own with sample data, without a server: see "Look around first" in the [README](../../README.md#look-around-first).

> **Early days.** Wrapt is young and changes quickly. Read the [release notes](https://github.com/wrapt-sh/wrapt/releases) before each upgrade, and [tell us](https://github.com/wrapt-sh/wrapt/issues) what does not work.
