import type { QueryOptions } from '@tanstack/react-query';
import type { KeyRef } from '@wrapt/api-client/refs';
import type { ComponentType, LazyExoticComponent, ReactNode, RefCallback } from 'react';
import type { ModuleContribution } from './extension-points';

/**
 * Module manifest contract (C16), frozen by ADR-0021 (ADR-0020, "Module manifest"). This file is
 * the normative source.
 */

/** The twelve first-party module short names (OR-2): tables that must be exhaustive stay keyed by these. */
export type CoreModuleId =
  | 'tasks'
  | 'notes'
  | 'boards'
  | 'meetings'
  | 'threads'
  | 'loops'
  | 'web'
  | 'product'
  | 'ab'
  | 'revenue'
  | 'crm'
  | 'campaigns';

/**
 * Module short names. Open since PL2 (ADR-0115): a plugin brings its own id, so the union keeps
 * the core ids for completion and accepts any other string. Code that needs every module must key
 * by `CoreModuleId` and tolerate an id it does not know.
 */
export type ModuleId = CoreModuleId | (string & Record<never, never>);

/**
 * The first element of every query key: a module id, or `'shell'` for what the shell owns
 * (`PC-` refs, sessions, tokens, users, the inbox).
 */
export type QueryScope = ModuleId | 'shell';

/** Roles (ADR-0009). */
export type Role = 'admin' | 'member' | 'guest';

/** A component that is either eager or created with `lazy(() => import(...))`. */
export type SlotComponent<P = object> = ComponentType<P> | LazyExoticComponent<ComponentType<P>>;

/** Props of the components a ref spec provides. */
export interface RefComponentProps {
  /** The ref text, for example `T-205`. */
  refId: string;
}

/** Bind these to a module-rendered `DrawerTitle` so naming and initial focus stay with the host. */
export interface PeekTitleProps {
  id: string;
  ref: RefCallback<HTMLHeadingElement>;
  tabIndex: -1;
  onFocus: () => void;
}

export interface PeekComponentProps extends RefComponentProps {
  /** Present only when the ref spec opts into rendering its own `DrawerTitle`. */
  titleProps?: PeekTitleProps;
}

/** Query options as produced by TanStack Query's `queryOptions()`. */
// eslint-disable-next-line @typescript-eslint/no-explicit-any -- the key and data types of each module differ
export type ManifestQueryOptions = QueryOptions<any, any, any, any>;

/**
 * Where a ref navigates to (C16, settled by ADR-0026). `to` is a route pattern of the module;
 * the shell adds `t` and the hash anchor. Structural on purpose: typing it against the
 * generated route tree would couple `shell/sdk` to it.
 */
export interface RefRoute {
  to: `/${string}`;
  params?: Record<string, string>;
  search?: Record<string, string>;
}

/** The least an entity payload must carry: its optimistic-concurrency `version` (ADR-0004). */
export interface EntityPayload {
  readonly version: number;
}

/**
 * What `RefSpec.entityQuery` returns: TanStack query options whose key is
 * `[scope, 'entity', ref]` (ADR-0021). A module's key starts with its own id; the shell's `PC`
 * spec uses `'shell'` (`RefSpec<'shell'>`). A manifest's `refs` are `AnyRefSpec`: TypeScript
 * cannot relate a query function typed for one key to the union of all scopes without
 * contortions, so the registry and `pnpm module-check` enforce the module's own id at runtime.
 */
export type EntityQueryOptions<M extends QueryScope = QueryScope> = QueryOptions<
  EntityPayload,
  Error,
  EntityPayload,
  readonly [M, 'entity', string]
>;

/** Props of a ref spec's `ChipIcon`: the status facet of the entity, or `null`. */
export interface ChipIconProps {
  status: string | null;
}

