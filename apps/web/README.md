# apps/web

The Wrapt single-page app: React 19, TypeScript (strict), Vite 8, TanStack Router and Query. It renders the app frame (module rail, view bar, peek, command palette, shortcuts), Home, Inbox, comments and settings, and mounts each module's routes from a typed module manifest (contract C16). `tasks` is the first business module (see "The Tasks module") and the reference for entity, comment and peek flows. Fixture modules also exercise the shell in tests and stories.

## Commands

Run from the repository root, after `pnpm install`. Node 24 and pnpm 10.22 (see `packageManager`).

| Command                                                         | What it does                                                                      |
| --------------------------------------------------------------- | --------------------------------------------------------------------------------- |
| `pnpm --filter web dev`                                         | Generate routes, start Vite (`WRAPT_WEB_PORT`, default 5173)                      |
| `pnpm dev:mock`                                                 | The whole app on MSW, no server: mock sign-in, mock API and socket (see Boot)     |
| `pnpm --filter web build`                                       | Generate routes, build to `apps/web/dist`                                         |
| `pnpm --filter web build:core`                                  | The same without plugins, to `apps/web/dist-core` (see "Without plugins")         |
| `pnpm --filter web dev:core` / `dev:mock:core`                  | `dev` and `dev:mock` without plugins                                              |
| `pnpm --filter web typecheck:core`                              | Type-check the app without plugins                                                |
| `pnpm --filter web routes:gen`                                  | Regenerate `module-mounts.gen.ts` and `routeTree.gen.ts`                          |
| `pnpm --filter web routes:check`                                | Fail if the generated files are stale or untracked                                |
| `pnpm --filter web depcruise`                                   | Boundary check on resolved paths (dependency-cruiser)                             |
| `pnpm module-check [id] [--index <file>]`                       | Manifest rules per module (see "module-check" below)                              |
| `pnpm --filter web budgets`                                     | Bundle, font and `mustBeLazy` budgets, after a build                              |
| `pnpm --filter web storybook` / `storybook:build`               | Storybook of the shell (`WRAPT_STORYBOOK_PORT`, default 6007) / static build      |
| `pnpm --filter web test`                                        | `node`, `dom`, `browser` and story projects (needs Chromium, see Tests)           |
| `pnpm --filter web test:unit` / `test:browser`                  | The `node`, `dom` and `core` projects / the `browser` and story projects          |
| `pnpm --filter web csp:check`                                   | Inline script hashes in `index.html` match `csp.json` (`--dist` checks the build) |
| `pnpm format:check`, `pnpm lint`, `pnpm typecheck`, `pnpm test` | The other gates (also run in CI)                                                  |
| `pnpm test:unit`, `pnpm test:browser`                           | The same split over every package (CI runs them in separate jobs)                 |

The `/api` path is proxied to `WRAPT_API_URL` (default `http://localhost:8080`).

## How a module plugs in

A module lives in `src/modules/<id>/`, where `<id>` is a short name from `ModuleId`.

1. `manifest.ts` default-exports `defineModule({ id, label, icon, basePath, nav, ... })`. It takes type imports only. The value imports it may have are `react` (for `lazy`), `@/shell/sdk`, `./api` and `@wrapt/ui`. Load components with `lazy(() => import(...))`.
2. `routes/` holds TanStack file routes, for example `routes/index.tsx` for `<basePath>/`.
3. Register the manifest in `src/modules/index.ts` (the `modules` array).
4. Run `pnpm --filter web routes:gen`. `dev` and `build` do it for you.

Module authors never edit `src/routes/` (shell-owned) or any `*.gen.ts` file by hand. The mounts and the route tree are generated from the `modules` array and committed; `routes:check` and CI fail on drift.

The manifest contract (C16) is frozen. Notes for authors:

