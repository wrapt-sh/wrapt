---
title: Threads
description: Give one piece of work to Claude Code, Codex or OpenCode, watch it, answer it and take over when you want.
---

A thread is one piece of work with one agent. You choose the agent, say what you want, and it works on a branch of your repository until it is done or needs you.

Before the first thread, Wrapt needs two things: an AI account and a place for agents to work.

## Connect an AI account

If you skipped this in the [setup](./setup.md#connect-your-ai-accounts), an admin adds an account for Claude Code, Codex or OpenCode under **Admin › Account pool**.

## Give agents a place to work

An agent runs programs, so it needs a machine. In Wrapt such a place is called a runner. A new Wrapt has none, and **Admin › Runners** shows what you have.

| Place | Good for | What it takes |
|---|---|---|
| **The computer Wrapt runs on** | Trying it alone | Wrapt running [without Docker, from source](../dev-setup.md#local-runner-on-the-native-dev-server-ov2). Each thread gets its own folder, a git worktree |
| **A virtual machine on your Mac** | Keeping agents away from your own files | [Lima](https://lima-vm.io) and the [setup command](../dev-setup.md#supported-setup-commands-wrapt-runner-lima-setup-and-wrapt-runner-remote-setup-os4g) |
| **A Linux server** | A team, or work that goes on when your laptop is closed | [Ubuntu 24.04](../dev-setup.md#pair-a-machine-as-a-runner-ov4b-ov4c), used for nothing else |

> **This still takes some work.** `wrapt server up` starts Wrapt without a runner. The virtual machine and the Linux server also need the thread image, the system that agents work in. A release does not include it yet: you [build it yourself](../../images/thread/README.md). The quickest way to try threads today is Wrapt from source, on your own computer.

> **On your own computer, agents work as you.** They can read and change every file that you can. Use this only for yourself. Wrapt does not offer it as soon as a second person joins.

## Start a thread

1. Choose **New thread**.
2. Say what you want in the first message. It also becomes the name of the thread.
3. Choose the project, the agent and the model.
4. Send it.

You can do the same from a task, or from the command line:

```sh
wrapt threads start --task T-12
```

### Give it what it needs to know

Type `[[` in the message to bring in a task, a note, a meeting or a company. The agent gets what is in it, and it can look up the rest by itself, as far as you may see it.

With **+** you attach files, link a task, choose skills, or ask for a plan first. With **Plan first**, which works with Claude Code only, the agent writes down what it is going to do and waits until you choose **Start on this plan**.

## Decide how freely it works

| Mode | What happens |
|---|---|
| **Full access** | It runs any command in its machine without asking |
| **Approve for me** | A safety check approves routine actions and asks you before risky ones |
| **Ask first** | Every command and every changed file waits for you in the chat |

Full access is what a new thread starts with. The other two work with Claude Code only. Codex and OpenCode always have full access inside their machine.

When the agent asks, you choose **Allow once**, **Allow for this thread** or **Deny**. With a denial you can tell it what to do instead.

## While it works

- **Chat** shows each step: the files it read, the commands it ran and the changes it made. Write at any time. It reads your message when it can.
- **Console** is the agent's real terminal. Open it to watch or to type yourself. It is there for Claude Code and Codex, on a wide screen.
- **The top of the thread** shows the changed files, and the pull request once there is one.
- **Your Inbox** tells you when an agent waits for an answer or an approval, so you do not have to watch.

## When it is done

Choose **Finish** in the thread's menu and say how it ended. The chat stays, linked to the task and the pull request.

In the same menu you can keep a thread awake, make it private, or hand it over to another person.

A thread that does nothing for a while goes to sleep and frees its machine. Write to it, or choose **Resume**, and it goes on where it stopped.

## From the command line

```sh
wrapt threads list                     # the threads you can see
wrapt threads show TH-7                # its status, task and pull requests
wrapt threads logs TH-7                # the chat, oldest first
wrapt threads finish TH-7
```

`wrapt login` comes first. See [Connect your own agent](./connect-agents.md).

## More

To run threads on other infrastructure, such as your own cluster, read the [runner author guide](../runner-author-guide.md). All details of the three places above are in the [development setup](../dev-setup.md).
