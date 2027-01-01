# Changelog

What people who use or run Wrapt will notice. The newest change comes first. Plugins have their own changelogs.

## Unreleased

This will be the first release: Wrapt itself, with threads and loops.

- **Moving to another server:** _Cancel_ opens this Wrapt again without waiting for the new server, also when that one is off. Wrapt goes on telling the new server until it lets go; until then the new server serves nothing. _Retry_ no longer ends with an error because the new server needs long to empty itself.
- **Inbox:** _Review_ opens what there is to review. The button was off for something new, such as a post a loop drafted, and for an approval a thread asks for it led to a page that was not found.
- **Review:** when it is not known whether an approved change was made, Wrapt says so and does not offer to try it again, so nothing happens twice. Check the record before you propose the change again.
- **Security:** an answer of the AI provider that starts with a byte order mark no longer crashes the reader, and the desktop app on Linux uses fixed versions of the libraries for desktop messages (RUSTSEC-2026-0733, -0740, -0741).
- **Threads:** give a job to Claude Code, Codex or OpenCode, with your own account or API key. The agent works in its own copy of your repositories, and you see the changed files and the pull request. Chat with it. When it waits for an answer or an approval, you find it in your Inbox.
- **Threads:** a message that waits while the agent's container stops, for example because the computer restarts, is no longer lost. It reaches the agent when the thread goes on. If the agent may have seen it already, the chat says so at the message, and you can send it again.
- **Loops:** an agent that runs on a schedule or on demand. Every run is recorded, and its results can wait for your approval.
- **Around them:** projects with their own repositories, people and accounts; search (⌘K); an Inbox; a review queue for what agents want to change; an audit log; and an administration for people, sign-in, AI accounts and the computers that threads run on.
- **For agents and scripts:** the `wrapt` command line, a REST API and an MCP server. Each works with a token that has only the rights you give it.
- **Your own server:** `install.sh --cli` installs the `wrapt` command line, and `wrapt server up` starts a server with Docker on Linux or a Mac, on Intel, AMD and Arm. It brings its own Postgres. `docs/self-hosting.md` covers sign-in, HTTPS, mail, backups and moving to another server.
- **A computer for the agents:** one command, copied from Admin, Runners, makes an Ubuntu 24.04 machine run your threads. It fetches Claude Code from Anthropic; `--without-claude` leaves it out. "Let agents work" in `docs/self-hosting.md` has the steps. A Mac cannot run threads yet.
- **Upgrades:** `wrapt server upgrade` saves the database and downloads every image before it changes anything. It refuses a version older than the running one. When it fails, it says what still runs and how to go back.
- **Plugins:** a plugin can be a program of its own that Wrapt installs from a marketplace, starts, watches and updates. Such a program runs on the server's computer with the server's rights, and Wrapt says so before you approve it. When an update does not work, the version before runs again with its data. Removing a plugin keeps its data, and requests about a person's data are still answered; `wrapt plugin purge` deletes it. `wrapt plugin list`, `install`, `update`, `remove`, `purge` and `log` do this from the command line, and `wrapt plugin pack` makes a package for authors. While such a plugin has data, Wrapt cannot move to another server yet. No such plugin is published yet.
- **Plugins:** such a program can read what it needs from Wrapt, such as people, projects and files, and can add to the Inbox and to the review queue. You accept each right when you install it, and it never shows somebody more than they may see. Its records appear in the search and can have files.
- **Your own thread image:** Bun, OpenCode and `cargo-binstall` moved from the base of the image into the layer `upstream`. `images/thread/build.sh` adds it by default. If you build with a list of layers of your own (`WRAPT_THREAD_HARNESS_MANIFESTS`), add `upstream/harness.json` to it. The image now says which parts of its programs are under the MPL or the LGPL, and where their source is, and has the licence texts of all parts (`/usr/share/doc/wrapt/COMPONENTS.md`).
- **No plugins yet.** Tasks, notes, boards, meetings, the CRM, campaigns, revenue and analytics are not in this release. They will come from a marketplace, each with its own versions, and cannot be installed yet. You can add a plugin you wrote yourself. The kit for a plugin's screens, with an example, is in `packages/plugin-web-sdk`.
- **No desktop app yet.** It comes when it is signed.
