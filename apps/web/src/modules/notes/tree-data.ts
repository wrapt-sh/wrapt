import { useQueries, useQuery, type UseQueryResult } from '@tanstack/react-query';
import { useMemo } from 'react';
import { sharedQuery, spacesQuery, treeQuery } from './requests';
import { SHARED_ID, showsPages, type SharedPages, type SpacePages } from './tree-model';
import { useTreeUi } from './tree-state';
import type { SharedList, Space, TreeList } from './types';

const NO_SPACES: readonly Space[] = [];

interface TreeState {
  status: UseQueryResult['status'];
  nodes: TreeList['items'] | undefined;
}

/** Keeps the combined result stable between renders while no space's pages changed. */
const combineTrees = (results: UseQueryResult<TreeList>[]): TreeState[] =>
  results.map((r) => ({ status: r.status, nodes: r.data?.items }));

/**
 * The spaces the caller sees and each space's pages (a list query in collection `notes`, so a
 * realtime change refetches them). Shared by the tree and the dialogs that choose a place.
 *
 * Only the trees of expanded spaces are fetched (PF-20); a collapsed space keeps whatever is
 * cached and reports `loading` otherwise. A dialog that needs every space passes `all`; a screen
 * that opens spaces of its own (the Library) says which with `shows`.
 */
export function useSpacePages(options: { all?: boolean; shows?: (space: Space) => boolean } = {}): {
  spaces: readonly Space[];
  pages: ReadonlyMap<string, SpacePages>;
  spacesStatus: UseQueryResult['status'];
} {
  const spacesQ = useQuery(spacesQuery());
  const spaces = spacesQ.data?.items ?? NO_SPACES;
  const { ui } = useTreeUi();
  const all = options.all === true;
  const shows = options.shows ?? ((space: Space) => showsPages(space, ui.expansion));
  const trees = useQueries({
    queries: spaces.map((space) => ({
      ...treeQuery(space.id),
      enabled: all || shows(space),
    })),
    combine: combineTrees,
  });
  const pages = useMemo(() => {
    const map = new Map<string, SpacePages>();
    spaces.forEach((space, index) => {
      const tree = trees[index];
      if (tree?.nodes) map.set(space.id, { state: 'ready', nodes: tree.nodes });
      else map.set(space.id, { state: tree?.status === 'error' ? 'error' : 'loading' });
    });
    return map;
  }, [spaces, trees]);
  return { spaces, pages, spacesStatus: spacesQ.status };
}

/**
 * The shared pages (NTS-FR-91), read while their section of the tree is open; a screen that shows
 * them itself (the Library) passes `shows`.
 */
export function useSharedPages(options: { shows?: boolean } = {}): {
  shared: SharedPages;
  query: UseQueryResult<SharedList>;
} {
  const { ui } = useTreeUi();
  const enabled = options.shows ?? ui.expansion.get(SHARED_ID) ?? true;
  const query = useQuery({ ...sharedQuery(), enabled });
  const nodes = query.data?.pages;
  const failed = query.isError;
  const shared = useMemo<SharedPages>(
    () => (nodes ? { state: 'ready', nodes } : failed ? { state: 'error' } : { state: 'loading' }),
    [nodes, failed],
  );
  return { shared, query };
}