/** One entity ref type of a module (ADR-0008). `M` is the owning module's id (or `'shell'`). */
export interface RefSpec<M extends QueryScope = QueryScope> {
  /** 1-4 capital letters, unique across modules. */
  prefix: string;
  kind: string;
  /**
   * `ref` is the canonical ref without its anchor (`L-3/run-42`); `parsed` is its parsed form,
   * so a module never re-splits the string.
   */
  route: (ref: string, parsed: KeyRef) => RefRoute;
  /** REST collection name of the kind (`tasks`); `^[a-z][a-z0-9_]*$`. */
  collection: string;
  /**
   * REST collection of the ref's children by child kind (`{ run: 'loop_runs' }` maps
   * `L-3/run-42`); a child kind not named here belongs to `collection`. The realtime bridge uses it.
   */
  childCollections?: Readonly<Record<string, string>>;
  entityQuery: (ref: string) => EntityQueryOptions<M>;
  /**
   * The status glyph of the chip. It must be an `@wrapt/ui` glyph, a tiny wrapper around one,
   * or `lazy()`: a module-local eager component would break the manifest import rule
   * (`pnpm module-check` budgets the manifest at 3 KB gzip).
   */
  ChipIcon: SlotComponent<ChipIconProps>;
  HoverCard?: SlotComponent<RefComponentProps>;
  Peek?: SlotComponent<PeekComponentProps>;
  /** Optional inline content after the key in the shell's single peek header row. */
  PeekHeaderExtras?: SlotComponent<RefComponentProps>;
  /** The Peek renders its own `DrawerTitle` using the supplied `titleProps`. */
  peekRendersTitle?: boolean;
  /**
   * The peek's drawer (additive, 2026-12-20). `default`: 560 px, the shell's padded and scrolling
   * body. `rail`: 800 px, icon buttons in the header with room for the module's own menu
   * (`PeekActionsSlot`), and a bare body: the `Peek` draws its content and its rail, and scrolls.
   */
  peekLayout?: 'default' | 'rail';
  Embed?: SlotComponent<RefComponentProps>;
}

/**
 * A module's claim on an external ref (`<namespace>:<id>`, ADR-0008 grammar), such as Revenue's
 * `stripe:<source>:<customer>`. External refs have no entity ledger row, so the shell does not ask
 * the resolver: it opens the module's `Peek` directly. The peek renders its own `DrawerTitle` with
 * the supplied `titleProps`; its read enforces access, and says so in the drawer when refused.
 */
export interface ExternalRefSpec {
  /** Lower-case namespace, `^[a-z][a-z0-9_]*$`, unique across modules. */
  namespace: string;
  kind: string;
  Peek: SlotComponent<PeekComponentProps>;
  /**
   * The module route that opens this ref (`/revenue/customers/<source>/<customer>`), for the
   * drawer's "Copy link": `/r/<ref>` routes graph refs only, so an external ref has no `/r/` URL.
   * Without it the drawer copies the `/r/` form.
   */
  canonicalPath?: (ref: string) => string | null;
}

/**
 * A ref spec of any scope: what `ModuleManifest.refs` holds and the registry hands out. The scope
 * is checked at runtime (see `EntityQueryOptions`).
 */
// eslint-disable-next-line @typescript-eslint/no-explicit-any -- see above
export type AnyRefSpec = RefSpec<any>;

/**
 * Context handed to a module's `commands` factory and to `when` and `run` (C16, settled by
 * ADR-0026).
 */
export interface CommandContext {
  /** The current pathname. */
  route: string;
  /** Refs of the entities in view; empty until list components report them. */
  refsInView: readonly string[];
  /** Selected refs; empty until list components report them. */
  selection: readonly string[];
  user: { id: string; role: Role };
}

/**
 * A command-palette entry (C16, settled by ADR-0026). Exactly one of `href`, `run` and
 * `children` is set.
 */
