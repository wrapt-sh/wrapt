---
title: Install
description: You install one command line. It starts Wrapt in Docker, with the server, the web app and Postgres.
---

You install one command line. It starts Wrapt in Docker: the server, the web app and Postgres.

## What you need

- **Docker** Engine 28 or newer, with Compose 2.35 or newer. Docker Desktop is fine.
- **Linux or a Mac.** Ubuntu 24.04, Debian 13, Fedora 40 or anything newer, on Intel, AMD or Arm. On Windows, use WSL 2.
- **4 GB of free disk,** or 6 GB with the analytics plugins.

> **Docker Desktop:** turn on "Use containerd for pulling and storing images" under Settings, General. Wrapt warns you if it is off.

## Install and start

```sh
curl -fsSL https://wrapt.sh/install.sh | sh -s -- --cli
wrapt server up
```

The first line puts `wrapt` into `~/.local/bin` after checking its checksum. It needs no administrator rights. If your shell does not find `wrapt`, add that folder to your path:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

The second line downloads the images, starts them and prints the address, normally `http://localhost:8080`. Only this computer can reach it. To let other people in, see [A server for a team](./team-server.md).

If port 8080 is taken, choose another one:

```sh
wrapt server up --port 9080
```

## Open it

On the same computer, open the address and Wrapt goes straight into the setup.

From another computer it asks for the setup code that `wrapt server up` printed. The code works once and for 24 hours. Run the command again for a new one.

What the setup asks you is on the next page, [First setup](./setup.md).

## With analytics

Web Analytics, Product Analytics and Revenue need a few more parts. You can add them now or later:

```sh
wrapt server up --with-analytics
```

Wrapt remembers this. You do not have to repeat the option.

## Look after it

```sh
wrapt server status            # is it running, and which version
wrapt server logs --tail 200   # what it says
wrapt server down              # stop it; your data stays
wrapt server up                # start it again
```

The settings are in `~/.workplace/server`. Two files matter to you:

- **`.env`** holds the passwords and keys that Wrapt made for itself. Keep it private and [back it up](./team-server.md#back-up).
- **`extra.env`** is yours. Settings such as mail go there, one per line. Run `wrapt server up` again after a change.

## Upgrade

Install the newest `wrapt` with the same command as the first time, then upgrade the server:

```sh
curl -fsSL https://wrapt.sh/install.sh | sh -s -- --cli
wrapt server upgrade
```

It saves a copy of the database first. If that fails, it changes nothing.

## From source

To change Wrapt itself, or to run it before a release has what you need, build it from the source. You need Docker, Node.js 24, pnpm and Rust. The steps are in the [README](../../README.md#run-it-from-source).

## Remove it

```sh
wrapt server down --delete-data
```

> **This deletes your database and files.** Wrapt asks you to type `wrapt` before it does.

The folder `~/.workplace/server` stays, with your settings and the copies made by upgrades. Delete it by hand when you are sure.

## More

The [self-hosting guide](../self-hosting.md) has every option, every settings file and what to do when an upgrade fails.
