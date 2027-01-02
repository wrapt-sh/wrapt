# Development setup

How to build, check and run Wrapt from source. The guide is written on a Mac; the server, the web app and the tests also run on Linux.

## Run the app

The fastest way to run Wrapt: Postgres runs in Compose, the server and the worker run natively in one process, and the SPA runs on Vite. Everything stays on `localhost`.

**Once:** install the tools in section 1, copy `.env.example` to `.env` and replace the placeholders (section 2), and run `pnpm install` in the repository root.

### Native (recommended)

Terminal 1, in the repository root:

```sh
dev/run-app.sh
```

The script runs these three commands, which you can also run by hand:

```sh
docker compose --profile core up -d --wait               # Postgres, Garage, Mailpit
cargo run -p wrapt-server -- migrate                  # migrations, grants, job schedules (safe to repeat)
cargo run -p wrapt-server -- serve --with-worker      # API on http://127.0.0.1:8080, worker in the same process
```

The first build takes several minutes. The server reads `config/development.toml` and your `.env`; it derives the database URL from the `WRAPT_PG_*` values, so nothing else needs setting. Stop it with Ctrl-C.

Terminal 2:

```sh
pnpm --filter web dev
```

Open <http://localhost:5173>. Without a session the app sends you to the sign-in page. There is no shortcut sign-in: you sign in the way a person does.

- **Fresh database:** the first visit goes through the real setup flow (the one-time link `serve` prints, see "First admin and recovery"); you create the first admin and a password.
- **Existing database** whose password you do not know: open the app, choose **Forgot your password?**, enter your email, open the message in Mailpit at <http://localhost:8025> and set a password with the link. Then sign in with email and password. Password sign-in is on in `config/development.toml` (`[identity.password] enabled = true`). With no SPA shell (`[web].dir` unset) the server-rendered `/auth/login` page has the same "Forgot your password?" form.

Tests do not use this path by hand: they load the fictional people in `fixtures/people.json` (Maya Lind, admin, and Tom Becker, member, `.example` emails, a committed test password each) with `wrapt-server fixtures load fixtures/people.json`. The loader runs only in `development` or `test`, and the command refuses the shared database `harness` unless `WRAPT_FIXTURES_ALLOW_DEFAULT_DB=1` (set by `dev/e2e.sh` for the disposable CI database). Rust tests call the test kit's `load_fixture_people` and `sign_in` (an in-process session through `Identity::start_session`); e2e and the smoke script sign in through the real login page and `POST /auth/password/sign-in`.

For the fictional demo data (about 15 tasks, `T-1` onwards, and a few notes) seed once, after `migrate`: `WRAPT_FIXTURES_ALLOW_DEFAULT_DB=1 cargo run -p wrapt-server -- seed` (idempotent; development only; without the variable the command refuses the default database `harness`, so that sample data never lands in a database you use by accident; it first loads the fixture people, so Maya and Tom exist with their fixture passwords). `dev/run-app.sh` does not seed.

Check the backend from a terminal at any time (with another web port, set `WRAPT_APP_ORIGIN`); it signs in as a fixture person through `POST /auth/password/sign-in` (load the fixtures first) and prints three `ok:` lines:

```sh
dev/smoke-signin.sh                          # against the server
dev/smoke-signin.sh http://localhost:5173    # through the Vite proxy
```

### In Compose (the container topology)

```sh
docker compose --profile core --profile app up -d --build --wait
pnpm --filter web dev
```

- `migrate` runs once (`wrapt-server migrate`) after Postgres is healthy; `server` and `worker` start only when it succeeded. The server publishes `127.0.0.1:8080` (`WRAPT_API_PORT` in `.env`).
- The first image build takes about nine minutes; later builds reuse the build cache. Rebuild after a code change with the same command.
- Logs: `docker compose --profile app logs -f server worker`. Stop: `docker compose --profile app down` (the `core` stack and its data stay).
- Do not run this and the native server at the same time: both listen on 8080.

### Without a backend

`pnpm dev:mock` runs the SPA alone: MSW answers every API call in the browser, and a mock sign-in page (an email and password form answered by a mocked `POST /auth/password/sign-in`) signs in the fixture people Maya Lind, Tom Becker and Gwen Hart (guest). Use it for UI work; nothing reaches a database.

### Files (uploads and downloads)