export interface Command {
  /** Unique, `<module>.<name>`; a duplicate throws in development. */
  id: string;
  title: string;
  /** Palette group label; defaults to the module label. */
  group?: string;
  keywords?: readonly string[];
  /** Display only, in the key grammar of the shortcut registry. */
  shortcut?: string;
  /**
   * Whether the command is offered. The palette evaluates it on each render of the component
   * that registered the command (`useCommand`) and again at activation (for a sub-page child,
   * for every ancestor on its path too), so it must depend on `ctx` or on state that re-renders
   * that component; a value that changes silently leaves the row stale until the next render
   * (activation then announces "No longer available"). A command returned by a module's
   * `commands(ctx)` has no host: its `when` must depend on `ctx` only. A `useCommand` command's
   * `when` may also depend on its host's state, which re-renders the host.
   */
  when?: (ctx: CommandContext) => boolean;
  /** Navigate (an in-app path only; it goes through the router). */
  href?: `/${string}`;
  /** Act. A throw or rejection keeps the palette open and is announced. */
  run?: (ctx: CommandContext) => void | Promise<void>;
  /**
   * A sub-page: selecting the command opens a page with these commands. A synchronous result
   * is re-read on each render of the host and at activation; a promise is awaited once when the
   * page opens (and again when the registered commands or the context change while it is open),
   * and a rejection shows an error state with Retry. So `children` is called on push, on refresh
   * (registration or context change; synchronous levels also on a host re-render and at
   * activation) and on retry, and it must be cheap and free of side effects when it returns an
   * array.
   *
   * `options.signal` is for the load only: pass it to the loader's fetch, and do not keep it for
   * `run`. It is aborted when the page is popped, cut, read again (every host re-render and
   * every activation, for a synchronous page), its load is cancelled or the palette closes,
   * also after the load has settled.
   */
  children?: (
    ctx: CommandContext,
    options: { signal: AbortSignal },
  ) => readonly Command[] | Promise<readonly Command[]>;
  /** The input placeholder of the sub-page. */
  placeholder?: string;
}

/** `[start, end)` offsets in UTF-16 code units. */
export type HighlightRange = readonly [start: number, end: number];

/** One search result as ADR-0011 returns it; the palette and `/search` render it. */
export interface SearchItem {
  ref: string;
  kind: string;
  title: string;
  subtitle?: string;
  snippet?: string;
  anchor?: string;
  highlights: { title: readonly HighlightRange[]; snippet: readonly HighlightRange[] };
  /** Facets the row renders (task status, experiment state). */
  chip: { status: string | null };
}

/**
 * Props of a module's search row component (`ModuleManifest.search[kind]`). A row renders inside
 * the palette: it must not register commands (`useCommand`) and must stay cheap. In development
 * `useCommand` in a row throws, and the palette shows its failure notice; in production the
 * registration is not kept reliably (opening a page from it unmounts the row and drops it).
 */
export interface SearchRowProps {
  item: SearchItem;
}

/**
 * A pill in Home's box (plan E3): an entity the person brought in with `[[` or *+ Context*. What a
 * pill means is the mode's business (Start a thread: the first task is `task`, the rest `context`).
 */
export interface LaunchPill {
  /** The canonical ref, `T-205`. */
  ref: string;
  /** The kind of the ref spec that claims the prefix (`task`, `meeting`), or `null` when none does. */
  kind: string | null;
  /** The entity's title as the search named it; `null` when unknown. */
  title: string | null;
}

/** Whether a launch mode is offered to the person in the current project (plan E1). */
export interface LaunchAvailability {
  available: boolean;
  /** Still deciding (the module's options load): the shell waits before it draws the box. */
  pending?: boolean;
  /** Why not, for tests and the console; never shown as a dead control. */
  reason?: string;
  /**
   * The mode could not decide because its data failed to load: with no other mode available, the
   * shell shows the box's error state, and its Retry calls this (SHL-FR-100).
   */
  retry?: () => void;
}

/** What a mode registers with the box (plan E1): whether Send is enabled, and the send itself. */
export interface LaunchSubmit {
  /** The box holds something this mode can send (Send is enabled; Enter sends). */
  ready: boolean;
  /** A send is in flight: Send is disabled and the box is read-only. */
  pending: boolean;
  send: () => void;
}

/**
 * Props of a mode's `Controls` (plan E1, E16). The shell owns the text, the pills, dictation and
 * Send; the mode renders its own chips (the row at the bottom of the box), builds its own request
 * and reports through `setSubmit` and `setNotice`.
 */
