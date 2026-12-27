/**
 * The palette's model (plan 4.8, ADR-0026 "Command palette"): pure functions, no React, no I/O.
 * Providers fill the sources; this file decides modes, group order, which row is active and how
 * sub-pages stack.
 */
import type { Command } from '../sdk/manifest';
import type { PaletteGroup, PaletteItem } from './types';

// ---------------------------------------------------------------------------------------------
// Query modes
// ---------------------------------------------------------------------------------------------

export interface ParsedQuery {
  /** `commands`: a leading `>` limits the list to commands (SHL-FR-15). */
  mode: 'all' | 'commands';
  /** The query without the `>` prefix and its leading spaces. */
  text: string;
}

export function parseQuery(raw: string): ParsedQuery {
  const trimmed = raw.trimStart();
  if (trimmed.startsWith('>')) return { mode: 'commands', text: trimmed.slice(1).trimStart() };
  return { mode: 'all', text: raw };
}

// ---------------------------------------------------------------------------------------------
// Groups
// ---------------------------------------------------------------------------------------------

export const GROUP_LABELS = {
  exact: 'Reference',
  commands: 'Commands',
  moreCommands: 'Other commands',
  recent: 'Recent',
  navigation: 'Go to',
  search: 'Search',
  ask: 'Ask',
} as const;

export interface EntityGroupInput {
  kind: string;
  label: string;
  items: PaletteItem[];
}

export interface CommandMatches {
  /** The title, or a word in it, starts with the query (and the query has two characters or more). */
  strong: PaletteItem[];
  weak: PaletteItem[];
  /**
   * `Search for "…"`: the fallback action for any query. It goes last, after navigation (in
   * the commands group after `>`), so Enter on "inbox" opens Inbox, not a search.
   */
  search?: PaletteItem | undefined;
}

export interface ComposeInput {
  mode: ParsedQuery['mode'];
  exact: readonly PaletteItem[];
  recent: readonly PaletteItem[];
  commands: CommandMatches;
  /** Already in the fixed kind order (see `orderKinds`). */
  entities: readonly EntityGroupInput[];
  navigation: readonly PaletteItem[];
  /** "Ask: <query>" (HL7), where Ask is offered and the query is not empty. */
  ask?: readonly PaletteItem[];
}

/**
 * Group order (ADR-0026, as amended by home-launchpad E14): exact ref; commands when `>` is used
 * or one matches strongly; recent; entity groups in a fixed kind order; commands that match
 * weakly; navigation; `Search for`; "Ask: …" last. After `>` only commands are listed, strong ones
 * first. Empty groups are dropped.
 */
export function composeGroups(input: ComposeInput): PaletteGroup[] {
  const group = (id: string, label: string, items: readonly PaletteItem[]): PaletteGroup => ({
    id,
    label,
    items: [...items],
  });
  let groups: PaletteGroup[];
  if (input.mode === 'commands') {
    groups = [
      group('commands', GROUP_LABELS.commands, [
        ...input.commands.strong,
        ...input.commands.weak,
        ...(input.commands.search ? [input.commands.search] : []),
      ]),
    ];
  } else {
    const strong = input.commands.strong.length > 0;
    groups = [
      group('exact', GROUP_LABELS.exact, input.exact),
      ...(strong ? [group('commands', GROUP_LABELS.commands, input.commands.strong)] : []),
      group('recent', GROUP_LABELS.recent, input.recent),
      ...input.entities.map((g) => group(`entities:${g.kind}`, g.label, g.items)),
      group(
        strong ? 'commands-more' : 'commands',
        strong ? GROUP_LABELS.moreCommands : GROUP_LABELS.commands,
        input.commands.weak,
      ),
      group('navigation', GROUP_LABELS.navigation, input.navigation),
      group('search', GROUP_LABELS.search, input.commands.search ? [input.commands.search] : []),
      group('ask', GROUP_LABELS.ask, input.ask ?? []),
    ];
  }
  return groups.filter((g) => g.items.length > 0);
}

/**
 * The fixed order of entity kinds: by the owning module's place in the module rail, then the
 * manifest's `refs` order. Kinds the registry does not know follow in the order given.
 * `modules` is in menu order already; each has its kinds in `refs` order.
 */
export function orderKinds(
  modules: readonly { kinds: readonly string[] }[],
  seen: readonly string[],
): string[] {
  const ordered: string[] = [];
  for (const m of modules) for (const k of m.kinds) if (!ordered.includes(k)) ordered.push(k);
  const known = new Set(ordered);
  return [...ordered.filter((k) => seen.includes(k)), ...seen.filter((k) => !known.has(k))];
}

