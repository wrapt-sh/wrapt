import { QueryObserver, useQueryClient, type QueryClient } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { entityQuery } from '@/shell/sdk';
import type { BoardUi } from '../board-ui';
import { setCardFaceResolver } from '../find/card-face';
import { useStoreChange } from '../store-hooks';
import { cardRef } from './card-display';
import { cacheCardFace } from './ref-face';

const STALE_MS = 30_000;

interface Watch {
  currentQuery: () => unknown;
  off: () => void;
}

/** The refs of the Wrapt cards of the board that have an entity query. */
function boardRefs(ui: BoardUi): Set<string> {
  const refs = new Set<string>();
  for (const item of ui.session.store.sortedItems()) {
    if (item.t !== 'ref_card') continue;
    const ref = cardRef(item);
    if (ref !== '') refs.add(ref);
  }
  return refs;
}

/** Observes the entity of every referenced card and lets go of the ones no card refers to. */
function syncObservers(queryClient: QueryClient, ui: BoardUi, watching: Map<string, Watch>): void {
  const wanted = boardRefs(ui);
  for (const [ref, watch] of watching) {
    if (wanted.has(ref)) continue;
    watch.off();
    watching.delete(ref);
  }
  for (const ref of wanted) {
    if (watching.has(ref)) continue;
    const options = entityQuery(ref);
    if (options === undefined) continue;
    // The options come from the module's ref spec; only the freshness is added.
    const queryKey = options.queryKey;
    if (queryKey === undefined) continue;
    const observer = new QueryObserver(queryClient, { ...options, queryKey, staleTime: STALE_MS });
    watching.set(ref, {
      currentQuery: () => observer.getCurrentQuery(),
      off: observer.subscribe(() => undefined),
    });
  }
}

/**
 * Connects the Wrapt cards of the open board to the rest of the board (BD4 T4):
 *  - installs the card face resolver that find and the PNG export read (`setCardFaceResolver`),
 *    which answers from the entity queries and so is permission-aware;
 *  - observes the entity of every Wrapt card on the board, so a card that is off screen or drawn
 *    on the canvas (not mounted) still has an active query: the realtime bridge subscribes to it,
 *    and an edit or a revocation reaches find, the canvas mode view and the PNG export;
 *  - observes a fresh query when the cache drops one (an ACL quarantine) and installs the
 *    resolver again whenever an entity query changes, so open views follow.
 * Draws nothing.
 */
export function RefFaces({ ui }: { ui: BoardUi }) {
  const queryClient = useQueryClient();
  const store = ui.session.store;
  const tick = useStoreChange(store, 'doc');
  const [watching] = useState(() => new Map<string, Watch>());

  useEffect(() => {
    let off = setCardFaceResolver(cacheCardFace(queryClient));
    const unsubscribe = queryClient.getQueryCache().subscribe((event) => {
      const key: unknown = event.query.queryKey;
      if (!Array.isArray(key) || key[1] !== 'entity') return;
      if (event.type === 'removed') {
        for (const [ref, watch] of watching) {
          if (watch.currentQuery() !== event.query) continue;
          watch.off();
          watching.delete(ref);
        }
        syncObservers(queryClient, ui, watching);
      } else if (event.type !== 'updated') {
        return;
      }
      off();
      off = setCardFaceResolver(cacheCardFace(queryClient));
    });
    return () => {
      unsubscribe();
      off();
      for (const watch of watching.values()) watch.off();
      watching.clear();
    };
  }, [queryClient, ui, watching]);

  useEffect(() => {
    syncObservers(queryClient, ui, watching);
    // `tick` stands for "the document changed".
  }, [queryClient, ui, watching, tick]);

  return null;
}