export interface LaunchControlsProps {
  /** The box's text, as typed. */
  text: string;
  /** The pills in the order they were added (at most 10). */
  pills: readonly LaunchPill[];
  /** Registers the mode's send; `null` while it has none. The latest call wins. */
  setSubmit: (submit: LaunchSubmit | null) => void;
  /** A message under the box (a refusal, a wait note); `null` clears it. */
  setNotice: (notice: ReactNode) => void;
}

/**
 * A composer mode of Home's box (C16, ADR-0020 "Home slots"; plan E1): the shell's Ask and Threads'
 * Start a thread. The shell offers the modes whose availability is true, in `priority` order; the
 * first is the default.
 */
export interface LaunchModeSpec {
  /** `^[a-z][a-z0-9-]*$`, unique across modules; `ask` is the shell's. */
  id: string;
  /** The label in the mode switch ("Start a thread"). */
  label: string;
  /** Ascending; ties by label. The first available mode is the default. */
  priority: number;
  /** The box's accessible name in this mode ("Describe the work"). */
  inputLabel: string;
  /** The box's placeholder in this mode; `things` is what a person can bring in ("a task or note"). */
  placeholder: string | ((things: string) => string);
  /**
   * A small hook the shell calls before it draws the mode switch. It ships in the manifest bundle
   * (`module-check` budgets it), so it reads only bootstrap data and the module's options query.
   */
  useAvailability: () => LaunchAvailability;
  /** The mode's chips and its send (`lazy()` keeps them out of the manifest). */
  Controls: SlotComponent<LaunchControlsProps>;
}

/** A pill a suggestion puts in the box: the ref and, when the source knows it, the entity's title. */
export interface SuggestionPill {
  /** The canonical ref, `M-41`. */
  ref: string;
  /** The title the pill shows after the ref ("Growth sync"); `null` shows the ref alone. */
  title: string | null;
}

/**
 * A job an agent could do now, suggested by a rule over a module's own data (plan E9). The shell
 * drops a card whose mode is not available, ranks, keeps one card per ref, cuts to four and renders
 * them (HL4); a card's only action fills the box with `prefill`, which the person sends.
 */
export interface Suggestion {
  /**
   * Unique within the module and stable for the subject (`M-41`, `T-224`): the shell keys
   * dismissals by `<module>:<id>`, so a dismissed card stays hidden until the next day.
   */
  id: string;
  module: ModuleId;
  /** The subject; the shell shows one card per ref, and the card's first line names it. */
  ref: string;
  /**
   * Why now, after the module's label and the ref on the card's first line ("ends today", "failed
   * 2 h ago"); empty when the source alone says it ("Meetings · M-41").
   */
  reason: string;
  /** The job ("Summarize AB-15 and propose a decision"): the chip's tooltip. */
  title: string;
  /**
   * The job in a few words, the chip's text under Home's box (Focus, SHL-FR-143): "Summarize AB-15",
   * "Pick up TH-18".
   */
  short: string;
  /**
   * Its name as the action of the Needs you item it is about (SHL-FR-144): "Summarize and decide",
   * "Prepare the follow-up". A button with this label fills the box as the chip does.
   */
  verb: string;
  /**
   * Ascending: 0 is due now. The first-party sources use A/B Tests and Tasks 0, CRM 1, Threads 2
   * and Meetings 3 (mockup `lpSuggestions`); ties keep the manifest order, then the report order.
   */
  rank: number;
  /** What the card puts in the box: a launch mode's id (`thread`, `ask`), the text and the pills. */
  prefill: { mode: string; text: string; pills: readonly SuggestionPill[] };
}

/**
 * What the shell tells a Home source about the day (plan E9, E10), so every source and the
 * dismissals agree on it: the person's time zone (preferences, else profile, else the device).
 */
export interface HomeSourceClock {
  /** The person's local date, `YYYY-MM-DD`. */
  today: string;
  /** The person's IANA time zone (`Europe/Berlin`). */
  timeZone: string;
}

