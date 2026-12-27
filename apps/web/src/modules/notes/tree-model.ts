import type { PageNode, SharedNode, Space, SpaceKind, TreeNode } from './types';

/*
 * The tree as data (WK2b D7; sections: plan notes-sidebar-library D2). Three sections at level 1:
 * Teamspaces, which holds the workspace spaces and then the restricted ones in the server's order,
 * Shared, the single pages that a share gives or that the person shared (NTS-FR-91), and the private
 * space, which is a section of its own. Pages nest by `parent` in `rank` order. The module renders
 * the flattened visible rows. `aria-level`, `aria-setsize` and `aria-posinset` come from here, never
 * from the window the virtualiser renders, so a screen reader hears the true position in a long
 * tree.
 */

const KIND_ORDER: Record<SpaceKind, number> = { workspace: 0, restricted: 1, private: 2 };

/** Workspace spaces, then restricted ones, then the private space; the server's order within. */
export function sortSpaces(spaces: readonly Space[]): Space[] {
  return spaces
    .map((space, index) => ({ space, index }))
    .sort((a, b) => KIND_ORDER[a.space.kind] - KIND_ORDER[b.space.kind] || a.index - b.index)
    .map((entry) => entry.space);
}

/** What the tree knows about a list of pages: one space's, or the shared ones. */
export type Pages<N> =
  { state: 'loading' } | { state: 'error' } | { state: 'ready'; nodes: readonly N[] };
export type SpacePages = Pages<TreeNode>;
export type SharedPages = Pages<SharedNode>;

export const spaceRowId = (spaceId: string): string => `space:${spaceId}`;

/** The rows of the Teamspaces and the Shared section. */
export const TEAMSPACES_ID = 'section:teamspaces';
export const SHARED_ID = 'section:shared';

/** A teamspace is what the interface calls a workspace or a restricted space (NTS-FR-06). */
export const isTeamspace = (space: Pick<Space, 'kind'>): boolean => space.kind !== 'private';

type Expansion = ReadonlyMap<string, boolean>;

/** Sections and spaces are open until they are closed; pages are closed until they are opened. */
const isOpen = (expansion: Expansion, id: string): boolean => expansion.get(id) ?? true;

/** Whether the tree shows the pages of `space`: it is open, and so is its section. */
export const showsPages = (space: Pick<Space, 'id' | 'kind'>, expansion: Expansion): boolean =>
  isOpen(expansion, spaceRowId(space.id)) &&
  (!isTeamspace(space) || isOpen(expansion, TEAMSPACES_ID));

/** The rows to open so that the pages of `space` show. */
export const spacePath = (space: Pick<Space, 'id' | 'kind'>): string[] =>
  isTeamspace(space) ? [TEAMSPACES_ID, spaceRowId(space.id)] : [spaceRowId(space.id)];

interface RowBase {
  /** The DOM id suffix and the key of expansion state: `section:<name>`, `space:<id>`, a page key, `status:<id>`. */
  id: string;
  level: number;
  setSize: number;
  posInSet: number;
  parentId: string | null;
}

/** The heading of Teamspaces or of Shared. */
export interface SectionRow extends RowBase {
  kind: 'section';
  title: string;
  expandable: true;
  expanded: boolean;
}

export interface SpaceRow extends RowBase {
  kind: 'space';
  spaceId: string;
  space: Space;
  expandable: boolean;
  expanded: boolean;
}

export interface PageRow extends RowBase {
  kind: 'page';
  spaceId: string;
  node: PageNode;
  expandable: boolean;
  expanded: boolean;
  /** The previous and next sibling's key, for Move up and Move down. */
  prevKey: string | null;
  nextKey: string | null;
}

/** "No pages", "Loading pages…" or the failure line of a space, or "No teamspaces"; never focusable. */
export interface StatusRow extends RowBase {
  kind: 'status';
  text: string;
}

export type TreeRow = SectionRow | SpaceRow | PageRow | StatusRow;
/** The rows that can take the roving focus. */
export type ItemRow = Exclude<TreeRow, StatusRow>;

/** A row drawn as a section's heading: Teamspaces, Shared and the private space. */
export const isHeading = (row: TreeRow): boolean =>
  row.kind === 'section' || (row.kind === 'space' && !isTeamspace(row.space));

