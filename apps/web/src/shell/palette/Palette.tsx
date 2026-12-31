import { refUrl } from '@wrapt/api-client/refs';
import {
  Command as CommandRoot,
  CommandDialog,
  CommandEmpty,
  CommandFooter,
  CommandInput,
  CommandList,
  CommandStatus,
  Kbd,
  SegmentedControl,
  type CommandGroupData,
} from '@wrapt/ui';
import { useRouter, useRouterState } from '@tanstack/react-router';
import {
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { useStore } from 'zustand';
import { useAskAvailability } from '../ask/availability';
import { useAskOverlayStore } from '../ask/overlay-store';
import { CONTACT_KINDS } from '../directory/contact-home';
import { announce } from '../frame/announcer';
import { visibleKinds } from '../gating';
import { useShortcut, useShortcutScope, useShortcutState, useShortcuts } from '../keyboard/hooks';
import { formatKeys } from '../keyboard/keys';
import { ProjectIdChip } from '../inbox/ProjectIdChip';
import { usePluginDisabledModules } from '../plugins/use-plugin-states';
import { useCurrentProject, useProjectModules, useProjects } from '../projects/current';
import { getProjectsState, pickLastProject } from '../projects/store';
import { useHelpStore } from '../keyboard/help-store';
import { useNavModel } from '../nav/use-nav';
import type { Command, CommandContext, SearchRowProps, SlotComponent } from '../sdk/manifest';
import { usePhoneLayout } from '../frame/use-phone-layout';
import { usePluginEnabled } from '../plugins/use-plugin-enabled';
import { useShellServices } from '../services';
import { setThemePreference } from '../theme-store';
import { endColdOpen, peekColdBuffer } from './cold-open';
import { InPaletteContext, registeredCommands, useCommandStore } from './commands-store';
import { createGlobalCommands, searchCommand } from './global-commands';
import { usePaletteStore, type PaletteScope } from './store';
import { createLookups } from './lookups';
import {
  composeGroups,
  countItems,
  effectiveActive,
  groupIds,
  initialState,
  parseQuery,
  reduce,
  shouldPopOnBackspace,
  statusMessage,
} from './model';
import { PaletteRow } from './PaletteRow';
import { askRow } from './providers/ask';
import {
  commandsSignature,
  listCommands,
  matchCommands,
  offered,
  pageItems,
  type CommandSources,
} from './providers/commands';
import { entityGroups } from './providers/entities';
import { failedExactRow, pendingExactRow } from './providers/exact-ref';
import { filterNavigation, navigationRows } from './providers/navigation';
import { filterRecent, visitsSource } from './providers/recent';
import { createPageStack, errorText, type Page } from './page-stack';
import type { PaletteItem } from './types';

/** The result count is announced once the list has stopped changing for this long (SHL-FR-13). */
const COUNT_SETTLE_MS = 300;

function useSettled(value: string, delayMs: number): string {
  const [settled, setSettled] = useState('');
  useEffect(() => {
    const timer = setTimeout(() => {
      setSettled(value);
    }, delayMs);
    return () => {
      clearTimeout(timer);
    };
  }, [value, delayMs]);
  return settled;
}

const ARROW_KEYS = new Set(['ArrowDown', 'ArrowUp', 'Home', 'End']);

const UNAVAILABLE = 'No longer available';
const RETRY_ID = 'page:retry';
const RETRY_ITEM: PaletteItem = { id: RETRY_ID, kind: 'command', title: 'Retry' };
const EXACT_RETRY_ID = 'exact:retry';

export interface PaletteProps {
  /** Close the palette (Esc, the scrim, Ctrl K, a command that ran). */
  onClose: () => void;
  /** Where to portal to; stories use it to lay out a narrow screen. */
  container?: HTMLElement | null | undefined;
}

/**
 * The command palette (lazy chunk; SHL-FR-10 to 15, ADR-0026 "Command palette"). The model decides
 * modes, group order and which row is active; the providers fill the groups; `@wrapt/ui`'s
 * `Command*` primitives render them (our own combobox, `aria-activedescendant`). The active row
 * is controlled by id: the first row until the user moves, the same row when results arrive.
 */
export default function Palette({ onClose, container }: PaletteProps) {
  const shell = useShellServices();
  // What a search with no result suggests: tasks and people belong to plugins.
  const tryNext = usePluginEnabled('tasks')
    ? 'a topic, a person or a task ID'
    : 'a topic or a thread ID';
  const { user, features, platform, refs, search } = shell;
  const nav = useNavModel();
  const router = useRouter();
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  const closePalette = onClose;
  const phone = usePhoneLayout();
  const singleKey = useShortcutState((s) => s.singleKey);
  const setSingleKey = useShortcutState((s) => s.setSingleKey);
  /** The modules of the viewer that are on in the current project (plan D5a). */
  const visible = useProjectModules();
  const pluginOff = usePluginDisabledModules();
  const { enabled: projectsOn, projects } = useProjects();
  const currentProject = useCurrentProject();
  const scope = usePaletteStore((s) => s.scope);
  const setScope = usePaletteStore((s) => s.setScope);
  // "This project" is the one of the URL; on a shell page (Inbox, Search) the one last used.
  const thisSlug = currentProject?.slug ?? pickLastProject(getProjectsState());
  /** `project=` of the entity search: only while projects are on (ADR-0112 rollout gate). */
  /**
   * What entity search can return: the current project's modules for "This project", every
   * module the viewer can see for "All projects" (a kind that is off here may be on elsewhere).
   * Commands stay filtered by the current project's modules (`visible`).
   */
  const entityModules = useMemo(
    () =>
      projectsOn && scope === 'all'
        ? shell.registry
            .visibleModules({ role: user.role, features })
            .filter((m) => !pluginOff.includes(m.id))
        : visible,
    [projectsOn, scope, shell.registry, user.role, features, visible, pluginOff],
  );
  const projectParam = !projectsOn ? undefined : scope === 'all' ? 'all' : thisSlug;
  const registrations = useStore(useCommandStore, (s) => s.registrations);
  const commandRevision = useStore(useCommandStore, (s) => s.revision);

  // Typed while the chunk loaded (cold open): the initial query. The listener goes after commit.
  const [initialQuery] = useState(peekColdBuffer);
  useLayoutEffect(() => {
    endColdOpen();
  }, []);

  const [state, dispatch] = useReducer(reduce, initialQuery, initialState);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const mounted = useRef(false);
  /** Set at once when a command's `run` starts; `busy` only reaches the DOM after a render. */
  const executing = useRef(false);
  const [stackPages, setStackPages] = useState<readonly Page[]>([]);

  const ctx = useMemo<CommandContext>(
    () => ({
      route: pathname,
      refsInView: [],
      selection: [],
      user: { id: user.id, role: user.role },
    }),
    [pathname, user.id, user.role],
  );

  /** The sub-page stack; `bind` below keeps its view of the live commands current. */
  const [stack] = useState(() =>
    createPageStack({
      roots: () => [],
      ctx: () => ctx,
      offered: (command) => offered(command, ctx),
      onChange: setStackPages,
      onUnavailable: () => {
        setError(UNAVAILABLE);
      },
    }),
  );

  const [lookups] = useState(() =>
    createLookups({
      refs,
      search,
      recent: visitsSource(shell.api, user),
    }),
  );
  const lookup = useSyncExternalStore(lookups.subscribe, lookups.getSnapshot);
  /** What entity search asks for: the kinds of the visible modules, and contacts with the Directory. */
  const allowedKinds = useMemo(
    () => [
      ...new Set([
        ...visibleKinds(entityModules, { role: user.role, features }),
        ...(__WRAPT_CORE__ ? [] : CONTACT_KINDS),
      ]),
    ],
    [entityModules, user.role, features],
  );
  // Read by the lookups when a search starts; set in the same commit that rendered the scope.
  useLayoutEffect(() => {
    lookups.configure({ kinds: allowedKinds, project: projectParam });
  }, [lookups, allowedKinds, projectParam]);
  useEffect(() => {
    mounted.current = true;
    lookups.start();
    lookups.loadRecent();
    lookups.setQuery(initialQuery, false);
    return () => {
      mounted.current = false;
      lookups.stop();
      stack.dispose();
    };
  }, [lookups, initialQuery, stack]);

  // The scope (or the project of the URL) changed: ask the same query again.
  const askedProject = useRef(projectParam);
  useEffect(() => {
    if (askedProject.current === projectParam) return;
    askedProject.current = projectParam;
    lookups.setQuery(state.query, stackPages.length > 0);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only a change of the project scope re-asks
  }, [projectParam, lookups]);

  useShortcutScope('overlay:palette');
  useShortcut({
    id: 'palette.close',
    keys: 'esc',
    scope: 'overlay:palette',
    group: 'General',
    label: 'Close the command palette',
    run: closePalette,
  });

  // Ask (home-launchpad E14): the "Ask: …" row, and ⌘J, which closes the palette and opens Ask
  // with the query. Bound here, over the global ⌘J, because only the palette knows its query.
  const askable = useAskAvailability().available;
  const askWith = (question: string): void => {
    const { invoker } = usePaletteStore.getState();
    closePalette();
    useAskOverlayStore.getState().openAsk({ text: question, invoker });
  };
  /** What ⌘J carries: the query, except after `>` or on a sub-page, where it is no question. */
  const askText = (): string => {
    if (stack.pages().length > 0) return '';
    const parsedNow = parseQuery(state.query);
    return parsedNow.mode === 'all' ? parsedNow.text.trim() : '';
  };
  useShortcuts(
    askable
      ? [
          {
            id: 'palette.ask',
            keys: 'mod+j',
            scope: 'overlay:palette',
            group: 'General',
            label: 'Ask about the query',
            run: () => {
              askWith(askText());
            },
          },
        ]
      : [],
  );

  // --- what the palette can run -----------------------------------------------------------
  /** The root commands from the live sources: globals, the visible modules', and `useCommand`'s. */
  const readSources = useCallback(
    (): CommandSources => ({
      globals: createGlobalCommands({
        setTheme: (preference) => {
          setThemePreference(preference);
        },
        openHelp: () => {
          useHelpStore.getState().openHelp();
        },
        singleKeyOn: () => singleKey,
        setSingleKey,
        copyLink: async () => {
          // The public URL: the router's own `pathname` has no project slug (ADR-0112 rewrite).
          await navigator.clipboard.writeText(
            `${window.location.origin}${router.state.location.publicHref}`,
          );
          announce('Link copied');
        },
      }),
      manifest: visible.flatMap((m) =>
        m.commands ? [{ label: m.label, commands: m.commands(ctx) }] : [],
      ),
      contextual: registeredCommands(),
    }),
    [singleKey, setSingleKey, router, visible, ctx],
  );
  /** Re-read whenever a host of `useCommand` rendered or (un)registered; the rows are compared next. */
  const live = useMemo(() => {
    const all = listCommands(readSources());
    return {
      roots: all.map((e) => e.command),
      entries: all.filter((e) => offered(e.command, ctx)),
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- registrations, commandRevision: a host rendered
  }, [readSources, ctx, registrations, commandRevision]);
  // The list is rebuilt only when what a row shows changed; a new `run` closure is not that.
  const entriesSignature =
    commandsSignature(
      live.entries.map((e) => e.command),
      ctx,
    ) +
    '|' +
    live.entries.map((e) => e.group).join('\n');
  // eslint-disable-next-line react-hooks/exhaustive-deps -- keyed on the signature on purpose
  const entries = useMemo(() => live.entries, [entriesSignature]);

  const navRows = useMemo(() => navigationRows(nav), [nav]);
  const kindModules = useMemo(() => {
    const rank = (id: string): number => {
      const top = nav.top.findIndex((item) => item.id === id);
      if (top >= 0) return top;
      for (const [parent, tabs] of Object.entries(nav.groups)) {
        if (tabs.some((tab) => tab.id === id))
          return nav.top.findIndex((i) => i.id === parent) + 0.5;
      }
      return nav.top.length;
    };
    return [...entityModules]
      .sort((a, b) => rank(a.id) - rank(b.id))
      .map((m) => ({ kinds: (m.refs ?? []).map((r) => r.kind) }));
  }, [entityModules, nav]);
  const moduleOfKind = useMemo(() => {
    const map = new Map<string, { icon: string; Row?: SlotComponent<SearchRowProps> }>();
    for (const m of entityModules) {
      for (const spec of m.refs ?? []) {
        const Row = m.search?.[spec.kind];
        map.set(spec.kind, { icon: m.icon, ...(Row ? { Row } : {}) });
      }
    }
    return map;
  }, [entityModules]);
  const moduleOfPrefix = useMemo(() => {
    const map = new Map<string, string>();
    for (const m of entityModules) for (const spec of m.refs ?? []) map.set(spec.prefix, m.icon);
    return map;
  }, [entityModules]);

  // --- groups ------------------------------------------------------------------------------
  const parsed = useMemo(() => parseQuery(state.query), [state.query]);
  const page = stackPages[stackPages.length - 1];
  const hasPage = page !== undefined;
  const pageState = page?.state;
  const pageFailed = pageState?.status === 'error' ? pageState.message : null;
  const livePage = pageState?.status === 'ready' ? pageState.items : null;
  const pageTitle = page?.command.title ?? '';
  const pageLabel = pageTitle.replace(/…$/, '');
  const pageSignature = !page
    ? ''
    : pageFailed !== null
      ? `failed:${pageFailed}`
      : livePage === null
        ? 'loading'
        : commandsSignature(livePage, ctx, pageLabel);
  // The rows are rebuilt only when what they show changed, not for every re-read of the page.
  // eslint-disable-next-line react-hooks/exhaustive-deps -- keyed on the signature on purpose
  const pageCommands = useMemo(() => livePage, [pageSignature, page?.key]);

  const groups = useMemo<CommandGroupData<PaletteItem>[]>(() => {
    if (hasPage) {
      if (pageFailed !== null) {
        return [{ id: 'page', label: `Could not load ${pageLabel}`, items: [RETRY_ITEM] }];
      }
      return [
        {
          id: 'page',
          label: pageLabel,
          items: pageCommands ? pageItems(pageCommands, pageLabel, state.query, ctx) : [],
        },
      ];
    }
    const { mode, text } = parsed;
    const exactRow =
      lookup.exactRef === null
        ? []
        : [
            lookup.exact?.ref === lookup.exactRef
              ? lookup.exact
              : lookup.exactFailed
                ? failedExactRow(lookup.exactRef)
                : pendingExactRow(lookup.exactRef),
          ];
    return composeGroups({
      mode,
      exact: exactRow,
      recent: mode === 'all' ? filterRecent(lookup.recent, text, lookup.exactRef) : [],
      commands: matchCommands(entries, text, mode),
      entities:
        lookup.entities && mode === 'all'
          ? entityGroups(lookup.entities, kindModules, allowedKinds)
          : [],
      navigation: mode === 'all' ? filterNavigation(navRows, text) : [],
      ask: mode === 'all' ? [askRow(text, askable)].filter((r) => r !== undefined) : [],
    });
  }, [
    askable,
    hasPage,
    pageLabel,
    pageFailed,
    pageCommands,
    state.query,
    parsed,
    ctx,
    lookup,
    entries,
    kindModules,
    allowedKinds,
    navRows,
  ]);

  const ids = groupIds(groups);
  const activeId = effectiveActive(ids, state.selection);
  const count = countItems(groups);
  const searching = page
    ? pageFailed === null && pageCommands === null
    : lookup.searching ||
      (lookup.exactRef !== null && lookup.exact?.ref !== lookup.exactRef && !lookup.exactFailed);
  const status = useSettled(
    statusMessage(count, searching, !page && lookup.searchFailed),
    COUNT_SETTLE_MS,
  );

  // --- actions -----------------------------------------------------------------------------
  const fail = (title: string, cause: unknown) => {
    if (mounted.current) setError(`${title}: ${errorText(cause)}`);
  };

  /** A full URL (`/r/<ref>?t=…`): the router parses its search the way links do. */
  const go = (href: string) => {
    closePalette();
    void router.navigate({ href } as never);
  };

  /**
   * A command's in-app path. Its search values go in as strings and the router quotes the ones
   * that look like JSON, so `/search?q=2026` reads back as the string "2026", not a number.
   */
  const goPath = (path: string) => {
    closePalette();
    const url = new URL(path, window.location.origin);
    void router.navigate({
      to: url.pathname,
      search: Object.fromEntries(url.searchParams),
      ...(url.hash === '' ? {} : { hash: url.hash.slice(1) }),
    } as never);
  };

  /** The root commands as they are right now (fresh `run`, `children`, `when`). */
  const freshRoots = (): Command[] => {
    const search = searchCommand(parsed.text);
    return [...listCommands(readSources()).map((e) => e.command), ...(search ? [search] : [])];
  };

  /** A row went stale: say so and rebuild the rows from the live commands. */
  const unavailable = () => {
    setError(UNAVAILABLE);
    useCommandStore.getState().touch();
  };

  useLayoutEffect(() => {
    stack.bind({ roots: freshRoots, ctx: () => ctx, offered: (command) => offered(command, ctx) });
  });

  // What the open sub-pages show follows the live commands (page-stack.ts, I3). A change of the
  // registrations or of the context re-reads every level; a host that merely rendered (a new
  // title, `when` or keywords) re-reads only the synchronous levels and revalidates the path,
  // and never calls an asynchronous loader again.
  useEffect(() => {
    stack.refresh(false);
  }, [stack, ctx, registrations]);
  useEffect(() => {
    stack.refresh(true);
  }, [stack, commandRevision]);
  // Pages the stack cut off (a command on their path went away) leave the model as well.
  const depth = stackPages.length;
  // A layout effect, so the model follows the stack in the same commit that shows the cut.
  useLayoutEffect(() => {
    if (state.pages.length <= depth) return;
    lookups.setQuery(state.pages[depth]?.returnQuery ?? '', depth > 0);
    dispatch({ type: 'truncate', length: depth });
  }, [depth, state.pages, lookups]);

  const popPage = () => {
    const top = stack.pages().at(-1);
    if (!top) return;
    stack.pop();
    setError('');
    dispatch({ type: 'pop' });
    lookups.setQuery(top.returnQuery, stackPages.length > 1);
  };

  /** A cut of the stack leaves the model too, in the same step. */
  const cutModel = () => {
    const depth = stack.pages().length;
    if (depth < state.pages.length) {
      lookups.setQuery(state.pages[depth]?.returnQuery ?? '', depth > 0);
      dispatch({ type: 'truncate', length: depth });
    }
  };

  /**
   * Runs what a row stands for. The row only names a command id; the page stack resolves it
   * again along the whole path from the live sources, so a closure that changed since the row
   * was built is the one that runs, and a command that is gone, no longer offered, or whose
   * ancestor is gone or reloading does not run.
   */
  const runCommand = async (stale: Command, from: PaletteItem) => {
    if (executing.current) return;
    // The row belongs to the page it was drawn on, however the stack changes below.
    const drawnOn = page?.key ?? null;
    // Synchronous levels are read again first, so the latest closures are the ones that run.
    stack.refresh(true);
    cutModel();
    const found = stack.resolve(stale.id, drawnOn);
    if (!found.ok) {
      if (found.reason === 'pending') announce('Updating…');
      else unavailable();
      return;
    }
    const command = found.command;
    if (command.children) {
      if (stack.push(command.id, state.query, from.id).ok) {
        setError('');
        const path = stack.pages().at(-1)?.path ?? [command.id];
        dispatch({ type: 'push', command, path, active: from.id });
        lookups.setQuery('', true);
      }
      return;
    }
    if (command.href) {
      goPath(command.href);
      return;
    }
    if (!command.run) return;
    executing.current = true;
    setBusy(true);
    try {
      await command.run(ctx);
      if (mounted.current) closePalette();
    } catch (cause) {
      fail(command.title, cause);
    } finally {
      executing.current = false;
      if (mounted.current) setBusy(false);
    }
  };

  const open = (item: PaletteItem) => {
    setError('');
    if (item.id === EXACT_RETRY_ID) {
      lookups.retryExact();
    } else if (item.id === RETRY_ID) {
      // The row belongs to the page it was drawn on; `retry` revalidates and reads it once.
      const result = stack.retry(page?.key ?? -1);
      cutModel();
      if (result === 'queued') announce('Updating…');
      else if (result === 'none') unavailable();
    } else if (item.kind === 'ask') {
      askWith(item.question ?? '');
    } else if (item.command) {
      void runCommand(item.command, item);
    } else if (item.ref) {
      // A search hit with an anchor (`N-4#7f3a9c2b1e`) opens the page there. The visit is
      // recorded by the shell's router subscriber when the entity's page resolves (E8).
      go(refUrl(item.search?.anchor ?? item.ref));
    } else if (item.href) {
      goPath(item.href);
    }
  };

  const onQuery = (next: string) => {
    setError('');
    dispatch({ type: 'query', query: next });
    lookups.setQuery(next, page !== undefined);
  };

  // --- rendering ---------------------------------------------------------------------------
  const renderItem = (item: PaletteItem) => {
    const prefix = item.ref ? /^[A-Za-z]+/.exec(item.ref)?.[0]?.toUpperCase() : undefined;
    const kindModule = item.search ? moduleOfKind.get(item.search.kind) : undefined;
    const icon = kindModule?.icon ?? (prefix ? moduleOfPrefix.get(prefix) : undefined);
    // Rows of the all-projects scope say which project they are in (PRD-14 5.5).
    const chip =
      scope === 'all' && item.projectId ? <ProjectIdChip projectId={item.projectId} /> : undefined;
    const fallback = (
      <PaletteRow
        item={item}
        moduleIcon={icon}
        chip={chip}
        shortcut={item.shortcut ? formatKeys(item.shortcut, platform) : undefined}
      />
    );
    const Row = kindModule?.Row;
    if (item.search && Row) {
      return (
        <>
          <Suspense fallback={fallback}>
            <Row item={item.search} />
          </Suspense>
          {chip}
        </>
      );
    }
    return fallback;
  };

  const marked = useRef(false);

  return (
    <InPaletteContext.Provider value>
      <CommandDialog
        open
        onOpenChange={(next) => {
          if (!next) closePalette();
        }}
        label="Command palette"
        container={container}
      >
        <CommandRoot
          groups={groups}
          value={state.query}
          onValueChange={onQuery}
          activeId={activeId}
          onActiveIdChange={(id) => {
            if (id !== null) dispatch({ type: 'active', id });
          }}
          onSelect={(_id, item) => {
            open(item);
          }}
          renderItem={renderItem}
        >
          <CommandInput
            aria-label="Search or run a command"
            placeholder={
              page
                ? (page.command.placeholder ?? page.command.title.replace(/…$/, ''))
                : 'Search, jump to a ref, or type > for commands…'
            }
            aria-busy={busy || searching}
            trailing={
              phone ? (
                <button
                  type="button"
                  data-slot="palette-cancel"
                  className="-my-1.5 -mr-2 inline-flex h-11 shrink-0 items-center rounded-md px-3 text-md text-accent-ink outline-offset-2 hover:bg-hover focus-visible:outline-2 focus-visible:outline-accent"
                  onClick={closePalette}
                >
                  Cancel
                </button>
              ) : undefined
            }
            onFocus={(event) => {
              // The caret goes after text typed during a cold open.
              const input = event.currentTarget;
              input.setSelectionRange(input.value.length, input.value.length);
              if (!marked.current) {
                marked.current = true;
                performance.mark('palette:open');
              }
            }}
            onKeyDown={(event) => {
              // An arrow key is a choice even when it lands on the same row (a single row).
              if (
                ARROW_KEYS.has(event.key) &&
                activeId !== null &&
                !event.ctrlKey &&
                !event.metaKey &&
                !event.altKey
              ) {
                dispatch({ type: 'active', id: activeId });
              }
              if (
                event.key === 'Backspace' &&
                !event.nativeEvent.isComposing &&
                shouldPopOnBackspace(state)
              ) {
                event.preventDefault();
                popPage();
              }
            }}
          />
          {projectsOn && !page ? (
            // Keeps the focus in the search box when the pointer picks a scope.
            // eslint-disable-next-line jsx-a11y/no-static-element-interactions
            <div
              className="flex shrink-0 items-center gap-2.5 border-b border-line px-3.5 py-2 text-sm"
              onMouseDown={(event) => {
                event.preventDefault();
              }}
            >
              <span className="text-fg-3">Search in</span>
              <SegmentedControl<PaletteScope>
                label="Search scope"
                value={scope}
                onValueChange={setScope}
                options={[
                  { value: 'this', label: 'This project' },
                  { value: 'all', label: 'All projects' },
                ]}
              />
              {scope === 'all' ? (
                <span className="text-fg-3">{projects.length} projects you can see</span>
              ) : null}
            </div>
          ) : null}
          {stackPages.length > 0 ? (
            <nav
              aria-label="Palette path"
              className="flex shrink-0 items-center gap-1.5 border-b border-line px-4 py-1.5 text-sm text-fg-2"
            >
              <span>Commands</span>
              {stackPages.map((entry) => (
                <span key={entry.key} className="flex items-center gap-1.5">
                  <span aria-hidden="true">›</span>
                  <span className="text-fg">{entry.command.title.replace(/…$/, '')}</span>
                </span>
              ))}
            </nav>
          ) : null}
          <CommandStatus>{status}</CommandStatus>
          <CommandEmpty>
            {searching
              ? 'Searching…'
              : projectsOn && scope === 'this'
                ? `Nothing matches “${parsed.text.trim()}” in this project. Try All projects, or ${tryNext}.`
                : `Nothing matches “${parsed.text.trim()}”. Try ${tryNext}.`}
          </CommandEmpty>
          <CommandList aria-label="Results" />
          <CommandFooter>
            <span>
              <Kbd>↑</Kbd> <Kbd>↓</Kbd> to move
            </span>
            <span>
              <Kbd>Enter</Kbd> to open
            </span>
            <span>
              <Kbd>&gt;</Kbd> for commands
            </span>
            {!page && lookup.searchFailed && !searching ? (
              // Visible twin of the polite CommandStatus message; deliberately not a live region,
              // so the failure is announced once. A command error (below) is shown beside it.
              <span data-testid="search-failed-note" className="min-w-0 truncate text-bad-ink">
                Search failed. Showing local results only.
              </span>
            ) : null}
            <span role="alert" className="ml-auto min-w-0 truncate text-bad-ink">
              {error}
            </span>
          </CommandFooter>
        </CommandRoot>
      </CommandDialog>
    </InPaletteContext.Provider>
  );
}
