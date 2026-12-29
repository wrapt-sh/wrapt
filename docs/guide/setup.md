---
title: First setup
description: The questions Wrapt asks when you open it for the first time, and how to change your answers later.
---

When you open a new Wrapt, it asks a few questions and then sets itself up. Nothing is set up before the last screen, where you check your answers. You can change almost all of them later.

## How will you use Wrapt?

| Answer | What it means |
|---|---|
| **Just me, on this computer** | No account and no email. This browser is signed in each time you come back. While the computer sleeps, agents pause. |
| **Just me, always on** | Wrapt runs on a computer that never sleeps, such as a Mac mini or a cloud server. You reach it from your laptop or phone. |
| **My team** | One Wrapt on a server that everyone signs in to. |

"Just me, on this computer" works only in a browser on the computer that runs Wrapt.

You can grow later. Before you invite someone to a Wrapt without accounts, open Settings and choose **Create your account**.

> **Anyone who can use this computer can open a Wrapt without accounts,** as with any program on it. If you share the computer, create an account.

## Where agents work

If you chose "Just me" and Wrapt runs without Docker, setup also lets agents work in folders on this computer. They work as you: they can read and change what you can.

In Docker, or on a server, you connect a place for agents after the setup. If a step called "Turning on folders for agents" fails, choose **Continue without it**. [Threads](./threads.md#give-agents-a-place-to-work) explains what to do next.

## What should Wrapt include?

Choose the plugins to start with. If you are not sure, take **Basic**: Tasks, Boards and Notes. An admin can switch the others on at any time, and Wrapt tells you when a plugin needs another one.

Some plugins ask for their own setup the first time you open them. The CRM, for example, asks what you sell and where the value of a deal comes from. Plugins marked with an exclamation mark need a public address: they work only on a server that the internet can reach. All of them are on the page [Plugins](./plugins.md).

## Connect your AI accounts

Agents work with your own account. Connect at least one, or skip this and do it later:

| Agent | What to paste | Who bills you |
|---|---|---|
| **Claude Code** | The token that `claude setup-token` prints on a computer where you use Claude Code. It works for a year | Your Claude plan |
| **Codex** | The contents of the `auth.json` file of a Codex sign-in that you made just for Wrapt | Your ChatGPT plan |
| **OpenCode** | An API key from Anthropic or OpenAI. Models in Ollama on the same computer need none | Anthropic or OpenAI, by use |

The setup shows the steps for each one. Wrapt stores what you paste encrypted.

For a team, you also choose who pays: a **company account**, which the company owns, or **pooled seats**, which are personal accounts that everyone on this Wrapt shares. Check the terms of each AI provider before you share an account.

## Your account and your people

Unless you chose "Just me, on this computer", you now create the first admin: a name, an email and a password. There is no default password.

A team can also invite people here, one email per line. Mail is off in a new Wrapt, so you get a link for each person to send yourself. How people sign in is under **Admin › Sign-in**.

## Your first project

After the setup, Wrapt asks for a name for your first project. A project keeps the tasks, notes, threads and repositories of one subject together.

- **Repositories** are optional. Agents work on the ones you add. To pick from your own on GitHub, an admin first [registers a GitHub App](../dev-setup.md#integrations-and-the-github-app-sv3) for your server.
- **Sample data** adds a few tasks and notes tagged "Sample", so that you can look around. One click on Home takes them away. If it is just you on this computer, you find them under Admin › Instance instead.

## Change your answers later

| To change | Go to |
|---|---|
| Plugins | Admin › Manage plugins |
| AI accounts | Admin › Account pool |
| People and invites | Admin › Users |
| How people sign in | Admin › Sign-in |
| Where agents work | Admin › Runners |
| GitHub, calendars and other services | Admin › Integrations |
| What is still to do, and the sample data | Admin › Instance |

Users and Sign-in appear once you have an account. In "Just me, on this computer" there is nobody to manage.

Next: [start your first thread](./threads.md).