type Linked = Pick<PageNode, 'key' | 'parent' | 'rank'>;
const byRank = (a: Linked, b: Linked): number =>
  a.rank < b.rank ? -1 : a.rank > b.rank ? 1 : a.key < b.key ? -1 : a.key > b.key ? 1 : 0;

/** The children of each page key (`''` for the top of the list), each list in rank order. */
export function childrenByParent<N extends Linked>(nodes: readonly N[]): Map<string, N[]> {
  const known = new Set(nodes.map((n) => n.key));
  const map = new Map<string, N[]>();
  for (const node of nodes) {
    // A page whose parent is not in the list (a parent in the trash) is shown at the top.
    const parent = node.parent !== null && known.has(node.parent) ? node.parent : '';
    const list = map.get(parent);
    if (list) list.push(node);
    else map.set(parent, [node]);
  }
  for (const list of map.values()) list.sort(byRank);
  return map;
}

/**
 * The shared pages by parent. Those at the top come from different places, so their ranks say
 * nothing about each other: the one shared last is first.
 */
export function sharedByParent(nodes: readonly SharedNode[]): Map<string, SharedNode[]> {
  const children = childrenByParent(nodes);
  const at = (node: SharedNode): string => node.share?.at ?? '';
  children.get('')?.sort((a, b) => (at(a) < at(b) ? 1 : at(a) > at(b) ? -1 : byRank(a, b)));
  return children;
}

/**
 * The pages to show under Shared. A page of a space that now gives the person a role is in that
 * space's tree: the two lists are read separately and must not show it twice.
 */
export const sharedNodes = (
  shared: SharedPages,
  spaces: readonly Pick<Space, 'id'>[],
): readonly SharedNode[] =>
  shared.state === 'ready'
    ? shared.nodes.filter((n) => n.mine || !spaces.some((space) => space.id === n.space_id))
    : [];

/** The pages of the private space that only its owner can open: none that is shared, or under one. */
export function onlyMine(
  nodes: readonly TreeNode[],
  shared: readonly Pick<SharedNode, 'key'>[] = [],
): TreeNode[] {
  const listed = new Set(shared.map((n) => n.key));
  const out = new Set<string>();
  for (const node of nodes) {
    if (!out.has(node.key) && (node.shared || listed.has(node.key)))
      for (const key of subtreeKeys(nodes, node.key)) out.add(key);
  }
  return nodes.filter((n) => !out.has(n.key));
}

/** The text of a list of pages that cannot be shown yet, or that is empty. */
export const pagesStatus = (data: Pages<unknown>, none = 'No pages'): string =>
  data.state === 'loading'
    ? 'Loading pages…'
    : data.state === 'error'
      ? 'Could not load the pages'
      : none;

export interface BuildInput {
  spaces: readonly Space[];
  pages: ReadonlyMap<string, SpacePages>;
  shared: SharedPages;
  /** Explicit expansion by row id; sections and spaces default to expanded, pages to collapsed. */
  expansion: Expansion;
}