/**
 * Props of a module's headless suggestion source (`homeSuggestions`, plan E9). A source renders
 * nothing. It reads only its module's own queries, calls `report` whenever its list changes (an
 * empty list when it has nothing) and does not report before its data is in. When its data cannot
 * be read it throws (`throwOnError`); the shell's boundary drops that source alone.
 */
export interface SuggestionSourceProps extends HomeSourceClock {
  /** Replaces this source's suggestions; an empty list clears them. Stable across renders. */
  report: (items: readonly Suggestion[]) => void;
}

/** One "Live now" row (plan E10): something running in the project. */
export interface LiveRow {
  /** Unique within the module. */
  id: string;
  module: ModuleId;
  /** The ref the row opens, when it is one entity (`L-3/run-42`, `AB-15`). */
  ref?: string;
  /** An in-app path the row opens instead (`/threads`). */
  href?: `/${string}`;
  /** A key shown before the text in the quiet key style (`L-3`, `AB-15`). */
  label?: string;
  /** The row's text ("2 agent threads running"); it wraps rather than truncates. */
  text: string;
  /** The quiet right-hand part ("1 failed today", "67% of sample", "running"). */
  detail?: string;
  /**
   * The dot before the quiet part (mockup `lpLive`, Focus): `good` for something at work now (agents,
   * loops), `bad` for a failure it reports ("1 failed today"), `quiet` for a test collecting its
   * sample, `info` for blue. A row with neither `label` nor `detail` has no dot.
   */
  tone: 'good' | 'bad' | 'info' | 'quiet';
  /** The text in the quiet colour ("and 1 more loop running"). */
  muted?: boolean;
  /**
   * Ascending: the first-party sources use Threads 0, Loops 1 and A/B Tests 2; ties keep the
   * manifest order, then the report order. The panel shows the first five.
   */
  rank: number;
}

/**
 * Props of a module's headless Live now source (`homeLive`, plan E10): the same contract as a
 * suggestion source. Live now shows its loading state until every source has reported or failed.
 */
export interface LiveSourceProps extends HomeSourceClock {
  /**
   * Replaces this source's rows; an empty list clears them. Stable across renders. `running` is how
   * many things the source has running, which the Live now word adds up ("Its word counts the running
   * things, not the rows", SHL-FR-146): the threads running, every loop with a run in progress, every
   * running test, also those its rows do not name. Without it the source's rows are counted.
   */
  report: (rows: readonly LiveRow[], running?: number) => void;
}

/** The Admin sections the shell owns (`apps/web/src/shell/admin/sections.ts`). */
export type ShellAdminSectionId =
  | 'users'
  | 'signin'
  | 'projects'
  | 'grants'
  | 'integrations'
  | 'audit'
  | 'system'
  | 'instance'
  | 'plugins'
  | 'email'
  | 'onboarding';

/**
 * The groups of the Admin menu, each drawn under its subheading in this order (admin-menu-groups
 * plan D1): Workspace, Agents, Plugins, System.
 */
export type AdminGroupId = 'workspace' | 'agents' | 'plugins' | 'system';

/**
 * A section of Admin or Settings. The shell mounts it at `/<surface>/<module>.<id>`.
 */
export interface SectionSpec {
  /** `^[a-z][a-z0-9-]*$`, unique per module and surface. */
  id: string;
  title: string;
  /** Ascending; ties by title. */
  order: number;
  Section: SlotComponent;
  /** Roles that see the section; absent means every role the module is visible to. */
  roles?: readonly Role[];
  /**
   * Admin only (admin-menu-groups plan D2, replacing `after`): the group of the Admin menu the
   * section is listed in, after the shell's own sections of that group and by `order` among the
   * modules'. Absent: `plugins`. On a Settings section, or with an unknown id, registry validation
   * fails.
   */
  group?: AdminGroupId;
}