- A `RefSpec` needs `collection` (the REST collection, `^[a-z][a-z0-9_]*$`) and an `entityQuery` whose key is `[<your module id>, 'entity', ref]` (the shell's `PC` spec uses `'shell'`; `QueryScope = ModuleId | 'shell'`). The registry rejects another scope.
- `ChipIcon` takes `{ status: string | null }`. Use an `@wrapt/ui` glyph, a tiny wrapper around one, or `lazy()`; never a module-local eager component.
- `admin` and `settings` hold `SectionSpec` (`id` as `^[a-z][a-z0-9-]*$`, `title`, `order`, `Section`, optional `roles`). The shell mounts them at `/admin/<module>.<id>` and `/settings/<module>.<id>`. `statusItems` hold `StatusItemSpec` (`id`, `order`, `Item`).
- `persist` lists `<module>.entity`, `<module>.list` or `<module>.aux.<name>` of your own module only.

### Without plugins

`build:core` builds the app of a Wrapt that has no plugins: the shell, Threads and Loops. What belongs to it is not in a list. `scripts/route-gen.ts --core` reads `plugins.lock` and the `plugin.core` flag of each `wrapt-plugin.json` and writes the modules and the route tree of the core to `.core/` (git-ignored); with `WRAPT_WEB_CORE=1` Vite takes these instead of the committed ones. The constant `__WRAPT_CORE__` tells the two builds apart, so `!__WRAPT_CORE__ && …` drops a plugin's part of the shell from the core. `vite-core-only.ts` fails the build when code of a plugin's module, or a part of the shell that only a plugin uses, is still in it.

- A text or a list that names what a plugin has asks for it: `useThings()` for the words ("a task, deal or note"), `usePluginEnabled(id)` for one plugin, `moduleIsHere(id, registry)` for a list of modules.
- An address or a ref of a plugin that is not installed says so (`NotInstalledRoute`).
- `src/test/core/` tests the shell without plugins (`*.core.test.tsx`, the Vitest project `core`); `words.core.test.tsx` opens every screen and fails when one names a plugin. The mock server leaves the plugins out too (`src/mocks/core.ts`).
- `visual/core.visual.ts` has the pictures, and `WRAPT_E2E_CORE=1 dev/e2e.sh` runs the journeys against a server without plugins.

### module-check

`pnpm module-check` (or `pnpm --filter web module-check [id]`) loads `src/modules/index.ts` through Vite and fails with one line per violation, naming the module and the rule:

1. **size:** `manifest.ts` built alone (bare, `@/` and `lazy()` imports external) is at most 3 KB gzip (1 KB = 1000 bytes);
2. **refs:** every ref has `Peek`, `HoverCard` and a `search` row for its `kind`;
3. **routes:** every file under `routes/` passes `validateSearch` to `createFileRoute`;
4. **inbox:** keys match `<module>.<type>` (`^<module>\.[a-z][a-z0-9_]*$`).

`--index <file>` writes the manifest index (`modules` with `prefixes`, `inbox` and `proposals`). A node test (`scripts/module-check.test.ts`) runs it on the app's modules, so `pnpm test` enforces the rules in CI. It takes about 2 s.

## Boundaries

Enforced by ESLint (`eslint.boundaries.js`, fast feedback) and dependency-cruiser (`.dependency-cruiser.cjs`, resolved paths, dynamic imports included). Rule tests: `scripts/boundaries.test.ts`.

- A module may import its own files, `src/shell/sdk`, `packages/**` and npm packages. It never imports another module, shell internals, `src/routes`, the router, `main`, the query client or the modules barrel.
- The shell reaches into modules only through `src/modules/index.ts` and the generated route tree.
- `packages/**` never import `apps/**`.
- `@base-ui/*` is imported only inside `packages/ui`; `tailwindcss` and `@tailwindcss/*` are never imported from `src/` of the app or of any package except `packages/ui` (config files such as `vite.config.ts` are fine). ESLint: the shared preset, opt-out `allowBaseUi: true`. dependency-cruiser: `base-ui-only-in-ui`, `no-tailwind-in-source`.
- A module imports `@wrapt/ui` only through its entry, never a subpath (`modules-ui-entry-only`); only the shell imports `@wrapt/ui/styles.css`.
- Build output (`dist`, `coverage`, `reports`, `storybook-static`) is excluded from the cruise.

## Styles and theme

`src/main.tsx` imports `@wrapt/ui/styles.css` (tokens, the generated Tailwind theme, fonts); `vite.config.ts` adds the Tailwind Vite plugin. Components and icons come from `@wrapt/ui` (`import { Button, Icon } from '@wrapt/ui'`); never import `@base-ui/*` or Tailwind in `src/`, and do not write colour literals (`pnpm --filter @wrapt/ui colors:check` scans this app too). `lucide-react` is a dependency here only so icon data can be imported; render it through `Icon`.

**Theme bootstrap.** `index.html` has a `<meta name="color-scheme" content="light dark">` and an inline script, before any stylesheet, that reads `localStorage['wrapt.theme']` and, for `light` or `dark`, sets `data-theme` and `style.colorScheme` on `<html>`. No stored value means System, which the `prefers-color-scheme` media query handles. The theme choice in the account menu (`AccountMenuPopup.tsx`, also reachable from the palette) calls `applyThemePreference` from `@wrapt/ui`; the storage key is `THEME_STORAGE_KEY`, and a test keeps the script and the constant equal.

**CSP hash.** `csp.json` records `{ "script-src": ["'sha256-...'"] }` for the inline script. Editing the script changes its hash: run `node scripts/csp-hash.ts --check`, copy the printed new hash into `csp.json`, and remove the stale one. `pnpm --filter web csp:check` checks `index.html`; with `--dist` it checks the built page (CI does both). Enforcement of the policy itself belongs to hosting (ADR-0018, ADR-0020).

## Shell routes and `/r/`

Shell routes live in `src/shell/routes/<name>.tsx` as plain route options (component, `validateSearch`, `beforeLoad`, `loader`, `staticData`); the files in `src/routes/` are thin wrappers, so the test route tree can mount the same options. Search params are Zod schemas with `.catch()` (a bad value is dropped, never thrown) and `stripSearchParams` (a default is removed from the URL).

| Route                   | Search                                                                                                      | Notes                                                                                                                                                         |
| ----------------------- | ----------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `/`                     | none                                                                                                        | Home: Needs you, company activity placeholder and module panels                                                                                               |
| `/inbox`, `/inbox/$tab` | `item?` (UUID or ref), `group?`, `unread?`, `class?`, `severity?`, `module?`, `view?` (UUID), `loop?` (ref) | `$tab` is one of `all needs_action mentions review done snoozed`, else not found. The view bar shows counts; `class`, `severity` and `module` are comma lists |
| `/search`               | `q` (default `''`), `kind` (default `all`)                                                                  | `q` is read as text: `?q=2026` and `?q=true` arrive from the router parser as a number and a boolean and are turned back into strings                         |
| `/r/$`                  | `t?` (seconds)                                                                                              | Ref resolution, below                                                                                                                                         |
| `/settings`             | none                                                                                                        | Redirects to `/settings/profile`; the layout with the section list                                                                                            |
| `/settings/$section`    | none                                                                                                        | `profile`, `appearance`, `shortcuts`, `notifications`, `tokens`, `sessions`, `connections`, or `<module>.<id>`; an unknown one shows the not-found state      |
| `/admin`                | none                                                                                                        | Admins only (others see the no-access state); redirects to `/admin/users`                                                                                     |
| `/admin/$section`       | none                                                                                                        | `users`, `grants`, `agents`, `integrations`, `costs`, `audit`, `system`, `privacy`, or `<module>.<id>`                                                        |
| every route             | `peek?` (ref)                                                                                               | The peek, below                                                                                                                                               |

A route's `staticData` gives the view bar its `title`, `icon`, and optionally `tabs` and `defaultTab` (the tab that is current when the path is none of the tabs'). Module routes get theirs from the navigation model.

