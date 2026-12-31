---
title: Plugins
description: What comes with Wrapt, how to switch plugins on and off, and how to add one from someone else.
---

Threads, loops and the Inbox are always there. Everything else is a plugin that an admin switches on or off.

## What comes with Wrapt

| Plugin | What it is for |
|---|---|
| **Tasks** | The tracker for all work |
| **Notes** | Pages that you write together and attach to anything |
| **Boards** | Whiteboards that people and agents draw on |
| **Meetings** | Recordings, transcripts and summaries from Zoom and Google Meet. What was agreed becomes suggested tasks |
| **CRM** | Companies, people and deals, next to their meetings and tasks |
| **Campaigns** | Marketing campaigns with one owner, one goal and tracked links |
| **Mail** | Mail through each person's own Gmail. Agents write drafts, a person sends them |
| **A/B Tests** | Experiments, feature flags and decisions |
| **Web Analytics** | Visits and sign-ups on your sites, stored on your server |
| **Product Analytics** | Events, funnels and metrics of your product |
| **Revenue Analytics** | Monthly revenue and what changes it, from Stripe |
You already have all of them. Switching one on downloads nothing.

Three connectors, for **Meta Ads, LinkedIn Ads and Google Ads**, are part of Wrapt too. They read the spend and clicks of your campaigns. The app has no screen for adding them yet, so for now they are only for people who [work with the source](../dev-setup.md).

Web, Product and Revenue Analytics need extra parts on the server. Start them with `wrapt server up --with-analytics`. To count visits and events, your sites and your app must be able to reach the server, so it needs [an address on the internet](./team-server.md).

## Switch one on or off

Open **Admin › Manage plugins**. The tab **Installed** lists every plugin with its state.

- **On:** if the plugin needs another one, Wrapt says which and switches on both.
- **Off:** its screens, agent tools and links disappear. **Its data stays,** and it is back when you switch the plugin on again.

To delete what a plugin stored as well, remove its data in the same place. Wrapt shows what will be deleted and asks first.

## Add a plugin from someone else

Other people publish plugins in a marketplace: a git repository with a list of plugins in it. There is no public directory of them yet, so you need the address of one that you trust.

1. Open **Admin › Manage plugins**, the tab **Marketplaces**, and choose **Add marketplace**.
2. Paste the git address. Wrapt shows the plugins in it and the **fingerprint** of each signing key.
3. Compare the fingerprint with the one its author gave you some other way, for example on their website. Then approve it.
4. Choose a plugin. Wrapt lists what it asks for: what it may read and change, which addresses it contacts, and which secrets it needs.
5. Approve that list to install the plugin.

If a new version asks for more, Wrapt asks you again. Until you approve it, the old version stays.

From the command line it is the same, in two steps each. The first command only shows what would happen, and the second one approves exactly that:

```sh
wrapt marketplace add https://git.example/my-plugins.git
wrapt marketplace add https://git.example/my-plugins.git --approve-key SHA256:…

wrapt plugin plan release-notes --marketplace my-plugins
wrapt plugin install release-notes --marketplace my-plugins --approve …
```

`--approve-key` takes the fingerprint that the first command printed, and `--approve` takes the digest that `wrapt plugin plan` printed.

> **Nobody has reviewed other people's plugins for you.** The signature proves who published a plugin and that nobody changed it since. It does not say that the plugin is harmless. Read what it asks for.

## Three kinds of plugin

| Kind | What it is | What installing does |
|---|---|---|
| **Content** | Files that agents read: skills, instructions, loop templates | Copies the files. Nothing in them runs on the server. Commands that come with them run in a thread, with the rights of that thread |
| **Service** | A program that its author or you run somewhere else | Connects it to Wrapt. It can do only what you approved |
| **Native** | Code that is part of Wrapt itself | Wrapt records the request. An admin builds their own Wrapt with it. The code can then do everything the server can, so read it first |

To make one, read [Write a plugin](./write-a-plugin.md).
