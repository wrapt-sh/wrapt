import { useQuery } from '@tanstack/react-query';
import { useMemo } from 'react';
import { useCurrentProject } from '@/shell/sdk';
import { groupLoops, type LoopGroup } from '../list-model';
import { loopListQuery } from '../requests';
import type { LoopListItem } from '../types';

export interface LoopListState {
  status: 'pending' | 'error' | 'success';
  items: LoopListItem[];
  groups: LoopGroup[];
  /** The total the server counted, when more than the page was loaded. */
  total: number | undefined;
  refetch: () => void;
}

/** The list of loops (`collection:loops`) with its groups. */
export function useLoopList(): LoopListState {
  const query = useQuery(loopListQuery(useCurrentProject()?.slug));
  const items = query.data?.items;
  const groups = useMemo(() => groupLoops(items ?? []), [items]);
  const total = query.data?.total;
  return {
    status: query.status,
    items: items ?? [],
    groups,
    total: total !== undefined && total > (items?.length ?? 0) ? total : undefined,
    refetch: () => {
      void query.refetch();
    },
  };
}