Inbox `unread` accepts `true` or `1` (false is omitted). Unknown filter values are dropped. `item` opens a detail; `group` keeps a grouped item's identity when its representative changes. `view` records the selected saved view. Filters apply to the loaded pages.

**`/r/<ref>`** is the one public link shape (`refUrl` builds it). It is a splat, not `/r/$ref`, because a child ref contains a slash (`L-3/run-42`).

- The router decodes the splat once while matching, and the route must not decode it again (a malformed escape never matches `/r/$`, so it is Not found). `/r/L-3%2Frun-42` is `L-3/run-42`; `/r/M-41%23u-311` is `M-41#u-311`.
- **Anchors** are read once, before any branch: the time anchor `t` (from `@01:40` in the ref, else `?t=`; the ref wins) and the fragment `hash` (from `#frag` in the ref, else the URL hash). Every redirect carries them, unless the target ref has its own.
- **Known prefix** (a module the user can see, or the shell's `PC`): `beforeLoad` throws a replace-redirect to the module's route from `RefSpec.route(ref, parsed)`.
- **Anything else** (unknown prefix, gated module, external ref) goes to `shell.refs.resolve` in the loader. `merged` and `redirected_from` continue with `canonical_ref`, at most 2 hops, and a cycle is Not found. An `active` or `archived` result with a `url` is followed only when the URL is same-origin, `http(s)` and not under `/r/`; otherwise the state view shows the title and no redirect. `restricted` and `deleted` have their own views; `unavailable` and an invalid ref read the same (Not found), so a private entity and a missing one cannot be told apart. A resolver error shows the route error view with Retry.
- `RefStateView` renders those states for `/r/`, the placeholder peek and the palette's exact-ref row.

## Navigation

`src/shell/nav.config.ts` holds the owner's module-rail order and `CORE_TOP` (Home, Threads, Loops come first; UR1) and per-module changes to the manifest's own `nav`. It has one real override, the Loops line:

```ts
loops: { placement: 'tab', parent: 'threads', order: 20 },
```

Loops launches as a tab under Threads (SHL-FR-02). Delete that line to promote Loops to the module rail. `src/shell/nav/model.ts` is a pure function from the registry, the config and the viewer (role, flags) to the top items, the tab groups and the view for a path; `ModelLink` takes `aria-current` from it, because the router's own active matching cannot know that Threads owns `/loops/*`. The theme menu lives in the account menu.

## Peeks

`?peek=<ref>` opens the drawer on any route. `EntityLink` (`<a href="/r/<ref>">`) and `EntityChip` are the building blocks; both are exported from `@/shell/sdk`.

- Plain click or Enter on an `EntityLink` opens the peek; Cmd/Ctrl/Alt-click and middle-click are the browser's; Shift-click goes to the full page.
- `usePeek()` returns `{ ref, open(ref, { invoker? }), close }`. Opening with no peek pushes a history entry marked `peekPushed`; opening inside an open peek replaces it. Close goes back when the entry is marked, and replaces the URL without `peek` for a deep link. Focus returns to the invoker.
- A module supplies its content as `RefSpec.Peek`; without one the shell shows `PlaceholderPeek` (title and state from the resolver). A bad or unreadable ref shows the same state views as `/r/`.
- The drawer (`PeekDrawer`) is a lazy chunk, loaded when the first peek is requested.

## Shortcuts

A shortcut is a `ShortcutBinding` (`id`, `keys`, `scope`, `group`, `label`, `when?`, `run`). `keys` is one chord (`mod+k`) or a space-separated sequence (`g i`, 800 ms window). Components register with `useShortcut(binding)` and `useShortcutScope(scope, active)`; the shell's globals (`mod+k`, `?`, `g h`, `g i`, one `g <letter>` per visible module) are in `keyboard/global-shortcuts.ts`.

- **Scopes**, lowest rank first: `global`, `route:<id>`, `list:<id>` | `player` | `editor`, `overlay:<id>`. Active scopes form a stack and the higher rank wins. Below the topmost overlay only `mod+k` and Esc pass.
- Single-key bindings and sequences never fire in a text field (`input`, `textarea`, `select`, contenteditable, `.xterm`); only chords do. Held keys and IME composition are ignored.
- **Off-switch (WCAG 2.1.4):** the help sheet (`?`) has a "Single-key shortcuts" switch, on by default. Off disables single-key bindings and sequences; chords such as `mod+k` stay. It is stored in `wrapt.shortcuts.single-key`.
- The help sheet lists the registered bindings grouped by `group`; it is a lazy chunk.

## Command palette

`mod+k` or the search button opens the palette (`src/shell/palette/`). It is a Base UI `Dialog` around `@wrapt/ui`'s own `Command*` combobox, with providers for navigation, global commands, contextual commands, recent refs, entity search and an exact-ref row. Enter on an entity result opens its full page (`/r/<ref>`) and adds the ref to the recents; the always-present `Search for "…"` row opens the `/search` page.

- **Contextual commands:** `useCommand(commandOrFactory)` registers commands for the life of a component (ids are unique, `<module>.<name>`; a duplicate throws in development). They can open a sub-page (`Assign to…`).
- **Lazy chunk:** the dialog, primitives and providers are one dynamic import (`Palette.tsx`, budget 45 KB gzip). `PaletteHost` starts it when the browser is idle after the first render (a 2 s timer where there is no `requestIdleCallback`), on pointer-enter or focus of the search button, and at the latest on the first open. A cold open buffers the keystrokes typed while the chunk loads and replays them as the query; Esc cancels.
- Ranking is the server's (SV1); the client only merges local and remote results with a stable selection.

## Services and mocks

`ShellServices` (`src/shell/services.ts`) is passed through the router context (`context.shell` in loaders, `useShellServices()` in components): `registry`, `nav`, `refs`, `search`, `user`, `features`, `prefs`, `platform`, `api` and bootstrap/environment data. Boot calls `createShellServices(bootstrap, …)` for the running app. `createDefaultShellServices()` supplies fixture services and an API stub for tests and stories:

| Fixture service             | Running app                                 |
| --------------------------- | ------------------------------------------- |
| `createMockRefResolver`     | HTTP resolver over `GET /api/v1/refs/{ref}` |
| `createMockSearchProvider`  | HTTP search over `GET /api/v1/search`       |
| `mockUser`, `mockBootstrap` | User, role and preferences from bootstrap   |

The mocks follow the server's rules (a guest sees `unavailable`, never `restricted`). Production ref and search services use the API; fixture services remain for tests and stories. Everything under `src/mocks/` is excluded from production by the `mustNotShip` budget rule.

## Shell screens

| Screen                | Behaviour                                                                                                                                                                                                                                                                                                                                                                                                           |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Home (`/`)            | Date in the profile time zone, needs-action count, the first seven items in server order and Open Inbox. Module panels sort by priority and contain their own failures. Across the company shows an empty state until the activity endpoint exists                                                                                                                                                                  |
| Inbox                 | Six tabs, counts, unread badge and document-title prefix; grouped rows, details and primary actions; immediate optimistic Done and Snooze batches. There is no Undo until the server provides an inverse. Unread, class, severity and module filters apply to loaded pages; the footer states that scope while more pages exist. Saved views retain the query and tab, with personal or shared visibility           |
| Comments              | `ActivityStream` on entity pages (currently the Task detail): roots and one level of replies, Markdown, edit/delete concurrency checks and a textarea composer with `[[` autocomplete and Ctrl/Cmd+Enter. Drafts are per user and purpose. Ref chips show only the ref or the author's label and link to `/r/<ref>`; they fetch no titles or states. Mentions are typed handles; unknown people display as Teammate |
| Review queue          | The Inbox's Review tab (`/inbox/review`): proposals waiting for me (pending) by default, with scope, state, kind, target and agent-run filters and `?loop=`; grouped by source; `?item=PC-n` opens the detail with the diff, sources, guard results and the decisions (approve, edit and approve, reject, retry, revert).                                                                                           |
| Notification settings | Six classes with Default, On or Off email choices, saved with `If-Match`. In-app is always on. Email delivery is a later backend feature                                                                                                                                                                                                                                                                            |

The Inbox is a four-column ARIA grid with one tab stop. J/K or Up/Down move rows while keeping the column; Left/Right and Home/End move cells. Enter opens the item, Space on the main cell peeks, X selects, Shift+J/K extends selection, E marks done, H opens Snooze, U toggles read/unread and Esc clears selection. Actions use the selection when present. Tab leaves the grid; the single-key off-switch disables letter shortcuts. Above 200 loaded items, rows are virtualised and the active row stays rendered. Half-visible rows are marked seen after one second; explicit unread cancels queued seen.

The review queue never requests test proposals. Its detail is an aux query (`['shell','aux','proposal',{ key }]`) so list rows never overwrite it through the write ledger; both follow `user:me`, and the detail polls every 3 s while an operation runs. Decisions send `If-Match` and an `Idempotency-Key` and write nothing into the cache; `409 proposal_stale` opens "Review again" with the current values and a rebase (`target_version`, the 409's `ETag`). `a`, `e` and `r` approve, edit and reject in the detail; `j`/`k` and Enter move and open in the list. Diffs come from `@wrapt/ui` (`FieldDiff`, `ProseDiff`), loaded only in the lazy review chunk.

Comments load every page through a per-subject scheduler: at most two requests at once, the tail and notified edit/delete pages first, older history newest first. Activity notices, resync and reconnection use that same scheduler. Above 200 comments the list is virtualised. Inbox and comment data are never persisted; failed refetches show the error state.

The SDK (`@/shell/sdk`) exposes the shared screens to modules:

| Export                                | Use                                                                                                                                                                                                      |
| ------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ActivityStream`                      | Lazy component with `{ subject: string }`; wrap it in `Suspense` on an entity page. It includes the comment composer                                                                                     |
| `Backlinks`                           | Lazy component with `{ subject, kinds?, prefix?, title, emptyText }`: the subject's incoming links as chips, from the shared `auxKey('shell', 'links', subject)` query (up to 800 links; realtime-fresh) |
| `useEditorServices`, `useCurrentUser` | Hooks: `EditorHostServices` for `@wrapt/editor` (ref search, chips, peek and page navigation; modules add `uploadFile` and `fileUrl`) and the signed-in `{ id, name, handle, role }`                     |
| `useModuleEnabled`                    | `useModuleEnabled(id)`: whether a module is enabled for the viewer (in the registry and past its gates); a link to another module's screen asks this first                                               |
| `notify`                              | `notify(...)`: raises a toast from module code (the data layer's notification queue)                                                                                                                     |
| `SavedViewMenu`                       | Lazy menu with `{ collection, query, layout, onApply }`; wrap it in `Suspense`. It lists, applies, saves, renames and deletes views                                                                      |

## People

The people directory (ID2) lives in `src/shell/people/`: a batching loader over
`GET /api/v1/users:batchGet`, auxiliary queries (`['shell','aux','person' | 'person-handle' | 'people', …]`)
refreshed every 5 minutes and purged on every `resync` or authorization change, and the components.
Modules use them through the SDK:

```tsx
import { PeoplePicker, PersonName, PersonChip, usePerson, searchPeople } from '@/shell/sdk';

// One optional assignee (the picker is lazy: keep it inside Suspense).
<Suspense fallback={null}>
  <PeoplePicker label="Assignee" value={task.assignee_id} onChange={setAssignee} allowNone noneLabel="Unassigned" />
</Suspense>
// Several people.
<PeoplePicker label="Participants" multiple value={ids} onChange={setIds} />
// A name, or avatar and name.
<PersonName userId={id} />  <PersonChip userId={id} />
```

`value` holds user ids; the picker offers active people only and keeps showing an inactive or
invisible selection ("(inactive)", "Unknown person"). `searchPeople(q, signal)` returns the editor's
`PersonSuggestion[]`. The comment composer's `@` autocomplete inserts `@handle` and skips handles
the mention parser would cut. `/settings/notifications?type=<type>&channel=<channel>` opens the
row an email linked to.

Use `PersonAvatar({ userId, size?, className? })` from the SDK for task cards: it renders nothing
when unassigned (`null` or `undefined`), a neutral circle while loading, initials with the person's
name as a native tooltip when resolved, and an outlined “?” for an unknown or invisible person.
Sizes follow `Avatar` (`sm`: 20 px, `lg`: 26 px). Adapters can call `usePeopleLookup(ids)` for a
small set of ids; it returns `{ people: ReadonlyMap<string, Person | null>, isLoading }` through
the shared person queries and batching loader, with `null` for invisible people and no request
for the signed-in user or Wrapt system user. Pending and failed ids are absent from the map.

## The Tasks module

`src/modules/tasks/` (PRD-01) is the reference for a full module.

| Part        | Where                                                   | Notes                                                                                                                                                                                                             |
| ----------- | ------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Contract    | `@wrapt/api-client/platform` (`Task`, `TaskSummary`, …) | Aliases of the generated schema; `CreateTask` and `DescriptionConflict` are hand-written because the server's OpenAPI document lacks them                                                                         |
| Data        | `api.ts`                                                | Factories and requests. Lists are `partialRows` (summary rows); sub-tasks, relations and the open task's aggregates are list keys of `tasks`, so `collection:tasks` refreshes them                                |
| Query model | `query/`                                                | DSL parse and print, chips, the request builder (built-in and saved views), relative dates in the viewer's zone, re-bucketing, ranks (`fractional-indexing`, parity-tested against the server's vectors)          |
| Screens     | `components/`, `routes/`                                | `/tasks` board (`@wrapt/ui` `Kanban`) and list (virtualised above 200 rows), filters, Display, views, saved views; `/tasks/$key` and the peek share `TaskPanel`; New task dialog; descriptions in `@wrapt/editor` |
| References  | `manifest.ts`, `refs.tsx`, `search.tsx`                 | `T` chip glyph, hover card, peek, search row, commands; gated by `tasks.enabled`                                                                                                                                  |
| People      | `components/AssigneePicker.tsx`                         | The one place that picks a person; the people directory's `PeoplePicker` replaces one line there                                                                                                                  |

Integration tests that need the mocks live in `src/test/tasks/` (a module's own files may not import `src/test` or `src/mocks`); browser journeys in `src/test/journeys/tasks.browser.test.tsx`; Playwright journeys in `e2e/tasks*.spec.ts`. In `pnpm dev:mock`, `src/mocks/tasks.ts` serves the Tasks API with the server's shapes and rules and sends realtime changes, and `src/mocks/files.ts` the upload endpoints.

## Boot, session and mock mode

`src/main.tsx` calls `boot()` (`src/boot/boot.ts`). In order: (1) `mock` mode only, start the MSW worker; (2) `mock` mode and `/auth/login`, render the mock sign-in page instead of the app; (3) `GET /api/v1/bootstrap`: 401 goes to `/auth/login?return=<path, search, hash>` (never from a path under `/auth/`), any other failure shows `BootError` whose Retry runs the sequence again; (4) session store (`data/session.ts`: CSRF token, user id, role), version check (an outdated client renders `OutdatedClient`), environment banner data, theme (bootstrap's `preferences.theme` wins and is written to `wrapt.theme`); (5) `createAppQueryClient()`, the `persistence` step, `createShellServices(bootstrap, { api })` (user from bootstrap, registry of the enabled modules only), the `realtime` step; (6) router and render. `BootDeps.persistence` and `BootDeps.realtime` are the two extension points (no-ops today): each is an async `BootStep` that may return a React wrapper and a `dispose`; the persistence one sets `providesQueryClient` when its provider replaces `QueryClientProvider`.

`data/api.ts` is the API surface (`PlatformApi`: typed methods over the platform DTOs plus a low-level `request`). Until KR7's client is on the branch it runs on a small `fetch` transport (`Harness-Client`, `X-CSRF-Token` on POST/PATCH/DELETE, `Idempotency-Key` on every mutation, one `onUnauthenticated` call per page); `transport()` is the one function KR7's client replaces. Sign-out (`boot/sign-out.ts`) empties the client's state (`clearClientState()`: session store, the two shell local stores, registered hooks such as the persisted cache), then submits a real `POST /auth/logout` form with the `csrf` field. Navigation goes through an injected `LocationAdapter` (`boot/location.ts`) so tests can follow it.

**Mock mode** (`pnpm dev:mock`, Vite `--mode mock`): no proxy, `publicDir` is `msw/` (the committed service-worker script, identical to the installed `msw` package; a test checks). `src/mocks/` holds the fictional fixtures, the handlers for every `PROVISIONAL_PATHS` endpoint (CSRF on unsafe methods, `state.stepUpRequired` toggles `step_up_required`, `Cache-Control: no-store` on bootstrap and `/me`), the mock `/api/v1/ws` socket (`welcome`, `pong`, `emitFrame`, `emitNotify`, `subIdsFor`) and `MockSignIn`. MSW cannot intercept a document navigation, so `/auth/login` is the SPA's own page here and sign-out uses `fetch`; the mock session lives in `sessionStorage` (no session: bootstrap answers 401). Nothing under `src/mocks/` may reach a production bundle: `budgets.json` `mustNotShip` fails the budget check if it does.

Inbox mocks implement tabs, counts, keyset pages, groups, overflow and batch actions with idempotency and the 200-item cap; `raiseMockItem` raises a live item. Comment mocks implement paged threads, create/edit/delete, versions and mentions that deliver Inbox items to mock users. Saved views, preferences (including notification merge patches), and batch ref resolution are mocked too. Proposal mocks (`mocks/review.ts`, fixtures `PC-1` to `PC-11`, plus the opt-in Notes fixtures `PC-12` and `PC-13`) mirror the review API's parameters, preconditions, stale and rebase, apply and revert through the Tasks mock, held operations (`holdOps`, `settleOps`) and the review Inbox items; `resetMockReview()` raises those items (loading the module never touches the Inbox). `NOT_MOCKED` in `scripts/mock-handlers.test.ts` lists the endpoints no screen calls yet (health, links, files, RUM, proposal withdrawal, runtime settings).

| Mock (`src/mocks/`) | Answers                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `notes.ts`          | Spaces, the page tree, pages (create, patch, move, trash, restore, purge), content (Markdown or ProseMirror), export, attach and detach, agent edits and their revert. Fixtures are in `notes-fixtures.ts`                                                                                                                                                                                                                                                          |
| `collab.ts`         | The collaboration socket `/api/v1/collab` (see Notes below)                                                                                                                                                                                                                                                                                                                                                                                                         |
| `boards.ts`         | Boards (list, create from a template, patch, star, duplicate, archive, delete, members), the built-in templates and the `B-n` refs. Fixtures are in `boards-fixtures.ts`                                                                                                                                                                                                                                                                                            |
| `boards-collab.ts`  | The board collaboration socket `/api/v1/boards/collab` over the in-memory collab test server; every live board is seeded with the fictional retrospective from `boards-items.ts`                                                                                                                                                                                                                                                                                    |
| `campaigns.ts`      | Campaigns (list with the text DSL, sort, group and cursor paging; create from a template; patch with `If-Match`; the lifecycle state machine with guards and `allowed_actions`; goals, tracked links and the UTM builder, spend, the task index, the built-in templates) and the `MC-n` refs, a stateful fake of the CM1 contract. Fixtures are in `campaigns-fixtures.ts`; a request with `x-mock-principal: agent` is answered as an agent write (`202` proposal) |
| `links.ts`          | `GET /api/v1/refs/{ref}/links`: the incoming links of a ref, including the notes attached to it                                                                                                                                                                                                                                                                                                                                                                     |
| `files.ts`          | The SV2 upload endpoints and a presigned store at `https://store.wrapt.example` (single and multipart PUTs, complete, content `302`). Owners are Tasks (`T-n`) or Notes pages (`N-n`): a page is readable when the user has a role in its space and writable for uploads and deletes for editors and admins (viewers get `403` with a detail). Error switches live on `mockTasks.files`                                                                             |
| `review.ts`         | The review proposals API (`PC-1` to `PC-11`; the Notes fixtures `PC-12`, pending, and `PC-13`, applied, are opt-in with `resetMockNoteProposals()` and also seeded by the dev worker). `notes.edit` proposals apply to and revert in the Notes mock; controls: `staleNext`, `revertConflict`, `failDetail`, `holdDetail`, `submitMockNoteProposal`                                                                                                                  |

`NOT_MOCKED` in `scripts/mock-handlers.test.ts` lists the generated paths with no handler on purpose: `/api/health`, `/api/health/ready`, `/api/v1/rum`, and the proposals' `:withdraw`.

## Notes

The Notes module (`src/modules/notes/`, ADR-0030 to 0035) mounts four routes:

| Route            | Shows                                                                                                                                                                                                                                                                                                                                                  |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `/notes`         | Hands over to the page edited last. Beside every Notes route is the sidebar: New page, Library, Recents, the tree (Teamspaces, Shared and Private, with row menus) and Trash. `?new=1` opens the new-page dialog; `space`, `parent` and `attach` preselect where it goes and what it attaches to. `?attach=<ref>` alone opens "Attach a page to <ref>" |
| `/notes/$key`    | One page: breadcrumbs, icon and title, the collaborative body, the save indicator (Saving…, Saved, Offline), "Editing now", properties, "Linked from" (`Backlinks`), the Share dialog (`ShareDialog`, NTS-FR-91), and a sidebar with Comments and Agent edits. A trashed page shows its notice and no body                                             |
| `/notes/library` | The Library: Teamspaces, `?tab=recents`, `?tab=shared`, `?tab=private`, with a search by title in the open tab                                                                                                                                                                                                                                         |
| `/notes/trash`   | Trashed pages with Restore; purged pages are gone after 30 days                                                                                                                                                                                                                                                                                        |

The page body is the `note` preset of `@wrapt/editor` on the page's UUID. It is loaded lazily with `@wrapt/editor/provider` and Yjs, so none of that is in the entry or the route chunks (`mustBeLazy` in `budgets.json`). The tab has one collaboration client (`modules/notes/collab.ts`) whose socket is `/api/v1/collab`; every open page shares it and it closes 60 s after the last page leaves. The server's access decides what the editor may do: a viewer or commenter, a too-large page, or a disabled feature makes the body read-only, and a page that is trashed or removed ends the session with a notice.

**Two roles.** A page has the person's role on the page (`note.role`: the higher of the space's and of a share) and the one through its space (`note.space_role`, `null` with a share only). Text, title, files and comments follow the first; Move, order, Trash and sharing need the second. `note.space.name` is `null` for somebody who has only the page: show `placeName(note.space)` from `modules/notes/sharing.ts`, which says "Shared", and never look the space up.

**Mock socket.** In `dev:mock` and in the tests `src/mocks/collab.ts` answers that socket with `createCollabTestServer` from `@wrapt/editor/testing`, over MSW's WebSocket interception. Every live fixture page is a document seeded from its Markdown; the user is the mock session's, and the role per page is the user's role in its space. Trashing or moving a page ends or re-evaluates the sessions; an `:edit` or an agent revert rewrites the document, and the Notes mock reads content and export back from the live document. A test can open a second person on the same socket with `collabUrlAs(userId)` (`?as=<user id>`), which module code never does.

**Attached notes in other modules.** A module shows the pages attached to its entities with the SDK's `Backlinks` and sends people to Notes by URL only (it never imports Notes code). The shape of it (the Task detail screen uses `Backlinks` the same way for its agent threads):

```tsx
<Suspense fallback={null}>
  <Backlinks subject={task.key} kinds={['attached', 'mentions']} prefix="N" title="Notes" emptyText="No notes yet" />
</Suspense>
<Link to="/notes" search={{ new: 1, attach: task.key }}>New note</Link>   {/* /notes?new=1&attach=T-1 */}
<Link to="/notes" search={{ attach: task.key }}>Attach a page</Link>      {/* /notes?attach=T-1 */}
```

The first link opens the new-page dialog with the page already attached to the ref; the second opens the dialog that attaches an existing page. The tests for the screens live in `src/test/notes/` (jsdom, with `clock.ts` running the provider's timers ten times faster) and `src/test/journeys/notes.browser.test.tsx` (two people in Chromium); the stories (`Notes/Page`, `Notes/Agent edits`, `Shell/Backlinks`, in `src/test/notes/` and `src/shell/links/`) run the real route tree over the mock handlers through `src/test/notes/story-world.tsx`.

## Client-side stores

`createLocalPrefs` (`src/shell/prefs.ts`) wraps shell preference storage in try/catch. Comment drafts use `src/shell/comments/drafts.ts`, Home's last box mode `src/shell/home/home-mode.ts` and its hidden suggestions `src/shell/home/dismissed.ts`, and the open rows of the Notes sidebar `src/modules/notes/tree-memory.ts`. All of them are cleared on sign-out.

| Key                          | Holds                                                                                                                                                            | Rules                                                                                                                                           |
| ---------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| `wrapt.shortcuts.single-key` | `'off'` when the user turned single-key shortcuts off; absent means on                                                                                           | Per browser                                                                                                                                     |
| `wrapt.palette.recent`       | Legacy key, read once at boot: its refs are posted to `POST /api/v1/me/visits` oldest first, then it is deleted (kept only when the server could not be reached) | Never written any more; refs the server refuses are skipped                                                                                     |
| `wrapt.comments.drafts`      | Per-user Markdown drafts under `new:<subject>`, `reply:<subject>:<root id>` and `edit:<comment id>`                                                              | Never written for a guest; another user's drafts are dropped; cleared on sign-out; submitted or cancelled drafts are removed independently      |
| `wrapt.home.mode`            | `{ user, mode }`: the mode Home's box was last in (plan E13): `ask` or `thread`                                                                                  | Never written for a guest; another user's value is dropped on read; cleared on sign-out                                                         |
| `wrapt.home.dismissed`       | `{ user, items: [{ id, until }] }`: Home's hidden suggestions (plan E13), `<module>:<id>` to a date                                                              | Shown again on `until`; never written for a guest; another user's value is dropped on read; expired items dropped on write; cleared on sign-out |
| `wrapt.notes.tree`           | `{ user, open, closed }`: the rows of the Notes sidebar that differ from the default (sections and teamspaces open, pages closed), ids only, the newest 500      | Never written for a guest; another user's value is dropped on read; cleared on sign-out                                                         |

The palette's recents come from `GET /api/v1/me/visits` (home-launchpad HL1), recorded by the shell's router subscriber and peek host; Notes' Recents come from the same list with `prefix=N`. The theme has its own key, `wrapt.theme` (see Styles and theme).

Home's Ask (HL6, ADR-0129) stores nothing in the browser: its questions and answers live only in the query cache of the open page, which never persists them (no manifest lists their keys), and the answer card is gone after a reload. In mock mode only, `wrapt.mock.ask` = `hold` keeps every mock turn running at its last step (the visual specs' running state).

## Tests

`pnpm --filter web test` runs six Vitest projects (`vitest.config.ts`):

| Project                         | Files                                                                         | Environment           |
| ------------------------------- | ----------------------------------------------------------------------------- | --------------------- |
| `node`                          | `scripts/**/*.test.ts` (boundaries, budgets, workflow pins, route generation) | node                  |
| `dom`                           | `src/**/*.test.{ts,tsx}` except `*.browser.test.tsx`                          | jsdom                 |
| `core`                          | `src/**/*.core.test.tsx`: the app without plugins                             | jsdom                 |
| `browser`                       | `src/**/*.browser.test.tsx`, the journey tests                                | Chromium (Playwright) |
| `stories-light`, `stories-dark` | every story, with its `play` function and axe                                 | Chromium              |

`pnpm test` runs everything. `pnpm test:unit` runs the `node`, `dom` and `core` projects of every package (no browser needed), and `pnpm test:browser` runs the `browser` and story projects. Each package keeps its own `test:unit` and `test:browser` scripts, and `scripts/ci-test-split.test.ts` fails if a Vitest project is in neither or if CI does not run it.

Run `pnpm --filter @wrapt/ui exec playwright install chromium` once. `scripts/vitest-projects.test.ts` keeps journeys out of `dom`. Browser projects set `screenshotFailures: false`, and `__screenshots__/` is git-ignored. Journey test titles carry the PRD-00 ids they prove (`@SHL-FR-23`).

**Test route tree and fixtures.** `src/test/route-tree.tsx` builds a code-based route tree from the same shell route options as the file routes plus, for each fixture module, an index route, its tabs and one route per ref pattern; each renders `FixtureDestination` (route id, params, search, hash). It never touches the generated `routeTree`. `renderApp(url, { services, routeTree })` mounts a memory-history router over it (or `'real'` for the app as shipped); `withShell` does the same for stories. Fixture modules, services, a task `Peek`, a search row and a 120-person command factory are in `src/test/fixtures/` and never enter `src/modules`.

**Storybook.** `.storybook/` mirrors `packages/ui`: `@storybook/react-vite`, `addon-a11y` (`test: 'error'`) and `addon-vitest`, with a Light/Dark decorator. `viteFinal` drops the TanStack route generator and `wrapt:font-preload` (a test asserts it), so Storybook never writes `routeTree.gen.ts`. CI builds it after the `@wrapt/ui` one.

## Visual baselines

The separate Playwright visual suite captures the Tasks board, drawer, one card and one column header in light and dark at 1440×900. It signs in as the fictional Maya Lind, freezes the clock before boot and waits for fonts and loading states; nothing is masked. Baselines live in `visual/__baselines__/tasks.visual.ts/` without a platform suffix. Comparisons use ADR-0025's `maxDiffPixelRatio: 0.001`, disabled animations and a hidden caret.

A picture that shows loaded data waits with `loaded` (`visual/loaded.ts`) first. A chip without its title yet and a part that arrives late have no mark of their own, so the helper asks the mock build for the requests and reads that are still open. A part whose code is still loading needs a wait for what it shows, as `visual/live-dot.ts` does.

CI runs the `visual` job on pull requests, merge queue checks and pushes to main; it gates the aggregate `web` check. The runner installs dependencies and runs `pnpm --filter web visual:build`. Only the Playwright step runs in `mcr.microsoft.com/playwright:v1.64.1-noble`, with its Chromium and bundled fonts, against the mounted mock build. A single job with `docker run` avoids transferring the build and dependencies between jobs. Failures upload the HTML report, traces and screenshot diffs.

From the repository root, `pnpm --filter web visual:docker` builds on the host and compares in that same Linux/amd64 image (including on an Apple Silicon host). Update baselines deliberately with `pnpm --filter web visual:docker:update`, inspect all changed PNGs and commit them in a labelled pull request as ADR-0025 requires; the owner applies the label. For the initial baselines, also verify once that a deliberate one-pixel card change fails the comparison and record the result (UI4 T-F7).

`pnpm --filter web visual:build` generates routes and builds mock mode to the ignored `dist-visual/`, and the app without plugins to `dist-visual-core/`, which `core.visual.ts` opens on the next port. `pnpm --filter web visual` compares an existing build, and `pnpm --filter web visual:update` updates its baselines; use these direct commands only inside the pinned image. The static server uses `WRAPT_VISUAL_PORT` (default 4710); no existing server is reused. Docker wrappers forward that override, use the host UID/GID and `HOME=/tmp`, and leave their reports in `apps/web/playwright-report/` and `apps/web/test-results/visual/`.

## Budgets

`budgets.json` holds the limits in KB gzip: initial JS 200 (fails above 230), CSS 40, each module route 80, plus vendor rows. A missing `fail` means `budget`, so every row blocks. `pnpm --filter web budgets` reads `dist/.vite/manifest.json`, prints a table and, in CI, adds it to the job summary.

**`mustBeLazy`.** A list of source files (a string, or `{ "file", "budget" }`) that must stay out of the entry's static import closure: Home, Inbox, the review queue, ActivityStream, Palette (budget 45), PeekDrawer, HelpSheet, SettingsSection, AdminSection, AccountMenuPopup, ToastBridge, the Tasks board and dialogs, the Notes body (`NoteBody`, with the editor, Yjs and the provider), its menus and dialogs, the Agent edits panel and `Backlinks`. Each gets a `Lazy <file>` row with the gzip size of its chunk's closure minus the initial closure. The check fails when a listed file's chunk is in the initial closure, when it has no chunk (renamed, deleted or merged into another chunk), or when a chunk with a budget is over it. A refactor that imports one of these statically breaks the build here.

**Fonts row.** `"fonts": { "budget": 120, "files": 2 }`. The `vite-font-preload.ts` plugin injects `<link rel="preload" as="font" crossorigin>` into `dist/index.html` for the Inter and JetBrains Mono latin subsets, and fails the build if either file is missing. The checker reads those links, sums the raw woff2 sizes (already compressed) and fails above the budget or when the number of preloaded fonts differs from `files`.

## Links

- ADR-0020: SPA stack and project structure
- ADR-0022: design system and [`@wrapt/ui`](../../packages/ui/README.md)
- ADR-0025: frontend quality, testing, performance, errors
- ADR-0026: navigation, refs, peeks, shortcuts, command palette
- [`A11Y.md`](A11Y.md): the manual screen-reader checklist
- [`@wrapt/api-client`](../../packages/api-client/README.md)
