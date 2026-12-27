# Wrapt desktop

A Tauri 2 thin client for Wrapt (OS3h, ADR-0116 section 2): one window per instance, an instance picker and tray, tokens in the system keychain, `workplace://` deep links, and sign-in through the system browser.

- `src-tauri/` is the Rust crate `wrapt-desktop`, its own Cargo workspace with its own `Cargo.lock` and `deny.toml` (not a member of the root workspace).
- `shell-ui/` holds the local pages: the picker (`index.html`), `runner`, `address`, `offline` and `error`.
- `shell-ui/setup/` is built, not written: the web app's own setup screens (`apps/web/src/shell/setup`), used for Start, Join, the questions, Setting up, starting and "could not start" (ADR-0130 section 3). Build it before the crate, and again after a change there: `pnpm install && pnpm --filter web build:app`. Never add a setup page here.

How to run and check it: `docs/dev-setup.md`, section "Run the desktop app".

## Notifications (OS3i)

The shell keeps a WebSocket per signed-in instance, raises generic OS notifications for new unread Inbox items and sets one aggregate badge. See ADR-0116 "OS3i as built".

## Local server and runner mode (OV3)

The shell can run a Wrapt on this computer. The new modules in `src-tauri/src/`:

- `localserver`: supervises `wrapt server run --no-docker --json`, keeps its record and restarts it with back-off. `WRAPT_DESKTOP_SERVER_DIR` points a development build at a directory with `wrapt`, `wrapt-server`, `config/` and `dist/`.
- `start` and `join`: the Start choice and the Join input (invite link or address).
- `allowance`: the one-time permission for the window to load a sign-in page of the local instance.
- `lima` and `runnermode`: "Use this computer as a runner" (a Lima VM on a Mac, `pkexec` on Linux).

Unsigned bundles are built by the release workflow.