const IRREGULAR: Readonly<Record<string, string>> = { person: 'People', company: 'Companies' };

/** The group label of an entity kind: "Tasks", "Companies", "People". */
export function kindLabel(kind: string): string {
  const irregular = IRREGULAR[kind];
  if (irregular) return irregular;
  const word = kind.charAt(0).toUpperCase() + kind.slice(1);
  return word.endsWith('y') ? `${word.slice(0, -1)}ies` : `${word}s`;
}

export function groupIds(groups: readonly PaletteGroup[]): string[] {
  return groups.flatMap((g) => g.items.map((i) => i.id));
}

export function countItems(groups: readonly PaletteGroup[]): number {
  return groups.reduce((n, g) => n + g.items.length, 0);
}

/** The text of the polite live region (SHL-FR-13: the result count is announced). */
export function statusMessage(count: number, searching: boolean, searchFailed = false): string {
  if (searchFailed && !searching) return 'Search failed. Showing local results only.';
  if (searching && count === 0) return 'Searching…';
  if (count === 0) return 'No results';
  return `${count.toString()} ${count === 1 ? 'result' : 'results'}`;
}

// ---------------------------------------------------------------------------------------------
// Selection by item id
// ---------------------------------------------------------------------------------------------

export interface Selection {
  activeId: string | null;
  /** The user moved the selection since the query last changed. */
  moved: boolean;
}

/**
 * The active id for the current items (ADR-0026): when the user has moved and the id is still
 * there, it stays active wherever it now sits; otherwise the first item is active (the user has
 * not moved since the query changed, or the id disappeared).
 */
export function effectiveActive(ids: readonly string[], selection: Selection): string | null {
  if (ids.length === 0) return null;
  if (selection.moved && selection.activeId !== null && ids.includes(selection.activeId)) {
    return selection.activeId;
  }
  return ids[0] ?? null;
}

// ---------------------------------------------------------------------------------------------
// State: query, sub-page stack, selection
// ---------------------------------------------------------------------------------------------

export interface PageEntry {
  /** The command that opened the page (its title and placeholder label the page). */
  command: Command;
  /** The ids from the root to the command: `['crm.assign', 'crm.assign.p-17']`. */
  path: readonly string[];
  /** The query and active row of the page below, restored when this page is popped. */
  returnQuery: string;
  returnActive: string | null;
}

export interface ModelState {
  query: string;
  pages: readonly PageEntry[];
  selection: Selection;
}

export type ModelAction =
  | { type: 'query'; query: string }
  | { type: 'active'; id: string | null }
  | {
      type: 'push';
      command: Command;
      path: readonly string[];
      active: string | null;
    }
  | { type: 'pop' }
  /** The page stack was cut to `length` pages (a command on the path went away). */
  | { type: 'truncate'; length: number };

export function initialState(query = ''): ModelState {
  return { query, pages: [], selection: { activeId: null, moved: false } };
}

export function reduce(state: ModelState, action: ModelAction): ModelState {
  switch (action.type) {
    case 'query':
      // A new query: the first row is active again until the user moves.
      return { ...state, query: action.query, selection: { activeId: null, moved: false } };
    case 'active':
      return { ...state, selection: { activeId: action.id, moved: true } };
    case 'push':
      return {
        query: '',
        pages: [
          ...state.pages,
          {
            command: action.command,
            path: action.path,
            returnQuery: state.query,
            returnActive: action.active,
          },
        ],
        selection: { activeId: null, moved: false },
      };
    case 'pop': {
      const top = state.pages[state.pages.length - 1];
      if (!top) return state;
      return {
        query: top.returnQuery,
        pages: state.pages.slice(0, -1),
        // The parent item is highlighted again, as a choice of the user.
        selection: { activeId: top.returnActive, moved: top.returnActive !== null },
      };
    }
    case 'truncate': {
      const cut = state.pages[action.length];
      if (!cut || action.length < 0) return state;
      return {
        query: cut.returnQuery,
        pages: state.pages.slice(0, action.length),
        selection: { activeId: null, moved: false },
      };
    }
  }
}

/** Backspace on an empty input pops a sub-page (Esc closes the palette). */
export function shouldPopOnBackspace(state: ModelState): boolean {
  return state.query === '' && state.pages.length > 0;
}