export function buildRows({ spaces, pages, shared, expansion }: BuildInput): TreeRow[] {
  const given = sharedNodes(shared, spaces);
  // Someone who sees no space (a guest) has no sections either, but may hold a shared page.
  if (spaces.length === 0 && given.length === 0) return [];
  const rows: TreeRow[] = [];
  const ordered = sortSpaces(spaces);
  const teamspaces = ordered.filter(isTeamspace);
  const own = ordered.filter((space) => !isTeamspace(space));
  const firstSection = spaces.length > 0 ? 1 : 0;
  const sections = firstSection + 1 + own.length;

  const addStatus = (id: string, text: string, level: number, parentId: string): void => {
    rows.push({ kind: 'status', id, text, level, setSize: 1, posInSet: 1, parentId });
  };
  const addPages = <N extends PageNode>(
    children: ReadonlyMap<string, readonly N[]>,
    parentId: string,
    level: number,
    spaceOf: (node: N) => string,
    /** Whether the pages at the top have an order of their own; under Shared they have not. */
    ranked: boolean,
  ): void => {
    const walk = (parentKey: string, parent: string, at: number): void => {
      const list = children.get(parentKey) ?? [];
      const siblings = ranked || parentKey !== '' ? list : [];
      list.forEach((node, index) => {
        const kids = children.get(node.key) ?? [];
        const open = kids.length > 0 && (expansion.get(node.key) ?? false);
        rows.push({
          kind: 'page',
          id: node.key,
          spaceId: spaceOf(node),
          node,
          level: at,
          setSize: list.length,
          posInSet: index + 1,
          parentId: parent,
          expandable: kids.length > 0,
          expanded: open,
          prevKey: siblings[index - 1]?.key ?? null,
          nextKey: siblings[index + 1]?.key ?? null,
        });
        if (open) walk(node.key, node.key, at + 1);
      });
    };
    walk('', parentId, level);
  };

  const addSpace = (
    space: Space,
    at: Pick<RowBase, 'level' | 'setSize' | 'posInSet' | 'parentId'>,
  ): void => {
    const id = spaceRowId(space.id);
    const expanded = isOpen(expansion, id);
    rows.push({ kind: 'space', id, spaceId: space.id, space, ...at, expandable: true, expanded });
    if (!expanded) return;
    const data = pages.get(space.id) ?? { state: 'loading' };
    const nodes =
      data.state !== 'ready' ? [] : isTeamspace(space) ? data.nodes : onlyMine(data.nodes, given);
    if (nodes.length === 0) {
      addStatus(`status:${space.id}`, pagesStatus(data), at.level + 1, id);
      return;
    }
    addPages(childrenByParent(nodes), id, at.level + 1, () => space.id, true);
  };
  const addSection = (id: string, title: string, posInSet: number): boolean => {
    const expanded = isOpen(expansion, id);
    const at = { level: 1, setSize: sections, posInSet, parentId: null };
    rows.push({ kind: 'section', id, title, ...at, expandable: true, expanded });
    return expanded;
  };

  if (firstSection > 0 && addSection(TEAMSPACES_ID, 'Teamspaces', 1)) {
    teamspaces.forEach((space, index) => {
      addSpace(space, {
        level: 2,
        setSize: teamspaces.length,
        posInSet: index + 1,
        parentId: TEAMSPACES_ID,
      });
    });
    if (teamspaces.length === 0) {
      addStatus('status:teamspaces', 'No teamspaces', 2, TEAMSPACES_ID);
    }
  }
  if (addSection(SHARED_ID, 'Shared', firstSection + 1)) {
    if (given.length > 0) {
      addPages(sharedByParent(given), SHARED_ID, 2, (node) => node.space_id, false);
    } else addStatus('status:shared', pagesStatus(shared, 'No shared pages'), 2, SHARED_ID);
  }
  own.forEach((space, index) => {
    const posInSet = firstSection + 2 + index;
    addSpace(space, { level: 1, setSize: sections, posInSet, parentId: null });
  });
  return rows;
}

/**
 * The rows to open so that the page `key` shows, under Shared or in its space's tree; null while the
 * lists that are loaded do not hold it.
 */
export function revealPath(
  { spaces, pages, shared }: Omit<BuildInput, 'expansion'>,
  key: string,
): string[] | null {
  const given = sharedNodes(shared, spaces);
  if (given.some((n) => n.key === key)) return [SHARED_ID, ...ancestorKeys(given, key)];
  for (const space of spaces) {
    const data = pages.get(space.id);
    if (data?.state !== 'ready') continue;
    const nodes = isTeamspace(space) ? data.nodes : onlyMine(data.nodes, given);
    if (nodes.some((n) => n.key === key)) return [...spacePath(space), ...ancestorKeys(nodes, key)];
  }
  return null;
}

/** The keys of the page's ancestors, nearest last, within one list of pages. */
export function ancestorKeys(nodes: readonly Linked[], key: string): string[] {
  const byKey = new Map(nodes.map((n) => [n.key, n]));
  const chain: string[] = [];
  let at = byKey.get(key)?.parent ?? null;
  for (let guard = 0; at !== null && guard < 200; guard++) {
    const node = byKey.get(at);
    if (!node) break;
    chain.unshift(node.key);
    at = node.parent;
  }
  return chain;
}

/** Whether a row can take the roving focus (status lines cannot). */
export const isNavigable = (row: TreeRow): row is ItemRow => row.kind !== 'status';

/** The keys of the page and every descendant (the Move dialog disables them). */
export function subtreeKeys(nodes: readonly Linked[], key: string): Set<string> {
  const children = childrenByParent(nodes);
  const out = new Set<string>();
  const walk = (k: string): void => {
    if (out.has(k)) return;
    out.add(k);
    for (const child of children.get(k) ?? []) walk(child.key);
  };
  walk(key);
  return out;
}
