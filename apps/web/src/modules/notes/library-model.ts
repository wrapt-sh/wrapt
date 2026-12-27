import { z } from 'zod';
import { childrenByParent, pagesStatus, sharedByParent, type SpacePages } from './tree-model';
import type { PageNode, SharedNode, Space, TreeNode } from './types';

/*
 * The Library's tables as data (NTS-FR-07; plan notes-sidebar-library D6): the flattened rows of a
 * teamspace table, of the shared pages and of the person's private ones, with what is open and with a
 * search.
 */

export const LIBRARY_TABS = ['teamspaces', 'recents', 'shared', 'private'] as const;
export type LibraryTab = (typeof LIBRARY_TABS)[number];
export const TAB_LABEL: Record<LibraryTab, string> = {
  teamspaces: 'Teamspaces',
  recents: 'Recents',
  shared: 'Shared',
  private: 'Private',
};

/** `/notes/library?tab=`: Teamspaces is the default and stays out of the URL (ADR-0026). */
export const librarySearchSchema = z.object({
  tab: z.enum(LIBRARY_TABS).exclude(['teamspaces']).optional().catch(undefined),
});

export interface LibrarySpaceRow {
  kind: 'space';
  id: string;
  space: Space;
  open: boolean;
}
export interface LibraryPageRow<N extends PageNode = PageNode> {
  kind: 'page';
  id: string;
  node: N;
  /** Steps of indent: 0 at the top of Shared and Private, 1 directly under a teamspace. */
  level: number;
  expandable: boolean;
  open: boolean;
  /** The titles above a page found by the search; null outside a search and at the top level. */
  path: string | null;
}
/** A line in place of pages: they are loading, could not be loaded, or there are none. */
export interface LibraryStatusRow {
  kind: 'status';
  id: string;
  text: string;
  level: number;
  /** The teamspace whose pages could not be loaded: the line offers Retry. */
  failed: Space | null;
}
export type LibraryRow = LibrarySpaceRow | LibraryPageRow | LibraryStatusRow;

export const matches = (title: string, q: string): boolean =>
  title.toLowerCase().includes(q.trim().toLowerCase());

const statusRow = (space: Space, data: SpacePages): LibraryStatusRow => ({
  kind: 'status',
  id: `status:${space.id}`,
  text: pagesStatus(data),
  level: 1,
  failed: data.state === 'error' ? space : null,
});

/** A list of pages by parent: the open part of its tree, or, with a search, what matches in order. */
function pageRows<N extends PageNode>(
  children: ReadonlyMap<string, readonly N[]>,
  level: number,
  open: ReadonlySet<string>,
  q: string,
): LibraryPageRow<N>[] {
  const rows: LibraryPageRow<N>[] = [];
  const walk = (parentKey: string, depth: number, above: readonly string[]): void => {
    for (const node of children.get(parentKey) ?? []) {
      const expandable = (children.get(node.key) ?? []).length > 0;
      const isOpen = expandable && open.has(node.key);
      if (q === '') {
        rows.push({
          kind: 'page',
          id: node.key,
          node,
          level: depth,
          expandable,
          open: isOpen,
          path: null,
        });
        if (isOpen) walk(node.key, depth + 1, above);
        continue;
      }
      if (matches(node.title, q)) {
        const path = above.length > 0 ? above.join(' / ') : null;
        rows.push({
          kind: 'page',
          id: node.key,
          node,
          level,
          expandable: false,
          open: false,
          path,
        });
      }
      walk(node.key, depth, [...above, node.title]);
    }
  };
  walk('', level, []);
  return rows;
}

/**
 * The Teamspaces table. A search keeps each teamspace that matches by name or holds a page that
 * does, open on its matches; one whose pages are not known says so instead of hiding.
 */
export function teamspaceRows(input: {
  teamspaces: readonly Space[];
  pages: ReadonlyMap<string, SpacePages>;
  open: ReadonlySet<string>;
  q: string;
}): LibraryRow[] {
  const q = input.q.trim();
  return input.teamspaces.flatMap((space): LibraryRow[] => {
    const data = input.pages.get(space.id) ?? { state: 'loading' };
    const head = { kind: 'space', id: space.id, space } as const;
    if (q === '') {
      if (!input.open.has(space.id)) return [{ ...head, open: false }];
      const rows =
        data.state === 'ready' ? pageRows(childrenByParent(data.nodes), 1, input.open, '') : [];
      return [{ ...head, open: true }, ...(rows.length > 0 ? rows : [statusRow(space, data)])];
    }
    if (data.state !== 'ready') return [{ ...head, open: true }, statusRow(space, data)];
    const found = pageRows(childrenByParent(data.nodes), 1, input.open, q);
    if (found.length === 0 && !matches(space.name, q)) return [];
    return [{ ...head, open: found.length > 0 }, ...found];
  });
}

/** The Shared table: the pages shared with the person and by her, the one shared last first. */
export function sharedRows(input: {
  nodes: readonly SharedNode[];
  open: ReadonlySet<string>;
  q: string;
}): LibraryPageRow<SharedNode>[] {
  return pageRows(sharedByParent(input.nodes), 0, input.open, input.q.trim());
}

/** The Private table: the person's own pages at the top level. */
export function privateRows(input: {
  nodes: readonly TreeNode[];
  open: ReadonlySet<string>;
  q: string;
}): LibraryPageRow[] {
  return pageRows(childrenByParent(input.nodes), 0, input.open, input.q.trim());
}