/** Props of the components a module adds to the Tasks screens (`ModuleManifest.taskExtras`). */
export interface TaskExtraProps {
  taskKey: string;
  /** The task's type key (`ab`, `dev`). */
  taskType: string;
  taskTitle: string;
  /**
   * The slug of the project the task is in, which a peek may show while another one is current;
   * absent when the server names none.
   */
  taskProject?: string | undefined;
}

/**
 * What a module adds to a task (additive, DT10b): `Section` is a titled block of the task drawer
 * and page, `Agents` the block with the task's agent threads and the field that starts one (Threads
 * only; its own slot because it sits right under the description), and `Chip` a small property on
 * the task card and row. Each may render nothing; the Tasks module draws them without importing
 * the module's code, inside a failure boundary.
 */
export interface TaskExtrasSpec {
  Section?: SlotComponent<TaskExtraProps>;
  Agents?: SlotComponent<TaskExtraProps>;
  Chip?: SlotComponent<TaskExtraProps>;
}

/** How a module's setup in a project ended. */
export type ModuleSetupOutcome = 'done' | 'skipped';

/** Props of a module's setup (`ModuleManifest.setup`). */
export interface ModuleSetupProps {
  /** Opened again from the settings: the current answers are shown, whatever is configured. */
  again: boolean;
  /** The slug of the project that is being set up. */
  project: string;
  /**
   * The person finished or skipped it. The shell records it and opens the module, also when it
   * could not be recorded: the setup is then offered again next time.
   */
  onEnd: (outcome: ModuleSetupOutcome) => Promise<void>;
  /**
   * Nothing has to be asked: the module is in use in the project already (`in_use`, recorded as
   * done), or that could not be read (`unknown`, not recorded). The shell opens the module.
   */
  onNotNeeded: (reason: 'in_use' | 'unknown') => void;
}

/**
 * The questions a module asks when somebody who may answer them first opens it in a project
 * (PRD-15 section 5.5). `Setup` is drawn in place of the module's screen, with the parts of
 * `@/shell/sdk/setup`; it first checks whether the project uses the module already.
 */
export interface ModuleSetupSpec {
  /** Who is asked. Everybody else always gets the module's own screen. */
  asks: 'project_admin' | 'workspace_admin';
  Setup: SlotComponent<ModuleSetupProps>;
}

/** An item in the status bar (rendered with SHL-FR-04). */
export interface StatusItemSpec {
  /** `^[a-z][a-z0-9-]*$`, unique per module. */
  id: string;
  order: number;
  Item: SlotComponent;
}

/** A query-key family a module lets the shell persist (ADR-0021). */
export type PersistKey<M extends ModuleId = ModuleId> =
  `${M}.entity` | `${M}.list` | `${M}.aux.${string}`;

/**
 * Navigation placement of a module (C16, settled by ADR-0026). `top`: the module rail. `tab`: a view-bar
 * tab under `parent`. `hidden`: reachable only by URL. A `tab` needs a `parent` (the type says
 * so; the registry checks it again for untyped manifests).
 */
export type ModuleNav =
  | {
      placement: 'top' | 'hidden';
      /** Top-menu order. */
      order: number;
      parent?: undefined;
    }
  | {
      placement: 'tab';
      /** Tab order inside the parent's view bar. */
      order: number;
      /** The top module whose view bar holds this module as a tab. */
      parent: ModuleId;
    };

/** A view-bar tab of a module. */
export interface ModuleTab {
  id: string;
  label: string;
  /** A path under the module's `basePath`. */
  to: `/${string}`;
  order: number;
  /**
   * A count shown after the label in the view bar (SHL-FR-03; additive, AG6b). Eager or `lazy()`;
   * it renders its own text and may render nothing. A failing count never breaks the bar.
   */
  Count?: SlotComponent;
}

/** Props of a module's own icon; an icon of `lucide-react` takes them. */
export interface ModuleIconProps {
  size?: number | string;
  className?: string;
}

export interface ModuleGate {
  feature?: string;
  roles?: readonly Role[];
}

