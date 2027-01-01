# Self-hosting Wrapt

Run your own Wrapt instance on one machine with Docker: Postgres, the server (with its worker in the same process), the web app and local-disk files. The `wrapt server` commands drive a Compose file; they do nothing else (ADR-0116 section 4).

**What you get.** Wrapt itself: threads and loops, with projects, search, the Inbox and administration around them. Tasks, notes, boards, meetings, the CRM, campaigns, revenue and analytics are plugins (ADR-0135). They will come from a marketplace, each with its own versions. **None of them can be installed yet**, and a server says so where one would be needed.

> This needs a release. As long as the [releases page](https://github.com/wrapt-sh/wrapt/releases) is empty, `wrapt server up` has no images to download: run Wrapt from source (`README.md`), or set `WRAPT_IMAGE` and `WRAPT_WEB_IMAGE` in `~/.workplace/server/.env` to images you built (`images/harness/Dockerfile`, targets `harness` and `harness-web`).

## Prerequisites

- Docker Engine 28 or newer **with the containerd image store**, and Docker Compose 2.35 or newer. The web app is taken from the `wrapt-web` image through an image volume, which Docker supports only on the containerd image store. Docker Desktop: Settings, General, "Use containerd for pulling and storing images". Docker Engine on Linux uses it when it was first installed with version 29 or newer; otherwise put `{"features": {"containerd-snapshotter": true}}` into `/etc/docker/daemon.json` and restart Docker (images and containers from before are then hidden, not deleted). `wrapt server up` warns when it cannot see either.
- An Intel, AMD or Arm (64-bit) computer: Linux with Ubuntu 24.04, Debian 13, Fedora 40 or anything newer, or a Mac with Docker Desktop. On an older Linux the `wrapt` program does not start (it needs glibc 2.39), and the installer says so.
- About 4 GB of free disk to start with. An upgrade needs room for the images of both versions; `docker image prune -a` removes the old ones after it.
- Windows: run `wrapt` and Docker inside WSL 2, or use Docker Desktop with the WSL backend. There are no Windows server binaries.

**There is no desktop app yet**, for a Mac, Linux or Windows: it is released once it is signed. You get the `wrapt` command line and the server in Docker, and use Wrapt in the browser.

## Install and start

```sh
curl -fsSL https://github.com/wrapt-sh/wrapt/releases/latest/download/install.sh | sh -s -- --cli
export PATH="$HOME/.local/bin:$PATH"   # if your shell does not look there yet
wrapt server up
```

The first line downloads the `wrapt` command line of the newest release, compares its checksum and puts it into `~/.local/bin` (`WRAPT_INSTALL_BIN_DIR` names another folder). It needs no administrator rights. To do it by hand, take `wrapt-<version>-<target>.tar.gz` and `SHA256SUMS` from the [releases page](https://github.com/wrapt-sh/wrapt/releases). A test version, such as `0.2.0-rc.1`, is never the newest release: set `WRAPT_INSTALL_BASE_URL=https://github.com/wrapt-sh/wrapt/releases/download/v0.2.0-rc.1` for `sh`.

`wrapt server up` starts the server of the same version as `wrapt`.

It creates `~/.workplace/server` (mode 0700) with:

| File | What it is |
|---|---|
| `compose.selfhost.yaml` | The stack, written once and never overwritten by `wrapt server up`. `wrapt server upgrade` replaces a file from before the database logins (below) and keeps the old one as `compose.selfhost.yaml.before-roles` |
| `.env` (mode 0600) | The settings, with generated secrets: the Postgres superuser password, the passwords of the two database logins (`WRAPT_PG_APP_PASSWORD`, `WRAPT_PG_MIGRATOR_PASSWORD`), the privacy pepper, the key that seals sign-in provider secrets and the feature keys: `WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY` (stored integration credentials), `WRAPT__THREADS__SEAT_KEY` (Threads seat credentials), `WRAPT__FILES__MEDIA__GRANT_KEY` (playback grants), `WRAPT__IDENTITY__TICKETS__SIGNING_KEY` (ticket signing, an Ed25519 key stored as a quoted one-line PEM) and `WRAPT__RELOCATION__SEAL_KEY` (seals what a move to another server keeps in the database). Never overwritten; a key missing from an older `.env` is added by `wrapt server up` and `wrapt server upgrade` (a key you set by hand in `extra.env` is adopted, never replaced; for a Compose file from before a key, the line is also added to `extra.env`, which that file reads). Set a key in `.env`, which wins. |
| `extra.env` | Optional extra settings, one `WRAPT__SECTION__KEY=value` per line (sign-in providers, mail, S3). Created empty, never rewritten; a value here wins over `caddy.env` |
| `caddy.env` (mode 0600) | Only with the `caddy` profile: `WRAPT__HTTP__TRUSTED_PROXY_HOPS=1` and, for an `https` public URL, `WRAPT__HTTP__HSTS=true`. Rewritten on every `wrapt server up` and `wrapt server upgrade` (edits are lost) and removed when the profile is off |
| `setup.env` (mode 0600) | Only with `--setup-token-sha256` or `--setup-token-sha256-file`: `WRAPT__IDENTITY__SETUP_TOKEN_SHA256`, the hash of a setup code someone else holds (a server that Wrapt created for a move). The server arms one setup token from it at start (72 hours, never re-armed). No setup link is printed. Removed once setup is complete |
| `pairing.env` (mode 0600) | Only with `--runner-links`: `WRAPT__THREADS__PAIRING__CORE_URL` and `WRAPT__SERVER__SANDBOX_LISTEN=0.0.0.0:8081` (inside the container, never published) and `WRAPT_RUNNER_LINK_UPSTREAM=server:8081`, so paired runners can dial this server through Caddy, which routes exactly three paths to it (the link, `/api/internal/runner-link/v1`, and a new runner's claim and status calls under `/api/internal/runner-pairing/v1`) and sends a proxy key on them; plus `WRAPT__THREADS__PAIRING__PROXY_KEY_SHA256`, the hash of that key (the key itself is `WRAPT_RUNNER_PROXY_KEY` in `.env`, generated by `wrapt server up --runner-links` and never printed). With the key the server tells each runner apart by its address on these three paths, so each runner gets its own claim, status and link limits |
| `garage.env` (mode 0600) | Only with `--with-garage`: the server's connection settings for Garage, rewritten on every `wrapt server up` |
| `backups/` | Database dumps made by `wrapt server upgrade` |

**An existing stack** keeps its saved Compose file, because `wrapt server up` never overwrites it. `wrapt server upgrade` brings a stack with runner links up to date (see Upgrade); `wrapt server up --runner-links` with a replaced file does the same.

Then it runs `docker compose up -d`, waits for `/api/health/ready` and prints the URL and, on a fresh instance, the **first-admin setup link**.

Options: `--url <URL>` (the address people will use: `https://…`, or `http://localhost…`), `--port <N>` (the local port, default 8080; the default URL follows it), `--version <V>` (the image version, default the version of `wrapt`), `--timeout <SECONDS>` (default 300). For a server that Wrapt creates or that you prepare for a move: `--domain <NAME>` (the app's host name; turns the `caddy` profile on), `--files-domain <NAME>` (the files host name, default `files.<domain>`), `--home-network` (a certificate from Caddy's own local authority, for a name or address only your network reaches; an IPv4 address as `--domain` is accepted only with it, and then `--files-domain` is required; with a setup code's hash, `up` and `status` also print the server's `fingerprint:`, see "Home network only" below), `--setup-token-sha256 <HEX>` or `--setup-token-sha256-file <PATH>` (see `setup.env`), and `--runner-links`. Keep `.env` and `backups/` private: `.env` holds the pepper, the feature keys and the database password. `--project <NAME>` (also on `wrapt server down` and `wrapt server status`) runs the stack as its own Compose project, so its containers and volumes never share names with another stack on the machine; a paired machine that became Wrapt's home uses `wrapt-home`.

The default address is `http://localhost:8080`, reachable from this machine only (the ports are published on `127.0.0.1`). Files are served from a second origin, `http://localhost:8090`, because uploaded content must never come from the app's origin (ADR-0014). If another program uses port 8090, set `WRAPT_FILES_PORT` and `WRAPT_FILES_URL` (`http://localhost:<port>`) in `~/.workplace/server/.env` and run `wrapt server up` again. To serve other people, see "HTTPS and other people" below.

## First admin

You run no command. Open the address `wrapt server up` printed.

- **On this computer** (the default `http://localhost:8080`): Wrapt goes straight into setup. There is no link and no login page. Choosing "Just me, on this computer" creates no account: this browser is signed in each time you come back.
- **From another computer, or a server and a team:** the setup screen asks for the **setup code**. `wrapt server up` prints it as `setup code: wsetup_…`, under the setup link. Paste the code (or the whole link) into the field. It works once and expires after 24 hours. The wizard creates the first admin, who chooses their own credentials: there is no default password.

If you lost the code, run `wrapt server up` again: starting Wrapt prints a new one. As an optional operator step, `wrapt-server setup-token --rotate` inside the server container also prints a new code and invalidates earlier ones. `wrapt-server admin create` and `admin reset-password` cover headless setup and a locked-out admin (ADR-0120).

**Sign-in on this computer (`[identity.local_access]`).** The server treats a request as coming from this computer only when the public URL is `localhost`, `127.0.0.1` or `[::1]`, the request carries that same host name, nothing proxied it, and the connection is local (ADR-0009, "Amendment 2026-12-01"). In Compose, `compose.selfhost.yaml` passes `WRAPT_BIND` (the address the ports are published on) as `WRAPT__IDENTITY__LOCAL_ACCESS__PUBLISHED_BIND`; keep it on `127.0.0.1`. Set `enabled = false` (`WRAPT__IDENTITY__LOCAL_ACCESS__ENABLED=false`) to switch it off: every visit then needs the code and an account. Anyone who can use this computer can open Wrapt on it, as with any local app.

**Create your account before you add people or move to a server.** An instance that has no account yet refuses invites, sign-up modes other than `closed` and a password for the owner. Open Settings, "Create your account", and choose an email and a password. This ends the no-account mode; the password then signs you in. A public URL that is not on this computer also ends it, so create the account first.

## Let agents work

A new Wrapt has everything but a computer for its agents. That computer is called a **runner**: each thread gets a container of its own on it. You set it up once, with one command.

**What you need**

- A machine with Ubuntu 24.04 (Intel, AMD or Arm, 64-bit) that you may change with `sudo`. Use it for nothing else.
- A Wrapt with a domain and a public certificate ("HTTPS and other people" below). Wrapt also has to reach the machine on port 8097.
- An account for Claude Code or Codex.

**Set it up**

1. In Wrapt, open Admin, Runners, _Add a machine_, _A machine you control_. Copy the command.
2. Run it on the machine for the agents. It takes some minutes and ends with a fingerprint and a code.
3. Back in Wrapt, type the machine's address, for example `runner.example.test`, and the code.
4. Compare the fingerprint that Wrapt shows with the one on the machine. Read the warning, tick it if you accept it, and choose _Confirm and enable_. Your first runner is used for all threads.
5. Connect an AI account, if you did not do it during the setup: Admin, Account pool. "Environment check and AI accounts" below says where to get what you paste.

Now start a thread. An account for Codex serves one thread at a time on such a machine: the next one waits until you finish the first.

**What the command does.** It installs Docker 29.10 from Docker's own server if the machine has none or an older one. A newer one stays. The first time it also changes Docker's settings and restarts Docker. It then downloads, each from its maker:

| What | From |
|---|---|
| The runner and the thread image, which has Codex | Wrapt's release on GitHub, and `ghcr.io` |
| Claude Code and the Claude Agent SDK | Anthropic, under Anthropic's terms |
| OpenCode, Bun and `cargo-binstall` | Their projects on GitHub |

The command ends with `--home`. That adds a small service that runs as root and does nothing until an admin moves Wrapt itself to this machine, see [Make a paired machine Wrapt's home](#make-a-paired-machine-wrapts-home). If you do not want that, take `--home` off before you run the command.

Without Claude: put `--without-claude` at the end of the command. Threads with Claude Code then do not start, all others do.

**The port.** If `ufw` is active, the command opens port 8097 in it, for every address. In a firewall of your provider, open the port yourself, and only for the server that Wrapt runs on.

**After a restart** of the machine, of Docker or of the runner, agents answer again after about two minutes. Until then Wrapt says that the runner is starting, and about how long that takes. Threads and their files stay. A message that you send in that time waits for the agent, and a new thread starts when the runner is ready. It can take up to 18 minutes if the runner was in the middle of starting or stopping a thread.

**Updates.** `wrapt server upgrade` does not touch the runner. When the release notes say that there is a new runner or a new thread image, copy the command from _Add a machine_ again and run it on the runner's machine; you do not pair it again. New threads get the new image, running ones keep theirs. For a new runner, also run `sudo systemctl restart wrapt-runner`. If the machine has an older Docker, the command updates it. That restarts Docker and stops every agent at work, so run it when none is; then the same holds as after any restart. Between releases you can update Docker yourself, with `sudo apt-get update` and `sudo apt-get install --only-upgrade docker-ce docker-ce-cli containerd.io docker-buildx-plugin`.

**When something does not work,** look on the runner's machine first:

```sh
sudo wrapt-sandbox runner status              # the fingerprint, the code and the connection
sudo journalctl -u wrapt-runner --lines 50    # what the runner says
```

| What you see | What to do |
|---|---|
| "This release installs runners on Ubuntu 24.04 only" | Use a machine with Ubuntu 24.04 |
| "the Docker of this machine comes from Ubuntu" | Remove it with the command in the message, then run the installation again. Containers and volumes stay. If Wrapt runs on this machine, see [Wrapt and the agents on one machine](#wrapt-and-the-agents-on-one-machine) first |
| "Wrapt could not reach that machine" | Check the address, and that port 8097 is open for the server |
| "That code is wrong or has expired" | `runner status` shows the current code |
| The runner is offline | `sudo systemctl restart wrapt-runner`, then wait as after any restart. Threads keep running |
| "claude is not installed in this image" | Claude Code was left out or could not be fetched. Run the command again, without `--without-claude`, and start a new thread |
| "Only Codex works on this runner until then" | A download from another maker failed. Run the same command again |
| "This server has no runner to offer yet" | This Wrapt was built from source. Only a release brings a runner |
| _Console_ says that Wrapt's terminal service is not running | It starts again by itself after a crash, or when it no longer answers. If it stays away, `wrapt server logs server` says why, in the lines with `terminal` |

**The terminal.** _Console_ in a thread shows the agent's own terminal, and you can open more windows there. Only the owner of the thread types there. Everybody else who sees the thread can watch. It needs no port and no setting: your browser reaches it at Wrapt's address, and Wrapt reaches the machine over the connection of the runner. What the terminals show is recorded and kept for 12 months among Wrapt's files; what somebody types is recorded only where the terminal shows it.

- A thread that ran before the upgrade to a Wrapt with the terminal gets it at the next start of its machine: suspend the thread and resume it. The runner itself needs no update for it.
- After a restart of the runner's machine or of its Docker, a thread is suspended. Its terminal is there again when you write to the agent in the chat or choose _Resume_ in the thread's menu.
- `wrapt thread ssh` and the previews of a web page that an agent built need a gateway of your own. An installation has none.

**Not there yet:** a Mac or another Linux as a runner, and a runner for a Wrapt that only your home network reaches (`--home-network`).

### Wrapt and the agents on one machine

If Wrapt itself runs on Ubuntu 24.04, the agents can work on that machine, too. No domain and no open port are needed.

> **An agent can then take over the machine, and Wrapt with it.** Wrapt and its agents share one Docker, and the containers of the agents are privileged, so that an agent can use Docker itself. An agent that breaks out of its container is root on the machine. It can read and change everything there: Wrapt's database, its settings and keys, every stored login, and the backups on that disk. This is so for one person, too. Do it only if you accept that, and take a second machine for the agents as soon as several people use Wrapt or its data matters to others.

Follow the steps above with two differences:

- Run the command on the machine that Wrapt runs on. Wrapt is away for a moment when Docker restarts.
- In step 3, the address is `host.docker.internal`, not `localhost`.

**If the command says that the Docker of this machine comes from Ubuntu,** do not copy it again after you removed that Docker. Wrapt is off then, and the first half of the command downloads a file from Wrapt. That file, `wrapt-install.sh`, is already in the folder where you ran the command. So run only the second half there, from `sudo bash wrapt-install.sh` on, with everything that follows it. It installs the other Docker, and Wrapt starts again with its data.

Make a [backup](#backup) first, and remove Ubuntu's Docker with `remove`, as the message says, never with `purge`: until the command has run again, `purge` deletes Wrapt's database and everything else that Docker keeps.

## Sign-in options

Password and generic OpenID Connect sign-in are built in; Google is one optional provider. Admins configure providers in the app (the admin settings). Settings that come from files or variables, such as a Google client, go into `extra.env`:

```
WRAPT__IDENTITY__GOOGLE__CLIENT_ID=…
WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET=…
```

then `wrapt server up` again (it recreates the server with the new settings).

**Google and embedded browsers.** Google's OAuth policy ("Use secure browsers", last modified 5 August 2026, checked 23 November 2026) says a developer must not direct a Google OAuth 2.0 authorization request to an embedded user-agent under the developer's control, and it states no exceptions. For Wrapt this means Google sign-in must open in the system browser, never in a web view inside an app. The desktop app does that (ADR-0116 section 2), and so should any wrapper you build. Password and other OIDC providers have no such limit from Google. Re-check the policy before relying on a wrapper: <https://developers.google.com/identity/protocols/oauth2/policies>.

## Mail

Mail is off. Invite links and password-reset links are shown to the admin to copy by hand. To send mail, add the SMTP settings to `extra.env` (`WRAPT__MAIL__…`; see `docs/dev-setup.md`, Mail) and run `wrapt server up`.

## HTTPS and other people

To serve a team, you need two host names (the app and the files, for example `wrapt.example.test` and `files.wrapt.example.test`) pointing at the machine, and HTTPS. Two ways:

1. **The `caddy` profile.** In `.env` set `WRAPT_APP_DOMAIN`, `WRAPT_FILES_DOMAIN`, `WRAPT_PUBLIC_URL=https://<app domain>` and `WRAPT_FILES_URL=https://<files domain>`, and `COMPOSE_PROFILES=caddy`; then `wrapt server up`. Caddy obtains certificates for both names and listens on ports 80 and 443. On every `wrapt server up` and `wrapt server upgrade` the profile writes `caddy.env` next to `.env` with `WRAPT__HTTP__TRUSTED_PROXY_HOPS=1` (so each visitor is told apart by address, for the sign-in rate limits and lockout) and, with an `https` public URL, `WRAPT__HTTP__HSTS=true`. The server reads `caddy.env` before `extra.env`, so a value you put in `extra.env` wins; edits to `caddy.env` itself are lost. The saved `compose.selfhost.yaml` is never overwritten: a stack whose saved file predates `caddy.env` gets the settings after you move that file aside and run `wrapt server up`, which saves this release's file. Until then set the two settings in `extra.env` as for an own proxy.
2. **Your own reverse proxy.** Forward the app name to `127.0.0.1:8080` and the files name to `127.0.0.1:8090`, set the two URLs in `.env`, and run `wrapt server up --url https://<app domain>`. Also put `WRAPT__HTTP__TRUSTED_PROXY_HOPS=<number of proxies in front of the server, normally 1>` and `WRAPT__HTTP__HSTS=true` in `extra.env`. Wrong values let clients spoof their address, or make everyone share one rate-limit bucket, so that one visitor can lock sign-in for all. Two paths of the app name are WebSockets, which many proxies have to be told: `/api/v1/ws` (pages that update by themselves) and `/api/v1/terminal/console` (the terminal of a thread). Pass on `Upgrade`, `Connection`, `Origin` and the host name, and keep a quiet connection open for a minute or more. For nginx, beside your `location /`:

   ```nginx
   location ~ ^/api/v1/(ws|terminal/console)$ {
       proxy_pass http://127.0.0.1:8080;
       proxy_http_version 1.1;
       proxy_set_header Upgrade $http_upgrade;
       proxy_set_header Connection "upgrade";
       proxy_set_header Host $host;
       proxy_set_header X-Forwarded-For $remote_addr;
       proxy_read_timeout 120s;
   }
   ```

While the hop is trusted, keep `WRAPT_BIND` on loopback (the default): with the `caddy` profile the server port is still published on `WRAPT_BIND`, and a client that reaches it directly could forge `X-Forwarded-For`. When you take the `caddy` profile off, the next `wrapt server up` removes `caddy.env`, and the hop count goes with it. With your own proxy the settings live in `extra.env`: remove `WRAPT__HTTP__TRUSTED_PROXY_HOPS` there when the proxy goes, as nothing removes it for you.

The files origin must differ from the app origin. Only `https` origins (or `http` on `localhost`) are accepted by the server.

## Which runner? (ADR-0117)

A fresh instance has **no thread runner enabled**; `wrapt server up` never enables one. "Let agents work" above has the steps. An admin chooses a runner profile in the admin settings (or with `wrapt runner`). The first runner an admin enables becomes the default, unless somebody already chose one, or chose to have none. The runner that runs agents directly on the server's machine (host worktree) gives agents the server's own file access, so it is off by default, you turn it on knowingly and only on a personal machine, and it is never offered when the instance has more than one person. Prefer a container, VM or remote runner for anything shared.

The managed local runner (a host-worktree runner the server starts itself, switched on from the web) is not available when the server runs in Docker: the Docker image reports `server_in_container` and the switch is refused. It works only on a native single-person local install (public origin on loopback, server not running as root); see [dev-setup](dev-setup.md), "Local runner on the native dev server (OV2)".

## Environment check and AI accounts (ADR-0123)

The setup wizard's Runner step asks the server what this machine can do, through `GET /api/v1/admin/instance/environment`. Only an administrator can call it. It reports the operating system and architecture, whether the server runs in a container or as root, whether the address in use is loopback, which of `git`, `tmux`, `node`, `claude`, `codex`, `limactl` and `docker` are installed (with versions), whether the Docker daemon is reachable and whether it is a threads VM, whether the seat store and the integrations key are configured, the runner profiles, and the number of members. It replaces running `wrapt runner doctor` by hand.

The tool probes are run by the server with fixed arguments (never a shell), an environment cleared to `PATH` and `HOME`, a 3-second timeout and a small output limit. Their results are cached for 30 seconds.

The wizard's AI accounts step stores a Claude Code or Codex credential in the seat pool, which needs a seat key. `wrapt server up` and `wrapt server upgrade` generate it (`WRAPT__THREADS__SEAT_KEY` in `.env`) and keep it; a seat key you already set in `extra.env` is adopted, never replaced. There is nothing to generate by hand. Keep it with the other keys (see Backup): without it the stored credentials cannot be read.

For Claude Code, get the credential to paste with `claude setup-token` on any machine where you are signed in to Claude. For Codex, paste the contents of its `auth.json`.

## Status, logs

```sh
wrapt server status          # containers, readiness and the server version
wrapt server logs            # all services; add a service name, --follow, --tail 200
```

## Upgrade

First install the newest `wrapt`, with the same command as the first time. Then upgrade the server to the version of that `wrapt`:

```sh
curl -fsSL https://github.com/wrapt-sh/wrapt/releases/latest/download/install.sh | sh -s -- --cli
wrapt server upgrade
```

`--version <V>` names another version. A version older than the running one is refused. With the version that already runs, the command restarts the server and says that there was nothing newer.

Order, which is the contract: (1) a database dump into `~/.workplace/server/backups/wrapt-<UTC time>-v<old version>.dump` and, beside it, the cluster roles as `….globals.sql` (a `pg_dump` archive holds no roles; the upgrade stops here if either fails and keeps neither file; nothing else has changed); (2) pull the images of the new version, the web app's included; (3) add to `.env` what this release needs and the stack does not have yet, such as the two database-login passwords (see Database logins); (4) start Postgres and create or check the two logins; (5) record the version in `.env` and restart; (6) wait for readiness. The server migrates its database itself on start (`auto_migrate`, self-host profile only; one server per instance). Migrations only go forward, so **to go back you restore the dump**; an older server refuses a newer database.

Read the release notes first. Never skip a release marked "migration barrier": upgrade to it, run it, then continue.

**Rollback of an instance in local mode.** The previous version has no local sign-in, and the local owner has no password. Before rolling back, create your account in Wrapt (Settings, "Create your account"): it ends the no-account mode, revokes the `local` sessions and leaves a password the previous version accepts. Or restore the dump the upgrade made. An instance that never used the no-account mode rolls back as before.

**A stack with runner links** (`WRAPT_RUNNER_LINK_UPSTREAM` set in `.env`) also gets what this release's runner routes need, before the restart: a `WRAPT_RUNNER_PROXY_KEY` in `.env` (a valid key stays; it is never printed), `pairing.env` with the key's hash, and, when the saved Compose file lacks the keyed runner route, this release's Compose file (the old one is kept as `compose.selfhost.yaml.before-runner-proxy`; re-apply any hand edits). Each runner then gets its own claim, status and link limits. Running the upgrade again changes nothing more, and a stack without runner links is left as it is.

**If the upgrade fails**, the command says what runs now. The dump always stays.

- An image could not be downloaded: nothing has changed, and the old version keeps running.
- The database logins could not be created (step 4): the old version keeps running. Run the upgrade again.
- The new version does not come up (steps 5 and 6): the command prints the steps that restore the dump and start the old version. It does not roll back by itself.

## Database logins

The server does not run as the Postgres superuser (ADR-0003). The stack has two logins besides it, the names the chart and ADR-0003 use:

| Login | Rights | Used by |
|---|---|---|
| `harness_app` | `LOGIN` only; reaches a module's tables only inside a transaction that switches to that module's role | `WRAPT__DB__URL` of `server` and `migrate` |
| `harness_migrator` | `LOGIN CREATEROLE`, `CREATE` on the database and on schema `public`; owns every object | `WRAPT__MIGRATOR__URL` of `server` (start-up migration, partition jobs) and `migrate` |

Their passwords are `WRAPT_PG_APP_PASSWORD` and `WRAPT_PG_MIGRATOR_PASSWORD` in `.env`, generated once, kept, never printed. The superuser (`WRAPT_PG_USER`, `WRAPT_PG_PASSWORD`) is used only to create the logins (the `wrapt-pg-roles` script inside the `postgres` service) and by `pg_dump` in the upgrade and the backup; keep its password. A new install gets the logins on first boot (Compose by hand: fill the two passwords in `.env` before the first start). `wrapt server up` and `wrapt server upgrade` also run `wrapt-pg-roles provision` (sets the logins and grants, safe to repeat; it sets the passwords from `.env` again) and `wrapt-pg-roles verify` (both logins authenticate over the network, a wrong password is refused, neither is a superuser, the migrator can create) once Postgres is healthy.

**An existing instance keeps working unchanged until you run `wrapt server upgrade`.** `wrapt server up` never touches the saved Compose file of such an instance and adds no keys. The upgrade generates the two passwords, saves the old file as `compose.selfhost.yaml.before-roles` and writes this release's file in its place (if you edited the old file, apply your edits to the new one), recreates only the `postgres` container, creates and checks the logins, then restarts the server on them. Objects stay as they are: `harness_migrator` already owned them. If creating or checking the logins fails, the upgrade stops before the server restarts and prints the restore steps.

**Going back to the superuser.** Nothing is removed from the database. Copy `compose.selfhost.yaml.before-roles` over `compose.selfhost.yaml`, run `wrapt server up`; optionally, as the superuser, `ALTER ROLE harness_app NOLOGIN` and `ALTER ROLE harness_migrator NOLOGIN`.

**How many connections.** The server takes up to 44 connections, and every plugin that is a program of its own up to 8 more. The Postgres that Wrapt brings allows 300, with Docker and without. Postgres itself allows 100, so with your own Postgres set `max_connections` to 300. When no connection is free, a plugin does not start, and Admin → Plugins says so. `wrapt server upgrade` keeps a Compose file that already has the two logins: if yours has no `max_connections`, add `command: ["postgres", "-c", "max_connections=300"]` to the service `postgres` and run `wrapt server up`. That makes the container new and keeps the data.

## Backup

`wrapt server upgrade` backs up Postgres (dump and roles) only. Back up all three of these on your own schedule:

1. **The database.** From a shell with the Compose helper below:
   ```sh
   WP_COMPOSE="docker compose --project-directory $HOME/.workplace/server -f $HOME/.workplace/server/compose.selfhost.yaml --env-file $HOME/.workplace/server/.env"
   STAMP=$(date -u +%Y%m%dT%H%M%SZ)
   $WP_COMPOSE exec -T postgres sh -c 'pg_dump -U "$POSTGRES_USER" -d "$POSTGRES_DB" --format=custom' > wrapt-$STAMP.dump
   $WP_COMPOSE exec -T postgres sh -c 'pg_dumpall -U "$POSTGRES_USER" --globals-only' > wrapt-$STAMP.globals.sql
   ```
   Take both: the dump holds no roles, and the globals file holds the roles the restore needs.
2. **The files volume** (`workplace_files-data`): the uploaded files, the privacy ledger, the URL signing key and, in the folder `.console`, the authority for the terminals of threads. That folder has a private key, so keep the backup as safe as `.env`. Without the folder the server makes a new authority, and threads that run then get their terminal back at the next start of their machine.
   ```sh
   docker run --rm -v workplace_files-data:/data:ro -v "$PWD":/backup debian:trixie-slim tar -czf /backup/wrapt-files.tar.gz -C /data .
   ```
3. **`~/.workplace/server/.env`**, above all the privacy pepper and the feature keys (the integrations master key, the Threads seat key, the playback grant key, the ticket signing key and the move seal key). Without the original pepper the erasure ledger cannot be read; without the integrations master key and the seat key the stored credentials cannot be read. Keep all of them together, for the life of the instance. After a move (below), the moved instance's keys are sealed in the database under the seal key, so `.env` with the seal key must stay in the backup.

## Restore

Restore into a stopped server, into an **empty** database (a restore over the existing one can stop half way and leave a mix), keep the same `.env` (same pepper), stop at the first error, and replay the erasure ledger **before any traffic**, so people who asked to be erased do not come back (ADR-0019):

```sh
WP_COMPOSE="docker compose --project-directory $HOME/.workplace/server -f $HOME/.workplace/server/compose.selfhost.yaml --env-file $HOME/.workplace/server/.env"
$WP_COMPOSE stop server
$WP_COMPOSE up -d postgres
# an empty database
$WP_COMPOSE exec -T postgres sh -c 'dropdb -U "$POSTGRES_USER" --if-exists "$POSTGRES_DB"'
$WP_COMPOSE exec -T postgres sh -c 'createdb -U "$POSTGRES_USER" "$POSTGRES_DB"'
# the roles ("role already exists" messages are harmless on the same cluster)
$WP_COMPOSE exec -T postgres sh -c 'psql -U "$POSTGRES_USER" -d postgres -f -' < backups/wrapt-….globals.sql
# the data; stops on any error
$WP_COMPOSE exec -T postgres sh -c 'pg_restore -U "$POSTGRES_USER" -d "$POSTGRES_DB" --exit-on-error' < backups/wrapt-….dump
# the two logins: a new database lost the CREATE grants, and globals from before the logins restore both roles as NOLOGIN
$WP_COMPOSE exec -T postgres wrapt-pg-roles provision
$WP_COMPOSE exec -T postgres wrapt-pg-roles verify
# set WRAPT_VERSION in .env to the version the dump came from (or newer), then:
$WP_COMPOSE run --rm --no-deps server wrapt-server migrate      # only if the dump is older than the binary
$WP_COMPOSE run --rm --no-deps server wrapt-server privacy restore-tombstones
wrapt server up
```

Restore the files volume first when you are on a new machine (the reverse of the tar command above). `restore-tombstones` prints a report and exits non-zero when an erasure is unfinished; read `docs/dev-setup.md`, Privacy, and run it again as it says before you start `wrapt server up`.


**A move fallback restored by hand.** The old computer keeps a fallback for 30 days after a move (see "Move to another server"). If you restore it by hand instead of using `wrapt-server move reopen`, repeat every erasure that was made on the new server after the move, before any traffic. The fallback does not know about them (ADR-0019).

## A plugin was malicious

For the day when a publisher says that a version of a plugin did harm.

A plugin of the kind "program" runs with the rights of the Wrapt server. It could read and change everything that the server can, and the server's passwords and keys too. **Disabling or removing the plugin, a withdrawn version, an update of Wrapt and going back to an older version do not undo anything it did.** Go through all of this.

**1. Was it here?** Compare the version in the announcement with Admin → Plugins, and think of versions that you had in between. With Docker, this lists the versions that Wrapt installed, with their SHA-256. The server stays stopped for it:

```sh
WP_COMPOSE="docker compose --project-directory $HOME/.workplace/server -f $HOME/.workplace/server/compose.selfhost.yaml --env-file $HOME/.workplace/server/.env"
$WP_COMPOSE stop server && $WP_COMPOSE up -d postgres
$WP_COMPOSE exec -T postgres sh -c 'psql -U "$POSTGRES_USER" -d "$POSTGRES_DB" -c "SELECT plugin_id, version, sha256 FROM plugins.plugin_version"'
```

Without Docker, stop Wrapt first, then start only its database:

```sh
cd ~/.workplace/server-native
PG=/opt/homebrew/opt/postgresql@17/bin    # where your PostgreSQL 17 is
PORT=$(sed -n 's/.*"postgres": *\([0-9]*\).*/\1/p' ports.json)
LC_ALL=C $PG/pg_ctl -D pg -w -l logs/postgres.log -o "-p $PORT -c listen_addresses=127.0.0.1 -c unix_socket_directories=" start
PGPASSWORD=$(sed -n 's/^WRAPT_PG_PASSWORD=//p' server.env) $PG/psql -h 127.0.0.1 -p $PORT -U postgres -d workplace \
  -c 'SELECT plugin_id, version, sha256 FROM plugins.plugin_version'
$PG/pg_ctl -D pg -m fast stop
```

No hit is not a proof: the program could change the database, an installation that failed after the program had started may leave no line, and deleting a plugin's data deletes its lines. When the version was offered while you installed or updated, treat it as a hit.

**2. Stop Wrapt, not the plugin.** With Docker: `wrapt server down`. Without Docker: quit Wrapt, or press Ctrl-C in its window, and take the computer off the network. Do not use "Disable" or "Remove" for this: Wrapt starts the program of such a plugin again when it has to export, erase or clean up data. **Do not start Wrapt again with this data.** It would start the program.

**3. Keep a copy,** if somebody is to look into it: the volumes `workplace_postgres-data`, `workplace_files-data` and `workplace_plugins-data` (the `docker run … tar` command under Backup, once for each) and the folder `~/.workplace/server`. Without Docker, copy `~/.workplace/server-native`. Do not run anything from the copy.

**4. Start from something the program could not touch.**

- **With Docker:** a backup from **before** the version was installed, into new, empty volumes. `wrapt server down --delete-data` deletes the old ones. Then take the passwords and keys out of `.env` (step 5), run `wrapt server up`, which makes new ones, and go on with [Restore](#restore), with this new `.env`. The server's container has no access to the computer around it, so that can stay, unless it also runs agents (next point).
- **Computers that run agents:** the server starts work on them, so the program could too. Look for threads that nobody started, and set the computer up again when in doubt.
- **Without Docker:** the program had the rights of your user account. Treat the whole computer as read by others, and set it up again or go back to a backup of the computer from before.
- **Files in an S3 bucket** belong to this too: the server's key for it was readable.
- **Without a backup from before** there is no state you can trust. Set up a new Wrapt, and take over by hand only what you can check.

The programs of your plugins are not in the backup, and that is good: none of them comes back by itself. A plugin without its program says so in Admin → Plugins. After step 6, install the same version again with `wrapt plugin upgrade <id>@<version>`. Its data stays.

**5. Change every password and key that the server could read,** before the new Wrapt is on the network:

- In `.env` (without Docker `server.env`): the passwords of the database (`WRAPT_PG_…`) and the keys that the table under [Install and start](#install-and-start) names. Delete these lines, and the next start writes new ones. **Keep the privacy pepper** (`WRAPT__PRIVACY__PEPPER`): without it Wrapt does not know who asked to be erased. What was stored with the old keys, such as AI accounts and connections, can then not be read, and you enter it again.
- At the other services: AI accounts, GitHub, Google, Stripe, mail, the S3 bucket, the sign-in provider.
- Without Docker, everything that was on that computer: SSH keys, browser sessions, password files.
- In Wrapt, sign everybody out and end all access tokens and open invitations. The backup also brought the old password of the database back. Do both in the restored database, before the last line of Restore starts the server:

```sh
$WP_COMPOSE exec -T postgres sh -c 'psql -v ON_ERROR_STOP=1 -v new="$POSTGRES_PASSWORD" -U "$POSTGRES_USER" -d "$POSTGRES_DB"' <<'SQL'
ALTER ROLE CURRENT_USER PASSWORD :'new';
UPDATE identity.session SET revoked_at = now() WHERE revoked_at IS NULL;
UPDATE identity.pat SET revoked_at = now() WHERE revoked_at IS NULL;
UPDATE identity.agent_token SET revoked_at = now() WHERE revoked_at IS NULL;
UPDATE identity.service_account_token SET revoked_at = now() WHERE revoked_at IS NULL;
UPDATE identity.invite SET revoked_at = now(), revoke_reason = 'revoked' WHERE revoked_at IS NULL AND redeemed_at IS NULL;
SQL
```

After the start, pair the computers that run agents again. Whoever had a password in Wrapt sets a new one.

**6. Update Wrapt** to the version in the announcement before you install plugins again. What people entered after the backup is lost. Tell them, and tell those whose data the program could read.

## Move to another server

Settings → "Move Wrapt" moves this instance to another server in one guided run: the database, the files and the keys. People sign in at the new address afterwards. Only an admin can start it, and every step asks for a fresh sign-in (step-up).

**What the new server needs**
- A new instance, started with `wrapt server up` and not yet set up (no admin, no data). It prints a setup link, `https://server.example/setup#token=…`.
- The same Wrapt version or a newer one. An older target is refused. A target from December 14, 2026 on also refuses a source from before that date ("The server runs a newer Wrapt than this computer"): update this Wrapt first, because the move now proves the setup code to the new server.
- The same `files.bucket_prefix`. The Compose file fixes it, so a self-hosted target already matches. A different prefix is refused with the setting to change.
- `WRAPT__RELOCATION__SEAL_KEY` in its `.env`. `wrapt server up` and `wrapt server upgrade` generate it.

**What an admin does**
1. Open Settings → Move Wrapt and paste the setup link (or the address and the setup code).
2. Read the checks. The sign-in check lists every active person who could not sign in at the new address and what fixes it: turn password sign-in on, test a provider, or deactivate the person. The worktree check lists threads on this computer: end each one or leave it suspended. The key check confirms this computer can read its own encrypted data.
3. Choose "Move now". The page shows the six steps (freeze, export, upload, restore, verify, ready).
4. If a step fails, choose Retry (the new server's partial copy is emptied and the export runs again) or Cancel (this instance returns to normal and the new server is released). Both work until the switch.
5. At "ready", copy the one-time sign-in links for the people the check listed. They are valid for 24 hours and can be refreshed. The switch is refused when a listed person has less than 12 hours left on a link.
6. Choose "Switch". This instance shows "Moved to https://…" and refuses everything else. The new server starts serving.

**Create the server from Settings.** "Where should Wrapt go?" offers five choices. Each says "not set up" until the operator has set `[relocation.servers]` (`docs/dev-setup.md`).
- **DigitalOcean.** Wrapt creates a server (4 GB or more) through a DigitalOcean connection (the company's, or your own).
- **AWS.** Wrapt opens a filled-in CloudFormation quick-create link; you press Create. Wrapt holds no AWS keys.
- **Kubernetes.** One Helm line and a setup file (needs Kubernetes 1.33 or newer, because the web app is an image volume). The database runs in the cluster or is your own.
- **Own server.** One command to run on an Ubuntu 24.04 server, shown once.
- **Home network only.** For your own server at home; see below.

In each case Wrapt generates a move key, keeps it, and gives the new server only the hash of its public key; the new server is ready to be moved to without anyone reading a setup link. That hash is in the user data, the stack parameters, the setup file or the command, and anyone who reads it learns nothing useful: to move into the server, Wrapt signs the move's handshake with the key, which never leaves it. The new server's setup page does not accept the hash or anything made from it. The page shows the steps (creating, installing, waiting for DNS, waiting for HTTPS) and then connects the move by itself, except for a server on the home network, which waits for its fingerprint (below). A server Wrapt created on DigitalOcean can be destroyed from the page only before the move has started or after you cancel it; any other server is "released", and you delete it yourself.

**Kubernetes: runners that dial the server.** The chart's `runnerLinks` (on by default) lets paired runners dial the new server at its address. The Ingress then routes exactly three more paths on the app host (`pathType: Exact` each): `/api/internal/runner-link/v1`, and a new runner's claim and status calls, `/api/internal/runner-pairing/v1/claim` and `/api/internal/runner-pairing/v1/status`, to a Service of its own, `<release>-runner-link`, on the server's port 8081. No other internal path is routed, and the port is never exposed outside the cluster in any other way.
- **What the ingress controller must do:** pass an HTTP/1.1 upgrade (`Upgrade: wrapt-link`, not `websocket`) and keep the upgraded connection open while it carries traffic. The link sends a keepalive both ways every 20 seconds, so idle timeouts of 60 seconds or more are fine. ingress-nginx and Traefik pass upgrades with their defaults. A proxy that caps the total length of a connection makes runners reconnect each time.
- **`ingress.annotations` apply to this path too.** While `runnerLinks` is on, do not put a sign-in in front of the host (for example ingress-nginx `auth-url`, `auth-signin` or an OAuth2 proxy), because the runner has no browser session, and do not use ingress-nginx `use-regex` or `rewrite-target`, which turn every path of the host into a pattern.
- **Inside the cluster** other pods can reach port 8081 of the server pod directly (so can hosts outside it when the cluster's pod addresses are routable, as on some cloud networks). Every route there needs its own credentials: the runner link its pinned keys, the pairing routes a signature, the rest a sandbox or service-account token. To admit only your ingress controller, set `runnerLinkNetworkPolicy.enabled=true` and name the controller's pods in `runnerLinkNetworkPolicy.from` (for example a `namespaceSelector` for the `ingress-nginx` namespace, or an `ipBlock` for a load balancer that connects from its own addresses). The policy leaves the app and files ports open to every source; it takes effect only on a cluster that enforces NetworkPolicies, and the chart refuses to render it with an empty `from`.
- **`runnerLinkProxyPeers`** (default empty) lists the addresses (CIDRs) your proxy connects from, so the server can tell runners apart by the address the proxy reports. Put in it only addresses that no other client uses: a load balancer subnet that connects straight to the pods, or the nodes of an ingress controller on the host network. Every listed address is trusted to report the client's address on the three runner paths, so a wide range is a mistake; `/0` is refused. It is used only with `runnerLinks`. The NetworkPolicy above does not prove who a caller is, so it sets no trust. With the list empty (the usual in-cluster controller) the server cannot trust the proxy, and all runners share one limit per controller replica.
- Status calls sent over an established link share one loopback limit, so they are not separated per runner.
- With `--set runnerLinks=false` the chart renders as before, and runners cannot dial the server.

**The two host names and DNS.** The new server needs two names under your control, for example `wrapt.example` and `files.wrapt.example`: uploaded files must never be served from the app's origin (ADR-0014). Point both at the address the page shows. Wrapt checks the names (DigitalOcean) and waits until the new server answers over HTTPS. A name from `wrapt.sh` is not offered yet.

**Home network only.** Both addresses are private `https` addresses (for example `https://192.0.2.10` and a second host name or address for files). The server uses a certificate from Caddy's own local authority, so each browser must trust it once. Passkeys and Google sign-in need a public name and do not work there. The move accepts that certificate only for this choice and only for a private address.

Because anyone on that network who read the published hash could answer in the new server's place, the move connects to a home-network server only after you type the fingerprint it printed (ADR-0125, amendment 2026-12-18):
1. Run the command on the server. When it is ready, `wrapt server up` prints `fingerprint: XXXX-XXXX-XXXX` (twelve letters and digits) under "Wrapt is waiting for the computer that created it". `wrapt server status` prints it again while the server waits. Inside the container, `wrapt-server move fingerprint` prints the same line.
2. Read it there, on the server's own screen or terminal. Do not copy it from a page of the server: that page reaches you over the same network.
3. On the computer, Settings → Move Wrapt asks for it once the server answers. Type it (case, spaces and dashes do not matter) and choose Connect.
4. If it does not match, nothing is sent. Check what you typed. If it is the same, another machine is answering at that address: stop and check your network.

Each setup code gives the server a new fingerprint. A server that runs an earlier Wrapt cannot show one, and the computer does not connect to it: the page says the server runs an older Wrapt and the step fails. Update the server, then create it again from the page. A move to a home-network server that an earlier release already connected cannot start, retry or switch; cancel it and create the server again.

**Runners that follow.** Paired runners (ADR-0125 §4) switch to the new server by themselves, after the new server has confirmed the switch: the old server tells each runner the new address, the runner saves it and answers, and its suspended threads resume there. A runner that is too old is asked to update first. The old computer's fallback deletion, when you chose to keep no copy, waits until every runner has answered or until 24 hours after that confirmation, and never longer than 30 days after the switch. A move from a server to a computer lists runners that have no address Wrapt can reach (they need the relay, planned).

**The reconnect list.** On the new server, Settings → Move Wrapt lists what still holds the old address: each sign-in provider (use "Test" at the new address, or mark it fixed), and each integration whose callback or webhook must be registered again (the list names the path to register at the provider). The list is kept for 30 days after the switch.

**The way back.** To bring Wrapt back from a server to a computer: on a new local Wrapt that is still in setup, choose "Bring Wrapt back from a server" and copy its code. On the server, open Settings → Move Wrapt, choose to move to a computer, and paste the code (valid for 15 minutes, once). The computer opens the connection to the server, so it needs no address. Keep the computer on and the app open until the page says the switch is done, and for a while after it: the computer keeps the connection until the server records the move as settled.

**What pauses.** While the move runs, writes are refused ("Wrapt is moving"), threads are suspended, Loops are paused, and outbound sends are held. Reading and signing in still work.

**Plugins with a program of their own.** They move in the same version, with their data, their settings and what you approved. So does a plugin that you removed and did not purge, because its data moves too.

- The new server may be another kind of computer. Then Wrapt gets the package for it from the plugin's marketplace before anything stops. If the marketplace has none, the move does not start and names the plugin: update it to a version that has one, or purge it, which deletes its data.
- Every plugin must run on the old server when you start the move. Wrapt tries them all first and names one that does not run.
- The new server checks each package against the version you approved and starts each program once, before you switch. Until then the plugins do no work of their own there.
- After a cancel they work on the old server again at once, and nothing of them stays on the new one.

**Space.** The copy is made where the files are, on both servers. The new server then also needs room for the files themselves, the database and the plugins. Wrapt checks before the start that everything fits, and adds up what is on the same disk. It cannot see two things, so check them yourself: an object store such as S3, and the database of a server in Docker or with a Postgres of its own. The page says how much the database needs.

**What does not move.** Settings you made in `extra.env` (set them again on the new server), browser sessions (everyone signs in again), the local-disk signing key for file URLs, and the authority for the terminals of threads. The new server makes its own two. The bundle holds no cluster roles: the new server keeps its own database logins.

**Keys after a move.** The moved instance's keys travel in the bundle. The new server seals them in its database under its seal key. They replace the matching `.env` values, which are then unused. Keep the new server's `.env` with the seal key in the backup: without it the stored keys cannot be read.

**The fallback on the old computer.** The old computer keeps the bundle and its own data for 30 days as a backup, then deletes them and keeps only the "Moved to" marker. To delete earlier, run `wrapt-server move delete-fallback` on it. It refuses until the new server has confirmed the move, because until then the fallback may be the only copy; `--without-confirmation` deletes it anyway. Without a confirmation the fallback is still deleted after 30 days; the "Moved to" page says so and, from day 23, names `move reopen` and `move accept`.

**Host commands.** Use these only when the page cannot help.

| Where | Command | Use it when |
|---|---|---|
| New server | `wrapt-server move fingerprint` | You need the fingerprint of a home-network server that waits for its computer, and `wrapt server status` is not at hand. Prints `fingerprint: XXXX-XXXX-XXXX`; changes nothing |
| New server | `wrapt-server move discard` | A move was abandoned and the page cannot release the fenced copy (for example the old computer is gone). Refused after the new server started serving |
| New server | `wrapt-server move accept` | The new server is ready and fenced, but the old computer deleted its fallback before the switch reached it. It asks the old computer's address whether it moved here; add `--source-gone` only when that computer is destroyed |
| Old computer | `wrapt-server move reopen` | You want this instance back after a move. It replays its own erasure ledger first. It is refused when the new server may have erased someone. Add `--target-never-served` only when the new server was destroyed before it served anyone: it relies on your word, and it is recorded in the audit log |
| Old computer | `wrapt-server move delete-fallback` | You want the fallback gone before 30 days. Refused until the new server has confirmed the move, unless you add `--without-confirmation` |


## Make a paired machine Wrapt's home

A machine that is already paired as a runner (Ubuntu 24.04 with Docker) can become the home of Wrapt, and its runner keeps working. The move goes over the machine's runner link, so no one types a command on it.

**What the admin does.** Open Settings → Move Wrapt → A paired machine, pick the machine, check the fingerprint it shows, choose the address (your own domain, or home network only), and confirm with a fresh sign-in. Wrapt shows the steps: checking the machine, downloading Wrapt, starting Wrapt, opening port 443, waiting for the address to answer, ready to receive. Then the usual move steps run.

**The machine must have been set up with `--home`.** The runner install command adds `--home` (Docker runners on Linux only) when Wrapt renders it for a machine you control and in the DigitalOcean cloud-init. A machine installed without it, or installed by an older installer, shows "Update this runner": run the install command again. The desktop app's runner, Kubernetes runners, Macs and runner servers created on AWS cannot be a home yet.

**What runs as root.** `--home` installs a small root helper next to the runner: `wrapt-home.path` and `wrapt-home.service` (it runs when the runner agent leaves a request in `/var/lib/wrapt-runner/home-request/`, and once at boot), `/var/lib/wrapt-home` for its records and the stack, and `/etc/wrapt/home.conf` with the two image repositories it accepts (`server_image_repository=`, `web_image_repository=`; defaults `ghcr.io/wrapt-sh/wrapt` and `ghcr.io/wrapt-sh/wrapt-web`). The helper acts only on a grant signed by Wrapt for this machine's fingerprint, valid for 10 minutes and usable once. It pulls the two images by digest, takes the `wrapt` program from the server image, and runs `wrapt server up --project wrapt-home` with `--runner-links`. It never touches the runner's unit, state, `daemon.json`, images or volumes, and never a `workplace` stack on the machine.

**Ports and firewall.** The machine needs ports 80, 443, 8080 and 8090 free, and Docker using the containerd image store (the installer never switches it). When `ufw` is active, the helper opens 443 only. For a DigitalOcean server that Wrapt created, Wrapt adds TCP 443 to its cloud firewall (the runner port 8097 stays). Elsewhere, open 443 yourself. Wrapt must be able to reach the address you chose.

**If it fails.** The page shows the machine's reason in plain words. The runner stays paired and working, and this Wrapt is unchanged. Choose "Try again" (a new sign-in, a new grant) or "Start over" (removes what was installed). A failure removes only the stack this install created. When a failed install is let go while its machine cannot be reached, the machine stays protected, and Wrapt asks it to remove that install as soon as it answers again; the protection then ends by itself. If the machine refuses, it stays protected. While a machine is a home, "Destroy server" and unpairing it are refused ("This server runs Wrapt. Move Wrapt elsewhere first."). A machine that holds a stack the install did not create answers "already installed".

After the cutover, that machine's own runner dials the Wrapt on the same machine (loopback) and its suspended threads resume; other runners follow as in "Move to another server".

**Moving Wrapt away from that machine later.** Moving again (to a server, another paired machine or back to a computer) works as any move. The machine stays reserved as Wrapt's home until the move is final: while the move can still be cancelled, "Destroy server" and unpairing it are refused on both sides. Once the new Wrapt has taken over (the commit), it frees the old machine by itself at its first start: its runner no longer shows "This machine", and the admin can destroy or unpair it. Wrapt frees only the machine it left, never the machine it now runs on, and a machine promoted later keeps its own protection. What stays on the old machine is the moved Wrapt: it shows "Moved to …" at its old address, keeps the copy you chose to keep and deletes it within 30 days, as in "Move to another server". Its 443 rule (a DigitalOcean server Wrapt created) stays open for that page and goes with the server. Destroying the old machine before the 30 days end also deletes that copy; after the move it is only a backup of the day of the move.

**Promoting the same machine again.** Once the moved Wrapt on that machine has told the machine's own runner where Wrapt went (it does so only after the move is final), the machine shows as available again under Settings → Move Wrapt → A paired machine. The install then replaces what is left of the old Wrapt there: while "Checking the machine" it takes the moved Wrapt down, with its "Moved to …" page and the copy it kept, and then installs as usual. That copy is a backup of the day of the earlier move, older than the Wrapt you are moving now, and this move keeps its own copy where Wrapt runs today. Until the machine's runner has followed the move, the machine keeps everything and refuses the install ("Something already listens on a port Wrapt needs" or "already installed"). A machine whose runner followed the move away before it was updated keeps refusing. The machine's records of earlier installs stay, so an old request can never be replayed.

**A machine whose pairing ended.** A pairing ends while the machine is reserved only when the same machine is paired again onto its profile (for example after `wrapt-sandbox runner pair --reset` on it); the old pairing is then replaced. Unpairing and "Destroy server" stay refused, and "Start over" (or releasing the server row) frees the reservation without contacting the machine, because no request can reach it through an ended pairing. A server row that was already released is freed by Wrapt within seconds. Each of these is in the audit log (`threads.runner_home_cleared`, and `threads.runner_home_left` for a move away). Wrapt cannot remove what the install left on that machine; the machine itself then refuses another install. For a DigitalOcean server Wrapt created, the 443 rule is closed when nothing else on that server needs it: while the machine is paired again (or another install holds it), the rule stays.

**Several Wrapt processes.** A machine's runner link lives in one Wrapt process. When the process that answers the admin's browser is not that one, the machine shows "This machine is connected to another Wrapt process" and cannot be picked from there: the check needs the machine's live answer. Installing, the move itself and removals run in the process that holds the link. "Start over" from another process shows the removal in progress until the process that holds the link has taken the install off the machine.

## Stop and remove

```sh
wrapt server down                # stops and removes the containers; data stays in the volumes
wrapt server down --delete-data  # also deletes the volumes: asks you to type "wrapt" (or pass --yes)
```

`down` never deletes `backups/`, `.env` or the Compose file.

## Settings reference

Every variable of `.env` is documented in `.env.selfhost.example` (the repository file; `wrapt` carries the same text). Server settings not in `.env` go in `extra.env`.

## What the server contacts by itself

Wrapt sends no usage data, and the server does not look for new versions of itself. Without being asked, and before you connect anything, it contacts one place:

| What | When | What the other side sees | How to switch it off |
|---|---|---|---|
| The list of Wrapt's marketplace, `https://github.com/wrapt-sh/marketplace`, read with `git`. Also the list of each marketplace that you add | Once a day, an hour after a failure, and when you choose _Refresh_ | Your server's address and that it runs `git`. Nothing about your Wrapt, its version or its plugins | `WRAPT_PLUGINS_CHECK_UPDATES=false` in `extra.env` (without Docker in the environment of `wrapt server run`) **before the first start**. Later: Admin → System, the setting `plugins.check_updates`, which wins over the variable |

Nothing is installed by this: Admin → Plugins says that there is a newer version, and an administrator installs it. _Refresh_ works with the check switched off too.

What you set up is used from then on, also at times when nobody clicks:

- AI accounts: a check every five minutes that the account still works.
- Connected services (GitHub, Google and others): new data, and new access before the old one ends.
- Sign-in with Google or another provider, mail, notifications in the browser (through the push service of that browser), files in an S3 bucket.
- Runners and cloud servers that you added. Agents contact their makers and whatever their work needs; a project's settings say what they may reach.
- With the `caddy` profile: Let's Encrypt, for the certificates.

Without Docker, the server also installs the agents' command line tools from npm after the first start and after an update, and asks them every six hours which models they have. They may contact their makers for it.

## Without Docker (binary mode)

`wrapt server run --no-docker` runs the server on native binaries beside a private PostgreSQL 17 server, with no container. It is what the desktop app runs for "Start" (ADR-0116 "OV3 as built"); you can also run it by hand. It stays in the foreground until you stop it. macOS and Linux only.

```sh
wrapt server run --no-docker
```

- **PostgreSQL 17 is a separate install.** Nothing is embedded. The command looks for the programs (`postgres`, `initdb`, `pg_ctl`, `pg_isready`, `pg_dump`, `psql`) in this order: `--pg-bin-dir`, `$WRAPT_PG_BIN_DIR`, Homebrew (`postgresql@17`), Postgres.app, `/usr/lib/postgresql/17/bin` (Debian and Ubuntu), `/usr/pgsql-17/bin` (RHEL), then `PATH`. A directory counts only for major version 17. With none it stops with `postgres_missing` and lists where it looked.
- **The binaries.** It needs `wrapt-server`, `config/` and `dist/` beside the `wrapt` command, as in the release archive; `--bin-dir` names another directory. `wrapt-gateway`, which is in the same archive, serves the terminal of threads; without it they have only the chat.
- **The home** is `~/.workplace/server-native` (`--home` changes it), mode 0700: `pg/` (the data directory), `files/`, `plugins/`, `runner/`, `backups/`, `logs/` (`postgres.log`, `server.log`), `server.env` (mode 0600, the generated secrets, never overwritten) and `ports.json`. It is separate from the Docker mode's `~/.workplace/server`.
- **Loopback only.** Every listener is on `127.0.0.1`, and the address is `http://127.0.0.1:<port>`. There is no way to bind another address; to serve other people use the Docker mode with HTTPS (above).
- **Ports are fixed at the first start.** The app port is 7300, or the next free one up to 7399; the other listeners and PostgreSQL get free ports. They are written to `ports.json` and never change, because sessions, tokens and passkeys are bound to the address. If a saved port is taken later, the command stops with `port_in_use` and names it.
- **One at a time.** A second `run` on the same home stops with `already_running` when the first one answers at its address. When the first one is stopping, or does not answer yet, the second waits up to 60 s for it (it prints `waiting`), then starts; if the first still holds the home after that, the second stops with `already_running`.
- **Upgrade.** When the version differs from the last start, the command first writes `backups/<old version>-<time>.dump` (`pg_dump -Fc`). If that fails it stops with `backup_failed` and changes nothing. The server migrates its database itself, and an older binary refuses a newer database; to go back, restore the dump.
- **Agent tools.** After the server is ready, the command installs the agent command line tools into `<home>/tools` with the bundled toolchain, when it has one. A failure never stops the server.
- **For tools:** `--json` prints one JSON object per line: `starting`, `waiting` (another `run` holds the home; with `home` and `seconds`), `postgres_starting`, `postgres_ready`, `backing_up`, `migrating`, `ready` (with `url` and `version`), `tools_installing`, `tools_ready`, `tools_failed`, `stopping`, `stopped` and `failed` (with `code` and `message`, and `port` or `found` for `port_in_use` and `postgres_wrong_version`). The other failure codes are `init_failed`, `postgres_failed`, `server_failed` and `not_ready`. The command has no restart policy; the desktop app owns it.
- **Stopping.** Press Ctrl-C or send SIGTERM. The command stops the server, then PostgreSQL, and exits 0. Data stays in the home; to remove everything, delete the home after the command has stopped. With `--stop-with-parent <pid>` it also stops this way once its parent is no longer that process, for example because the program that started it exited (the desktop app passes its own pid).

## Optional services

- **Garage (S3-compatible files) for a new instance:** `wrapt server up --with-garage`. It starts a single-node Garage (`dxflrs/garage:v2.4.1`) next to the server, generates its keys into `.env` (never defaults), sets `WRAPT_FILES_BACKEND=s3` and adds `garage` to `COMPOSE_PROFILES`, and writes `garage.env` (mode 0600, rewritten on every `up`) with the server's S3 settings. The server creates its buckets itself. Files are then served from Garage's S3 port, `http://localhost:3900` by default (`WRAPT_GARAGE_URL`, `WRAPT_GARAGE_PORT` in `.env`); behind the `caddy` profile set `WRAPT_GARAGE_URL` to the https files host name and `wrapt` points Caddy's files host at Garage. The flag is for a new stack: an existing local-disk instance is refused, because its files and erasure ledger would stay behind on the disk volume. Back up the `garage-meta` and `garage-data` volumes with the files. `wrapt server down --delete-data` removes them.
- **Your own S3 store instead of local-disk files:** set `WRAPT_FILES_BACKEND=s3` in `.env` and the `WRAPT__FILES__S3__*` settings (endpoint, region, access keys) in `extra.env`, pointed at your own store, and create the buckets (`<prefix>-files`, `-media`, `-llm-logs` and the privacy buckets) or set `WRAPT__FILES__CREATE_BUCKETS=true` in `extra.env`. The backend goes in `.env` because the Compose file sets `WRAPT__FILES__BACKEND` from it in its `environment:` block, and a variable set in that block cannot be overridden from `extra.env`.

## Continuous check

The `selfhost-boot` workflow builds the images from a pull request, boots this stack on a runner with Docker's containerd image store, completes the first-admin setup, makes a loop and a thread, uploads and reads back a file (local disk, and with the Garage profile), checks what Caddy passes on (`dev/selfhost-caddy-check.sh`) and whether the terminal of threads answers (`dev/selfhost-terminal-check.sh`), runs `wrapt server status` and removes everything. It also upgrades a server of the newest release to the pull request's build (`dev/upgrade-check.sh`), and looks into the images for parts of plugins. It runs when the stack's files or a migration change, and on demand. `dev/selfhost-boot-check.sh` is the script it runs; you can point it at your own instance.
