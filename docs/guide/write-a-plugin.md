---
title: Write a plugin
description: Teach agents something new, connect a service or build a whole app, and share it from your own git repository.
---

A plugin can be a folder of text files or a whole product. This page makes a small one and publishes it. It takes one skill, and nothing has to be built.

## Choose a kind

| Kind | What it can add | What you write |
|---|---|---|
| **Content** | Skills, agent instructions, hooks, MCP servers and loop templates | Text files |
| **Service** | Agent tools, reactions to events, stored data and panels in the app | A program in any language, which you run |
| **Native** | Tables, an API, agent tools and screens | Rust and React, built into your own Wrapt |

Start with content. Most ideas need nothing more.

## 1. Start from the template

You need git and, for the checks further down, [Rust](https://rustup.rs).

```sh
git clone https://github.com/wrapt-sh/wrapt
cp -r wrapt/marketplace/template my-plugins
cd my-plugins && git init -b main
```

`my-plugins` is now a marketplace that works: `wrapt-marketplace.json` is its index, `plugins/sample-pack` is a sample plugin, and `scripts` has two helpers.

Rename the sample to `plugins/release-notes`, and rename its folder `skills/hello` to `skills/release-notes`.

## 2. Write the skill

A skill is a text file that tells an agent how to do something. Put this into `plugins/release-notes/skills/release-notes/SKILL.md`:

```md
---
name: release-notes
description: Write release notes from the tasks finished since the last release.
---

Find the tasks that were finished since the last release.
Group them into New, Better and Fixed. Write one line for each, for a customer.
Leave out work that customers do not notice.
```

The description decides when an agent uses the skill, so say when it helps.

## 3. Say what the plugin is

Change `plugins/release-notes/wrapt-plugin.json`:

```json
{
  "$schema": "https://wrapt.sh/schemas/wrapt-plugin.schema.json",
  "plugin": {
    "id": "release-notes",
    "name": "Release notes",
    "version": "0.1.0",
    "kind": "skill-pack",
    "tier": "content",
    "license": "MIT",
    "repository": "https://git.example/my-plugins",
    "authors": ["Your name"],
    "description": "Writes release notes from finished tasks."
  },
  "compat": { "wrapt": ">=0.1, <1", "plugin_api": "1" },
  "content": { "skills": ["skills/*"] }
}
```

With `$schema`, your editor completes the fields and marks mistakes.

Then change the index, `wrapt-marketplace.json`. Give `marketplace` an `id`, a `name` and an `owner` of your own, and describe your plugin instead of the sample:

```json
"id": "release-notes",
"repository": "https://git.example/my-plugins.git",
"subdir": "plugins/release-notes",
"description": "Writes release notes from finished tasks.",
"license": "MIT",
"publisher": "Your name",
```

> **`repository` is the address that Wrapt downloads the plugin from.** It has to be the real one. The check in step 6 does not notice a wrong address, but installing fails with "The repository could not be reached".

## 4. Make a signing key

You do this once. Keep the key outside the repository. The name after `-C` becomes part of the public line; without it, that is your user name and the name of your computer.

```sh
ssh-keygen -t ed25519 -C "my-plugins" -f ../marketplace-key
git config gpg.format ssh
git config user.signingkey ../marketplace-key.pub
```

Put the line from `../marketplace-key.pub` into the index, as `"keys": ["ssh-ed25519 …"]` inside `marketplace`. People who add your marketplace approve this key once. From then on only you can change what it offers.

## 5. Tag the version and pin it

```sh
git add . && git commit -m "Release notes 0.1.0"
git tag -s v0.1.0 -m "v0.1.0"
WRAPT_DIR=../wrapt scripts/pin.sh . --tag v0.1.0 --subdir plugins/release-notes
```

The last command prints a commit and a checksum. Copy both into the version's entry in the index.

> **A published version never changes.** To fix something, publish 0.1.1. To take a bad version back, mark it with `"yanked": true`.

## 6. Sign and check

```sh
scripts/sign.sh ../marketplace-key
cd ../wrapt
cargo xtask marketplace-check ../my-plugins --verify --repo ../my-plugins
```

Sign again after every change of the index.

## 7. Publish

```sh
cd ../my-plugins
git remote add origin https://git.example/my-plugins.git
git add . && git commit -m "Publish 0.1.0"
git push -u origin main --follow-tags
```

Any git host will do. Give people the address and, some other way, the fingerprint of your key:

```sh
ssh-keygen -lf ../marketplace-key.pub
```

They add it as described in [Plugins](./plugins.md#add-a-plugin-from-someone-else). Add it to your own Wrapt first and try the skill in a thread.

## Connect a service

A service plugin is a program that you run. Its manifest names the address and what the plugin wants to do. When an admin installs it, your program gets a token with exactly those rights, and signed messages about the events it asked for. If one of its tools changes something, the change waits for a person's approval first.

The [author guide](../module-author-guide.md#25-writing-a-service-plugin-pl8-1) has the manifest, the messages and the limits.

## Build an app

A native plugin is a module of Wrapt, made in the same way as Tasks or the CRM. It is compiled into the server, so whoever wants it builds their own Wrapt. The [author guide](../module-author-guide.md) takes you through it, and the source of [Notes](../../crates/modules/notes) is a good example.

## The schemas

- [`wrapt-plugin.schema.json`](https://wrapt.sh/schemas/wrapt-plugin.schema.json) describes the manifest.
- [`wrapt-marketplace.schema.json`](https://wrapt.sh/schemas/wrapt-marketplace.schema.json) describes the index.
