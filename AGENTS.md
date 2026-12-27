# Wrapt

Wrapt is an open-source workspace where a team's work, notes, conversations, customers, numbers and AI agents live in one place and reference each other. Agents work with the same context as people.

This file is for everyone who changes the code, people and coding agents alike. `CONTRIBUTING.md` explains how to propose a change.

## Architecture in brief

| Area | Choice |
|---|---|
| Backend | A Rust modular monolith (Tokio, Axum, sqlx). A module is a pair of crates: `wrapt-<m>-api` (its contract) and `wrapt-<m>` (its implementation) |
| Data | Postgres 17 with one schema per module, UUIDv7 ids and `PREFIX-n` keys; ClickHouse for analytics; S3-compatible storage or a local disk for files |
| API | REST under `/api/v1` with OpenAPI and a generated TypeScript client; one WebSocket for live updates |
| Agents | Reach data only through the MCP gateway and the `wrapt` CLI, with scoped tokens |
| Frontend | React 19, Vite, TanStack Router and Query, Tailwind, shadcn on Base UI |
| Plugins | Skill packs and harnesses, services, and built-in modules. See `docs/module-author-guide.md` |

## Where things are

| Path | Contents |
|---|---|
| `crates/platform/`, `crates/services/` | The core: identity, events, jobs, search, files, plugins |
| `crates/modules/` | One folder per module |
| `crates/sandbox/` | Where agent threads run |
| `crates/apps/`, `apps/web/`, `apps/desktop/` | Server, CLI, web app, desktop app |
| `packages/`, `sdks/` | The UI kit, the API client, the SDKs for plugins and flags |
| `images/`, `packaging/` | Container images and installers |
| `xtask/`, `dev/` | Checks and development tools |
| `docs/` | Development setup, self-hosting, plugin and runner guides |

## Rules

1. **Respect module boundaries.** A module uses another one only through its `-api` crate, and never touches another module's tables. `cargo xtask arch-check` enforces this.
2. **Applied migrations are never edited.** Add a new one. Each migration works with the previous release: add first, remove in a later release.
3. **Contracts change in two steps.** For the API, events, MCP tools and plugin contracts: add the new form, keep the old one for a release, then remove it.
4. **Generated files are generated.** The OpenAPI document, the TypeScript client, the query cache and the notices have a command; CI fails when they are stale.
5. **Never commit secrets,** and use invented people and companies with `.example` domains in tests, screenshots and docs.
6. **Agents never get secrets or direct database access.** They go through the gateway with the rights of the person they act for.
7. **Show names, never raw ids,** in every screen.
8. **Dependencies** need a licence from the list in `deny.toml`.

Numbers such as `ADR-0009` in comments point to the maintainers' internal design records. The comment itself should say what matters; if it does not, ask in the pull request.

## Before you open a pull request

- Run the format, lint and type checks, and the tests of the crates or packages you changed. `docs/dev-setup.md` has the commands.
- A bug fix comes with a test that fails without the fix. A visual change updates the screenshots.
- One pull request does one thing. Its description says what changes, why, and how you checked it.
- Sign off each commit (`git commit -s`): you confirm that you may contribute the code under Apache-2.0 (`CONTRIBUTING.md`).
- CI runs the full suite on every pull request. The runs of outside contributors wait for a maintainer's approval.
