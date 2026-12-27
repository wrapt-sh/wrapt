import { useQueries } from '@tanstack/react-query';
import { useMemo, useState } from 'react';
import { useProjectSlug } from '@/shell/sdk';
import { actionItemsQuery } from '../requests';
import type { ActionItemFilters } from '../types';

/**
 * The action items across meetings, a page at a time (the caller asks for more). New filters start
 * from the first page.
 */
export function useActionItems(filters: ActionItemFilters) {
  const project = useProjectSlug();
  const signature = JSON.stringify({ ...filters, project });
  const [cursors, setCursors] = useState<{ signature: string; list: string[] }>({
    signature,
    list: [],
  });
  // Adjusted while rendering (not in an effect): React renders again straight away.
  if (cursors.signature !== signature) setCursors({ signature, list: [] });
  const list = cursors.signature === signature ? cursors.list : [];
  const pages = useQueries({
    queries: [undefined, ...list].map((cursor) => actionItemsQuery(filters, cursor, project)),
  });
  const items = useMemo(() => pages.flatMap((p) => p.data?.items ?? []), [pages]);
  const first = pages[0];
  const nextCursor = pages.at(-1)?.data?.next_cursor ?? null;
  return {
    items,
    status: first?.isError ? 'error' : first?.data ? 'success' : 'pending',
    hasMore: nextCursor !== null,
    more: () => {
      if (nextCursor !== null) setCursors({ signature, list: [...list, nextCursor] });
    },
    refetch: () => {
      void first?.refetch();
    },
  } as const;
}