export interface ModuleManifest {
  id: ModuleId;
  /**
   * The plugin that owns this module, when its id differs from the module id (`web` belongs to the
   * `web-analytics` plugin). Defaults to `id`. The shell hides the module while the plugin is not
   * enabled (PL2).
   */
  plugin?: string;
  label: string;
  /** One line about it, for lists of modules (a project's Modules tab). */
  description?: string;
  /**
   * The name of one of the app's icons. A plugin that has its own puts any name here and the
   * component in `Icon`.
   */
  icon: string;
  /** Its own icon, drawn like those of the app: `size`, `className`, the colour of the text. */
  Icon?: ComponentType<ModuleIconProps>;
  /** Validated at runtime by the registry: `^/[a-z][a-z0-9-]*$`. */
  basePath: `/${string}`;
  nav: ModuleNav;
  /** View-bar tabs (paths under `basePath`). */
  tabs?: readonly ModuleTab[];
  gate?: ModuleGate;
  /**
   * A short live count shown after the module's label in the parent's view bar while the module is
   * placed as a tab (`nav.placement: 'tab'`); ignored when it is promoted to the module rail. It
   * renders its own text, for example `5 to review`, and may render nothing. A count that throws
   * or fails to load is dropped without touching the bar.
   */
  navCount?: SlotComponent;
  /** Each ref's entity key starts with the module's own id (checked by the registry). */
  refs?: readonly AnyRefSpec[];
  /** External refs the module opens in the peek drawer (`stripe:<source>:<customer>`). */
  externalRefs?: readonly ExternalRefSpec[];
  /** Search result rows keyed by entity kind. A row must not register commands (`SearchRowProps`). */
  search?: Readonly<Record<string, SlotComponent<SearchRowProps>>>;
  /** Inbox renderers keyed by item type id (`<module>.<type>`). */
  inbox?: Readonly<Record<string, SlotComponent<{ id: string }>>>;
  /** Optional custom proposal previews keyed by ApplyHandler kind. */
  proposals?: Readonly<Record<string, SlotComponent<{ id: string }>>>;
  /**
   * Root palette commands. The palette calls it with the current context when it opens, whenever
   * it re-reads the root commands (the context or the registrations changed, or a `useCommand`
   * host rendered) and at every activation, so it must be cheap and free of side effects. The
   * result may depend on `ctx` only (there is no host component to re-render).
   */
  commands?: (ctx: CommandContext) => readonly Command[];
  /**
   * Composer modes of Home's box (plan E1; ADR-0020 "Home slots"). The `home` panel slot is gone
   * (2026-12-10): the registry refuses a manifest that still has a `home` key.
   */
  launch?: readonly LaunchModeSpec[];
  /** A headless source of Home's "Suggested for you" (plan E9, SHL-FR-143). One per module. */
  homeSuggestions?: SlotComponent<SuggestionSourceProps>;
  /** A headless source of Home's "Live now" rows (plan E10, SHL-FR-146). One per module. */
  homeLive?: SlotComponent<LiveSourceProps>;
  admin?: readonly SectionSpec[];
  settings?: readonly SectionSpec[];
  statusItems?: readonly StatusItemSpec[];
  /**
   * A section in the task drawer and a chip on task cards (A/B tests: the test of the task). Short
   * for a contribution to `taskExtrasPoint`.
   */
  taskExtras?: TaskExtrasSpec;
  /** What the module adds to the screens of others: `contribute(point, …)` (extension points). */
  contributes?: readonly ModuleContribution[];
  /**
   * A small indicator inside the module's rail item, for a module placed `top` (additive,
   * AG6b), e.g. Threads' "agents running" dot. Eager or `lazy()`; it may render nothing.
   */
  navIndicator?: SlotComponent;
  /** The questions for an administrator on the module's first launch in a project. */
  setup?: ModuleSetupSpec;
  /** Boot prefetch queries (ADR-0021). */
  prefetch?: readonly ManifestQueryOptions[];
  /** Query families that may be persisted; each must name this module (ADR-0021). */
  persist?: readonly PersistKey[];
}

/** Declares a module. Returns its input unchanged, keeping literal types. */
export function defineModule<const M extends ModuleManifest>(manifest: M): M {
  return manifest;
}