- **Configuration.** Nothing to add: with `WRAPT_S3_ACCESS_KEY` and `WRAPT_S3_SECRET_KEY` in `.env`, the app derives `[files.s3]` (endpoint and presigned-URL host `http://127.0.0.1:${WRAPT_S3_PORT:-3900}`, region `garage`, path style) and `config/development.toml` sets `[files] bucket_prefix = "harness-dev"` and `create_buckets = true`, so the server and the worker create the bucket `harness-dev-files` at start, with CORS for the app origin and lifecycle rules. Without the keys, or when Garage is down at start, the app runs and every files call answers `503` (one log line says why; restart after starting Garage). The Compose `app` profile passes the same values with the endpoint `http://garage:3900`.
- **Try it** from a signed-in browser session (for example the devtools console; unsafe requests need the session's CSRF token from `/api/v1/bootstrap`): `POST /api/v1/files/uploads` with `{"filename":"note.txt","content_type":"text/plain","size":5,"purpose":"attachment","owner_ref":"T-1"}`, `PUT` the five bytes to `parts[0].url`, `POST /api/v1/files/uploads/{upload_id}:complete` with `{}`, then `GET /api/v1/files/{id}` and `GET /api/v1/files/{id}/content` (a `302` to Garage). Only modules that register an attachment policy (Tasks does) accept files.
- **Local-disk files (OS3c).** Without S3, set `WRAPT__FILES__BACKEND=local`, `WRAPT__FILES__LOCAL__DIR=<directory>` and, if the defaults do not fit, `WRAPT__FILES__LOCAL__BLOB_LISTEN` (default `127.0.0.1:8090`) and `WRAPT__FILES__LOCAL__BLOB_ORIGIN` (default `http://127.0.0.1:8090`, must differ from the app origin). Blobs are served by that second listener through signed, expiring URLs with no cookies. The signing key is created at `<dir>/.signing-key`. Behind a proxy give the blob listener its own host name. The SPA's CSP must admit the blob origin (OS3b).
- **Housekeeping.** The worker's `files.sweep` job (every 10 minutes) expires uploads that were never completed (after 24 hours) and deletes the store keys the service no longer needs.

### The Notes collaboration socket (`/api/v1/collab`)

- **Who serves it.** Every server process (`serve` and `serve --with-worker`) competes for the collaboration leader lock (ADR-0032 as implemented); the holder serves `/api/v1/collab` and hosts the open documents, others answer the upgrade with `503` and `Retry-After`. In development the single `serve --with-worker` process leads within about 2 s of starting. A worker-only process never leads; server-side operations from it (and from any non-leader) go through the `notes.doc_request` queue.
- **Protocol (the contract WK2b's `WraptYProvider` implements).** One WebSocket per tab, same origin, authenticated by the session cookie like `/api/v1/ws`. Binary frames only (a text frame closes with 1003): `kind: u8 | note: 16 bytes (the UUID's bytes) | payload`, with kind 0 = sync (one y-protocols sync message after the outer type: `varUint(0 Step1 | 1 Step2 | 2 Update)` + `varUint8Array(data)`), 1 = awareness (`encodeAwarenessUpdate` bytes), 2 = control (UTF-8 JSON with `t`; nil UUID when it concerns no note).
  - Client → server: `{"t":"join"}`, `{"t":"leave"}` (at most 64 joined notes per socket).
  - Server → client: `{"t":"joined","role":…,"read_only":bool,"doc_version":n}` (again after any role change), `{"t":"persisted","upto":n}` (the client's Update/SyncStep2 frames for that note, counted from 1 after each `join`; the `joined` re-sent after a role change keeps the count, are saved up to `n`: show "Saved" when `upto` reaches the last count), `{"t":"read_only","reason":"role|too_large|disabled"}`, `{"t":"warning","reason":"large"}`, `{"t":"closed","reason":"not_found|removed|trashed|disabled|capacity|resync"}` (rejoin after a backoff for `resync` and `capacity`), `{"t":"error","code":"not_joined|bad_control|too_many_notes|…"}` (informational).
  - Join: `join` → `joined` → server SyncStep1 and current awareness → client SyncStep2 and its own SyncStep1 → server SyncStep2 (synced). Then Update frames both ways. A read-only session's sync frames are dropped.
  - Limits: Update frames ≤ 2 MB (the first SyncStep2 after a join ≤ 20 MB); documents warn at 5 MB and turn read-only at 20 MB; ≤ 60 sync and ≤ 10 awareness messages per second (sync over the rate is back-pressured, never dropped); awareness states ≤ 8 KB whose `user.id` is the session user.
  - Close codes: 4401 (authentication ended), 4008 (slow consumer: more than 2,000 frames or 16 MiB queued), 1013 (temporarily unavailable), 1012 (leader change or drain), 1008 (policy), 1003 (text frame), 1001 (idle 45 s; the server pings every 30 s). Reconnect with backoff and rejoin every note; the resync re-sends anything unsaved.

### First admin and recovery (OS6c)

A fresh database is in setup state; an existing one never is, and `seed` completes it (through the fixture loader). `serve` prints a one-time setup link on stderr (24 hours, single use, the token only in the URL fragment). Open it, create the first admin, and finish from the admin Home.

```sh
cargo run -p wrapt-server -- setup-token [--rotate]        # a new link; refuses once an admin exists
cargo run -p wrapt-server -- admin create --email maya@wrapt.example [--name "Maya Lind"] [--force-additional] [--complete-setup] [--enable-password]
cargo run -p wrapt-server -- admin reset-password --email maya@wrapt.example [--enable-password]
```

`admin create` and `reset-password` print a one-day link to choose a password; with password sign-in off they need `--enable-password`. Each writes an `admin_cli.*` audit event with actor `host`.

### The `wrapt` CLI

The agent-facing CLI (ADR-0012) runs against the same server. With the server and Vite running as above:

```sh
cargo run -p wrapt-cli -- login                    # opens http://localhost:5173/auth/cli/authorize in your browser
cargo run -p wrapt-cli -- api GET /api/v1/me       # any REST endpoint; JSON on stdout, errors as JSON on stderr
cargo run -p wrapt-cli -- auth status              # which server, and whether a token is stored (never the token)
```

- `login` reads the server's `/.well-known/oauth-authorization-server`, opens the sign-in page on the public origin (`http://localhost:5173`), and after you approve stores a 90-day `cli` token in the macOS keychain (service `wrapt`, one entry per server). The approval needs a sign-in within the last 15 minutes; with a password session, signing in again is enough. `--no-browser` prints the URL instead.
- The server is `http://127.0.0.1:8080` unless `--server` or `WRAPT_URL` says otherwise; `WRAPT_TOKEN` overrides the keychain (a token from Settings › Tokens works too).
- `whoami`, `get <REF>`, `refs resolve <REF>`, `links <REF>` and `tools list|call` use the MCP gateway at `POST /mcp`. A journey that needs no browser: create a token in Settings › Tokens, then

  ```sh
  export WRAPT_TOKEN=<the token>                    # never commit or paste it anywhere else
  cargo run -p wrapt-cli -- whoami                  # Maya Lind, admin
  cargo run -p wrapt-cli -- tools list              # wrapt_get, wrapt_whoami, internet_fetch, links_list, search_query
  cargo run -p wrapt-cli -- get T-1                 # a task, if the token's scope names tasks
  ```

  `wrapt login` followed by `wrapt whoami` does the same with the browser sign-in instead of a pasted token.
- Any MCP client can use the gateway with a token: `POST http://127.0.0.1:8080/mcp` (Streamable HTTP, stateless, `Authorization: Bearer <token>`, `Accept: application/json, text/event-stream`). Only the platform tools exist in Phase 0. The gateway accepts the `Host` of the app origin and of the listen address only (DNS-rebinding protection).
- **Sandbox listener (optional).** Agent tokens (`hrn_agt_`) work only on a second listener, which is off unless `WRAPT__SERVER__SANDBOX_LISTEN=127.0.0.1:8081` (loopback, and not the main port) is set; it serves `POST /mcp` and the internal API (empty in Phase 0). Threads and loops (Phase 2) issue those tokens; nothing in Phase 0 needs the listener.
- `--format table|json|ndjson` (default: a table on a terminal, JSON otherwise). Exit codes: 0 ok, 2 usage, 3 auth, 4 not found, 5 forbidden, 6 conflict, 7 rate limited, 1 other.

### The sandbox egress tier (AG3)

> **As built (AG6c):** thread dev machines have internet through the VM's NAT and agents run without proxy variables (ADR-0092). This section is optional, for AG3's own tests and possible production use; the tier is not in the thread path.

`wrapt-egress` (ADR-0055) is AG3's CONNECT/HTTP proxy: it allows only the sandbox's effective policy and provides an `mcp.` route that injects the agent token, and one route per configured name that injects a credential of the thread. For optional AG3-only use in the threads VM, see section 9. To build and start it on the Mac against a local server:

```sh
# 1. The server with its sandbox listener (loopback):
WRAPT__SERVER__SANDBOX_LISTEN=127.0.0.1:8081 dev/run-app.sh
# 2. A service account for the egress tier (the token is printed once; keep it out of git):
cargo run -p wrapt-server -- service-accounts create --name wrapt-egress --scope sandbox:admin
# 3. Restart the server with that account's id listed: only a listed account reaches the egress
#    tier's routes (runner and gateway accounts hold sandbox:admin too and are refused there):
WRAPT__SERVER__SANDBOX_LISTEN=127.0.0.1:8081 WRAPT__SANDBOX__EGRESS_ACCOUNTS=<id> dev/run-app.sh
# 4. The egress tier:
docker build -f dev/egress.Dockerfile -t wrapt-egress:dev .
WRAPT_CONFIG_DIR=crates/sandbox/egress/config WRAPT__EGRESS__CORE_URL=http://127.0.0.1:8081 \
WRAPT__EGRESS__SERVICE_TOKEN=<token> \
WRAPT__EGRESS__DOMAIN=sb.wrapt.example cargo run -p wrapt-egress
```

- Configuration: `crates/sandbox/egress/config/default.toml`, overridden by `WRAPT__EGRESS__<KEY>` (`CORE_URL`, `SERVICE_TOKEN`, `DOMAIN` required; `PROXY_LISTEN` (`0.0.0.0:3128`), `INJECT_LISTEN` (`0.0.0.0:80`; the image uses `8080`), poll intervals, the directory poll capped at 5 s, the session poll at 30 s).
- Without a Threads or Loops `EgressDirectory` in the server (AG6, AG7) the directory is empty and every connection is refused: the tier fails closed.
- A named route is a `[egress.routes.<name>]` section with a `base_url`. Its credential is not in the configuration: a thread gets the one its owner connected.
- Tests need nothing running: `cargo nextest run -p wrapt-egress-api -p wrapt-egress` (fake core and fake upstreams on loopback).

### Threads in development (AG6a)

AG6a is the Threads backend: lifecycle, REST, the seat pool, grants, chat and approvals, context, the kill switch, the Inbox, MCP tools, search, PR links, the CLI and the internal sandbox API. AG6c adds the sandbox side (control loop, threadd and drivers); run it as described below to start real thread machines. Thread machines are regular dev machines with internet access, so none of this needs the egress tier. Values below are fictional.

1. **Static configuration** (git-ignored `.env`, never committed):
   - `WRAPT__THREADS__SEAT_KEY`: 32 random bytes as base64 (`openssl rand -base64 32`). It encrypts the subscription-seat credentials at rest; without it Threads cannot store a seat.
   - `WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS`: the **names** of the service accounts allowed to call the internal sandbox API, comma-separated (for example `wrapt-control-plane`). Empty: every internal route answers 403.
   - `WRAPT__THREADS__REPOS`: the repositories a thread may work on, `owner/name`, comma-separated (for example `acme/shop-api,acme/shop-web`).
   - Optional: `WRAPT__THREADS__SEAT_PROBE__ANTHROPIC` and `WRAPT__THREADS__SEAT_PROBE__OPENAI`, the base URLs the seat probe calls (defaults are the providers' own; `https`, or `http` for loopback). `WRAPT__THREADS__SEAT_PROBE__CHATGPT` (default `https://chatgpt.com/backend-api`) is where a Codex login made with a ChatGPT account is checked (`{base}/wham/usage`, ADR-0054 amendment 2026-12-09), same rule.
   - Optional: `WRAPT__LOOPS__SANDBOX_RUNS_ENABLED` is on by default, so `sandbox` loops run on Threads. `false` turns them off: publish and run are refused "Sandbox loop runs are switched off ([loops] sandbox_runs_enabled)".
2. **Start the server with the sandbox listener**, then create the control-plane service account (the token is printed once; keep it out of git):

```sh
WRAPT__SERVER__SANDBOX_LISTEN=127.0.0.1:8081 dev/run-app.sh
cargo run -p wrapt-server -- service-accounts create --name wrapt-control-plane --scope sandbox:admin
```

3. **Add the development seats** as an admin (the SPA's pool screen, or the REST routes; the CLI covers the same): `POST /api/v1/threads/pool/buckets {"label": "dev-claude", "provider": "anthropic", "sharing": "org_seat", "holder_id": "<user id>", "slots": 2}`, then `POST /api/v1/threads/pool/buckets/{id}/credential {"credential_type": "claude_oauth_token", "secret": "..."}` (or `codex_auth_json` with the text of a Codex `auth.json`; the secret is write-only and never printed), then `POST .../{id}:check`. For OpenCode threads (ADR-0118 OS5c-1) add an API-key account instead: `"provider": "anthropic_api"` with `{"credential_type": "anthropic_api_key", "secret": "sk-ant-api03-..."}`, or `"openai_api"` with `openai_api_key`; it is billed per use, and an OpenCode thread leases the account of its model's vendor. Pooled seats need a recorded acceptance (`POST /api/v1/threads/pool/pooled-acceptance`, step-up).
4. **Settings bootstrap.** The defaults (`threads.max_running = 60`, `threads.loop_reserved = 10`) do not fit three machines. Set the reservation first, then the cap, through `PATCH /api/v1/admin/settings/{key}` (merge patch of `value`): `threads.loop_reserved = 0`, then `threads.max_running = 3`. Other settings: `threads.enabled`, `threads.idle_suspend_minutes` (30), `threads.codex_enabled` (true since AG6c's entry gate passes; an admin can switch it off), `threads.opencode_enabled` (true; OpenCode needs an API-key account to run).
5. **Core tests.** `crates/apps/app/tests/threads/threads_internal.rs` and the end-to-end test drive the internal API with a simulated control plane using the account above (state reports, step reports, event ingest, seat and credential delivery). Without a running control plane, a thread stays `queued` or `provisioning` until a machine is reported.
6. **CLI.** `wrapt threads` (alias `wrapt thread`) with `start`, `list`, `show`, `open`, `ssh` (AG4), `resume`, `suspend`, `finish`, `logs`, `usage`, `brief` (`--format md` for the plugin's SessionStart hook) and `handover`; `wrapt pool` (alias `pools`) with `list`, `show` and, for admins, `add`, `disable`, `enable`, `drain`, `rotate`, `check`. Seat secrets come from stdin or `--credential-file`, never an argument. `wrapt runner` (alias `runners`, admins only, OS4b) manages runner profiles: `list`, `show NAME`, `add NAME --kind docker|k8s [--config key=value] [--secret-ref setting=env:NAME|file:NAME|store:NAME] [--allowed-for everyone|admins|ID,ID] [--enable --acknowledge]`, `enable NAME [--acknowledge]`, `disable NAME`, `set-default NAME|--none [--project SLUG]` and `secret set|list|delete PROFILE [NAME]` (OS4b-4: the value for a `store:NAME` reference comes from stdin or `--value-file`; tests are `crates/apps/cli/tests/cli/runner_secrets.rs`); every command takes `--json`. No flag takes a secret value: a profile holds only references the control plane resolves, and a value that looks inline is refused before any request. PRD-04's `cost` command is not built (costs were dropped by the owner); `usage` replaces it. See the CLI section above for sign-in and exit codes.

Tests need no VM: `cargo nextest run -p wrapt-threads-api -p wrapt-threads` and `cargo nextest run -p wrapt-app -E 'test(threads)'` use the lane Postgres only.

**Agent model lists (OS5b-1).** The picker's models come from the agents themselves. A thread in the image uses `crates/modules/threads/impl/src/service/catalog/pinned.json`; after a pin bump, regenerate it with `images/thread/agent-driver/scripts/pinned-catalog.sh` (it runs the pinned agents in a throwaway container, without credentials) and commit the result, or the image test `u-53-agent-catalog.sh` fails. On a computer that runs the host-worktree runner, the server lists the installed CLIs itself (`node <toolchain>/agent-driver/src/main.ts --catalog <agent>`, job `threads.agent_catalog.refresh`, table `threads.agent_catalog`); a new thread with no usable account of its agent is refused, so a development instance needs a seat (step 3) before it starts threads. The tests need nothing beyond the lane Postgres: `cargo nextest run -p wrapt-threads --test threads agent_availability:: agent_catalog::` and, for the driver, `npm test` in `images/thread/agent-driver`.

### Integrations and the GitHub App (SV3)

SV3 adds the integrations framework (ADR-0015 "As built (SV3)"): connections with encrypted credentials, the webhook ingress, and the GitHub App connector. Everything is optional. Nothing here blocks the rest of the app, and the steps are the owner's: an agent never reads or writes `.env`.

**What works with nothing configured.** The app starts and creates its integrations key (step 1). `GET /api/v1/integrations/catalog` lists the providers whose secret is the connection's own (Granola, Stripe) as configured, so an admin connects them from Admin → Integrations, and GitHub, Google and Zoom as not configured (they need their app settings). `GET /api/v1/integrations/connections` is empty. Threads clone public repositories as before. Without a key (a server in a container, or a configuration directory the server cannot write), every provider is not configured and `POST /api/v1/integrations/connections:connect` answers `409` with the problem member `reason: integrations_key_missing`.

1. **The integrations key.** A development server on the host creates it at its first start and uses it on every later start: `config/integrations-master.key` (the configuration directory, so the host runner never gets a working root that contains it; mode `0600`; git-ignored, and left out of every Docker image and release archive built from the checkout). The log says `integrations: using the local encryption key` with the path. ADR-0015 "As built (integrations-local-key, 2026-12-08)".
   - **Keep it.** Credentials written under another key cannot be read (`KeyMismatch`), so a new key means reconnecting every integration. It is not in the database: back it up with the database, or reconnect after restoring a dump on another computer. Move Wrapt carries it. `git clean -fdx` deletes it, as it deletes `.env`. A malformed file stops the server with a message naming the file; it is never overwritten.
   - **Your own key instead.** A configured key always wins, and the file is then not read. Run this and put the output in the git-ignored `.env`:

     ```sh
     openssl rand -base64 32
     ```

     `WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY=<the output>`. The server in a container (the Compose `app` profile) never creates a key: set the variable there. `selfhost` and production always need it (`wrapt server` generates it).
   - `WRAPT__INTEGRATIONS__KEY_PROVIDER=local` is the default; `kms` is refused until the production track. The key is separate from `WRAPT__THREADS__SEAT_KEY`.
2. **Register the GitHub App** in the company's GitHub organization (Settings, Developer settings, GitHub Apps, New GitHub App):
   - Repository permissions: Contents read and write, Pull requests read and write, Metadata read, Checks read, Actions read. **No** Workflows and **no** Issues.
   - Subscribe to events: Pull request, Create, Delete, and optionally **Check suite**. The Installation events (`installation`, `installation_repositories`) are always on. *Check suite* is optional, for teams that use the App; each person's fine-grained token is the planned default, with polling for checks (ADR-0128, GT5). It feeds the stream `github_check_suite` live (threads-composer TC9b, ADR-0015 "As built (threads-composer TC9b)"); Threads uses it to show whether a pull request's checks passed. Without it, Threads reads a pull request's check suites when the pull request is linked and when its head moves, and the first backfill and the daily reconcile read them too, so a check that finishes later can show a day late. An App registered before 2026-12-04 lacks it: add it under the App's Permissions & events, Subscribe to events.
   - Optional: also subscribe to **Repository**. A `repository.publicized` delivery revokes at once the tokens of threads with a restricted class that cover a repository made public (ADR-0057 "As built (threads-token-revocation)"). Without it, the job `integrations.issued_tokens` finds the change within a minute.
   - Webhook URL: a placeholder, `https://hooks.wrapt.example/v1/github/<token>`. Real deliveries cannot reach a development Mac without a public URL; step 5 shows how to forward them. A webhook secret of your choice.
   - "Where can this GitHub App be installed?": **Only on this account**.
3. **Install the App** on the selected repositories (not "All repositories") and note the installation id from the installation's URL (`.../settings/installations/<id>`).
4. **Download the private key** (Generate a private key) to a file **outside the repository**, for example under `~/.config/workplace/`, and restrict it (`chmod 600`). Then add to `.env`:
   - `WRAPT__INTEGRATIONS__GITHUB__APP_ID=<the App's id>`
   - `WRAPT__INTEGRATIONS__GITHUB__PRIVATE_KEY_PATH=<absolute path of the key file>`
   - `WRAPT__INTEGRATIONS__GITHUB__INSTALLATION_ID=<the installation id>`
   - `WRAPT__INTEGRATIONS__GITHUB__WEBHOOK_SECRET=<the secret from step 2>`
   - Optional: `WRAPT__INTEGRATIONS__GITHUB__API_BASE_URL` (default `https://api.github.com`; tests point it at a fake).

   The server connects the configured installation at startup and every minute until it succeeds (task `integrations.ensure`). An unreadable or malformed key file makes GitHub "not configured" with a warning; fix the file and restart.
5. **Webhook listener (optional in development).** `WRAPT__SERVER__HOOKS_LISTEN=127.0.0.1:<port>` starts the listener that serves only `POST /v1/<provider>/<token>`. It must differ from `WRAPT__SERVER__LISTEN` and `WRAPT__SERVER__SANDBOX_LISTEN`. The connection's `webhook_path` (admins see it in the connections list) is the path to register with a forwarding tool later.

   **Receiving real deliveries (WK3).** Run the hooks listener, and expose only that listener through a forwarding tool. Use a Cloudflare quick tunnel (`cloudflared tunnel --url http://127.0.0.1:<port>`) or a smee.io channel (`smee-client --url <channel> --target http://127.0.0.1:<port><webhook_path>`). Then set the App's webhook URL to `<public URL><webhook_path>`, where `webhook_path` is the connection's path from the connections list. The HMAC signature check does not change. The payloads pass through the forwarder's service, so use it with test repositories only. Tests never use real GitHub. Tasks links a delivered pull request to a task by its key and applies the status rules R1 to R4; an administrator configures them in the setting `tasks.github` (System, Settings). To run the WK3 tests: `cargo nextest run -p wrapt-tasks` and `cargo nextest run -p wrapt-app --test modules tasks_github::`.
6. **Restart the server** (`dev/run-app.sh`, with the listeners you use). Check as an admin: `GET /api/v1/integrations/connections` shows the GitHub connection `active` with its repositories in the streams' status.

**Private repositories in threads.** With the App installed and connected, add private repositories to `WRAPT__THREADS__REPOS` (`owner/name`, comma-separated) and restart. Each thread gets a 1-hour installation token for its repositories that the installation covers (permissions as in step 2, never Workflows), refreshed by threadd and used through `wrapt-threadd git-credential` by `git` and `gh`. A repository the App cannot reach fails the thread's repository step with "The Wrapt GitHub App cannot access <owner/name>": install the App on it. Public repositories clone with no App at all. Commits are authored as the owner and carry a `Wrapt-Thread: TH-n` trailer.

**Repository discovery (OV4h).** With the App installed and connected, setup's "First project" step and a project's Repos tab list the repositories the installation can see (searchable, paged, with Public or Private and the default branch) at `GET /api/v1/threads/repos/available`, and a repository picked from it is bound to the project and usable by its threads with no change to `WRAPT__THREADS__REPOS`. Without a GitHub connection the list is the allow-list `WRAPT__THREADS__REPOS`, as before; entries on the allow-list that the installation lacks are still listed. The list follows the installation's repository selection (the `installation_repositories` webhook, and a read on open). Supported restriction: a thread's token comes from one installation, so a project's private repositories should all come from one installation; a repository the chosen installation does not cover fails the thread's repository step with "The Wrapt GitHub App cannot access <owner/name>". Discovery adds no token permission.

Tests need no GitHub or key file: `cargo nextest run -p wrapt-integrations-api -p wrapt-integrations -p wrapt-integrations-github` and `cargo nextest run -p wrapt-app -E 'test(integrations)'` use the lane Postgres, generated test keys and a fake GitHub.

### Google Calendar per person (SV3b)

SV3b adds the Google connector (`wrapt-integrations-google`, provider `google`, ADR-0015 "As built (SV3b)", ADR-0046). Each person connects their own Google account in Settings → My connections (per person, not domain-wide delegation). The connector reads the person's **primary calendar** with the narrowest scope (`calendar.events.readonly`, plus `openid` and `email` to identify the account) and emits `integrations.google_calendar_event.synced` for Meetings (CC2). Nothing here blocks the rest of the app; the steps are the owner's, and an agent never reads or writes `.env`.

**What works with nothing configured.** The catalog lists Google as not configured, and `POST /api/v1/integrations/connections:connect` with `{"provider":"google","scope_kind":"user"}` answers `409` with `reason: provider_not_configured`. The integrations key (step 1 of the section above) is needed as well: without it the answer is `409 integrations_key_missing`.

1. **Create the OAuth client** in the company's Google Cloud project (a Workspace admin, once):
   - APIs and services → Library: enable the **Google Calendar API**.
   - OAuth consent screen: user type **Internal** (only company accounts; refresh tokens of an "External, testing" app expire after 7 days). Scopes: `openid`, `.../auth/userinfo.email` and `https://www.googleapis.com/auth/calendar.events.readonly`. No other scope.
   - Credentials → Create credentials → OAuth client ID → **Web application**. Authorized redirect URI: `<public_origin>/api/v1/integrations/oauth/callback`, in development `http://localhost:5173/api/v1/integrations/oauth/callback` (the SPA's origin, `[identity] public_origin`; Vite proxies `/api` to the server). It is derived from `public_origin` and not configurable, so register exactly this URL. This client is separate from the sign-in client (`WRAPT__IDENTITY__GOOGLE__*`).
2. **Put the id and secret in `.env`:**
   - `WRAPT__INTEGRATIONS__GOOGLE__CLIENT_ID=<client id>.apps.googleusercontent.com`
   - `WRAPT__INTEGRATIONS__GOOGLE__CLIENT_SECRET=<client secret>`

   Both or neither: one without the other is a configuration error. Optional: `WRAPT__INTEGRATIONS__GOOGLE__BACKFILL_DAYS` (default 90: how far back the first read goes), and the endpoint overrides `…__API_BASE_URL`, `…__AUTH_URL`, `…__TOKEN_URL`, `…__REVOKE_URL`, `…__USERINFO_URL` that tests point at the fake (`https`, or `http` only on loopback).
3. **Restart the server** (`dev/run-app.sh`). Unlike GitHub, nothing is connected at startup: people connect.
4. **Connect.** Signed in, with a recent sign-in (step-up), `POST /api/v1/integrations/connections:connect` with `{"provider":"google","scope_kind":"user"}` answers `202` with `{authorize_url, expires_at}`; open `authorize_url` in the same browser, consent, and Google sends you back to the callback, which redirects to `/settings/connections?oauth=connected&provider=google&connection=<id>` (or `?oauth=failed&reason=<reason>`). The My connections screen (lane `integrations-screens`) drives exactly this. The state lives 10 minutes and works once.
5. **Check.** `GET /api/v1/integrations/connections` shows your Google connection `active`, with the stream `google_calendar_event` and a recent `last_success_at`.

**How changes arrive in development: polling.** Google's push channels need a public HTTPS address, which a development Mac does not have, so the connector polls: a calendar is read every 10 minutes, and every 2 minutes while it has an event within the next 30 minutes (ADR-0046). Each read uses the calendar's sync token, so it returns only what changed. With a public hooks URL (production track, ADR-0016) set `WRAPT__INTEGRATIONS__GOOGLE__PUSH_BASE_URL=https://hooks.<domain>` and the connector also registers push channels (renewed below 48 hours), which reach `POST /v1/google/<token>` on the hooks listener.

**When it stops working.** A revoked grant, an expired refresh token or lost calendar access moves the connection to `needs_reauth` and puts "Google needs to be reconnected" in the person's Inbox; Reconnect (`POST /api/v1/integrations/connections/{id}:connect`, again `202` and the consent screen) restores it. Disconnect revokes the grant at Google.

Tests need no Google account: `cargo nextest run -p wrapt-integrations-google --features fake` and `cargo nextest run -p wrapt-app --test integrations integrations_google::` use the crate's stateful fake (`wrapt_integrations_google::fake::FakeGoogle`) with fictional fixtures.

### Granola meeting notes (CC1)

CC1 adds the Granola connector (ADR-0047; ADR-0015 "As built (CC1)"). Meeting transcripts, notes and summaries come from the company's Granola workspace; only notes shared to one designated **Wrapt folder** (and its subfolders) are imported. The connector stores nothing about meetings: it emits `integrations.granola_note.synced` events and offers `GranolaNotes` reads, which the Meetings module (CC2) consumes. Until CC2 exists, nothing shows in the UI besides the catalog and the connections list. Everything is optional, and the steps are the owner's: an agent never reads or writes `.env`.

**Owner actions** (once):

1. In Granola (Business plan, as a workspace admin): Settings, Connectors, **Workspace API keys**, create a key. It never expires, is not tied to a person, and reads workspace-visible notes and notes in spaces with "Allow access with a workspace API key" on; never private notes.
2. Create the **Wrapt folder** in the Team space (visible to the whole workspace). Only notes in it, or in its subfolders, reach Wrapt, so notes in restricted spaces stay out even though the key can read them.
3. Adopt the company practice "share every work-meeting note to the Wrapt folder", and turn on Granola's automated chat message for the workspace if the plan allows it (ADR-0047 §7), otherwise ask each person to.
4. Decide the coverage target N (proposed 90%), `backfill_days` (proposed 90) and the notice wording (ADR-0047 "Open questions").

**Development path.** The integrations key from the SV3 section's step 1 must be set. Find the folder id with the key (it prints folder names and ids only):

```sh
curl -s -H "Authorization: Bearer $GRANOLA_KEY" "https://public-api.granola.ai/v1/folders?page_size=30" \
  | jq -r '.folders[] | "\(.id)  \(.name)"'
```

Then add to `.env` and restart the server:

- `WRAPT__INTEGRATIONS__GRANOLA__API_KEY=grn_…` (the workspace key)
- `WRAPT__INTEGRATIONS__GRANOLA__FOLDER_ID=fol_…` (required with the key; the server refuses to start without it)
- Optional: `WRAPT__INTEGRATIONS__GRANOLA__BASE_URL` (default `https://public-api.granola.ai`; `https`, or `http` on loopback for tests).

At startup the server connects the org connection (task `integrations.ensure`, retried every minute), then backfills notes created in the last 90 days, polls for changed notes every 2 minutes (`integrations.poll`, stream `granola_note_changes`) and reconciles daily at 03:17 UTC (stream `granola_note`: notes updated since the last reconcile, then notes created in the last 30 days, which catches notes shared late). An admin can instead connect through `POST /api/v1/integrations/connections:connect` with provider `granola`, scope `org`, secret `api_key` and config `{folder_id, backfill_days?, reconcile_lookback_days?}`. Check as an admin: `GET /api/v1/integrations/connections` shows the Granola connection `active`, named "Granola · <folder name>". A folder that is deleted later moves the connection to `error` (`folder_not_found`) at the next daily rediscovery.

**Tests** need no Granola account: `cargo nextest run -p wrapt-integrations-granola --features fake` runs against a deterministic fake Granola API with fictional fixtures, and `cargo nextest run -p wrapt-app --test integrations integrations_granola::` runs the composed app against it. The contract tests against the real API are read-only, print counts only, and run only with a key:

```sh
WRAPT_GRANOLA_CONTRACT_API_KEY=grn_… WRAPT_GRANOLA_CONTRACT_FOLDER_ID=fol_… \
  cargo nextest run -p wrapt-integrations-granola --features fake --test integrations_granola contract::
```

Without the variables they print "skipped" and pass.

### Native recordings: Zoom and Meet (CC1b)

CC1b brings the video of a meeting into Wrapt from the sources themselves: Zoom cloud recordings through one **Server-to-Server OAuth** app (`wrapt-integrations-zoom`, provider `zoom`, stream `zoom_recording`, event `integrations.zoom_recording.synced`) and Google Meet recordings from each person's Drive (`wrapt-integrations-google`, stream `google_meet_recording`). The connectors emit ids, sizes and times only (no topic, host or email) and offer streamed downloads to the Meetings module. Both are optional, and the steps are the owner's: an agent never reads or writes `.env`.

**Zoom (once).**

1. In the [Zoom App Marketplace](https://marketplace.zoom.us) as an account admin: Develop → Build App → **Server-to-Server OAuth**. Name it for Wrapt.
2. Scopes: `cloud_recording:read:list_user_recordings:admin`, `cloud_recording:read:list_recording_files:admin`, `user:read:list_users:admin` and `meeting:read:meeting:admin`.
3. **Activate** the app, then copy the **Account ID**, **Client ID** and **Client secret** from App Credentials.
4. Put them in the git-ignored `.env` (never commit them), set the integrations key from the SV3 section's step 1 if you have not, and restart the server:
   - `WRAPT__INTEGRATIONS__ZOOM__ACCOUNT_ID=<account id>`
   - `WRAPT__INTEGRATIONS__ZOOM__CLIENT_ID=<client id>`
   - `WRAPT__INTEGRATIONS__ZOOM__CLIENT_SECRET=<client secret>`
   - Optional: `…__BACKFILL_DAYS` (default 30, up to 365: how far back the first read, the daily reconcile and a catch-up after an outage go), `…__BASE_URL` (default `https://api.zoom.us`) and `…__OAUTH_URL` (default `https://zoom.us`); both URLs are `https`, or `http` on loopback for tests.

   The three credentials go together: one or two of them is a configuration error. The client secret stays in server configuration and is never stored as a connection credential; the server mints an access token (1 hour) with it when it needs one. At startup the server declares the organization connection (task `integrations.ensure`), then reads recordings every 15 minutes and once a day. If Zoom refuses the app (a wrong secret, an app deactivated) the connection moves to `needs_reauth`; fix `.env`, restart, and the next ensure reconnects it.

**Google Meet (once).** The Meet recordings reuse the SV3b OAuth client and each person's own Google connection.

1. In the company's Google Cloud project: APIs and services → Library: enable the **Google Meet REST API** and the **Google Drive API**.
2. OAuth consent screen → Data access: add the scopes `https://www.googleapis.com/auth/meetings.space.readonly` and `https://www.googleapis.com/auth/drive.meet.readonly`.
3. People reconnect Google in Settings → My connections (Reconnect). The connection stays active for the calendar in the meantime; Meetings raises an Inbox item asking for the reconnect once per person whose connection lacks either scope. A person's recordings are read only after they grant both scopes.

Optional overrides for tests: `WRAPT__INTEGRATIONS__GOOGLE__MEET_BASE_URL` and `…__DRIVE_BASE_URL`.

**Tests** need no Zoom or Google account:

```sh
cargo nextest run -p wrapt-integrations-zoom --features fake
cargo nextest run -p wrapt-integrations-google --features fake
cargo nextest run -p wrapt-app --test integrations integrations_zoom:: integrations_google::
```

They run against fakes on loopback (the Zoom fake also serves a second "CDN" port with generated bytes, to prove the token does not follow a redirect to another host). The Zoom contract tests against the real API are read-only (a token, one page of users, one page of recent recordings), print counts only, and run only with the app's credentials:

```sh
WRAPT_ZOOM_CONTRACT_ACCOUNT_ID=… WRAPT_ZOOM_CONTRACT_CLIENT_ID=… WRAPT_ZOOM_CONTRACT_CLIENT_SECRET=… \
  cargo nextest run -p wrapt-integrations-zoom --features fake --test integrations_zoom contract::
```

Without all three variables they print "skipped" and pass.

### Meeting media (CC3)

Stored native recordings (CC1b) are packaged into HLS by ffmpeg, which runs in a throwaway container and is never installed on your Mac (ADR-0014 "As built (CC3)", ADR-0041 "As built (CC3)"). Docker Desktop must be running.

**Build the image once:**

```sh
docker build -t wrapt-media:dev images/media
```

`config/development.toml` already points at it:

```toml
[files.media]
toolchain = "docker"
image = "wrapt-media:dev"
```

`toolchain` is `docker`, `process` (ffmpeg and ffprobe on `PATH`) or `none`. The playback grant key is random per server process in development, so grants stop working after a restart (a reload of the meeting issues a new one); other environments must set it.

**Without the image or Docker**, packaging answers `toolchain_unavailable`. The recording stays `stored` and waits in `waiting_toolchain`; the Recorder shows why (`media_toolchain {mode, available}`), and the recordings sweep retries once the image exists. A failed package can be retried with `POST /api/v1/meetings/{key}:retry`.

**The media origin.** In development the app serves the packaged files itself at `GET /api/v1/media/g/{token}/{*rel}`. The token is in the path, so relative playlist URLs keep working. This route is a plain router outside OpenAPI and the generated client; the manifest of `GET /api/v1/meetings/{key}/media` carries its base URL. Production will serve the same grants with CloudFront signed cookies (a later track).

**Real-ffmpeg test (opt in).** It runs with generated media and needs the image; CI builds it as `wrapt-media:ci`. Locally:

```sh
docker build -t wrapt-media:test images/media
WRAPT_TEST_MEDIA_IMAGE=wrapt-media:test cargo nextest run -p wrapt-files --test files media_ffmpeg::
docker rmi wrapt-media:test
```

Without `WRAPT_TEST_MEDIA_IMAGE` the test skips.

### Privacy (SV7)

The privacy service (ADR-0019 "As built (SV7)") needs nothing to run in development. It stores erasure ledgers in object storage, so it uses the Garage buckets `<prefix>-privacy-exports` (7 days), `<prefix>-privacy-ledger` and `<prefix>-privacy-replay` (40 days), created on first use when `create_buckets` is on. Admin endpoints are under `/api/v1/admin/privacy`; `wrapt admin privacy ropa` prints the Record of Processing Activities.

**The pepper.** Tombstone hashes and sealed replay records are keyed by `WRAPT__PRIVACY__PEPPER`: base64 of at least 32 random bytes. Generate one with `openssl rand -base64 32` and put it in the git-ignored `.env` (or the environment). It is **required outside `development` and `test`**: the server and worker refuse to start in any other `WRAPT_ENV` without it. In `development` and `test`, when it is not set, a fixed public pepper is used and one warning is logged (`privacy.pepper is not set: using the public development pepper`); do not rely on it for anything that matters. Changing the pepper later makes the existing tombstones and replay records unreadable (hashes no longer match, sealed records no longer open), so treat it like a database key and keep one value per environment.

**After a database restore, before traffic:**

```sh
wrapt-server privacy restore-tombstones
```

It reads the ledger and replay buckets (which survive a database restore), loads every tombstone, re-applies each erasure the restored database does not show as completed, prints a JSON report, and exits non-zero when a task failed or an erasure is still unfinished. It runs the tasks itself; the one thing it cannot finish alone is file bytes waiting for `files.sweep`, so when it reports unfinished tasks, start the worker and run the command again (it resumes the same requests and retries failed tasks). It does not migrate: run `wrapt-server migrate` first if the restore is older than the binary.

**Tests.** The privacy tests of `wrapt-app` run against the test database (section 3), one binary at a time:

```sh
cargo nextest run -p wrapt-app --test privacy privacy_api:: privacy_sweep:: privacy_platform:: \
  privacy_registry:: privacy_crm:: privacy_e2e:: privacy_restore::
```

`privacy_api` covers the admin API, `privacy_sweep` the daily sweeper, `privacy_platform` the identity, audit, events, graph, jobs and api handlers, `privacy_registry` that every table of every schema is in exactly one registry entry (a new table without one fails it), `privacy_crm` the CRM adapter, `privacy_e2e` an erasure of a fictional staff member seeded across every module followed by a scan of every text, JSON and uncompressed `bytea` column of every schema, and an access request whose export has a section from every handler that found data, and `privacy_restore` the restore command (two erasures, a simulated restore from an earlier backup, both re-applied, a bystander untouched).

### Stripe client and its test-mode contract suite (DT7a)

`wrapt-integrations-stripe` (ADR-0074 "As built (DT7a)") needs nothing to test: `cargo nextest run -p wrapt-integrations-stripe` runs every test against a fake Stripe in the process, with fictional fixtures and no database.

The contract suite (`tests/integrations_stripe/contract.rs`) can also run against **Stripe's test mode**. It is opt-in, never runs in CI, with a key of your own Stripe test account:

```sh
WRAPT_STRIPE_TEST_KEY=sk_test_… cargo nextest run -p wrapt-integrations-stripe --test integrations_stripe --run-ignored all contract:: --success-output immediate
```

- Only a test-mode key is accepted (`sk_test_…` or a restricted `rk_test_…`); any other value fails the test before a request is sent. The test-mode case is marked `#[ignore]`, so an ordinary run shows it as skipped; run without the variable it fails and names it.
- It creates three customers in the test account with `.example` emails and `metadata[wrapt_contract]=dt7a`, lists and retrieves them, checks idempotent replay and the pinned `Stripe-Version`, and compares the top-level fields of one real object per resource with the fixtures (resources the test account has none of are skipped with a note).
- Put the key in your shell for the one command, not in `.env`, and do not commit it.

### Revenue dbt (DT7b)

The revenue dbt project (`crates/modules/revenue/dbt/`, ADR-0073 "As built (DT7b)") builds on a ClickHouse of its own, with Docker only (no Python on the Mac):

```sh
WRAPT_DBT_CH_PASSWORD=<any local password> images/dbt/run.sh all
```

It starts a disposable ClickHouse container (`wrapt-revenue-dbt-ch`, `127.0.0.1:18123`), builds the `wrapt-dbt` image, creates the revenue ClickHouse objects (`images/dbt/run.sh schema`), loads the fictional synthetic seed, runs `dbt build --exclude tag:real_data` into the database `revenue_b0`, and runs the scenario checks. Remove the container and its volume with `images/dbt/run.sh down`.

- Single steps: `run.sh up`, `image`, `schema`, `seed [--reset]`, `dbt <args>` (for example `run.sh dbt parse`), `check`, `down`. `run.sh --help` lists the settings (`WRAPT_DBT_CH_CONTAINER`, `WRAPT_DBT_CH_PORT`, `DBT_BUILD_SCHEMA`, `DBT_REPORTING_TIMEZONE`).
- It always uses a **disposable** ClickHouse, never the shared stack's. `run.sh schema` writes DDL straight into the server and bypasses the migration ledger, so do not point it at the stack from the section above. The shared stack gets the revenue schema from `wrapt-server migrate` once DT7c registers it.
- dbt's `target/` and logs land in `target/dbt/` in the repository.
- CI runs the same build in `.github/workflows/revenue-dbt.yml`. See `images/dbt/README.md` for the image.

### Revenue (DT7c)

Revenue (`crates/modules/revenue/`, ADR-0073/0074/0075 "As built (DT7c)") runs with the stack from the section above. `wrapt-server migrate` creates its Postgres schema `revenue` and its ClickHouse databases `revenue_raw`, `revenue_dict` and `revenue_api`.

- **Seed.** `wrapt-server seed` creates the fictional source `demo` ("Demo (synthetic)"), loads DT7b's synthetic seed (10 customers) into `revenue_raw` and publishes build 1, so the Revenue API has data without Stripe. The source has no Stripe connection, so it is created paused with the reason `synthetic` (no fetch, pull or drift job runs for it). With no dbt runner, build 1 is a committed fixture of the marts (`crates/modules/revenue/impl/seed/marts.jsonl`, regenerated by `seed/export.sh`, frozen at its generation date); with the Docker runner, the seed queues a real build instead. Running the seed again changes nothing. The synthetic customers stop paying after 2025-12, so MRR is non-zero up to then (for example `GET /api/v1/revenue/summary?source=demo&from=2025-12-01&to=2025-12-31`) and zero in the current period.
- **The dbt runner** (`[revenue.dbt]` in `config/local.toml`, see `config/development.toml`). The default is `runner = "none"`: builds cannot start (`POST /api/v1/revenue/builds` answers `503 runner_unavailable`), and the status says builds are not configured. To build locally, build the image with `images/dbt/run.sh image` and set:

  ```toml
  [revenue.dbt]
  runner = "docker"
  image = "wrapt-dbt:<tag>"      # the tag run.sh printed
  network = "harness_default"      # a Docker network that reaches ClickHouse
  host = "clickhouse"              # ClickHouse as the container sees it
  password_env = "WRAPT_DBT_CLICKHOUSE_PASSWORD"   # the name of an env var, never the value
  ```

  The tick starts a build when data is dirty (every 30 minutes in business hours, 60 minutes outside; settings `revenue.build_interval_*`) and nightly (`revenue.nightly_cron`). A build runs `dbt run` and the critical tests, then publishes. `GET /api/v1/revenue/status` and `GET /api/v1/revenue/builds` show the state.
- **The raw archive.** `config/development.toml` sets a public, fictional `[revenue.archive] master_key`. Every other environment sets `WRAPT__REVENUE__ARCHIVE__MASTER_KEY` (32 random bytes as base64). The archive lands in the files store's bucket `<prefix>-revenue-raw` (Garage locally).
- **Stripe.** Tests never call Stripe; they use DT7a's fake. Live keys (`sk_live_…`, `rk_live_…`) are refused unless `[integrations.stripe] allow_live = true`, which development never sets. Test mode works with a test key (see "Stripe client" above for the contract suite).

**Going live with a Stripe account:**
1. As an org admin holding `dc:revenue`, connect Stripe with a restricted key through the integrations API (`POST /api/v1/integrations/connections:connect`, provider `stripe`; the Revenue Sources settings screen comes with DT7c-b). Choose a source key and a label. The connection registers the webhook endpoint and starts the backfill.
2. Watch the backfill in `GET /api/v1/revenue/status` (per object kind). Webhooks and the hourly gap-fill keep the data current from then on.
3. With a dbt runner configured, the first build starts on its own once data is dirty; `POST /api/v1/revenue/builds` starts one at once. A publish needs the critical tests to pass.
4. Check MRR against the Stripe Dashboard.
5. Map customers: most link automatically (`product_trait`, Stripe metadata, checkout reference, CRM domain). The rest appear in `GET /api/v1/revenue/mapping/unmapped`; link them with `POST /api/v1/revenue/customers/{source}/{id}:link`. Correct MRR by hand with `POST /api/v1/revenue/mrr-overrides` (REV-FR-23).
6. The revenue metric drafts (`new_mrr`, `net_new_mrr`, `paid_conversion`, `arpa_converted`) appear in the metric catalog after the first publish; a person certifies them.

### Run a thread in the threads VM

1. Start the server with its sandbox listener and create the control-plane account as above. Put its name in `[threads] control_plane_accounts` (`WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS`), keep the token in a private file, and apply the three-machine settings bootstrap.
2. Create/start the threads VM, apply the host guard and start the plane (`dev/threads-vm.sh create`, `host-guard`, `plane-up`; section 9). Build and promote the image on that VM (`build-image`, then `promote-image <VERSION>`); the real image includes threadd and both SDK drivers. For the console, configure and run the gateway below with the same tunnel CA directory.
3. Run the control plane on the Mac:

```sh
cargo run -p wrapt-sandbox -- control \
  --docker-host "$(dev/threads-vm.sh docker-host)" \
  --core-url http://127.0.0.1:8081 \
  --core-token-file "$HOME/.config/workplace/control-plane-token" \
  --concurrency 4 \
  --tunnel-ca-dir "$HOME/.config/workplace/tunnel-ca" \
  --tunnel-addr tunnel.sb.wrapt.example:443 \
  --tunnel-server-name tunnel.sb.wrapt.example \
  --repo-url-template 'https://github.com/{repo}.git' \
  --image-repository wrapt-thread --domain sb.wrapt.example \
  --plane workplace-mirror,workplace-tunnel --max-running 3 --thread-memory-cap-mib 6144
```

`--core-url` also reads `WRAPT_SANDBOX_CORE_URL` (control default `http://127.0.0.1:8081`); the guest gets `host.lima.internal` in place of a loopback host. `--guest-core-host` (`WRAPT_SANDBOX_GUEST_CORE_HOST`, default `host.lima.internal`) replaces that name, for a remote threads host ("Threads on a remote host", section 9); it takes a DNS name or an IPv4 address. `--core-token-file` takes precedence over `WRAPT_SANDBOX_CORE_TOKEN`; the token itself stays in the file or environment. Concurrency defaults to 4 and repository URLs to the template shown. `--docker-host` also reads `WRAPT_SANDBOX_DOCKER_HOST`; the other local-provider flags use the `WRAPT_SANDBOX_` prefix with `IMAGE_REPOSITORY`, `DOMAIN`, `PLANE`, `MAX_RUNNING` and `THREAD_MEMORY_CAP_MIB`. Flags are defined in `crates/sandbox/sandbox/src/cli.rs`. Without `--tunnel-ca-dir`, no tunnel material is installed; without a tunnel address, threadd keeps agent traffic running over the relay.

4. Add a subscription seat through the web app's admin pool screens (the bucket, credential and check described above), then start a thread from the web app with an allowed repository and agent. Use a public repository until SV3 supplies GitHub App tokens for private clones. The control plane claims and attaches its machine, pushes its binding and reports readiness; threadd runs the repository and agent steps.

#### Try a sandbox loop run

A `sandbox` loop run starts a `loop_run` thread in the threads VM. You need the setup above (a VM with a promoted image built from AG6e or later, the control plane running, a Claude seat added for your user) and `threads.enabled` and `loops.enabled` on.

1. Create a `sandbox` loop with agent Claude, a short instruction (for example "Summarise the README of the repository in three lines"), a machine spec with one repository from `WRAPT__THREADS__REPOS` (or none) and the skill `wrapt-context`. The Loops screen's *New loop* dialog covers the instructions and agent. The skills list is part of the loop's definition (`skills`); set it with `POST /api/v1/loops` or the `loops-write` MCP tools. Publish it (`wrapt loop publish L-n --yes` or *Publish* in the screen).
2. Press *Run now* (or `wrapt loop run L-n`).
3. Expect a thread `L-n/run-m` of kind `loop_run` in Threads. Its agent answers the prompt in chat without asking anything. The run ends `succeeded` with the agent's last message as the summary, and the thread is suspended with the reason `loop_run_ended`.
4. Put `no-such-skill` in `skills` and run again. The run fails and its error reads `The thread failed: driver_failed. unknown skill "no-such-skill": the image does not bundle it for Claude Code`.

**Owner one-time steps:** install Lima and provision the VM, configure the seat key and repository list, create/list the control-plane account and keep its token, bootstrap the capacity settings, add the seats, and build/promote the image. For console/SSH, create the tunnel and SSH CAs and the gateway account as below; also list the control-plane account's **id** in `[console] gateway_accounts` (`WRAPT__CONSOLE__GATEWAY_ACCOUNTS`) so its startup `GET /api/internal/console/ssh-ca` can read the public key. Restart the control plane after changing that key; it reads it once at startup (503/403 means no SSH CA).

### The console gateway (AG4)

The console gateway (ADR-0053) connects browsers (`/console`), local `ssh` (`/ssh`) and private previews to the thread's tmux session through `wrapt-threadd`, which dials out over an mTLS tunnel. In development the gateway runs on the Mac: public listener `127.0.0.1:8090`, tunnel listener `127.0.0.1:8091`. The threads VM's plane container `workplace-tunnel` relays TCP from `tunnel.sb.wrapt.example:443` to `host.lima.internal:8091`; TLS stays end to end between threadd and the gateway. `config/development.toml` points the server at `ws://localhost:8090`, with previews on `http://<port>--th-1.preview.localhost:8090`. Threads implements `ConsoleAccess` (AG6a); AG6c installs/runs the full threadd daemon in AG1's image and delivers the SSH user CA.

An installation needs none of this: with `[console] managed = true`, which `config/selfhost.toml` sets, the server starts `wrapt-gateway` itself, for the terminal only. The steps here are for a gateway of your own, which also serves SSH and previews.

```sh
# 1. The SSH user CA: put the private key in .env as WRAPT__CONSOLE__SSH__CA_KEY="…" (double
#    quotes, line breaks kept); the last line printed is the public key.
cargo run -p wrapt-server -- console ssh-ca generate
# 2. A service account for the gateway; list its id in .env as WRAPT__CONSOLE__GATEWAY_ACCOUNTS
#    (comma-separated ids) and keep its token for step 7:
cargo run -p wrapt-server -- service-accounts create --name wrapt-gateway --scope sandbox:admin
# 3. The server with its sandbox listener:
WRAPT__SERVER__SANDBOX_LISTEN=127.0.0.1:8081 dev/run-app.sh
# 4. Create the development tunnel CA once (safe to repeat):
dev/console-gateway.sh tunnel-ca
# Or select a CA directory for both this helper and the gateway:
# export WRAPT__GATEWAY__TUNNEL_CA_DIR="$HOME/.config/workplace/tunnel-ca"
# dev/console-gateway.sh tunnel-ca --dir "$WRAPT__GATEWAY__TUNNEL_CA_DIR"

# 5. With the threads VM created (§9), allow the core and tunnel ports, then start the plane.
#    Reapply the guard on existing VMs; the defaults are now 8081,8091. Port 8090 stays blocked.
export WRAPT_THREADS_VM_HOST_PORTS=8081,8091
dev/threads-vm.sh host-guard
dev/threads-vm.sh plane-up
# The console needs no egress tier (thread machines are regular dev
# machines with internet access). plane-up always starts the mirror and tunnel relay. Relay only:
# dev/console-gateway.sh relay-up
# dev/console-gateway.sh relay-down

# 6. New thread networks attach the configured plane containers through AG2's provider hook.
export WRAPT_SANDBOX_DOCKER_HOST="$(dev/threads-vm.sh docker-host)"
# The console needs only workplace-tunnel in this list; keep the other plane containers you run (§9).
export WRAPT_SANDBOX_PLANE=workplace-mirror,workplace-tunnel
# Requires an image running the full threadd daemon (above):
cargo run -p wrapt-sandbox -- local start --sandbox th-1 --thread TH-1 \
  --tunnel-ca "$HOME/.config/workplace/tunnel-ca"
# Resume issues credentials for the NEW machine, reusing the workspace's thread key:
# cargo run -p wrapt-sandbox -- local suspend --sandbox th-1
# cargo run -p wrapt-sandbox -- local resume --sandbox th-1 \
#   --tunnel-ca "$HOME/.config/workplace/tunnel-ca"

# 7. Gateway terminal: set WRAPT__GATEWAY__CORE_TOKEN to the token from step 2
#    in the environment, then run (the helper never prints or writes it):
dev/console-gateway.sh run
```

- Configuration: `crates/sandbox/gateway/config/default.toml` documents every `[gateway]` key and its `WRAPT__GATEWAY__<KEY>` variable (its defaults are the development values: `environment`, `core_url` `http://127.0.0.1:8081`, `app_origin` `http://localhost:5173`); the token is a `Secret`. Both listeners refuse non-loopback addresses in development.
- `run` selects `crates/sandbox/gateway/config` and defaults `WRAPT__GATEWAY__TUNNEL_CA_DIR` to `~/.config/workplace/tunnel-ca`. `--tunnel-ca` on `local start`/`resume` loads that CA's `ca.pem` and `ca.key`, issues a client identity naming the sandbox, thread and current machine, and delivers `ca.pem`, `key.pem` and `cert.pem` as root-owned mode 0600 runtime files under `/run/wrapt/tunnel/`. The CA signing key stays on the Mac. Without the flag no tunnel files are delivered. A start needs `--thread`; resume uses the saved thread key.
- The relay uses the official digest-pinned `haproxy:3.2.26-alpine`, inline TCP configuration and no Mac mount or published port. It joins `harness-plane-out` and existing AG2 thread networks with alias `tunnel.<domain>`; include `workplace-tunnel` in `WRAPT_SANDBOX_PLANE` for future start/resume networks. `WRAPT_THREADS_VM_DOMAIN` and `WRAPT_SANDBOX_DOMAIN` must agree when overriding `sb.wrapt.example`. `plane-down` removes the relay with the other plane containers. The host guard permits the plane bridge and thread bridges to reach Mac ports 8081 and 8091 by default; VM processes and thread containers cannot reach 8090.
- SSH from a terminal or an editor: `wrapt thread ssh TH-1`, or `wrapt thread ssh TH-1 --print-config >> ~/.ssh/config` and then `ssh th-1` (the `Match exec` line renews the 15-minute certificate before OpenSSH loads it).
- Tests need nothing running: `cargo nextest run -p wrapt-gateway -p wrapt-threadd` (fake core, real tmux; the end-to-end test runs the built `wrapt-threadd`), `cargo nextest run -p wrapt-console`, `cargo nextest run -p wrapt-app -E 'test(console)'`, `cargo nextest run -p wrapt-cli -E 'test(ssh)'` (a private unprivileged `sshd`), `pnpm --filter @wrapt/media test`.

Offline development-script checks: `bash dev/console/test-console-dev.sh` and `bash dev/threads-vm/test-threads-vm.sh`. The ignored topology test needs Docker Desktop, host `ssh`, `ssh-keygen` and `python3`, and free Mac loopback ports 8090/8091. It uses a non-privileged Ubuntu 24.04 stand-in with tmux, sshd, Python's real HTTP server and the workspace's Rust-built threadd. It proves console output, SSH with a real user certificate (rejecting an uncertified key), an authenticated preview, stored asciicast recordings and public-listener isolation. It uses `host.docker.internal:8091` in the relay and a fake core on Mac loopback; it does not use Lima or the running app.

```sh
export CARGO_BUILD_JOBS=4 CARGO_INCREMENTAL=0 NEXTEST_TEST_THREADS=4
dev/console-gateway.sh standin-build
docker --context default pull haproxy:3.2.26-alpine@sha256:5893840576071e6217cd52ebdcc14f454c6f7a631056fa6f4e0f40d3cac4215b
cargo nextest run -p wrapt-gateway --test gateway --no-run  # compile without Docker
cargo nextest run -p wrapt-gateway --test gateway topology:: --run-ignored only
```

The topology test tags the prepared images with random names; its containers and networks also carry a random suffix. A `Drop` guard removes all those resources on success or panic, retaining the prepared shared images. No image is pushed. The threads VM run above exercises the same development certificate/relay path through `local start --tunnel-ca`. For a thread created in the web app, use `wrapt-sandbox control` above with the gateway and AG6a's `ConsoleAccess`.

### Serving the web app from the server (OS3b, ADR-0116)

Development is unchanged: Vite serves the SPA on its own port and proxies `/api` and `/auth`. The server can also serve a built web app itself: build it (`pnpm --filter web build`), then set `WRAPT__WEB__DIR=apps/web/dist` (the build emits `security-headers.json` next to `index.html`; the server refuses to start without both). With the variable unset nothing is served, as before. Origins for a separate S3 endpoint or console gateway go in `[web.csp_extra]`. `GET /api/v1/version` is public. A self-hosted server runs with `WRAPT_ENV=selfhost` (`config/selfhost.toml`, `[server] auto_migrate` on); the self-host Compose file is `compose.selfhost.yaml`, driven by `wrapt server` (`docs/self-hosting.md`).

Dev frame origins (PL8-3): unset, the Vite dev server sends no policy header, as before. `WRAPT_DEV_FRAME_SRC=http://127.0.0.1:9001,http://127.0.0.1:9002` makes it send `Content-Security-Policy: frame-src 'self' <those origins>`, so a service plugin's panel on those origins can be framed, and a panel on any other origin shows "Reload to open this panel". Entries must be bare http(s) origins (no path, query, credentials, wildcard or spaces); an invalid entry stops the dev server at start.

### Licence gates

CI (`.github/workflows/licences.yml`, and `cargo xtask licence-map` in `ci.yml`) checks licences. Locally, without installing anything:

```sh
PATH=/opt/homebrew/opt/node@24/bin:$PATH node --test 'dev/licences/*.test.mjs'   # gate unit tests
PATH=/opt/homebrew/opt/node@24/bin:$PATH node dev/licences/gate.mjs npm-lock images/thread/agent-driver/package-lock.json
cargo xtask licence-map                                                          # every package declares Apache-2.0
```

The allow-list and the reviewed exceptions (each with a reason) are `dev/licences/allowlist.json`. A dependency outside it fails the `licences` workflow: replace the dependency, or add an exception with a written reason in the pull request. `pnpm licenses`, `go-licenses`, `pip-licenses` and `reuse lint` run only in CI.

### Troubleshooting

| Symptom | Fix |
|---|---|
| `error: the database is not usable` or "migrations are not applied" | Run `cargo run -p wrapt-server -- migrate` (in Compose, check `docker compose --profile app logs migrate`) |
| Port 8080 is taken | Native: `WRAPT__SERVER__LISTEN=127.0.0.1:8081 cargo run -p wrapt-server -- serve --with-worker` and `WRAPT_API_URL=http://localhost:8081 pnpm --filter web dev`. Compose: set `WRAPT_API_PORT=8081` in `.env` and use the same `WRAPT_API_URL` |
| Vite starts on 5174 instead of 5173 | Free port 5173: sign-in only accepts the configured origin `http://localhost:5173`. To use another port, also set `WRAPT__IDENTITY__PUBLIC_ORIGIN` and `WRAPT__HTTP__APP_ORIGIN` to that origin for the server |
| Sign-in answers "The request was refused" | Open `http://localhost:5173`, not `127.0.0.1:5173`: the origin must match exactly |
| `429` on a sign-in page | More than 10 anonymous sign-in requests in a minute from one address (ADR-0004); wait a minute |
| The Tasks entry is missing from the top menu | The server you run predates the module, or `migrate` has not run since: run `migrate`, restart the server, reload |
| `/tasks` is empty | Load the demo data once: `WRAPT_FIXTURES_ALLOW_DEFAULT_DB=1 cargo run -p wrapt-server -- seed` (development only) |
| The Postgres log shows `server process (PID n) exited with exit code 2`, then `terminating any other active server processes`, and the server logs pool timeouts | The Postgres container predates `init: true` in `compose.yaml`, so the postmaster is PID 1 and treats orphaned `docker exec` processes as crashed backends. Recreate it: `docker compose --profile core up -d --force-recreate postgres` (the data volume is kept), then restart the server |
| `ws proxy error` lines in the Vite log, or the reconnecting banner | The server is not running or not ready (`curl http://127.0.0.1:8080/api/health/ready`); it answers 503 until it has read the change feed and its notification listener is up. The e2e run ignores only `ECONNRESET`/`EPIPE` resets at browser teardown (`dev/e2e.sh`, `apps/web/vite-proxy-errors.ts`) |

### End-to-end tests (Playwright on the running stack)

`dev/e2e.sh` runs the Playwright journeys of ADR-0025 against a real server and Vite, the same way CI does: it migrates and seeds a **scratch** database, starts `wrapt-server serve --with-worker` and Vite on their own ports, runs `pnpm --filter web e2e`, then a CLI check (a token, `wrapt whoami` and `wrapt tools list`), and stops what it started. It never uses ports 8080 or 5173, and it refuses the shared `wrapt` database.

```sh
docker compose exec postgres createdb -U "$WRAPT_PG_USER" wrapt_e2e      # once; drop and recreate for a fresh run
WRAPT__DB__URL="postgres://$WRAPT_PG_USER:$WRAPT_PG_PASSWORD@127.0.0.1:${WRAPT_PG_PORT:-5432}/wrapt_e2e" dev/e2e.sh
```

With `WRAPT_E2E_CORE=1` the web app has no plugins, and `WRAPT_SERVER_BIN` names a server without plugins: the setup journey and the journeys that need no plugin run (`apps/web/e2e/core.spec.ts` and a few others, see `apps/web/playwright.config.ts`).

That server has no analytics. The setups of Web and Product analytics, and the journey of a contact that only Web Analytics knows, need them, so before the main run `dev/e2e-analytics.sh` starts a server of its own with the collector (ports 18083, 18084 and 15175, database `<name>_analytics`, dropped afterwards) and runs `apps/web/e2e-analytics/`. It needs a ClickHouse for tests: `WRAPT_TEST_CLICKHOUSE_URL`, `WRAPT_TEST_CLICKHOUSE_USER` and `WRAPT_TEST_CLICKHOUSE_PASSWORD`, as for the store tests below. Without the address these journeys are left out, except under `CI`, where that fails. The ClickHouse databases keep their fixed names (`analytics`, ...) and stay, so do not name one whose data matters.

Logs, traces and the HTML report land in `apps/web/test-results/` and `apps/web/playwright-report/`. The CLI login journey writes to the OS keychain, so it runs only with `WRAPT_E2E_CLI=1` (CI sets it).
| A Postgres authentication error | Your `.env` differs from the values the volume was created with (section 2, "One shared stack") |

## 1. Prerequisites

| Tool | Install |
|---|---|
| Rust toolchain | Install rustup if missing (`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \| sh`), then run `rustup toolchain install` in the repo. `rust-toolchain.toml` pins the version. |
| A C compiler and libclang | For the parser of Postgres, which checks the migrations of plugins. On a Mac: `xcode-select --install`. On Debian and Ubuntu: `sudo apt-get install build-essential libclang-dev` |
| Cargo tools | `cargo install --locked cargo-nextest@0.9.148 cargo-hakari@0.9.39 cargo-deny@0.20.2` |
| sqlx-cli | `cargo install --locked sqlx-cli@0.9.0 --no-default-features --features postgres,rustls,sqlx-toml` (used by `cargo xtask sqlx-prepare`) |
| squawk 2.70.0 | Download the binary for your platform from [the v2.70.0 release](https://github.com/sbdchd/squawk/releases/tag/v2.70.0), check its SHA-256, `chmod +x` it and put it on `PATH` (see below). `npm install --global squawk-cli@2.70.0` or `brew install squawk` also work; check that `squawk --version` prints 2.70.0. |
| gitleaks | `brew install gitleaks` (local secret scan) |
| Docker | On a Mac, Docker Desktop: its VM needs about 8 GB. Set it in Settings, Resources. |
| Node.js 24 and pnpm | `.node-version` has the Node.js version. pnpm comes with Node.js: `corepack enable`, and `package.json` pins its version |

Release binary checksums for squawk 2.70.0 (the release publishes no checksum file; the digests come from GitHub's release asset metadata):

| Platform | Asset | SHA-256 |
|---|---|---|
| macOS arm64 | `squawk-darwin-arm64` | `6d96c07032109202a43802e212b2c592d48a11b208d661b2c8814a7eca4a984a` |
| Linux x64 | `squawk-linux-x64` | `836ba2ab0c0ec30ae02c9f2cec065b341ff853765ceaa3965c22109c2f53eb1c` |

```sh
shasum -a 256 squawk-darwin-arm64     # on Linux: sha256sum squawk-linux-x64
```

## 2. Local stack

The stack (compose profile `core`) runs Postgres 17, Garage (S3-compatible store) and Mailpit (mail catcher). The optional profile `analytics` adds ClickHouse (see "Analytics (ClickHouse)").

### Tuned Postgres settings

The `postgres` service in `compose.yaml` starts with a `command:` that tunes it for development:

| Setting | Value | Why |
|---|---|---|
| `max_connections` | 300 | server pool 30 + worker 20 + test processes (about 7 each) + tools |
| `shared_buffers` | 1GB | Postgres default is 128MB |
| `effective_cache_size` | 3GB | planner hint, allocates nothing |
| `work_mem` | 16MB | per sort or hash node; fine for a single user |
| `maintenance_work_mem` | 256MB | faster index builds and vacuum |
| `random_page_cost` | 1.1 | SSD |
| `effective_io_concurrency` | 200 | SSD |
| `autovacuum_vacuum_scale_factor` | 0.05 | vacuum large tables earlier |
| `max_wal_size` | 4GB | fewer checkpoints during bulk loads |
| `track_io_timing` | on | I/O time in `EXPLAIN (ANALYZE, BUFFERS)` |
| `jit` | off | JIT costs more than it saves on short queries |

The service also sets `shm_size: 256mb` (Docker's default 64 MB `/dev/shm` is too small for parallel queries). The values come from the unmeasured PF-32 baseline; they are a starting point, not a validated gain. Docker Desktop's VM needs about 2 GB free for `shared_buffers` plus connections.

**Applying it recreates the Postgres container; your data is kept.** The data lives in the `postgres-data` volume, which the change does not touch:

```sh
docker compose --profile core up -d --force-recreate --no-deps postgres
```

Never use `down -v`, which removes volumes. Stop the server and worker first (they reconnect on their own, but running statements are cut). Check the result with `dev/check-postgres-settings.sh`, or by hand: `docker compose exec postgres psql -U "$WRAPT_PG_USER" -d "$WRAPT_PG_DB" -c 'show shared_buffers'`.

**Create `.env`.** Copy `.env.example` to `.env` (git-ignored) and replace the placeholders with real values. The commands to generate them are in the file's comments. Add your `ANTHROPIC_API_KEY` there if you need it (ADR-0092).

```sh
cp .env.example .env
```

| Task | Command |
|---|---|
| Start and wait until healthy | `docker compose --profile core up -d --wait` |
| Stop (keep data) | `docker compose --profile core down` |
| Reset (delete all data) | `docker compose --profile core down -v` |
| Check it works | `dev/check-stack.sh` |

`dev/check-stack.sh` checks Postgres (`pg_isready`, `select 1`), Mailpit (HTTP 200) and Garage (signed `PUT` then `GET` of `smoke/<timestamp>.txt`). It prints one line per check and exits non-zero on failure. It reads `COMPOSE_PROJECT_NAME` (default `wrapt`) and every stack variable in `.env.example` (including the Garage RPC secret and admin token, which compose requires) from the environment, or from an env file if they are unset: `--env-file <path>`, else `WRAPT_STACK_ENV_FILE`, else `.env`. It passes that file to every `docker compose` call. Secrets are never put on a command line.

### Ports

Every port is bound to `127.0.0.1` only. Set the variable in `.env` to change it.

| Service | Default | Variable |
|---|---|---|
| Postgres | 5432 | `WRAPT_PG_PORT` |
| Garage S3 API | 3900 | `WRAPT_S3_PORT` |
| Garage admin API | 3903 | `WRAPT_S3_ADMIN_PORT` |
| Mailpit SMTP | 1025 | `WRAPT_SMTP_PORT` |
| Mailpit web UI | 8025 | `WRAPT_MAILPIT_UI_PORT` |
| ClickHouse HTTP (profile `analytics`) | 8123 | `WRAPT_CH_PORT` |

### One shared stack

`compose.yaml` sets `name: wrapt`, so `docker compose` in any worktree addresses the same containers.

- Start the stack from the main checkout.
- Postgres and Garage keep the credentials of their first start in their volumes. Every worktree must use the same stack values. Copy only the stack variables into a worktree's `.env`, never the `ANTHROPIC_API_KEY` line.
- If `dev/check-stack.sh` reports a 403 from Garage or a Postgres authentication failure, your credentials differ from the ones the volume was initialised with. Use the original values, or reset with `down -v`.
- To test the stack without touching the shared one, use another project name, other ports and a separate env file: `docker compose -p wrapt-smoke-1 --env-file <file> --profile core up -d --wait`, then `COMPOSE_PROJECT_NAME=wrapt-smoke-1 dev/check-stack.sh --env-file <file>`, then `docker compose -p wrapt-smoke-1 --env-file <file> --profile core down -v`.

### Other profiles

`app` runs `migrate`, `server` and `worker` from one image built by `dev/app.Dockerfile` (see "Run the app"); the SPA dev server runs natively.

### Analytics (ClickHouse)

The `analytics` profile runs one ClickHouse 26.8 container (`clickhouse/clickhouse-server:26.8.36.3-alpine`, ADR-0061, ADR-0092) for the analytics store. It is optional: without it the app starts and every other module works.

**`.env` keys.**

| Key | Meaning |
|---|---|
| `WRAPT_CH_PASSWORD` | Required to use ClickHouse. Choose a local password. Setting it also switches on the app's ClickHouse wiring |
| `WRAPT_CH_USER` | Admin user, default `wrapt` |
| `WRAPT_CH_PORT` | Host port, default `8123` (HTTP only, bound to `127.0.0.1`) |

The container refuses to start with an empty `WRAPT_CH_PASSWORD` ("set WRAPT_CH_PASSWORD in .env"). The other profiles do not need these keys.

**Start it.**

```sh
docker compose --profile core --profile analytics up -d --wait
curl http://127.0.0.1:8123/ping          # Ok.
```

With the Compose app, add the profile and `migrate` waits for ClickHouse and runs its schemas: `docker compose --profile core --profile analytics --profile app up -d --build --wait`. Natively, run `cargo run -p wrapt-server -- migrate` as usual. The app derives its `[clickhouse]` settings from the `.env` keys (`http://127.0.0.1:<WRAPT_CH_PORT>`); an explicit `WRAPT__CLICKHOUSE__URL` wins, and an empty one means "not configured".

**What `migrate` prints.**

- `clickhouse: not configured, skipped`: `WRAPT_CH_PASSWORD` is unset.
- `clickhouse analytics: applied [...], skipped [...]`: the versions run now and the ones already in the ledger (`analytics.schema_migrations`).

**A shell.** Read the password from your `.env` into the shell yourself; do not paste it into history or logs.

```sh
docker exec -it wrapt-analytics-1 clickhouse-client -u "$WRAPT_CH_USER" --password
```

**When ClickHouse is not configured or not running.**

- Not configured: `migrate` skips it and the server and worker log `clickhouse: not configured, analytics store skipped`.
- Configured but not running: the server and worker start and log a warning (`clickhouse is configured but unreachable; the analytics store is unavailable until it is started`). `wrapt-server migrate` fails with a message naming the URL. Start the profile (`docker compose --profile analytics up -d`), or unset `WRAPT_CH_PASSWORD` to run without ClickHouse.
- The schema is behind or modified: the server and worker refuse to start and say to run `wrapt-server migrate`. A schema that is ahead (after a rollback of the binary) is accepted.

Readiness (`/api/health/ready`) does not depend on ClickHouse. Data lives in the `clickhouse-data` volume; `docker compose --profile analytics down -v` deletes it.

## 3. Database tests

Tests that use a database (`wrapt_testkit::TestDb`) need a running Postgres.

1. Start the stack: `docker compose --profile core up -d --wait`.
2. Run the tests: `cargo nextest run --workspace --locked --profile ci`.

**Test binaries.** A package's integration tests are grouped into a few binaries (`tests/<group>/main.rs`, for example `wrapt-app`'s `api`, `mcp`, `privacy` and `analytics`); each former test file is a module of its group (`tests/<group>/<file>.rs`), so a test is named `<package>::<group> <file>::<test>`. Run one former file with a substring filter, `cargo nextest run -p wrapt-app --test mcp mcp_boards::`, or exactly with `-E 'test(/^mcp_boards::/)'`; several files of one group take several filters (`--test privacy privacy_api:: privacy_sweep::`). Run the tests with nextest, which starts one process per test; plain `cargo test` runs all modules of a binary in one process, so statics, environment variables and global subscribers set by one module reach the others. `wrapt-ab-stats` keeps its four binaries (`golden`, `simulation`, ...), which the nightly workflow runs by name. A new integration test is a module of a group (module author guide, "Tests"). CI builds the test binaries in six legs, listed in `dev/test-legs/legs.mjs`: a new `wrapt-app` group lands in `app-3` and a new package in `modules` (or in `app-3` if it depends on `wrapt-app`) unless the file names another leg, so move a big new group or package to a leg with room there (the `cargo-timings-<leg>` artifact of a CI run shows each leg's compile times).

**How `TestDb` finds the server.**

1. `WRAPT_TEST_DATABASE_URL`, if set, for example `postgres://harness:<password>@127.0.0.1:5432/postgres`.
2. Otherwise a URL built from `WRAPT_PG_USER`, `WRAPT_PG_PASSWORD` and `WRAPT_PG_PORT`, read from the environment or from `.env`, with host `127.0.0.1`.

The URL must name a superuser on a maintenance database such as `postgres`. Compose's `WRAPT_PG_USER` is a superuser, so the default works.

**What `TestDb` does.**

- It builds one template database, `wrapt_tpl_<hash>`, by running every migrator. The hash covers the bootstrap SQL, each migration's version and checksum, and `wrapt_db::migrate::TEMPLATE_FORMAT`, so a changed migration gets a new template. Bump `TEMPLATE_FORMAT` whenever sqlx is upgraded or anything else that shapes a migrated database outside the migration files changes (sqlx's history-table DDL, for one); a unit test in `wrapt-db` compares `TEMPLATE_FORMAT_SQLX_VERSION` with the sqlx in `Cargo.lock` and fails with the instruction. Concurrent test processes build it once.
- Each test gets its own clone, `t_<uuidv7>`, and the clone is removed when the test ends. A test may end with `db.close().await`, which closes both pools and drops the database on the test's own runtime. Dropping the `TestDb` instead is also enough and does not wait: it marks both pools closed and force-drops the database from a helper thread, which terminates any connection still open. A `close` that fails or is cancelled leaves the removal to the drop.
- `TestDb::db()` connects as `harness_app` (the production role model), `TestDb::admin()` as the superuser.

**Store tests (Garage).** Tests of `wrapt-files` and `wrapt-app` that need an S3 store read `WRAPT_TEST_S3_ENDPOINT`, `WRAPT_TEST_S3_REGION` (`garage`), `WRAPT_TEST_S3_ACCESS_KEY` and `WRAPT_TEST_S3_SECRET_KEY`; each test creates its own buckets under a random prefix. When they are unset, those tests skip with a message, except under `CI`, where they fail. To run them against the shared stack, export the four from your `.env` values (`http://127.0.0.1:3900`, region `garage`, `WRAPT_S3_ACCESS_KEY`, `WRAPT_S3_SECRET_KEY`); an orchestration lane runs its own Garage container instead.

**Store tests (ClickHouse).** Tests of `wrapt-clickhouse`, the analytics schema (`crates/apps/app/tests/analytics/clickhouse_*.rs`) and the migrate wiring read `WRAPT_TEST_CLICKHOUSE_URL` (for example `http://127.0.0.1:8123`), `WRAPT_TEST_CLICKHOUSE_USER` and `WRAPT_TEST_CLICKHOUSE_PASSWORD`. When they are unset, those tests skip with a message, except under `CI`, where they fail. Each test creates databases with a random `t<12 hex>_` prefix and drops them afterwards; `WRAPT_TEST_KEEP_DB=1` keeps them. The user must be able to `CREATE USER` and `GRANT` (the Compose service sets `CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1`). An orchestration lane runs its own container rather than using the shared stack's:

```sh
docker run --init -d --name <name> -p 127.0.0.1:<port>:8123 \
  -e CLICKHOUSE_USER=harness -e CLICKHOUSE_PASSWORD=<password> \
  -e CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1 --ulimit nofile=262144:262144 \
  clickhouse/clickhouse-server:26.8.36.3-alpine
```

**Keeping databases.** A test that panics keeps its database. `WRAPT_TEST_KEEP_DB=1` keeps every database, so you can inspect it with `psql`. List and drop kept databases:

```sql
SELECT datname FROM pg_database WHERE datname LIKE 't\_%' ORDER BY datname;
DROP DATABASE "t_<uuidv7>" WITH (FORCE);
```

Old templates are not dropped automatically. A template cannot be dropped until it is unmarked:

```sql
SELECT datname FROM pg_database WHERE datname LIKE 'wrapt_tpl_%';
ALTER DATABASE "wrapt_tpl_<hash>" WITH IS_TEMPLATE false;
DROP DATABASE "wrapt_tpl_<hash>" WITH (FORCE);
```

**Roles stay in the cluster.** Roles are cluster-wide, so dropping databases does not remove `harness_migrator`, `harness_app` or the per-schema `harness_<schema>` roles. They are harmless and reused. The `fx_*` fixture schemas' roles can be dropped (`DROP ROLE harness_fx_widgets`) once no database uses them.

**Link graph tests.** `wrapt-graph`'s tests use the fixture crates `wrapt-fixture-widgets` and `wrapt-fixture-gadgets` as stand-in modules (their migrations carry the generated graph grants) and register the fixture prefixes `WG` and `GD` in code. The fixture prefixes' key sequences exist only in test databases: `crates/platform/graph/tests/support` creates them in each clone as `harness_migrator`, with the same statements `cargo xtask new-prefix` writes.

**Event tests.** `wrapt-events`' tests use the fixture crates as emitting modules (their migrations carry the generated events grants, and `fx_widgets` has the standard `processed_event` table and a `tally` table for consumer tests). Tests that need events published and consumed call `wrapt_testkit::events::drain(&events, &db)`; `assert_emitted!` checks the outbox inside the writing transaction. A few tests run concurrent writers, publishers and readers on a larger pool; they take under a second each.

**Jobs tests.** `wrapt-jobs`' tests drive leases, backoff, schedules and singleton leases with a manual clock (`wrapt_testkit::manual_clock`); real-time waits poll with a 30-second cap, so they finish in milliseconds on a quiet machine and survive a loaded one. The concurrency tests run four workers, each with its own small pool. `wrapt_testkit::jobs::drain_until_idle` (feature `jobs`) runs every due job and advances the manual clock through backoffs; queue rows must exist first (`Jobs::sync`). The `events.partitions` and `threads.event_partitions` jobs run their DDL as `harness_migrator`, so their tests pass `TestDb::admin()` as the DDL pool; locally, use a pool logged in as the Compose superuser.

**Mail tests.** `wrapt-mail`'s and `wrapt-app`'s mail tests send real email to a Mailpit and read it back through its API. They read `WRAPT_TEST_MAILPIT_SMTP` (`host:port`) and `WRAPT_TEST_MAILPIT_API` (base URL); without them a Mailpit test prints a skip line and passes, except under `CI` (GitHub sets it), where it fails. Point them at a Mailpit of your own rather than the shared stack's, so tests do not fill the inbox you read: `docker run --init -d --name <name> -p 127.0.0.1:<smtp port>:1025 -p 127.0.0.1:<api port>:8025 axllent/mailpit:v1.31.6`. Each test sends to its own `t-<uuid>@wrapt.example` address, so tests can share one Mailpit.

**Search relevance tests.** `wrapt-search`'s `relevance` test module (in the `search` test binary) runs a judged evaluation set of 200 queries (`crates/services/search/impl/tests/data/relevance/`) through the real query service and fails below the thresholds in `tests/relevance/eval.rs`; `WRAPT_SEARCH_EVAL_DUMP=<file>` writes every query's complete response, to prove that a query change leaves results identical. There is no search latency or load test (ADR-0011).

**Connection budget.** One test process holds at most about 7 connections (4 for `harness_app`, 2 admin, 1 maintenance). Nextest runs as many processes as CPU cores, so 10 cores can use about 70 of Postgres's default `max_connections = 100`, and other clients count too. If tests fail with "too many clients", lower parallelism (`cargo nextest run --test-threads 4 ...`) or raise the limit and restart Postgres:

The compose Postgres already runs with `max_connections=300` (see "Tuned Postgres settings"), which covers about 40 test processes. Command-line settings from `compose.yaml` win over `ALTER SYSTEM`, so to change a value edit `compose.yaml` and recreate the container.

For faster local tests you may also set `fsync`, `synchronous_commit` and `full_page_writes` to `off` the same way. Do that only on a Postgres you can lose.

### Volume seed for performance work

`dev/perf/seed-volume.sh` fills a migrated, seeded database with realistic volume (about 50k tasks, 122k search documents, 48k inbox items; fictional data only) so plans and statement counts match a large company. Use a **separate** throwaway database or container, never the one you work in; it refuses to run twice on the same database.

```sh
# Point every command at the throwaway database explicitly; without this they use the checkout's
# development database. Use the container's host port, a free listen port and development mode.
export WRAPT__DB__URL=postgres://harness:perf@127.0.0.1:<port>/harness
export WRAPT__SERVER__LISTEN=127.0.0.1:<free port>
export WRAPT_ENV=development
cargo run -p wrapt-server -- migrate && WRAPT_FIXTURES_ALLOW_DEFAULT_DB=1 cargo run -p wrapt-server -- seed   # fixture people first
dev/perf/seed-volume.sh <postgres-container> 1 0                                # scale 1, no blobs; 0.05 for a smoke run
docker exec <postgres-container> psql -U harness -d harness -c 'ANALYZE'       # refresh planner statistics
# then, to measure: cargo run -p wrapt-server -- serve   (with the same three variables)
```

`seed-volume.sh` selects the database with `PGDATABASE` (default `wrapt`) and the user with `PGUSER`.

## 4. Migrations

Each crate that owns a Postgres schema has its migrations in `crates/<...>/migrations/`, a `sqlx.toml` that names its schema and migration table, and an entry in `crates/platform/db/migrators.toml`, which fixes the order migrators run in. See ADR-0003.

**Write a migration.**

```sh
cargo xtask new-migration --package <crate> --schema <schema> <slug>        # first migration of a crate
cargo xtask new-migration --package <crate> <slug>                          # later ones
cargo xtask new-migration --package <crate> --no-transaction <slug>         # CREATE INDEX CONCURRENTLY
cargo xtask new-migration --package <crate> --schema <second> <slug>        # a platform crate's second schema
```

**Two schemas in one crate.** A platform crate may own two schemas (`wrapt-events` owns `events` and `audit`). The schema its `sqlx.toml` names keeps `migrations/`; the second gets `migrations-<schema>/`, its own history table `<schema>._sqlx_migrations` and its own `migrators.toml` entry with `migrations = "migrations-<schema>"`. A file may reference only the schema of its own directory. An entry may add `privileges = "append-only"` (as `audit` does): the schema role then gets only `SELECT, INSERT` on its tables, also on partitions created later.

**Removing a module's schema.** When a module is removed, replace its `[[migrator]]` entry with a `[[retired]]` entry (`schema`, `reason`) in `migrators.toml`. `cargo xtask db migrate` (and `wrapt-server migrate`) then drops the schema where it still exists, including its history table, and revokes the schema role's grants on the live schemas, one object at a time; the role itself stays. A grant on an object `harness_migrator` cannot manage (for example a partition created at runtime by another role) stays, and the migrate step logs a warning naming the object and the `REVOKE` to run by hand. See ADR-0003, "Retiring a schema".

**Partitions created at runtime.** Partition jobs create their partitions as `harness_migrator`. A partition the migrate step's login role owns (the threads sweep created them that way until 2026-10-27) is handed to `harness_migrator` by the next `cargo xtask db migrate` (or `wrapt-server migrate`), with the schema role's default table privileges. A partition it cannot hand over, for example one locked by a running query for more than 5 s, stays as it is with a warning naming it and the statements to run by hand; the next migrate tries again. See ADR-0003, "Partitions created at runtime".

The first migration of a crate also creates its `sqlx.toml` and its `migrators.toml` entry, and prints the three items the crate must export (`SCHEMA`, `MIGRATOR`, `migrator_spec`). It also creates or updates the crate's `build.rs` so that adding a migration rebuilds the crate (`sqlx::migrate!` cannot track a new file on stable Rust); `cargo xtask arch-check` fails a migrator crate whose build script does not print `cargo:rerun-if-changed=<dir>` for each of its migration directories. The default form runs in a transaction. The no-transaction form holds exactly one statement and exists for `CREATE INDEX CONCURRENTLY`. Write the index without `IF NOT EXISTS`: that clause would skip an invalid index left by an earlier failed build and hide it. If a concurrent build fails, Postgres leaves an invalid index behind; sqlx records nothing for the failed migration. `run_all` checks the schema after every no-transaction migration and fails with an error naming the invalid index: drop it (`DROP INDEX <schema>.<name>`), fix the cause, and re-run, which applies the migration again.

**Rules.** `cargo xtask arch-check` enforces them:

- the file has the standard header (`SET lock_timeout` and `SET statement_timeout`, or the three-line no-transaction header);
- it touches only its own schema;
- foreign keys point only to `identity."user"(id)` and `graph.entity(id)`;
- no enums;
- forward-only: applied migrations are never edited and there are no down migrations;
- only statements on the allow-list;
- `GRANT` only for derived grants on platform objects (below).

**Derived grants on platform schemas.** A module's role reaches the `graph`, `events`, `audit` and `jobs` schemas only through the privileges listed in `crates/platform/graph/grants.toml`, `crates/platform/events/grants.toml` and `crates/platform/jobs/grants.toml` (ADR-0002 enforcement 4). Do not write those `GRANT`s by hand:

```sh
cargo xtask new-grants --package <crate>                # USAGE on schemas graph, events, audit, jobs and the table privileges
cargo xtask new-prefix <PREFIX> --package <crate>       # graph.key_seq_<p> in wrapt-graph, and USAGE on it for <crate>
```

`arch-check` admits a `GRANT` in a module, service or fixture migration only when the object, every privilege and the grantee (the crate's own `harness_<schema>` role, without grant option, `ALL` or column lists) match a `grants.toml` entry. A crate that grants anything from a platform file must grant all of it, and every module crate must. `REVOKE` and grants in platform migrations stay forbidden. At startup, `wrapt_graph::Graph::check_database` reports a missing role, schema, table or sequence privilege and a registered prefix without its sequence.

| Command | What it does |
|---|---|
| `cargo xtask squawk` | Lints every migration with squawk, using `.squawk.toml`. |
| `cargo xtask db migrate [--create-database]` | Runs all migrators on the database in `DATABASE_URL`. The URL comes from the environment, never from a flag. |
| `cargo xtask sqlx-prepare [--check]` | Refreshes (or verifies) the committed `.sqlx` query data of every crate that uses sqlx query macros, in dependency order (a crate after the crates it depends on, dev-dependencies included). Needs `DATABASE_URL` for a migrated database. |
| `cargo xtask new-grants --package <crate>` | Writes the crate's derived-grants migration from every platform `grants.toml`. |
| `cargo xtask new-prefix <PREFIX> --package <crate>` | Writes the key sequence migration in `wrapt-graph` and the owning crate's `USAGE` grant on it. |

Example for the query data:

```sh
export DATABASE_URL=postgres://harness:<password>@127.0.0.1:5432/wrapt_sqlx
cargo xtask db migrate --create-database
SQLX_OFFLINE=false cargo xtask sqlx-prepare
```

`SQLX_OFFLINE=true` (set in CI, and a good default locally) makes the query macros read `.sqlx` instead of a database, so builds and clippy need no Postgres.

**Production.** `harness_migrator` and `harness_app` must be provisioned before the first deploy: `harness_migrator` as `LOGIN CREATEROLE` with `CREATE` on the database, `harness_app` as `LOGIN` with nothing else (production prerequisites in ADR-0003). `run_all` creates the per-schema roles. Locally a superuser creates them.

## 5. Checks

`cargo xtask check` runs the Rust checks below. Run them individually when you need to:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p wrapt-app -p wrapt-server -p wrapt-worker --no-default-features --all-targets --locked -- -D warnings
cargo nextest run --workspace --locked --profile ci
cargo test --doc --workspace --locked
cargo xtask arch-check
cargo xtask module-conformance
cargo xtask squawk
cargo xtask refs-grammar --check
cargo xtask openapi --check
cargo deny check
cargo hakari generate --diff && cargo hakari manage-deps --dry-run && cargo hakari verify
docker compose --env-file .env.example --profile core config --quiet
docker compose --env-file .env.example --profile '*' config --format json | jq -e '
  ([.services[] | .ports[]? | .host_ip == "127.0.0.1"] | all)
  and ([.services[] | (.network_mode // "") | (. == "" or . == "bridge" or . == "none")] | all)
  and ([(.networks // {})[] | ((.driver // "bridge") == "bridge") and ((.external // false) | not)] | all)'
gitleaks git --redact --exit-code 1
```

The `app` profile's startup order is checked the same way: `docker compose --env-file .env.example --profile '*' config --format json | jq -e '(.services.server.depends_on.migrate.condition == "service_completed_successfully") and (.services.worker.depends_on.migrate.condition == "service_completed_successfully") and (.services.migrate.depends_on.postgres.condition == "service_healthy")'`.

The last three are not part of `cargo xtask check`: run them yourself when you change `compose.yaml` or before pushing. The `jq` check keeps every published port on `127.0.0.1` and every service on a bridge network, which keeps the development stack private (section 6).

**Two builds.** The feature `bundled-plugins` of `wrapt-app`, `wrapt-server` and `wrapt-worker` compiles our plugins into the server. It is on by default. A build with `--no-default-features` is the core alone: the platform, the services, the shell, Threads, Loops and projects. It has no plugin's crate, schema, role, job, tool or setting, and it answers a plugin's REST paths, agent tools and CLI commands with `plugin_unavailable`. A package of the plugin from a marketplace (tier `process`) can be installed there: it takes over the row, the paths, the scopes and the toolsets that are kept for it. A build that contains the plugin refuses the package. `dev/pack-plugin.sh tasks` makes the package of Tasks for your computer: the program, the screens and what is in `crates/plugins/tasks/package`. Tasks needs Wrapt 0.2.0, and your own build counts as the version in `Cargo.toml`, which is older: start the server with `WRAPT__RELEASE__VERSION=0.2.0` to install it there. A change to the app has to compile and pass its tests in both:

```sh
cargo run -p wrapt-server --no-default-features -- serve
WRAPT_TEST_CORE_ONLY=1 cargo nextest run -p wrapt-app -p wrapt-server -p wrapt-worker -p wrapt-plugin-counters -p wrapt-plugin-tasks -p wrapt-plugin-boards --no-default-features
```

`WRAPT_TEST_CORE_ONLY=1` makes `wrapt_testkit::TestDb` build databases with the core's schemas only; tests of the core build need it. A test that needs a plugin has `#[cfg(feature = "bundled-plugins")]`. The tests of Tasks' API, agent tools and GitHub events run twice from the same files: in `wrapt-app` with the module that is compiled in, and in `wrapt-plugin-tasks` with the program (`crates/apps/app/tests/support/tasks_form.rs` is the difference). A test that compares a list of the whole app keeps one list and takes the absent plugins' names out with `crates/apps/app/tests/support/build.rs`. `xtask`'s test `core_build` fails when a crate of a plugin gets into the core build, and `crates/apps/app/tests/plugins/core_build.rs` holds the lists of the core's schemas and roles.

**OpenAPI document and TypeScript types.** `cargo xtask openapi` writes the API's OpenAPI 3.1 document, generated from the handlers' annotations (ADR-0004), into two files: the server's, `crates/apps/server/openapi.json` (by running `cargo run -p wrapt-server -- openapi`, which needs no configuration or database), and the fixture API's, `crates/fixtures/widgets/openapi.json` (by running `cargo run -p wrapt-http --example openapi`; KR7's tests use it). Run it after changing a route, a DTO or a schema, and commit the result; `--check` (CI `drift`) fails when either file is stale. Then run `pnpm --filter @wrapt/api-client openapi:gen` to regenerate the TypeScript types from the server's document (and the test-only fixture types from the fixture's); `openapi:check` (CI `web`) fails when they are stale.

**Event payload schemas.** `cargo xtask events` writes every registered event type's payload schema to `docs/events/<type>.v<n>.json` (from `wrapt-server events`, no configuration or database). Run it after changing an event payload and commit the result; `--check` (CI `drift`) fails when the files are stale, and `--breaking origin/main` (CI `lint`, pull requests) fails when a published version changed incompatibly: add a new version with an upcaster instead (ADR-0006).

**`.sqlx` data.** `cargo xtask sqlx-prepare` first runs each crate's `cargo check` and then `cargo sqlx prepare`, with `--lib` for a crate whose query macros are all in its library, so each crate's `.sqlx` holds only its own queries (arch-check lints them per crate).

**Reference grammar vectors.** `cargo xtask refs-grammar` writes `crates/platform/core/testdata/refs-grammar.json`: the ref grammar's regular expressions and test vectors for parsing, `[[ref|label]]` and extraction from Markdown, generated from `wrapt_core::refs` (ADR-0008). Run it after changing `wrapt_core::refs` and commit the result; `--check` (CI `lint`) fails when the file is stale. The SPA's `parseRef` must pass the same vectors (ADR-0026).

**A/B statistics golden vectors (DT8, ADR-0072).** `wrapt-ab-stats`' golden tests read committed vectors in `crates/modules/ab/stats/tests/golden/*.json`, produced by independent oracles: `gbstats` pinned by GrowthBook commit (`packages/stats`, with GrowthBook's own hashed requirements), `ssrm-test` 0.1.5 for the sequential SRM test, and `scipy` for the power planner, Holm and Benjamini–Hochberg. Regenerate them only when you change the generator or a pin: `crates/modules/ab/stats/golden/regenerate.sh` (needs `python3` ≥ 3.9 with `venv`, `git`, and network access to PyPI and GitHub; about two minutes, longer on the first numpy import). It builds a throwaway virtualenv in `target/ab-stats-golden/`, installs nothing globally and deletes the environment afterwards (`--keep-venv` keeps it; `--out DIR` writes elsewhere). To check the engine against freshly generated vectors without touching the committed ones: `crates/modules/ab/stats/golden/regenerate.sh --out /tmp/ab-golden && AB_STATS_GOLDEN_DIR=/tmp/ab-golden cargo nextest run -p wrapt-ab-stats --test golden`. Per-PR CI does not run the script; the nightly `ab-stats-nightly.yml` does. The simulation tests take `AB_STATS_SIM_SEED` and `AB_STATS_SIM_RUNS` (defaults: a fixed seed and 10,000 runs).

**Analytics SDKs (DT1, ADR-0063).** The tracker, the Node SDK, their shared core and the wire vectors are pnpm workspace packages under `sdks/`, so `pnpm typecheck`, `pnpm lint`, `pnpm format:check` and `pnpm test:unit` cover them. The rest:

```sh
pnpm --filter @wrapt/analytics-web build && pnpm --filter @wrapt/analytics-web size   # size is a report, never a gate
pnpm --filter @wrapt/analytics-web test:e2e   # CI runs Chromium, Firefox and WebKit
cd sdks/analytics-go && gofmt -l . && go vet ./... && go test -race -count=1 ./...
```

The SDKs point at any endpoint (`host`, `apiHost`); until `wrapt-collect` exists (DT3) the tests use the fake receiver in `sdks/conformance`.

**Flags SDKs (DT9, ADR-0071).** `@wrapt/flags-core` (the vendored GrowthBook JS core behind our evaluator), `@wrapt/flags-web` (the browser `flags` module, `x.js` and the combined `sx.js`) and `@wrapt/flags-node` are pnpm workspace packages, so the root scripts cover their unit tests, lint, typecheck and format. `wrapt_ab_stats::assign` is the Rust re-implementation of the hashing; `sdks/conformance/vectors/flags/` holds GrowthBook's `cases.json`, the Rust-generated assignment vectors, the scenario vectors and the signed-policy vectors that every SDK runs. The rest:

```sh
pnpm --filter @wrapt/analytics-web build && pnpm --filter @wrapt/flags-web build
pnpm --filter @wrapt/flags-web size       # report only, never a gate
pnpm --filter @wrapt/flags-web test:e2e   # CI runs Chromium, Firefox and WebKit
cd sdks/flags-go && gofmt -l . && go vet ./... && go test -race -count=1 ./...
WRAPT_UPDATE_VECTORS=1 cargo nextest run -p wrapt-ab-stats --test assign   # regenerate assignment.json
```

The vendored GrowthBook cores stay byte-identical (SHA-256 manifests checked by tests): re-vendor with `node sdks/flags-core/scripts/vendor-growthbook.mjs --write` or `sdks/flags-go/scripts/vendor-growthbook.sh`, never by hand. The SDKs point at configurable `flagsHost` and `apiHost` endpoints; until DT10 publishes payloads and DT3 serves `/_hx/policy`, the tests use the fake flags server in `sdks/conformance`.

## 6. Configuration

Binaries load settings with `wrapt-config`, in this order (later wins):

1. `config/default.toml`
2. `config/<env>.toml`, where `<env>` is `WRAPT_ENV` (default `development`; letters, digits, `_` and `-` only); this file is optional
3. environment variables named `WRAPT__SECTION__KEY`

`WRAPT_CONFIG_DIR` sets the directory (default `./config`). For example, `WRAPT__TELEMETRY__LOG_FILTER=debug` sets `log_filter` in the `[telemetry]` section. Secrets in the config are typed `Secret` and appear as `[redacted]` in logs.

`wrapt-server` and `wrapt-worker` share one configuration (ADR-0002): `[server] listen` (default `127.0.0.1:8080`), `[http]` (KR7's `HttpConfig`; `app_origin` must equal `[identity] public_origin`), `[db] url`, `[migrator] url` (migrations and partition maintenance; defaults to `[db] url` in `development` only), `[identity]`, `[telemetry]`, `[worker] queues` (empty: all), `[release]` and `[environment] data_mode`. `config/default.toml` holds production-safe defaults (no origin: production must set it), `config/development.toml` the local run's values.

**`[mail]`** (ADR-0015 as built). Mail is off unless the section says otherwise (`config/default.toml`); `config/development.toml` sends through the stack's Mailpit:

```toml
[mail]
transport = "smtp"                          # "disabled" (the default) or "smtp"
from = "Wrapt <wrapt@wrapt.example>"
retention_days = 90                          # how long sent and failed records are kept
[mail.smtp]
host = "127.0.0.1"                           # `mailpit` inside Compose (the app profile sets it)
port = 1025
tls = "none"                                 # "none" (development only), "starttls" or "tls"
timeout_secs = 20                            # the budget of one delivery attempt (1-30)
# username / password: optional, together; never with tls = "none"
```

In development `WRAPT__MAIL__SMTP__PORT` is derived from `WRAPT_SMTP_PORT` in `.env` when it is not set, so a changed Mailpit port needs no second edit. A real SMTP relay is a configuration switch (ADR-0092); put its credentials only in `.env` (`WRAPT__MAIL__SMTP__USERNAME`, `WRAPT__MAIL__SMTP__PASSWORD`).

**`[ai]`** (ADR-0013 as built, SV5). AI is off without a key. The key is never written in a TOML file: it comes only from `WRAPT__AI__ANTHROPIC__API_KEY`, which in development is derived from `ANTHROPIC_API_KEY` in `.env` when it is not set (Compose forwards it to the app profile the same way; an empty value means off). The rest has defaults:

```toml
[ai.anthropic]
base_url = "https://api.anthropic.com"      # https only; plain http only for loopback (tests)
inference_geo = "global"
[ai.lanes]                                  # per-process concurrency of model requests
interactive = 16                            # a person is waiting
pipeline = 8                                # jobs and workflow steps
bulk = 4                                    # batch-like work, re-runs
```

Routes are changed at runtime by an admin through the setting `ai.route_overrides` (model, effort, or `disabled` per route id). Spend and rate limits live in the Anthropic console; there are no budgets in the app. The opt-in live smoke test makes one tiny Haiku call and one web search through the real wiring with the key from the checkout's `.env` (never run in CI, never prints the key): `WRAPT_AI_LIVE=1 WRAPT_AI_LIVE_ENV_DIR=<checkout with .env> cargo nextest run -p wrapt-app --run-ignored only -E 'binary(ai_live)'` (with `WRAPT_TEST_DATABASE_URL` set, section 3).

**`[privacy]`** (ADR-0019 as built, SV7). One key, `pepper` (secret, base64 of at least 32 bytes), from `WRAPT__PRIVACY__PEPPER`. Required outside `development` and `test`; see "Privacy (SV7)" above for the development fallback, how to generate one and the restore step.

**`[retention]`** . How many days each growth table keeps its rows. Every key is a number of days named `<schema>_<table>_days` (a purge of soft-deleted content ends in `_trash_days`); **`0` means keep**, so the module's housekeeping job skips that table, and so does a key a config file leaves out (a custom config without this section deletes nothing). The values `config/default.toml` ships are the owner-approved horizons (decisions of 2026-12-03): job-like rows 30 days, resolved failures and bookkeeping 90, import and sweep evidence 180 or 365, dead sessions and credentials 30 to 180, the trash of threads and CRM people 30, `loops.run` 365, `notes.version` 90, `ai.call` 30, interim experiment snapshots 365. A self-hoster changes one in `config/<env>.toml` or with `WRAPT__RETENTION__<KEY>=<days>`, for example `WRAPT__RETENTION__AI_CALL_DAYS=0` to keep every model call; a value above 36500 (a century) is refused at start, and an unknown key is refused like in every section. Notes, tasks, boards, CRM records, campaign verdicts, the revenue ledger and the audit trail have no key: they are never deleted by age. The section is only the numbers. Each module deletes from its own tables in its own housekeeping job (ADR-0002), through `wrapt_db::retention`: a `Rule::new(SCHEMA, "<table>", "<timestamp column>")`, optionally `.only_where("<predicate>")` (for example `resolved_at IS NOT NULL`; the predicate may use `$3` for a `Bound`, such as the replay bound of the event feed) and `.batch(n)`, then `rule.purge(db, cx, config.retention.<key>, bound)`. A purge deletes the oldest rows first, at most 5,000 per statement (the batch size may be lowered, never raised), each statement in its own short transaction as the module's schema role, skips rows another transaction holds, runs at most 200 batches per call and reports `more` when it stopped early, so the next scheduled run continues. Index the timestamp column (expand-only migration) before wiring a rule. The two trash horizons, `threads_thread_trash_days` and `crm_person_trash_days`, are not `Rule`s: they set the default of the privacy sweeper rules `threads.trash` and `crm.person_trash`, which delete one entity at a time with everything that hangs off it and skip entities under a legal hold (0 registers the rule as indefinite; an admin retention override wins). Their tests: `cargo nextest run -p wrapt-threads --test threads trash::` and `cargo nextest run -p wrapt-crm --test crm person_trash::`. The history and meeting keys of retention D4 and D6 work the same way: `loops_run_days`, `notes_version_days`, `shell_inbox_occurrence_days`, `ai_call_days`, `meetings_calendar_event_days`, `experiments_result_snapshot_days`, `experiments_payload_days`, `campaigns_ad_spend_day_days` and `campaigns_ad_reach_window_days` set the defaults of their modules' sweeper rules (`loops.run`, `notes.version`, `shell.inbox_occurrence`, `ai.call_records`, `meetings.calendar_event`, `ab.result_snapshot`, `ab.payload`, `campaigns.ad_spend_day`, `campaigns.ad_reach_window`), so legal holds and the admin override apply. `meetings_calendar_event_days` also covers all-day events, counted from their last day plus 36 hours (they carry a date, stored in `meetings.calendar_event.ends_on`); an all-day event cached before 2026-12-06 has no date and stays until its next sync rewrites it (test: `cargo nextest run -p wrapt-meetings --test meetings retention_histories::`). The tests: `cargo nextest run -p wrapt-db --test db retention::`, `cargo nextest run -p wrapt-config`, `cargo nextest run -p wrapt-app --test instance config::`.

**`[db]` lookup pool** (PJ8i). Besides the process pool, each server and worker process opens a small pool the projects registry answers its lookups from, so a request that holds a pool connection never waits on the same pool for its lookup. `lookup_max_connections` (default 4, 1 to 100; `WRAPT__DB__LOOKUP_MAX_CONNECTIONS`) and `lookup_acquire_timeout_ms` (default 2000; a full pool answers `503` within it). Count them in the Postgres connection budget (up to 4 more per process). `LISTEN` connections come from a third lazy pool, `listener_max_connections` (default 8, 5 to 100; `WRAPT__DB__LISTENER_MAX_CONNECTIONS`), also counted in the budget.

**`.env` in development.** When `WRAPT_ENV` is unset or `development`, the binaries also read the first `.env` in the current directory or its parents. Values already in the process environment win, and nothing is written back. When `WRAPT__DB__URL` is not set, they build it from `WRAPT_PG_USER`, `WRAPT_PG_PASSWORD`, `WRAPT_PG_HOST` (default `127.0.0.1`), `WRAPT_PG_PORT` (default `5432`) and `WRAPT_PG_DB` (default `wrapt`). Outside `development` nothing reads `.env`.

**Commands.** `wrapt-server [serve] [--with-worker]`, `wrapt-server migrate [--generation N]` (the deploy step: migrations, the identity and settings roles' derived grants, then `Jobs::sync`; the generation defaults to the current Unix time), `wrapt-server seed`, `wrapt-server openapi`, `wrapt-server announce-release` (KR11: records `[release]` in the `system.release` setting so clients still on another release see "New version available"; GO1 runs it after the SPA is published); `wrapt-worker [run] [--queues a,b]`, `wrapt-worker seed [--dataset sample]` (the fixture people).

### Sign-in in development

`wrapt-identity` reads the `[identity]` section (ADR-0009, ADR-0092); `config/development.toml` sets these values for the local run:

```toml
[identity]
public_origin = "http://localhost:5173"      # the origin the browser uses for the SPA, /api and /auth
workspace_domains = ["wrapt.example"]      # Google `hd` values that may sign in
bootstrap_admins = ["maya@wrapt.example"]  # become admin at first sign-in
[identity.password]
enabled = true                               # a real sign-in method for development
```

- **Password sign-in** (no Google client needed). The development sign-in (`[identity.dev_sign_in]`, `POST /auth/dev/sign-in`) was removed on 2026-12-01 (`real-sign-in-tests`): the route answers 404 and an old `[identity.dev_sign_in]` key loads with a deprecation warning and is ignored. Sign in with a password as described in section 1; tests load `fixtures/people.json` (Maya Lind `maya@wrapt.example`, admin; Tom Becker `tom@wrapt.example`, member). The Compose rule stays: the `jq` check in section 5 and CI require every published port to bind `127.0.0.1` on a bridge network.
- **Google sign-in.** Create an OAuth client of type "Web application" in the company's Google Cloud project (a Workspace admin does this once), with the authorized redirect URI `<public_origin>/auth/callback`, for example `http://localhost:5173/auth/callback`. Enable the `auth_time` claim for the client in Google's security settings, so step-up can work (ADR-0009 open question 11). Put the id and secret only in the git-ignored `.env`:
  ```sh
  WRAPT__IDENTITY__GOOGLE__CLIENT_ID=<client id>
  WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET=<client secret>
  ```
  Without both values Google sign-in is off; the server logs which two variables to set and `/auth/login` says the same.
- **Cookies.** With an `http://localhost` origin the session cookie is `workplace_session` (no `Secure`); with `https` it is `__Host-workplace_session`. An `http` origin is refused outside `development` or with a host other than `localhost`, `127.0.0.1` or `[::1]`.

### Invites and the first-run gate (OB1, ADR-0109)

People join by admin invite, and a new member or admin is **gated** until they finish the first-run checklist (Connect Google, and any step an admin requires). There is no waiver: a person who cannot finish stays pending, and an admin revokes or re-invites them.

- **Settings.** `[identity.invites] ttl_hours = 24` (in `config/default.toml`) is how long an invite link works; `WRAPT__IDENTITY__INVITES__TTL_HOURS` overrides it. A resend issues a new link and its own 24-hour clock.
- **Who is not gated.** Bootstrap admins (`bootstrap_admins`), the fixture people (Maya Lind and Tom Becker) and people created before the migration are onboarded (`identity.user.onboarded_at` is set), so the development stack and the e2e tests never meet the gate. Guests are never gated.
- **Make a pending person in tests.** Use the support helper `pending_user(&t, user)` (in the app's `tests/support/mod.rs`; identity has the same in its `support`): it clears `onboarded_at` and evicts the cached credentials. Outside tests, set it by hand on your own database and the next request sees a pending person: `UPDATE identity."user" SET onboarded_at = NULL WHERE email = 'tom@wrapt.example';`.
- **Invite someone in development.** Sign in as Maya (admin), then `POST /api/v1/admin/invites` with `{"emails": ["ada@wrapt.example"], "role": "member"}` (an `admin` role needs step-up). The response carries the link `http://localhost:5173/invite#hrn_inv_...` once; the server stores only its hash. With the compose `core` profile up (the email is sent inline by the request, so no worker is needed), the invite email arrives in Mailpit at <http://localhost:8025> unless `send_email` is `false`; when no mail transport is configured the response has `email_enabled: false` and `email_status: not_requested` and only the link is offered. The mail service keeps the message (and so the link) until its retention purges it. Real Google sign-in through an invite needs a Google OAuth client (see "Sign-in in development"); without a Google client, create the person with the helper above instead.
- **Endpoints.** Admin (admin only): `POST /api/v1/admin/invites`, `GET /api/v1/admin/invites`, `POST /api/v1/admin/invites/{id}:resend`, `POST /api/v1/admin/invites/{id}:revoke`. Unauthenticated, same origin, rate limited, CSRF-exempt like `/auth`: `POST /auth/invite/preview`, `POST /auth/invite/start`, `GET /auth/invite/retry`. The checklist: `GET /api/v1/onboarding`, `POST /api/v1/onboarding:complete`, `POST /api/v1/onboarding/steps/granola:tick`.
- **The gate allow-list.** While pending, only these answer: `GET /api/v1/bootstrap`, `GET /api/v1/me`, `/auth/login`, `/auth/google`, `/auth/callback`, `/auth/logout`, `/auth/invite/*`, the three onboarding endpoints, `GET /api/v1/integrations/catalog`, `GET /api/v1/integrations/connections`, `POST /api/v1/integrations/connections:connect`, `POST /api/v1/integrations/connections/{id}:connect`, `POST /api/v1/integrations/connections/{id}:disconnect`, `GET /api/v1/integrations/oauth/callback` and the realtime upgrade (which closes at once with reason `onboarding_required`). Everything else, including `/mcp`, PAT creation and the CLI login (`/auth/cli/authorize`, `/api/v1/auth/token`), answers `403 onboarding_required`. The list is the const `ALLOW_LIST` in `wrapt-http`'s `onboarding_gate`; `crates/apps/app/tests/auth/api_onboarding_gate.rs` walks every operation of the OpenAPI document, so a new route is refused for a pending person until it is added there on purpose.
- **CLI exit codes (ADR-0012).** `onboarding_required` exits 5 (like `forbidden`): finish the checklist in the browser at `/welcome`, then retry. `onboarding_incomplete` (from `POST /api/v1/onboarding:complete`, with `missing: [...]`) exits 6 (like `conflict`).
- **A provider that is not configured is not required.** Without Google OAuth credentials the Google step is `unavailable`. A development server on the host has its own integrations key (see "Integrations and the GitHub App", step 1), so a step for a provider that needs no app settings is required as its policy says; without a key (a server in a container) no connection is required.

### The web app against the server, or on mocks

- `pnpm --filter web dev` serves the SPA on `http://localhost:5173` (`WRAPT_WEB_PORT`) and proxies `/api` (with the WebSocket `/api/v1/ws`) and `/auth` to `WRAPT_API_URL` (default `http://localhost:8080`, the server's `[server] listen`). The proxy keeps the browser's `Origin`, so `[identity] public_origin` must be the SPA's origin, as above. The app boots from `GET /api/v1/bootstrap`; without a session it goes to `/auth/login` and comes back to the page it was on.
- `pnpm dev:mock` runs the same app without any backend: MSW answers every API call and the WebSocket in the browser, and a mock sign-in page at `/auth/login` (an email and password form over a mocked `POST /auth/password/sign-in`) signs in the fictional users Maya Lind (admin), Tom Becker (member) and Gwen Hart (guest). The mock session lives in the tab's `sessionStorage`.

### Web Analytics settings

The `web` module (PRD-06, DT5a) is gated by `web.enabled` (on by default; every `/api/v1/web` route answers `503` and the `web.sessions_rebuild` job snoozes while it is off). Its screens are **Web** in the top menu (`/web`: Overview with the tracker snippet and consent summary, Companies, Events with the virtual-event and goal editors) and **Admin → Web analytics** (`/admin/web.web`: properties, hosts, internal networks, keys and snippet, consent and regions, channel rules, session rebuilds); `pnpm --filter web dev:mock` serves both from fictional mocks. The analytics session jobs read each property's active channel rules and goals from this module; a rule change applies to sessions written from then on, and a session rebuild re-materialises a chosen day range. Tests: `cargo nextest run -p wrapt-web`, and `cargo nextest run -p wrapt-app --test web web_api:: web_rebuild:: web_directory::` and `cargo nextest run -p wrapt-app --test analytics analytics_sessions_rules::` (ClickHouse tests need `WRAPT_TEST_CLICKHOUSE_*`); SPA: `pnpm --filter web exec vitest run src/modules/web src/test/web`. DT5b adds the reports, read through C3 (`/api/v1/web/properties/{property}/overview`, `/live` and `/events`): the Overview tiles, chart and tables with ranges, custom dates, compare and filters, On the site now (polled every 10 s), the Events tab with seen events, counts and "Where this data goes", and the live events drawer. Each goal gets two draft catalog metrics from the `web.goal_metrics_sync` job, and the hourly `web.tracking_health` job raises `web.tracking_anomaly` Inbox items. Agents use the `web` and `web-write` toolsets; the CLI has `wrapt web query|events|companies`. Report tests: `cargo nextest run -p wrapt-app --test web web_reports:: web_goal_metrics:: web_tracking_health::` and `cargo nextest run -p wrapt-app --test mcp mcp_web::` (ClickHouse needed).

DT5c adds the company side. Jobs: `web.identification_handoff` (every minute; turns the analytics identification records into `web.visitor.identified`), `web.crm_intake` (per identified visitor; calls the CRM's `WebIntake`), `web.company_visits_daily` (02:00 UTC, the previous UTC day, `web.company.visited`), `web.buying_signals` (every 15 minutes, `web.company.buying_signal`) and `web.company_signals` (maps both events to CRM signal facts). The admin setting `web.buying_signal_rules` holds the thresholds (intent paths, minimum people, window, pricing path, debounce); the CRM setting `crm.web_lead_source` (off by default) writes `Web: <channel>` as a company's source when the intake creates or matches its person; `[analytics] free_mail_domains` replaces the built-in free-mail list. The company dictionaries need ClickHouse, so the tests need `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` and skip without them. Run them by module: `cargo nextest run -p wrapt-app --test web web_companies:: web_signals:: web_identification::`, `cargo nextest run -p wrapt-app --test mcp mcp_web::` and `cargo nextest run -p wrapt-app --test analytics analytics_dt5c:: analytics_dt5c_reads::`; the CRM side: `cargo nextest run -p wrapt-crm --test crm web_intake web_directory`; SPA: `pnpm --filter web exec vitest run src/modules/web src/test/web`.

### Product Analytics

The `product` module and the change-attribution part of `analytics` (PRD-07, ADR-0069, DT6a) are gated by the admin setting `product.enabled` (on by default in development; every `/api/v1/product` route answers `503` while it is off). Other settings: `product.default_dashboard` (default `product-health`) and `analytics.attribution_readouts` (on; off keeps annotation markers and answers `impact:query` with `409 readouts_disabled`). `cargo run -p wrapt-server -- seed` adds the sample dashboards (idempotent). Readouts compute only for certified metrics, so name the certifier group (`analytics.metric_certifiers`) first. Jobs: `analytics.annotations_app_version` hourly, `analytics.annotations_campaigns` at 00:30 UTC, `analytics.impact_refresh` at 03:00 UTC; the consumer `analytics.annotations_tasks` follows task and code-link events. Screens: **Product** in the top menu (`/product`: Metrics, Funnels, Retention, Changes); `pnpm --filter web dev:mock` serves them from fictional mocks. Tests: `cargo nextest run -p wrapt-analytics -p wrapt-product`, `cargo nextest run -p wrapt-app --test analytics analytics_attribution:: product_api::` (ClickHouse tests need `WRAPT_TEST_CLICKHOUSE_*`); `pnpm --filter @wrapt/charts test`; SPA: `pnpm --filter web exec vitest run src/test/product`.

### CRM backend

The CRM (PRD-10, CC4a) is gated by the admin setting `crm.enabled` (on by default in development; every `/api/v1` CRM route answers `503` while it is off, and its jobs and consumers idle). The default pipeline, its stages, profile fields and the erasure key come from the module's migrations. `cargo run -p wrapt-server -- seed` adds the mockup's fictional companies, contacts, deals and four next actions (idempotent; `.example` domains only). `wrapt crm board`, `crm company show|search|create`, `crm deal move` and `crm next-action set` talk to it through the MCP gateway, and `crm export --format csv` streams the REST export; the CLI needs a token with `crm:read` or `crm:write`. Its tests use the same `WRAPT_TEST_DATABASE_URL` as the others: `cargo nextest run -p wrapt-crm`, and `cargo nextest run -p wrapt-app --test api api_crm:: --test mcp mcp_crm::`.

## 7. CI

| Workflow | Jobs |
|---|---|
| `ci.yml` | Starts everything a merge needs, on every pull request, on `main` and in a merge queue. `scope` decides from the changed files what can be affected (`dev/ci-scope/decide.mjs`). The cheap tier: `fast-lint` (sign-off lines of commits from forks, format, deny, hakari, architecture checks, module conformance, reference grammar vectors, realtime protocol schema drift, event schema breaking changes on pull requests, squawk, compose config and published ports on `127.0.0.1`), `clippy`, `web-checks` and `web-build`. The full tier then calls `rust.yml`, `web.yml`, `e2e.yml`, `selfhost-boot.yml` and `images-thread.yml`. `result` checks that every planned job ran and passed; it is the check that a merge requires. It also writes the commit status `full-suite`, so `main` does not repeat the suite for a tree that passed on its pull request. A pull request from a fork has a read-only token and no secrets, so it writes no status, and `main` runs the suite again after it. Most jobs run on `ubuntu-24.04-arm`; the ones that stay on x64 are listed in `.github/tests/arm-runners.test.mjs` |
| `rust.yml` | `db` (ADR-0010: a Postgres 17 service, `cargo xtask db migrate --create-database` on a fresh `wrapt_sqlx` database, then `cargo xtask sqlx-prepare --check`); and `drift` (the OpenAPI document and event schema drift checks, which build wrapt-server); and the tests, in five kinds of job: `test (build <leg>)`, six legs in parallel (`app-1`, `app-2`, `app-3`, `platform`, `services`, `modules`; `dev/test-legs/legs.mjs` turns a leg into `cargo nextest archive` package and target arguments), each compiling its share of the test binaries once and uploading its archive (an artifact kept one day) and a `cargo-timings-<leg>` report; `test (<leg> k/of)`, 20 shards, each downloading its leg's archive and running one slice of it (`cargo-nextest nextest run --archive-file … --partition slice:k/of`, which deals every binary's tests round-robin, so a leg's shards are balanced without weights and nothing compiles in a shard; the archive is extracted into the checkout so the compile-time paths stay valid); `test (doc)` runs the doc tests (`cargo test --doc --workspace`, which cannot be archived); and `test (cleanup)` deletes the archives after a green run (skipped on fork and Dependabot pull requests, whose token is read-only; after a failure they stay for a day, so "Re-run failed jobs" still finds them). The shards start when the slowest leg ends. Every shard has a Postgres 17 service, Mailpit, ClickHouse, a Garage container for the store tests and the pinned toolchain (some tests run `cargo`). Two slow steps run only in the legs whose tests need them: the media image in `services` (`wrapt-files`), tmux and the OpenSSH server in `platform` and `app-3` (`wrapt-threadd`, `wrapt-gateway`, `wrapt-cli`). Move such a package to another leg and its tests fail until the step's `if` names that leg. A new crate or test file joins automatically (a new package lands in the `modules` leg, or in `app-3` if it depends on `wrapt-app`; a new `wrapt-app` group in `app-3`); The core build (`legs.mjs core`) is compiled in the leg `app-3` and its tests run in that leg's shards after the leg's own; changing a leg's shard count means editing its entries in the `test` job's `include` list (`.github/tests/test-legs.test.mjs` checks that every leg has shards 1 to `of`, each once) |
| `api-compat.yml` | `oasdiff` breaking-change report on the server's OpenAPI document (pull requests; the `api-breaking` label waives enforcement, never the report) |
| `web.yml` | `unit` (two shards), `browser` (Vitest browser projects and Storybook builds) and `visual` (four shards of screenshots) |
| `e2e.yml` | `server` (builds `wrapt-server` with and without our plugins, and `wrapt`) and `playwright` (Postgres from Compose and a ClickHouse service, `dev/e2e.sh`: the Playwright journeys and the CLI check, then those of a Wrapt without plugins on a database of their own) |
| `rust-deps.yml` | Packs the compiled third-party crates into one cache entry on `main`, when dependencies change and once a day if the entry is lost. The Arm jobs that compile Rust restore it (`.github/actions/rust-deps`). If a job warns that it found no entry, run this workflow by hand on `main` |
| `selfhost-boot.yml` | Starts the self-hosted stack from the server and web images, with the local blob store and with Garage, and checks the notices, that no part of a plugin is in the images, and the upgrade from the newest release. It uses the release build when packaging, a `Cargo.toml`, `Cargo.lock` or the toolchain changed, and a debug build otherwise (`RELEASE_PATHS` in `dev/ci-scope/scope.mjs`) |
| `secrets.yml` | `gitleaks` |
| `images-thread.yml` | `wrapt-thread` image (ADR-0051): `changes`, `lint` (shellcheck, manifest checksums), `build-test (arm64)` on `ubuntu-24.04-arm` and `build-test (amd64)` on `ubuntu-24.04` (build, every contract case including the privileged ones, gitleaks scan target, Syft SBOM and Grype gate on fixable critical CVEs, one SBOM and one Grype artefact per architecture; image size and disk use in the job summary) when the image inputs change, nightly and on demand; `cli-stage (arm64)` and `cli-stage (amd64)` (the image's `wrapt` CLI stage only) when only shared Cargo inputs change |
| `threads-remote.yml` | Remote threads host scripts (ADR-0092 amendment of 2026-10-28), when `dev/threads-remote*`, `dev/threads-vm*` or `dev/console/` change: `lint` (shellcheck, the offline test scripts, `nft -c` on the rendered host guard, `sshd -t` on the rendered drop-in) and `loopback-e2e` (one runner plays both the Mac and the host: provision twice, tunnels, plane, `check`, thread-like probes, reconnect after a killed ssh, tunnels down, port change) |
| `threads-isolation.yml` | The provider contract and the containment tests on a real Docker daemon ("Real-VM tests" in section 9), when the local provider, the VM scripts or these tests change, every Monday, and on demand. Before the tests it checks that the Mac's ports can be reached without the host guard and not with it |
| `desktop.yml` | Desktop shell (OS3h, ADR-0116), when `apps/desktop/` changes: `linux` (fmt, clippy, tests, `cargo deny` in `apps/desktop/src-tauri`, with the Tauri 2 system packages) and `macos` (`cargo check --locked`); no release or signing |
| `ab-stats-nightly.yml` | `wrapt-ab-stats` (DT8, ADR-0072 "Validation"), nightly and on demand: `golden` regenerates the vectors from the pinned oracles into a temporary directory and runs the golden tests against them; `simulations` runs the simulation tests in release mode with a fresh seed and 100,000 runs |
| `sdks.yml` | Analytics and flags SDKs (ADR-0063, ADR-0071), when `sdks/` or the pnpm workspace changes: `go` and `flags-go` (gofmt, vet incl. Windows, `go test -race`), `tracker` and `flags-web` (build, gzip size report in the job summary, Playwright on Chromium, Firefox and WebKit inside the pinned Playwright image) and the aggregate `sdks` |

## Regenerate third-party notices

The `THIRD_PARTY_NOTICES.md` files (one per distributed binary, the web app and each SDK, plus the root index) are generated from the lockfiles by `dev/licences/notices.mjs`; the `notices` job in `.github/workflows/licences.yml` fails when a committed file is stale.

```sh
node dev/licences/notices.mjs generate --only rust   # Rust files; runs cargo metadata, no network
node dev/licences/notices.mjs check --only rust      # what CI runs, for one ecosystem
node dev/licences/notices.mjs generate               # everything; needs pnpm install and go-licenses
```

The JS and Go files need `node_modules` and `go-licenses`. Without them, push and take the `notices-regenerated` artifact of the failed `notices` job, copy its files over the repository and commit them. A crate with no licence file needs a reviewed text in `dev/licences/supplemental/`. The web build (`pnpm --filter web build`) needs `apps/web/THIRD_PARTY_NOTICES.md` to exist.

## Image notices and the copyleft allowlist

The `harness` image carries `/usr/share/doc/workplace/`, the `wrapt-thread` image `/usr/share/doc/wrapt/` and `harness-web` `/licenses/`, with `LICENSE`, `NOTICE`, the third-party notices, `SOURCE-NOTICE.txt` and `image-inventory.tsv`; the thread image also has `COMPONENTS.md` and `components/<id>/` licence texts (OS1c-3, ADR-0114). `image-inventory.tsv` has one line per installed package: `package`, `version`, `arch`, `source`, `source_version`, `licences` (tab separated, licence tokens from the package's copyright file; `unknown` means none was found and counts as copyleft until reviewed).

CI (the `notices` job of `selfhost-boot` for the server image, case `u-52` for the thread image) fails when the inventory holds a copyleft or `unknown` source package that is not in `dev/licences/images.json`, or a denied token (AGPL, SSPL, proprietary, non-free). To review one: read its licence column, then add an entry to the image's `allowlist`, keyed by the source package name (it survives version bumps):

```json
{ "source": "ffmpeg", "class": "GPL-2+ with LGPL libraries", "note": "Debian package, unmodified; source attached to the release" }
```

A denied token needs `"denyOverride": true` and a reason in `note`. A stale entry (no such package any more) is only a warning. Commands, with CI's report to read first (`gh run download`, artifact `image-inventory-report`):

```sh
node dev/licences/image-sources.mjs check-config                       # images.json, Dockerfiles, release.yml
node dev/licences/image-sources.mjs check-inventory --image harness --inventory image-inventory.tsv
node dev/licences/image-sources.mjs check-files --image harness --root <extracted /usr/share/doc/workplace>
node --test 'dev/licences/*.test.mjs'
```

## 8. Thread image (`wrapt-thread`)

The image every thread runs in (ADR-0051, "As built (AG1)"), built from `images/thread/` for `linux/arm64` (and `linux/amd64` for a remote threads host, CI-tested). AG2's `local` provider runs it as privileged containers inside the threads VM (ADR-0092), never in Docker Desktop.

- **Build:** `images/thread/build.sh` tags `wrapt-thread:<YYYY.MM.DD>` and `wrapt-thread:canary` and prints the size (about 4.4 GB). It refuses to start unless Docker Desktop's VM has at least 13 GB free (the CI build's peak disk growth plus 5 GB for the other lanes; check with `docker run --rm alpine df -h /`). When it refuses, push the branch and let the `images-thread` workflow build it.
- **Contract tests:** `images/thread/tests/run.sh [--only <case>] [--update-golden]`. `u-` cases run in ordinary containers and work on a Mac. `p-` cases (systemd boot, sshd, Docker-in-Docker) need `--privileged`; `run.sh` runs them only when the Docker daemon is not Docker Desktop and has no host file share, so on the Mac they are skipped and CI runs them. No test container mounts a Mac path. The tests run no real model: a mock serves the model and MCP endpoints, and every credential is fictional.
- **Clean up:** `images/thread/clean.sh` removes only `wrapt-thread:*` tags, `wrapt-thread-test-*` containers, networks and volumes, and this image's build-cache records; `--dangling` keeps the current tags. `images/thread/promote.sh <version>` adds the local `stable` tag.
- **Versions:** every pinned version and checksum is in `images/thread/versions.toml`; `images/thread/check-versions.sh` checks it. Bump a tool there, run the workflow, and update the golden streams with `--update-golden` when a CLI release changes its output.

## 9. Threads VM

> **As built (AG6c):** thread dev machines have internet through the VM's NAT, normal DNS and no agent proxy variables. The host guard still limits access to the Mac's ports (default 8081,8091). The egress steps below are optional, for AG3 only.

Thread sandboxes run in a dedicated Lima Linux VM with rootful Docker and no Mac folder mounts (ADR-0092, development decision 2). Each thread is a privileged container; its workspace is a Docker volume. Docker Desktop continues to run the platform stack.

**Once:** `brew install lima`. The scripts require Lima ≥ 2.2.0 and < 3, use Apple Virtualization on arm64, and forward only the Docker Unix socket. They disable Rosetta, host SSH keys, SSH agent forwarding, X11 forwarding and automatic guest port forwarding.

```sh
dev/threads-vm.sh create                         # create, start and check
dev/threads-vm.sh check                          # isolation, host guard and Mac TCP probes
dev/threads-vm.sh host-guard                      # apply the default plane/thread Mac ports: 8081,8091
dev/threads-vm.sh status
dev/threads-vm.sh stop
dev/threads-vm.sh start
dev/threads-vm.sh docker-host                    # unix://.../sock/docker.sock
dev/threads-vm.sh docker-env                     # export DOCKER_HOST=...
dev/threads-vm.sh delete                         # confirms; --yes skips the question
```

`create` applies the host guard after starting the VM and before checking isolation. It refuses an existing instance. `delete` removes the VM and all its images, workspaces, snapshots and mirror data, freeing the VM's disk in Lima's instance directory; `stop` keeps them. Lima keeps the downloaded cloud image in its download cache (`~/Library/Caches/lima`) for the next `create`. The isolation check fails if Lima lists mounts, a host-share filesystem or device is present in the guest, `/Users` is visible, or Docker lacks `harness.threads-vm=true`. Kernel `fusectl` mounts are allowed. The check also requires the host-guard nft table and its enabled, active systemd service, starts a temporary Mac loopback TCP listener, and proves that the VM and (when up) the plane cannot reach that listener. It verifies that every configured plane Mac port is connected or refused within three seconds; a timeout means it is filtered. Plane probes are reported as skipped when the mirror is down.

The host guard restricts access to the Mac address resolved from `host.lima.internal` (currently `192.168.5.2`). VM processes get only Lima DNS and DHCP; forwarded containers get DNS, and containers on the plane bridge `harness-plane0` or thread bridges `hth-*` get the configured Mac TCP ports. Established replies remain allowed so Lima SSH and the Docker socket forward keep working. The defaults are **8081**, the core's sandbox listener (`WRAPT__SERVER__SANDBOX_LISTEN=127.0.0.1:8081`) for direct `/mcp` and `/api/internal/sandbox/*` calls, and **8091**, the console gateway's tunnel listener. The mirror needs only internet access. Other Mac services, including the development server on 8080, are blocked.

```sh
dev/threads-vm.sh host-guard --ports 8081,9000      # replace the plane/thread allowed Mac ports
dev/threads-vm.sh host-guard --ports ''             # allow no Mac TCP ports
```

`WRAPT_THREADS_VM_HOST_PORTS` sets the default port list for `host-guard`, `create`, `check` and the real-VM tests; unset means `8081,8091` (the core's sandbox listener and the console gateway's tunnel listener, AG4), while an explicitly empty value allows none. After changing ports, use the same list for later checks and test runs (for example, export the variable). The rules live in `/etc/wrapt/host-guard.nft`, loaded at boot before networking and Docker by `wrapt-host-guard.service`. Reapplying `host-guard` replaces them idempotently.

The defaults are **4 CPUs, 8 GiB memory and 60 GiB disk**, a sizing deviation from ADR-0092's 6 / 14 / 100 while Docker Desktop also holds memory and disk space is tight. The disk is sparse: 60 GiB is its growth ceiling, not space allocated at creation. To use the ADR's starting size:

```sh
dev/threads-vm.sh create --cpus 6 --memory 14 --disk 100
```

`WRAPT_THREADS_VM_CPUS`, `WRAPT_THREADS_VM_MEMORY` and `WRAPT_THREADS_VM_DISK` set the creation defaults; flags override them. `WRAPT_THREADS_VM_NAME` selects the instance (default `harness-threads`) for every command. `LIMACTL` selects the executable, and Lima honours `LIMA_HOME`; paths are read from Lima rather than assuming `~/.lima`.

**Plane and images.** Start the Docker Hub pull-through mirror before running threads:

```sh
dev/threads-vm.sh plane-up
# AG1's free-space guard needs a local alpine image on the VM daemon:
env -u DOCKER_CONTEXT -u DOCKER_TLS -u DOCKER_TLS_VERIFY -u DOCKER_CERT_PATH \
  DOCKER_HOST="$(dev/threads-vm.sh docker-host)" docker pull alpine
WRAPT_THREAD_MIN_FREE_GB=15 dev/threads-vm.sh build-image
dev/threads-vm.sh promote-image 2026.10.25         # replace with the version build-image printed
# Or stream an existing image from the default Docker context:
dev/threads-vm.sh load-image wrapt-thread:stable
dev/threads-vm.sh plane-down                      # remove containers and network; keep cache
dev/threads-vm.sh plane-down --purge              # also remove the mirror cache volume
```

`plane-up` creates the ordinary `harness-plane-out` network with the fixed Linux bridge name `harness-plane0` and starts `workplace-mirror` from a digest-pinned `registry:3`, with a persistent cache and no published port, plus the console tunnel relay `workplace-tunnel`. `plane-down` removes the plane containers and the outbound network, keeping the cache volume unless `--purge` is given. If an existing network lacks the fixed bridge name, run `dev/threads-vm.sh plane-down`, then `dev/threads-vm.sh plane-up` to recreate it. The local provider gives each thread an ordinary Docker NAT network with Linux bridge name `hth-<10 hex>` and normal DNS, and attaches the configured plane containers (the mirror by default, plus the tunnel relay when configured). `load-image` prints the image size before streaming; images over 5 GB require `--yes`.

The start environment sets `WRAPT_URL` to the core URL and `WRAPT_MCP_URL` to `<core-url>/mcp`, defaulting to `http://host.lima.internal:8081` and `http://host.lima.internal:8081/mcp`. Set the local CLI's `--core-url` or `WRAPT_SANDBOX_CORE_URL` to override it. The start environment contains no proxy variables; the upstream URL of a credential arrives with it.

**Optional: AG3's egress tier (not in the thread path).** The tier stays for AG3's own tests and possible production use. `dev/threads-vm.sh build-egress` builds `wrapt-egress:dev` on the VM daemon; `dev/threads-vm.sh plane-up --egress-image wrapt-egress:dev` runs it with the service-account token in `WRAPT_EGRESS_SERVICE_TOKEN`; the server must list that account's id in `WRAPT__SANDBOX__EGRESS_ACCOUNTS` (see "The sandbox egress tier" above). Threads have NAT internet access without it, and the local CLI rejects `wrapt-egress` in `--plane` / `WRAPT_SANDBOX_PLANE`.

`build-image` runs AG1's `images/thread/build.sh` with `DOCKER_HOST` pointing at the VM. Its free-space guard runs `df` in `WRAPT_THREAD_GUARD_IMAGE` (default `alpine`, pulled above) with `--pull=never`. That image must exist on the VM daemon and its entrypoint must let `df` run; the stand-in's entrypoint is `/sbin/init`, so it cannot be the guard image. Alternatively, check `limactl shell harness-threads df -h /` yourself, then set `WRAPT_THREAD_MIN_FREE_GB=0` for the build.

`WRAPT_THREAD_MIN_FREE_GB` defaults to **13 GiB**; the example above uses **15 GiB** on a **30 GiB or larger** disk. Leave room for Ubuntu, build cache, workspaces, snapshots and the mirror. The build tags the printed version (`wrapt-thread:2026.10.25`, for example) and `wrapt-thread:canary`. Run `dev/threads-vm.sh promote-image <version>` to add `wrapt-thread:stable` on the same VM daemon. The VM wrapt needs both `stable` and `canary`; when loading images instead, load both tags.

**Development CLI.** Build/run the `wrapt-sandbox` binary with `cargo run -p wrapt-sandbox -- local ...`, or use the built binary. Its connection flags and `WRAPT_SANDBOX_*` environment fallbacks are listed in `wrapt-sandbox local --help`; point it at the socket printed by `docker-host`. This is separate from the server's `WRAPT__` configuration.

| Command | What it does |
|---|---|
| `wrapt-sandbox local doctor` | Checks daemon identity, VM CPUs and memory, plane containers and image tags |
| `wrapt-sandbox local start --sandbox demo --thread TH-1 --size 4x16 --channel stable` | Claims a machine, creates a workspace, attaches it and prints the machine as JSON |
| `wrapt-sandbox local suspend --sandbox demo` | Removes the machine and keeps its workspace |
| `wrapt-sandbox local resume --sandbox demo` | Attaches the existing workspace to a new machine with its saved size and channel |
| `wrapt-sandbox local destroy --sandbox demo` | Removes the machine, workspace and snapshots |
| `wrapt-sandbox local list` | Prints inventory as JSON |

**Real-VM tests.** The ignored tests need a running, checked VM and the mirror. **CI runs the contract and containment tests** (`threads-isolation.yml`): every Monday, on demand, and on a pull request that touches the local provider, the VM scripts or these tests. There the runner is the VM and a network namespace the Mac (`dev/threads-vm/ci-host.sh`). The tests of the real image below still run only by hand. Run one test at a time on a small VM. First, build the stand-in (systemd and an environment helper, with a stub Docker service) and run the provider contract and containment tests:

```sh
dev/threads-vm.sh check
dev/threads-vm.sh plane-up
dev/threads-vm.sh build-standin
WRAPT_THREADS_VM_DOCKER_HOST=$(dev/threads-vm.sh docker-host) \
WRAPT_THREADS_VM_IMAGE_REPOSITORY=wrapt-thread-standin \
NEXTEST_TEST_THREADS=1 \
  cargo nextest run -p wrapt-sandbox --all-features --run-ignored only --test sandbox -E 'test(/^(vm_contract|vm_containment)::/)'
```

Then build and promote the real image on the VM daemon and run the image, agent and control-plane tests. Replace `<VERSION>` with the version `build-image` prints:

```sh
dev/threads-vm.sh build-image
dev/threads-vm.sh promote-image <VERSION>
WRAPT_THREADS_VM_DOCKER_HOST=$(dev/threads-vm.sh docker-host) \
WRAPT_THREADS_VM_IMAGE_REPOSITORY=wrapt-thread \
NEXTEST_TEST_THREADS=1 \
  cargo nextest run -p wrapt-sandbox --all-features --run-ignored only --test sandbox -E 'test(/^(vm_image|vm_agents|vm_control)::/)'
```

`WRAPT_THREADS_VM_PLANE` selects the comma-separated plane containers (default `workplace-mirror`); keep the mirror for these checks. `WRAPT_THREADS_VM_HOST_PORTS` must match the host guard's configured ports as described above.

`vm_contract` runs the provider contract against the VM daemon. `vm_containment` checks public DNS and HTTPS, separation between threads, container settings, runtime tmpfs and the host guard. Its host-guard probe uses a privileged helper (host PID namespace, `SYS_ADMIN`, `NET_ADMIN`, `SYS_PTRACE`, AppArmor unconfined) only to read the VM's `nft` table with the VM's own binary.

The four `vm_image` cases require a parsed AG1 `/etc/wrapt/image.json` and fail with setup instructions on the stand-in. They check systemd and the `/data` layout, inner Docker pulls through the mirror, workspace and inner-volume persistence across a new container, and the Codex tmpfs credential's absence from `/data`, snapshots and the resumed machine. The VM wrapt uses the smallest machine size with one CPU and 1 GiB test caps.

`vm_agents` checks that the dev environment has no proxy variables, `WRAPT_URL` equals the configured core URL, `WRAPT_MCP_URL` equals that URL plus `/mcp`, and public HTTPS works directly. It launches the pinned `claude` and `codex` CLIs as `dev` with fictional credentials in a non-login shell sourcing `/etc/wrapt/agent.env`. The CLIs contact vendors directly (expect 401 refusals for fictional credentials); their exit status and output tails are printed as an observation, not a gate.

`vm_control` runs the real control-plane worker and threadd relay against a loopback fake core: start → ready → suspend → resume → finish → purge leaves no machine, workspace or snapshot. On the `harness-threads` VM (2026-10-26), the stand-in passes 24/24 (`vm_contract` 19, `vm_containment` 5) and the real image passes 6/6 (`vm_image` 4, `vm_agents` 1, `vm_control` 1).

Tests remove the containers, networks, volumes and temporary image tags they create. Images you built (`wrapt-thread:*`, `wrapt-thread-standin:*`) stay until you remove them with `docker rmi` on the VM daemon.

**Recreate a deleted VM.** Images and volumes must be rebuilt after deletion. For example:

```sh
dev/threads-vm.sh delete
dev/threads-vm.sh create --cpus 2 --memory 4 --disk 30
dev/threads-vm.sh plane-up
env -u DOCKER_CONTEXT -u DOCKER_TLS -u DOCKER_TLS_VERIFY -u DOCKER_CERT_PATH \
  DOCKER_HOST="$(dev/threads-vm.sh docker-host)" docker pull alpine
WRAPT_THREAD_MIN_FREE_GB=15 dev/threads-vm.sh build-image
dev/threads-vm.sh promote-image 2026.10.25         # use the new build's printed version
```

Build images in the VM to avoid using Docker Desktop's disk for another copy. Images, build caches, workspaces, snapshots and the mirror all consume the VM's sparse disk and the Mac's free space as they grow. Stop the VM when idle to release its memory; before using 14 GiB, reduce Docker Desktop to about 8 GiB (ADR-0092). The local provider caps running threads at three and each thread at 6 GiB, further limited by the VM's available memory.

A thread is root in a privileged container and can become root in the shared VM, exposing other threads' workspaces and runtime credentials. The VM shares no Mac folders. Lima's user-mode network maps the Mac address `192.168.5.2` (`host.lima.internal`) to Mac loopback services; the host guard restricts that access as described above. VM root can remove the guard, so it is a second line behind the container boundary; keeping it on is the default that answers ADR-0092's AG2 OWNER question.

### Supported setup commands: `wrapt runner lima setup` and `wrapt runner remote setup` (OS4g)

The supported way to get a Docker runner is a `wrapt` command that ends with a runner profile (you must be signed in as an administrator). The `dev/threads-vm.sh` and `dev/threads-remote.sh` scripts stay as the development tools they were (plane, images, tunnels).

- `wrapt runner lima setup [--name harness-threads] [--profile lima] [--cpus 4] [--memory 8] [--disk 60] [--ports 8081,8091] [--sysbox] [--enable --acknowledge] [--json]` writes the mount-free Lima template, creates and starts the VM or reuses it, applies the host guard on every run, checks that the VM has no mounts, and creates or updates a `docker` profile whose `host` is the VM's Docker socket. Each step prints what it did (`created`, `started`, `reused`, `unchanged`, `updated`, `kept`). It never stops or deletes a VM, never changes the sizes of an existing one, and installs nothing.
- `wrapt runner remote setup <ssh-alias> [--name remote] [--sysbox] [--yes] [--forward-ip 10.209.255.1] [--ports 8081,8091] [--ssh-config FILE] [--enable --acknowledge] [--json]` probes the host over SSH (`BatchMode=yes`, read only), refuses an unsupported host (Ubuntu 24.04 with systemd, passwordless sudo, amd64 or arm64), and, only with `--yes`, runs the same provisioning as `dev/threads-remote.sh provision --yes`. Without `--yes` on an unprovisioned host it prints what provisioning would do and exits 1. Then it creates or updates the profile with the forwarded socket as `host`. The tunnels still run with `dev/threads-remote.sh tunnels up`.
- **Sysbox (`--sysbox`, profile setting `runtime: sysbox`).** Threads run unprivileged under the `sysbox-runc` runtime, so the profile reports `userns` isolation and `unprivileged` Docker-in-thread and is `isolated` (the choice for a shared instance). The commands only detect the runtime and refuse when the host lacks it; installing Sysbox is yours. `runtime` can never change on an existing profile (the server answers `409 runner_identity_changed`, and setup refuses first): add a new profile with another name.
- **Enabling.** A new profile is created disabled. The server treats it as `shared` until its control plane announces, so `--enable` needs `--acknowledge`. For Sysbox, start the control plane with `--runner <name>`, then `wrapt runner enable <name>`.
- Both commands are idempotent: a second run changes nothing. Tests use fake `limactl` and `ssh` only; run the real commands yourself.

### Threads on a remote host

Thread sandboxes can run on a remote x86_64 Ubuntu 24.04 host instead of the Lima VM (ADR-0092, amendment of 2026-10-28). Wrapt, Postgres, Compose, the control plane and the console gateway stay on the Mac. One SSH connection carries the Docker socket and the core (8081) and console (8091) ports. The Lima VM stays the default; nothing here changes `dev/threads-vm.sh`. The host name below is fictional.

1. **The host.** Ubuntu 24.04 on x64 with at least 4 vCPUs, 8 GB of RAM and 80 GB of disk. Use it for nothing else: no other services and no VPC peers. Provisioning installs Docker, firewall rules and an sshd drop-in, and turns off SSH password login, so first prove that key login works. A thread is root in a privileged container, so treat the host as disposable; destroying it wipes every workspace.
2. **The SSH alias** in `~/.ssh/config` (key login only; the scripts always use `BatchMode=yes`):

   ```
   Host harness-threads-host
     HostName threads-host.example
     User root
     IdentityFile ~/.ssh/id_ed25519
     IdentitiesOnly yes
   ```

   The login user must be root or have passwordless `sudo`. Provisioning adds that user to the `docker` group, which the forwarded socket needs.
3. **Point the scripts at it:** `export WRAPT_THREADS_REMOTE_HOST=harness-threads-host`.
4. **Provision the host** (once; repeat it after changing ports):

   ```sh
   dev/threads-remote.sh provision             # asks [y/N]; --yes skips the question
   ```

   It streams `dev/threads-remote/provision.sh` and `host-guard.sh` to the host. On the host it:
   - creates the dummy interface `harness-fwd0` with the forward address and the unit `wrapt-forward-address.service`;
   - writes the sshd drop-in `/etc/ssh/sshd_config.d/10-harness-threads.conf` (`GatewayPorts clientspecified`, `PermitListen` for the configured ports only, no password login), checks it with `sshd -t` and reloads sshd without restarting it;
   - configures ufw (deny incoming, allow SSH and the configured ports from the thread networks to the forward address; other rules are kept);
   - installs the Docker Engine of the thread image, or keeps a newer one, with the label `harness.threads-vm=true` and the address pool `10.210.0.0/16`;
   - loads the host guard (`wrapt-host-guard.service`) and writes `/etc/wrapt/threads-remote.conf`.
5. **Start the tunnels:**

   ```sh
   dev/threads-remote.sh tunnels up           # background loop under caffeinate; prints the Docker URL
   dev/threads-remote.sh tunnels status
   ```

   `tunnels up` checks the host's `/etc/wrapt/threads-remote.conf` first and refuses to start when the forward address or the port list differs from yours. The loop reconnects with backoff after a dropped connection.

   *Optional: keep the tunnels with launchd.* The scripts print the agent but never load it:

   ```sh
   dev/threads-remote.sh tunnels plist > ~/Library/LaunchAgents/com.harness.threads-remote.harness-threads-host.plist
   launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.harness.threads-remote.harness-threads-host.plist
   # Before tunnels down (it refuses while the agent is loaded, because launchd would restart the loop):
   launchctl bootout gui/$(id -u)/com.harness.threads-remote.harness-threads-host
   ```

   Do not use `tunnels up` while the agent is loaded.
6. **Start the plane** (the registry mirror and the console relay; there is no egress tier):

   ```sh
   dev/threads-remote.sh plane up
   ```
7. **Build and promote the image on the host** (the architecture comes from the host's daemon, `linux/amd64` on x64), or stream one from the Mac:

   ```sh
   dev/threads-remote.sh image build
   dev/threads-remote.sh image promote 2026.10.28      # use the version image build printed
   # Or, for an image built for the same architecture in the default Docker context:
   dev/threads-remote.sh image load wrapt-thread:stable   # load both stable and canary; --yes above 5 GB
   ```
8. **Check isolation:** `dev/threads-remote.sh check`. It reports `ok` or `FAIL` lines for the Docker label, the firewall, the host guard, the sshd settings and, from a temporary probe container, which addresses a thread can reach.
9. **Run the control plane on the Mac.** Use the command from "Run a thread in the threads VM" with two changes: the Docker socket comes from this script, and `--guest-core-host` makes threads call the forward address instead of `host.lima.internal`:

   ```sh
   cargo run -p wrapt-sandbox -- control \
     --docker-host "$(dev/threads-remote.sh docker-host)" \
     --guest-core-host 10.209.255.1 \
     --core-url http://127.0.0.1:8081 \
     --core-token-file "$HOME/.config/workplace/control-plane-token" \
     --concurrency 4 \
     --tunnel-ca-dir "$HOME/.config/workplace/tunnel-ca" \
     --tunnel-addr tunnel.sb.wrapt.example:443 \
     --tunnel-server-name tunnel.sb.wrapt.example \
     --repo-url-template 'https://github.com/{repo}.git' \
     --image-repository wrapt-thread --domain sb.wrapt.example \
     --plane workplace-mirror,workplace-tunnel --max-running 3 --thread-memory-cap-mib 6144
   ```

   The two flags also read `WRAPT_SANDBOX_DOCKER_HOST` and `WRAPT_SANDBOX_GUEST_CORE_HOST`; `eval "$(dev/threads-remote.sh sandbox-env)"` exports both. The console gateway setup is unchanged: the relay reaches the gateway on the Mac through the forwarded 8091.
10. **Look and stop:**

    ```sh
    dev/threads-remote.sh status                # tunnels, daemon label and architecture, plane, image tags, guard and ufw
    dev/threads-remote.sh down                  # stop the tunnels
    dev/threads-remote.sh down --plane          # remove the plane first (the mirror cache is kept)
    dev/threads-remote.sh plane down --purge    # also remove the mirror cache volume
    ```

    Stop the control plane before `down`; running threads lose their core connection when the tunnels stop.

**Variables.** All are optional except the first.

| Variable | Default | Meaning |
|---|---|---|
| `WRAPT_THREADS_REMOTE_HOST` | none | The SSH alias (letters, digits, `.`, `_`, `-`; not starting with `-`) |
| `WRAPT_THREADS_REMOTE_SSH_CONFIG` | unset | An ssh config file, passed as `ssh -F` |
| `WRAPT_THREADS_REMOTE_FORWARD_IP` | `10.209.255.1` | The forward address on the host: a private IPv4 address outside `10.210.0.0/16` |
| `WRAPT_THREADS_REMOTE_PORTS` | `8081,8091` | Mac ports threads may reach; an explicitly empty value means none |
| `WRAPT_THREADS_REMOTE_STATE_DIR` | `$HOME/.workplace/threads-remote` | Holds `<alias>/docker.sock`, `tunnel.pid`, the `tunnel.lock` directory (one running loop per alias) and `tunnel.log` (mode 0700) |
| `WRAPT_THREADS_REMOTE_DOMAIN` | `sb.wrapt.example` | The relay's domain, as `WRAPT_THREADS_VM_DOMAIN` for the VM |
| `WRAPT_THREADS_REMOTE_CAFFEINATE` | `1` | `0` does not wrap the tunnel loop in `caffeinate -i` |

**Changing ports.** The list drives sshd, ufw, the host guard and the forwards. Change `WRAPT_THREADS_REMOTE_PORTS` (and keep it in every shell that uses the script), run `dev/threads-remote.sh provision --yes` again, then `tunnels down` and `tunnels up`. `host-guard` re-applies only the guard from the same list.

**Keep the Mac awake.** Threads reach the core through the tunnel, so a sleeping Mac cuts them off. `tunnels up` and the launchd agent already run the loop under `caffeinate -i`, which is built into macOS. While the Mac is offline or asleep, threads lose the core and the console and reconnect when the tunnel returns.

**Switching between the Lima VM and the remote host.** Run one control plane at a time. The core's command feed is not split by host, so stop the VM's controller before starting the remote one, and the reverse. Workspaces and snapshots are Docker volumes on the daemon that made them and do not move, so switch only when no thread is running (suspend or end them first); a thread suspended on one host can be resumed only on that host. To go back, stop the remote controller and start the VM controller with `dev/threads-vm.sh docker-host`. The VM's volumes are untouched; no migration exists.

**Troubleshooting.**
- *"the host was provisioned with forward address … and ports …, but this shell has …"*: the host and your variables disagree. Fix the variables, or run `provision --yes`, then `tunnels down` and `tunnels up`.
- *"cannot read /etc/wrapt/threads-remote.conf"*: the host is not provisioned, or ssh failed. Run `provision`, and try `ssh harness-threads-host true`.
- *"the socket path is … bytes, over the 100-byte limit"*: set a shorter `WRAPT_THREADS_REMOTE_STATE_DIR`; macOS limits Unix socket paths to 104 bytes.
- *Docker label missing* (`harness.threads-vm=true`, reported by the control plane's daemon check or by `check`): the socket points at another daemon, or the host is not provisioned. Check `docker-host` and `status`.
- *ufw*: `status` prints the ufw state; the thread rules carry the comment `harness-threads`. If the ports are blocked, run `provision --yes` again; it does not reset other rules.
- A loop that will not start usually has a live earlier loop; see `tunnels status` and `$WRAPT_THREADS_REMOTE_STATE_DIR/<alias>/tunnel.log`.

**Offline checks.** `bash dev/threads-remote/test-threads-remote.sh` needs no host; it uses fake `ssh`, `docker` and `caffeinate` binaries. CI also runs the scripts end to end on one runner (section 7).

### Local runner on the native dev server (OV2)

On a single-person local instance whose server runs natively, an administrator can start threads on this computer's own worktrees with one switch, with no terminal setup of the control plane (ADR-0117 "OV2 as built", ADR-0123 section 3). It is **not available when the server runs in Docker** (it reports `server_in_container`), when the server runs as root, when more than one person is active, or when the configured public origin is not loopback.

```sh
cargo build -p wrapt-sandbox -p wrapt-threadd         # next to the server binary (target/debug)
cargo xtask host-toolchain --out var/runner/toolchain          # assemble the bundle from images/thread
# the xtask prints two npm lines (driver and the pinned Claude Agent SDK in agent-sdk/); or pass --with-deps
```

- `--with-deps` runs both `npm ci` commands itself (`agent-driver`: `--ignore-scripts`; `agent-sdk`: `--omit=dev --omit=optional --ignore-scripts`, the Claude Agent SDK at the image's pinned version). Without it the xtask prints the lines and exits non-zero until both `node_modules` exist; the server reports `toolchain_missing` until then. The driver finds the SDK in `$WRAPT_AGENT_SDK_DIR`, else `agent-sdk/` beside it.
- `WRAPT_PROTECTED_DIRS` (`:`-separated) lists extra directories the runner must never touch (the server sets it to the local files directory); the doctor and the child's claim-time policy read it. The child gets `<env>.toml` as `--server-config` when it has `[runners.host]`, else `default.toml`.
- The server finds the bundle in `[runners.managed] toolchain_dir`, else `toolchain` beside the server binary, else `toolchain` under the run root (`[runners.managed] root`, default `var/runner`). `git`, `tmux`, `node` and `claude`, `codex` or `opencode` must be on the server's `PATH` (`wrapt server run --no-docker` installs the pinned versions of all three into its `tools`).
- The public origin (`[identity] public_origin`) must be loopback, for example `http://localhost:5173`.
- Then switch it on with the API (the onboarding screens of OV1 call the same routes): `POST /api/v1/admin/local-runner:enable` with `{"acknowledge": true}` (administrator, after step-up). `GET /api/v1/admin/local-runner` lists the reasons while it is unavailable. The server then supervises `wrapt-sandbox control --runner managed-local` itself and creates the profile `managed-local`.
- **The console (LC1).** Set `[runners.managed] console_listen` and `tunnel_listen` to two free loopback addresses (for example `127.0.0.1:7305` and `127.0.0.1:7306`; `wrapt server run --no-docker` and the desktop app choose them itself) and build `wrapt-gateway` beside the server binary (`cargo build -p wrapt-gateway`). The supervisor then runs the gateway beside the controller with its own service account (`local-console`) and CA (`<run root>/console/`), and the runner's threads show Chat | Console; without the gateway binary, or with tmux missing, the runner announces `console: none` and its threads stay chat only. *Connect* (SSH) and previews are not offered for these threads. In development, where the web app is served by Vite, the console WebSocket goes to the local gateway's own origin. Tests need nothing running: `cargo test -p wrapt-app --test threads local_runner::` (fake children), `cargo test -p wrapt-threadd --test threadd pty_only` (real tmux), `cargo test -p wrapt-threadd --lib host_home`.

### Pair a machine as a runner (OV4b, OV4c)

A Linux machine (Ubuntu 24.04) becomes a Docker runner by pairing (ADR-0125 §3; ADR-0125 and ADR-0117 "OV4b as built"). Only an admin pairs, and every step needs a recent sign-in.

1. **Wrapt's side.** Set `[threads.pairing]` on the server: `core_url` is the address the machine's control plane dials for the internal sandbox API (`https`; `http` only for a loopback host), `thread_core_url` and `thread_console_addr` are where the machine forwards threads' core calls and console tunnel (defaults: `core_url`, and its host with port 8091). For the cloud-init block also set `runner_binary_url`, `runner_binary_sha256` and `thread_image` (digest-pinned) until release packaging publishes them. Wrapt and the machine talk over one link with pinned keys (OV4c): when `core_url` is set the machine dials Wrapt there; when it is not (Wrapt on a laptop), Wrapt dials the machine at the address typed in step 3, and `thread_core_url` and `thread_console_addr` are not needed. `proxy_key_sha256` (the SHA-256 of the key a proxy sends in `X-Wrapt-Proxy-Key` on the three runner paths) and `proxy_peers` (CIDRs of the proxy; loopback never counts and `/0` is refused) let the sandbox listener take the client address a proxy reports on those paths; both are empty by default. `[threads.link] direction` (`auto`, `wrapt_dials`, `runner_dials`) overrides the choice for new pairings, and `[threads.link] console_addr` (default `127.0.0.1:8091`) is where Wrapt reaches the console gateway's tunnel listener. `[threads] seat_key` must be set: it seals Wrapt's link key. For the console on paired runners set `[threads.pairing] tunnel_ca_dir` to the gateway's tunnel CA directory (`ca.pem`, `ca.key`).
2. **The machine.** `curl -fsSL https://<wrapt>/runner/install.sh | sudo bash -s -- --runner --sandbox-url <url> --sandbox-sha256 <sha> --thread-image <ref@sha256:…>` installs Docker on a dedicated, labelled daemon, the forward address `10.209.255.1` with the host guard (ports 8081 and 8091), the console relay, the thread image and `wrapt-runner.service`. It prints a code and the machine's fingerprint; `sudo wrapt-sandbox runner status --state-dir /var/lib/wrapt-runner --runtime-dir /run/wrapt-runner` shows them again. A new server can instead take the cloud-init block from Admin → Runners → Add a machine → "Set it up with a command" (a one-time token, 60 minutes).
3. **Pair.** Admin → Runners → Add a machine: type the address (`host[:8097]`) and the code, or pick the machine from those found on the network. Wrapt shows the fingerprint: compare it with the machine's, then "Confirm and enable". Until then the runner is disabled and the machine has no token.
4. **Adopt** an existing Docker profile (for example the remote host's) by choosing it under "Replace an existing runner": the machine must serve the same Docker daemon; after confirmation its threads continue there.

`sudo wrapt-sandbox runner status --state-dir /var/lib/wrapt-runner --runtime-dir /run/wrapt-runner` shows the link (`connected since …`, `waiting for Wrapt since …`, or why it was refused), Wrapt's key fingerprint and the direction.

Tests: `cargo nextest run -p wrapt-runner-link`, `cargo nextest run -p wrapt-runner-pairing --all-features`, `cargo nextest run -p wrapt-threads --test threads runner_`, `cargo nextest run -p wrapt-sandbox --test sandbox runner_agent control_`, `cargo nextest run -p wrapt-app --test threads threads_internal`, `bash crates/modules/threads/impl/assets/runner/test-wrapt-install.sh`.

### Move the remote host to the link (OV4c)

The remote host of "Threads on a remote host" moves from the SSH tunnel to the link by adoption (ADR-0092 amendment, ADR-0125 §3); its threads keep their sandboxes.

1. Stop the tunnel on the Mac: `dev/threads-remote.sh tunnels down <alias>` (and unload its launchd agent if you use one).
2. On the host, run the installer's runner mode (step 2 above). It keeps the provisioned daemon and its settings, the forward address, the host guard and `/etc/wrapt/threads-remote.conf`, and opens port 8097 in `ufw` when `ufw` is active.
3. Admin → Runners → Add a machine: the host's public address and its code; under "Replace an existing runner" choose the remote profile; compare the fingerprint and confirm. Wrapt on the Mac then dials the host, and the Mac's control plane for that profile is unbound and stops serving it.
4. Suspended threads resume on the host. The SSH tunnel keeps working until the next release, as a fallback; while it is still up, the runner agent waits for ports 8081 and 8091 and `runner status` says so.

### Create cloud runners from Admin (OV4d)

Admin → Runners → "Add a machine" can create a DigitalOcean server, open an AWS quick-create link, show a cloud-init block or show a Helm line (ADR-0125 "OV4d as built"). Every choice stays unavailable, with a plain reason, until its settings exist. With a stable address (`[threads.pairing] core_url`) the new server dials Wrapt; without one (Wrapt on a laptop) Wrapt dials the server, as described under "Servers from Wrapt on a laptop" below.

- **DigitalOcean.** Create an OAuth application in DigitalOcean (API → OAuth applications) and set its callback to `<public_origin>/api/v1/integrations/oauth/callback` (in development `http://localhost:5173/api/v1/integrations/oauth/callback`; derived from `[identity] public_origin`, not configurable). Then set `[integrations.digitalocean] client_id` and `client_secret` (`WRAPT__INTEGRATIONS__DIGITALOCEAN__CLIENT_ID`, `..._CLIENT_SECRET`; the secret belongs in `.env`). `scopes` defaults to `read write`; narrower custom scopes are `droplet:create droplet:read droplet:delete regions:read sizes:read account:read tag:create tag:read`, plus `firewall:create firewall:read firewall:delete` for servers created from a laptop (OV4d2). The overrides `auth_url`, `token_url`, `revoke_url` and `api_base_url` are for tests and must be `https` unless loopback. The installer inputs of the pairing section above (`runner_binary_url`, `runner_binary_sha256`, `thread_image`) are needed too. An admin then connects the company's account or their own from the dialog.
- **AWS.** Upload `GET /runner/aws-runner.yaml` (served by Wrapt, no secrets) to an S3 bucket and set `[threads.cloud] aws_template_url` to its `https://BUCKET.s3.REGION.amazonaws.com/KEY` URL (`WRAPT__THREADS__CLOUD__AWS_TEMPLATE_URL`). `aws_instance_types` is an optional allow-list (default: the template's allowed values; comma-separated in the environment). Wrapt holds no AWS keys. For Wrapt on a laptop, also upload `GET /runner/install.sh` of the running version next to the template and set `[threads.cloud] aws_installer_url` to its S3 URL (`WRAPT__THREADS__CLOUD__AWS_INSTALLER_URL`; validated like the template URL): the server cannot download the installer from a laptop, and the user data still checks it against the installer's checksum, so re-upload it after each upgrade. Re-upload the template too: the laptop path uses its `WraptDials`, `InstallerUrl` and `WraptKey` parameters.
- **Kubernetes.** Set `[threads.pairing] runner_image` (a digest-pinned image that holds `wrapt-sandbox`; the production `harness` image does) beside `thread_image`. The chart is served at `/runner/chart.tgz`. Its values: `server`, `image`, `threadImage`, `pairingToken` (set with `--set-file`), `linkService` and `wraptKey` (Wrapt on a laptop: a `LoadBalancer` or `NodePort` Service `wrapt-runner-link` on port 8097, and Wrapt's public link key), and optional `runtimeClassName`, `storageClassName`, `snapshotClassName`, `nodeSelector` (`key=value,...`), `tolerations` (`key=value:Effect,...`), `threadServiceAccount`, `fsGroup` (default 10001, the runner image's group; the state volume is made writable for it), `serverPort`, `consolePort`, `kubernetesApiPort`. The runner pod reads them as `WRAPT_RUNNER_THREAD_IMAGE`, `WRAPT_RUNNER_RUNTIME_CLASS`, `WRAPT_RUNNER_STORAGE_CLASS`, `WRAPT_RUNNER_SNAPSHOT_CLASS`, `WRAPT_RUNNER_NODE_SELECTOR`, `WRAPT_RUNNER_TOLERATIONS` and `WRAPT_RUNNER_THREAD_SERVICE_ACCOUNT`. Without `nodeSelector` and `tolerations` thread pods use the cluster's default scheduling.

Tests: `cargo nextest run -p wrapt-integrations-digitalocean`, `cargo nextest run -p wrapt-app --test integrations integrations_digitalocean::`, `cargo nextest run -p wrapt-threads --test threads runner_cloud runner_chart runner_pairing_k8s`, `cargo nextest run -p wrapt-sandbox --test sandbox runner_agent k8s`, `cargo nextest run -p wrapt-app --test threads runner_cloud_app::`.

#### Servers from Wrapt on a laptop (OV4d2)

When `[threads.pairing] core_url` is unset, a server cannot dial Wrapt, so Wrapt dials it over the runner link (ADR-0125 §4, "OV4d2 as built"). The server's runner waits for Wrapt (`wrapt-sandbox runner run --wait-for-wrapt`) on the pairing port 8097 with its one-time token and Wrapt's public link key; Wrapt's link hub (the process holding the link dialer's lock) dials it and runs the token handshake `pair.v2-token`, in which neither side sends the token. The pairing is recorded with `link_direction = wrapt_dials`, the profile is created disabled, and an admin confirms the fingerprint as for every pairing.

- **Needs** `[threads] seat_key` (it seals Wrapt's link key and the join token) and the running link hub, besides each choice's own settings. Without them DigitalOcean, AWS and Kubernetes say "Not set up on this computer: the operator still has to set seat_key."
- **DigitalOcean:** Wrapt attaches a cloud firewall named `wrapt-server-<server id>` that allows only TCP 8097 inbound (all outbound), dials the droplet only after the firewall exists, and removes the firewall with the droplet. SSH is closed: the fingerprint is on the droplet's Recovery Console.
- **AWS:** the quick-create link sets `WraptDials=true` (one security group rule: TCP 8097), `InstallerUrl` and `WraptKey`; the admin pastes the stack's `PublicIp` output into the dialog.
- **Kubernetes:** the Helm line sets `linkService=LoadBalancer` and `wraptKey`, and must run on the laptop (the chart URL is Wrapt's own address); the admin pastes the `wrapt-runner-link` Service's EXTERNAL-IP. A cluster agent of this release runs over the runner link in both directions; one paired before keeps direct mode, and without `seat_key` a cluster's claim still pairs in direct mode.
- **Another cloud provider** stays unavailable on a laptop.
- The routes `POST /api/v1/admin/runner-pairing-tokens/{id}:address` and `GET /api/v1/admin/runner-pairing-tokens/{id}/join` set and read the address Wrapt dials.

Tests: `cargo nextest run -p wrapt-runner-pairing --features server,client`, `cargo nextest run -p wrapt-sandbox --test sandbox runner_agent`, `cargo nextest run -p wrapt-threads --test threads runner_join runner_cloud runner_chart runner_pairing_k8s`, `bash crates/modules/threads/impl/assets/runner/test-wrapt-install.sh`.

### Move Wrapt to a server it creates (OV4g)

Settings → Move Wrapt can create the server (ADR-0125 "OV4g as built"). Every server choice says "not set up" until `[relocation.servers]` is set (environment names such as `WRAPT__RELOCATION__SERVERS__CLI_URL`):

| Key | What it is for |
|---|---|
| `cli_url`, `cli_sha256` | Where the new server downloads the `wrapt` CLI, and its SHA-256 |
| `installer_url`, `installer_sha256` | Where the AWS template and the cloud-init fetch `install-server.sh` (it must serve that file byte for byte), and its SHA-256. The AWS choice needs it, as an `https` address a server on AWS can reach; without it AWS says "not set up" (a laptop's own address is never used) |
| `image` | Optional image reference for the new server's Wrapt (default: the CLI's own) |
| `web_image` | Optional image reference for the new server's web app. For "A paired machine" both `image` and `web_image` must be digest-pinned (`repository@sha256:<hex>` or `repository:tag@sha256:<hex>`); otherwise that choice says "not set up" |
| `aws_template_url` | The `https` S3 URL of `GET /move/aws-wrapt.yaml` for the AWS choice |

A paired machine (OV4g2) also needs the machine's runner installed with `--home`; the root helper's allowed image repositories come from `/etc/wrapt/home.conf` on that machine (`--server-image-repository`, `--web-image-repository` of `wrapt-install.sh`). Tests: `cargo nextest run -p wrapt-sandbox --test sandbox runner_home home_helper`, `cargo nextest run -p wrapt-app --test relocation`, `bash crates/modules/threads/impl/assets/runner/test-wrapt-install.sh`.

DigitalOcean also needs `[integrations.digitalocean]` (OV4d, above). The public routes `GET /move/aws-wrapt.yaml`, `GET /move/wrapt-chart.tgz` and `GET /move/install-server.sh` serve the assets in `crates/services/relocation/impl/assets/server/` and carry no secrets. The installer has offline tests: `sh crates/services/relocation/impl/assets/server/test-install-server.sh`.

The move tests run `pg_dump` and `pg_restore` (version 17). Without them on the path, set `WRAPT_TEST_PG_BIN` to a directory that holds them; `dev/pg-tools/` has shims that run the `postgres:17.11` image, which CI uses (`.github/workflows/rust.yml`): `export WRAPT_TEST_PG_BIN="$PWD/dev/pg-tools"`. Then `cargo nextest run -p wrapt-app --test relocation` and `cargo nextest run -p wrapt-relocation`.

## 10. The ingestion edge (DT3)

`wrapt-collect` (ADR-0060) receives browser and server events and writes them to ClickHouse and the Garage archive. It has no database of its own: it pulls a configuration snapshot from the app's internal listener every 30 seconds and is not ready (`/readyz` 503) until the first snapshot loads. Its settings are `config/collect/default.toml` and `development.toml`; secrets come from `.env`:

| `.env` key | Becomes |
|---|---|
| `WRAPT_CH_USER`, `WRAPT_CH_PASSWORD`, `WRAPT_CH_PORT` | `[collect.clickhouse]` (as the app reads them) |
| `WRAPT_S3_ACCESS_KEY`, `WRAPT_S3_SECRET_KEY`, `WRAPT_S3_PORT` | `[collect.archive]` credentials and endpoint (Garage) |
| `WRAPT_COLLECT_TOKEN` | `[collect.snapshot] token` (the service-account token) |
| `WRAPT_COLLECT_POLICY_KEY` | `[collect.policy] signing_key` (base64 seed) |
| `WRAPT__ANALYTICS__EMAIL_PEPPER` | `[collect] pii_pepper`, the key of the registry `hash` pii rule (HMAC-SHA256; the same secret as the app's pepper; development has a public fictional one; unset or empty: `hash` removes the value) |

**One-time owner steps** (the edge needs the `core` and `analytics` profiles, see "Analytics (ClickHouse)"):

```sh
# 1. A service account for the edge; keep the printed token, note the account id.
cargo run -p wrapt-server -- service-accounts create --name collect --scope web:admin
#    .env: WRAPT_COLLECT_TOKEN=<hrn_sat_ token>
#    The account's id goes in the app's [analytics] collect_accounts, for example in .env:
#    WRAPT__ANALYTICS__COLLECT_ACCOUNTS=<service account id>   (comma-separated for several)
# 2. The policy signing key; put "signing_key" in .env as WRAPT_COLLECT_POLICY_KEY. The public
#    key goes into the SDK keyrings.
cargo run -p wrapt-collect -- keygen
# 3. The SDK files the edge serves (/_hx/*):
pnpm --filter @wrapt/analytics-web build && pnpm --filter @wrapt/flags-web build
# 4. The geo databases: download by hand into dev/geo/ (git-ignored; never scripted, never in CI):
#    DB-IP Lite City (CC BY 4.0)   -> dev/geo/dbip-city-lite.mmdb
#    IPinfo Lite ASN (CC BY-SA 4.0) -> dev/geo/ipinfo-lite-asn.mmdb
#    Without them the edge still runs; country, city and ASN stay empty.
# 5. The app with its internal listener (the snapshot route lives there), then restart it after
#    changing collect_accounts:
WRAPT__SERVER__SANDBOX_LISTEN=127.0.0.1:8081 dev/run-app.sh
```

**Run the edge** from the repository root, natively or in Compose:

```sh
cargo run -p wrapt-collect -- serve                     # http://127.0.0.1:8090
docker compose --profile core --profile analytics --profile collect up -d --build --wait
```

In Compose the edge reaches the app's listener at `host.docker.internal:8081` (Docker Desktop); override it with `WRAPT_COLLECT_SNAPSHOT_URL` in `.env`. The container mounts `sdks/*/dist` and `dev/geo` read-only. `curl -s http://127.0.0.1:8090/readyz` answers 200 once the snapshot has loaded.

**Create a property** through the API as a signed-in admin (a personal token `hrn_pat_...` of an admin that holds `harness:admin`, which property administration requires; `slug` and `name` are examples). The response carries the browser key and, once, the first server write key:

```sh
curl -s -X POST http://127.0.0.1:8080/api/v1/analytics/properties \
  -H "Authorization: Bearer $WRAPT_PAT" -H 'Content-Type: application/json' \
  -d '{"slug":"shop-example","name":"Shop (example)","kind":"web","hosts":[{"host":"localhost","environment":"development"}]}'
```

### Visual baselines

The screenshot comparison (`apps/web/playwright.visual.config.ts`) is strict: `maxDiffPixels: 0`, so one changed pixel fails it. Playwright's per-pixel colour `threshold` still absorbs anti-aliasing. Baselines are rendered only in the pinned Linux image that CI uses (UI4 D39).

- **A screen change updates its baselines in the same pull request.** Never leave them stale for a later pull request.
- **Refresh without local `node_modules`:** let the CI `visual` job fail (it runs as four shards), then download all the artifacts into a new empty directory (`gh run download <run-id> -p 'web-reports-visual-*' -D <dir>`; a passing shard uploads nothing). Treat it as data: copy only the PNGs. Check each `*-diff.png` first, and copy `<name>-actual.png` over `apps/web/visual/__baselines__/<spec>/<name>.png` only when the change is intended. Do not re-baseline a diff that looks like a regression.
- **A nondeterministic screen** gets its cause fixed (mask a clock, freeze an animation), not a looser global setting.

## 11. Run the desktop app

The desktop shell (OS3h, ADR-0116) is a Tauri 2 thin client in `apps/desktop/`: a window per Wrapt instance, an instance picker and tray, tokens in the system keychain, `wrapt://` deep links (`workplace://` is also registered for one release, ADR-0124). It is its own Cargo workspace (`apps/desktop/src-tauri/`, own `Cargo.lock` and `deny.toml`), so root `cargo` commands do not build it.

**Prerequisites.** The Rust toolchain from section 1. On Linux, the Tauri 2 system packages (`libwebkit2gtk-4.1-dev`, `libsoup-3.0-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, `libdbus-1-dev`, `libxdo-dev`, `build-essential`, `pkg-config`). `cargo tauri dev` needs the Tauri CLI, which you install yourself: `cargo install tauri-cli --version '^2' --locked`. Nothing in the repository installs it.

**The setup screens come first.** Start, Join and setup are the web app's own screens, built into `apps/desktop/shell-ui/setup/` (git-ignored) and compiled into the app. Run the build once, and again after a change in `apps/web/src/shell/setup`:

```sh
pnpm install
pnpm --filter web build:app
```

Without it the crate compiles with a warning, the shell's page tests fail, and a release build stops.

**Checks** (from `apps/desktop/src-tauri`; the same as `desktop.yml`):

```sh
cd apps/desktop/src-tauri
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo deny check
```

**Run it:** `cd apps/desktop/src-tauri && cargo tauri dev`. With an empty instance list the app shows the Start screen. To use an instance that already runs, choose "Join" and enter its address, for example `http://localhost:8080` for the local stack (`http` is allowed only for `localhost`, `127.0.0.1` and `[::1]`; any other instance needs `https`). The shell checks `/api/v1/version`, then opens the instance; with no token in the keychain it opens the system browser for the Google sign-in and returns through the deep link. The token is kept in the keychain under the service `wrapt-desktop`, one entry per instance.

**Deep links.** The `wrapt://` and `workplace://` schemes are registered by the bundled app on macOS, so sign-in returns only to a bundled build there; under `cargo tauri dev` on macOS the browser cannot reach the running binary. Linux and Windows register the scheme at run time.

**Run the local server from a source build (OV3).** "Set up a new Wrapt" on the Start screen runs `wrapt server run --no-docker --json` from the app's resources. A development build has no bundled server, so point it at a directory yourself: set `WRAPT_DESKTOP_SERVER_DIR` to a directory that holds `wrapt`, `wrapt-server`, `config/` and `dist/` (`cargo build --release -p wrapt-cli -p wrapt-server` for the two binaries, the web app's `dist/` from `apps/web`, and `config/` from the repository; `cargo xtask host-toolchain` can add `toolchain/`), and install PostgreSQL 17 (`brew install postgresql@17`). Then `WRAPT_DESKTOP_SERVER_DIR=<dir> cargo tauri dev`. The server's data lives in the app's data directory under `server/`, its logs in `server/logs/` (the supervisor's own in `desktop-supervisor.log`). Without the variable the Start card says "Not available in this build". The runner mode needs a thread image digest stamped at build time (`WRAPT_DESKTOP_THREAD_IMAGE`) and is not available in development builds. `docs/self-hosting.md` describes the binary mode itself.

**The shell's tests** run without a server, a database or a window: `cd apps/desktop/src-tauri && cargo test --locked`. The local server, the runner mode and the Lima and `pkexec` calls sit behind traits with fakes.

**Not built yet:** release signing, notarization and the updater (OS3j). Unsigned bundles are built by `release.yml` (`docs/releasing.md`).

## 12. Per-plugin database pools (optional)

By default every plugin uses the one `[db]` pool and nothing here applies. A deployment that wants a plugin's transactions on a connection pool of their own (ADR-0115, PL1b-2) turns it on per plugin.

The migrate step (`cargo xtask db migrate`, `wrapt-server migrate`) creates a role `workplace_plugin_<id>` for every plugin that owns schemas (the id with `-` as `_`, for example `workplace_plugin_ab_tests`). It is `NOLOGIN`, has no password, is a member of the schema roles of that plugin's schemas and of nothing else, and `harness_app` is not a member of it. Which schemas belong to a plugin comes from the `plugin = "<id>"` key of the `[[migrator]]` entries in `crates/platform/db/migrators.toml`; `cargo xtask plugin-check` verifies the key against the manifests.

To use the role, an operator enables it once per database cluster (roles are cluster-wide), as a superuser or the role's admin, and keeps the password in the secret store:

```sql
ALTER ROLE workplace_plugin_tasks LOGIN PASSWORD '<generated secret>';
```

Then point the plugin at it in the configuration:

```toml
[db]
connections_budget = 80            # optional: main + lookup + listener + DDL + plugin pools must not exceed it

[db.plugin_pools.tasks]
url = "postgres://workplace_plugin_tasks:<secret>@db.example:5432/harness"
max_connections = 5
```

The pool is created lazily, so the app starts even before the role is enabled or the migrate step has run; the first transaction of that plugin is the first connection. The start-up check (`check_versions`) verifies, for the plugins that have an entry, that the role exists, is a member of exactly its own schema roles and that `harness_app` is not a member of it. With a `connections_budget` set, start-up fails with the sum and the budget when the pool sizes add up to more (nothing is measured). Some plugins have a floor: `[db.plugin_pools.mail]` needs `max_connections` of at least 2, because a send keeps the purge fence's transaction on one connection across the Gmail call and commits its claim on a second one (ADR-0110 section 11); a smaller value fails start-up with a configuration error. To go back, remove the entry and run `ALTER ROLE workplace_plugin_tasks NOLOGIN PASSWORD NULL`.

## Running a service plugin locally (PL8)

A service-tier plugin is a process you start yourself (`cargo run`, a container or a script); Wrapt never starts it. To try one:

1. Run it on a port you chose, for example `http://127.0.0.1:8090`. Its manifest `service.endpoint` must be exactly that URL, and the app must be able to reach it (from the dev container, use the host name the container sees, such as `host.docker.internal`, not `127.0.0.1`).
2. Add its marketplace (with `plugins.allow_local_sources` on for a local directory) and install it with `wrapt plugin plan` and `wrapt plugin install`. Loopback and private addresses are refused for every host except the approved endpoint of an installed, enabled plugin, so no setting is needed for the endpoint itself.
3. The token and the webhook signing secret are shown once in the install result. Copy them into the plugin's environment. If you lose them, `wrapt plugin service credentials <id>` mints new ones and the old ones stop working.
4. Check `wrapt plugin service health <id>` (the check runs every minute), `wrapt plugin service deliveries <id>` for webhook attempts and `wrapt plugin service refresh-tools <id>` after changing its tools.

Tests never need a running plugin: they start a fake on loopback (`crates/services/plugins/impl/tests/support/fake_service.rs`).

### Sign-in providers (OS6b)

Sign-in providers are managed in Admin (`/api/v1/admin/auth-providers`). Google keeps working from `[identity.google]` with no admin action. To store the client secret of a provider an admin adds, set `WRAPT__IDENTITY__PROVIDER_SECRET_KEY` to 32 random bytes in base64 (for example `openssl rand -base64 32`); without it, saving a secret answers `503 secret_store_unconfigured`.

### Seed packs and neutral defaults (OS7c)

A seed pack is a directory with `pack.yaml` (`format: 1`, `name`) and optional `analytics/metrics.yaml`, `product/insights.yaml`, `product/dashboards.yaml`, `crm/pipelines.yaml` and `crm/fields.yaml`. The two CRM files list pipelines (`slug`, `name`, `stages` with `key`, `name`, `kind` open, won or lost, optional `lost_reasons`, `counted_field`, `unit_label`) and custom field definitions (`entity`, `key`, `label`, `type`, optional `options`, `required`); they are applied by the CRM in one transaction, need the `crm:admin` scope, create a pipeline by slug and a field by entity and key when missing, and never edit an existing one. An entry may say `replaces: sales` (pipeline) or `replaces: existing_customer` (company field): on a fresh instance, with no company in the project, that neutral row is renamed to the entry instead of a second one being added, so a company's own pipeline and flag are the only ones; on a used instance the entry is created beside the existing row. Core ships `seed-packs/demo/` (fictional). Apply one with a PAT that has the `harness:admin` scope: `wrapt seed apply demo`, or `wrapt seed apply ./my-pack --project <slug>`. It is idempotent: what exists is reported as `existing` and left alone. `wrapt-server seed` (development sample data) is separate and unchanged. A company keeps its own pack in its own repository.

Company values are configuration: the Kubernetes label domain (`label_domain` in the runner profile, `--k8s-label-domain`, `WRAPT_SANDBOX_K8S_LABEL_DOMAIN`; default `sandbox.example`: set the domain your nodes are labelled with), the thread image's mirror list (build argument `WRAPT_MIRROR_REPOS`, empty by default) and the admin setting `revenue.metrics_namespace` (empty: the revenue pipeline creates no catalog metrics).
