import { parseQueryKey } from '@wrapt/api-client/query';
import {
  useInfiniteQuery,
  useQuery,
  useQueryClient,
  type InfiniteData,
  type QueryClient,
} from '@tanstack/react-query';
import { useCallback, useEffect, useRef, useState } from 'react';
import { groupChainQuery, taskListQuery } from '../api';
import { pruneSnapshots, rebucket } from '../query/buckets';
import type { GroupedPage, GroupKey, TaskPage, TaskQueryRequest, TaskSummary } from '../types';

export function useTaskPage(request: TaskQueryRequest, enabled = true) {
  const client = useQueryClient();
  const signature = JSON.stringify(request);
  const [snapshot, setSnapshot] = useState<{ signature: string; page: TaskPage }>();
  const options = taskListQuery(request);
  const query = useQuery({
    ...options,
    enabled,
    queryFn: async (context) => {
      const page = await options.queryFn(context);
      setSnapshot({ signature, page });
      return page;
    },
  });
  useEffect(
    () =>
      onTaskRowsChange(client, () => {
        setSnapshot((previous) => {
          if (!previous || previous.signature !== signature) return previous;
          const [page] = pruneSnapshots(
            [previous.page],
            currentRefs(client, request, previous.page),
            request.group_by?.field,
          );
          return page && page !== previous.page ? { signature, page } : previous;
        });
      }),
    [client, request, signature],
  );
  return { query, snapshot: snapshot?.signature === signature ? snapshot.page : query.data };
}

export interface GroupPaging {
  more: boolean;
  loading: boolean;
  error: Error | null;
  load: () => void;
}
interface Chain extends GroupPaging {
  pages?: readonly TaskPage[];
  snapshots?: readonly TaskPage[];
}
const rowsOf = (page: TaskPage): TaskSummary[] =>
  'groups' in page ? page.groups.flatMap((g) => g.items) : page.items;

/** Server reads replace snapshots in queryFn; manual cache writes must purge retained rows. */
function onTaskRowsChange(client: QueryClient, changed: () => void) {
  return client.getQueryCache().subscribe((event) => {
    if (event.type !== 'updated' || event.action.type !== 'success' || !event.action.manual) return;
    const key = parseQueryKey(event.query.queryKey as readonly unknown[]);
    if (key?.module === 'tasks' && key.kind === 'list' && key.collection === 'tasks') changed();
  });
}

/** Read every current page directly, including chains whose observers have not rendered yet. */
function currentRefs(client: QueryClient, request: TaskQueryRequest, snapshot: TaskPage) {
  const page = client.getQueryData<TaskPage>(taskListQuery(request).queryKey);
  const keys = new Set<GroupKey>(
    [snapshot, ...(page ? [page] : [])].flatMap((part) =>
      'groups' in part ? part.groups.map((group) => group.key) : [null],
    ),
  );
  const rows = page ? [...rowsOf(page)] : [];
  for (const key of keys) {
    const chain = client.getQueryData<InfiniteData<TaskPage>>(
      groupChainQuery(request, key).queryKey,
    );
    if (chain) rows.push(...chain.pages.flatMap(rowsOf));
  }
  return new Set(rows.map((row) => row.key));
}
const grouped = (page: TaskPage): GroupedPage =>
  'groups' in page
    ? page
    : {
        groups: [
          {
            key: null,
            count: page.total ?? page.items.length,
            items: page.items,
            next_cursor: page.next_cursor,
          },
        ],
      };

/** Group chains replace their original first page and are discarded when the request changes. */
export function useTaskRows(
  request: TaskQueryRequest,
  page: TaskPage,
  snapshot: TaskPage,
  order: string,
  clock: { now: Date; zone: string },
) {
  const client = useQueryClient();
  const [expanded, setExpanded] = useState<readonly GroupKey[]>([]);
  const [chains, setChains] = useState<ReadonlyMap<GroupKey, Chain>>(new Map());
  const update = useCallback((key: GroupKey, chain: Chain) => {
    setChains((previous) => new Map(previous).set(key, chain));
  }, []);
  const snapshots = new Map<GroupKey, readonly GroupedPage[]>();
  const rows = [...rowsOf(page)];
  for (const [key, chain] of chains) {
    if (chain.pages) {
      snapshots.set(key, (chain.snapshots ?? chain.pages).map(grouped));
      rows.push(...chain.pages.flatMap(rowsOf));
    }
  }
  const current = currentRefs(client, request, snapshot);
  const buckets = rebucket({
    pages: [grouped(snapshot)],
    rows: rows.filter((row) => current.has(row.key)),
    group: request.group_by?.field ?? 'none',
    order,
    chains: snapshots,
    ...clock,
  });
  if (!request.group_by) {
    const bucket = buckets[0];
    if (bucket && !('groups' in page) && page.total === undefined)
      bucket.count = bucket.items.length;
  }
  const paging = (key: GroupKey): GroupPaging => {
    const chain = chains.get(key);
    if (chain) return chain;
    const cursor =
      'groups' in page ? page.groups.find((g) => g.key === key)?.next_cursor : page.next_cursor;
    return {
      more: Boolean(cursor),
      loading: expanded.includes(key),
      error: null,
      load: () => {
        setExpanded((old) => (old.includes(key) ? old : [...old, key]));
      },
    };
  };
  return {
    buckets,
    paging,
    observers: expanded.map((key) => (
      <GroupChain key={JSON.stringify(key)} request={request} groupKey={key} update={update} />
    )),
  };
}

function GroupChain({
  request,
  groupKey,
  update,
}: {
  request: TaskQueryRequest;
  groupKey: GroupKey;
  update: (key: GroupKey, chain: Chain) => void;
}) {
  const client = useQueryClient();
  // Flat lists use a single synthetic status group. The same factory keeps one coherent chain.
  const options = groupChainQuery(request, groupKey);
  const [snapshots, setSnapshots] = useState<ReadonlyMap<string | null, TaskPage>>(new Map());
  const chain = useInfiniteQuery({
    ...options,
    queryFn: async (context) => {
      const page = await options.queryFn(context);
      setSnapshots((previous) =>
        new Map(context.pageParam === null ? [] : previous).set(context.pageParam, page),
      );
      return page;
    },
  });
  const started = useRef(false);
  const { data, fetchNextPage, isFetching, hasNextPage, error } = chain;
  useEffect(
    () =>
      onTaskRowsChange(client, () => {
        setSnapshots((previous) => {
          const pages = [...previous.values()];
          const first = pages[0];
          if (!first) return previous;
          const kept = pruneSnapshots(
            pages,
            currentRefs(client, request, first),
            request.group_by?.field,
          );
          return kept === pages
            ? previous
            : new Map([...previous].map(([cursor, page], index) => [cursor, kept[index] ?? page]));
        });
      }),
    [client, request],
  );
  useEffect(() => {
    if (!started.current && data && !isFetching) {
      started.current = true;
      if (data.pages.length === 1 && hasNextPage) void fetchNextPage();
    }
  }, [data, isFetching, hasNextPage, fetchNextPage]);
  useEffect(() => {
    update(groupKey, {
      ...(data
        ? {
            pages: data.pages,
            snapshots: data.pages.map((page, i) => {
              const cursor = data.pageParams[i];
              return snapshots.get(typeof cursor === 'string' ? cursor : null) ?? page;
            }),
          }
        : {}),
      more: hasNextPage,
      loading: isFetching,
      error,
      load: () => {
        void fetchNextPage();
      },
    });
  }, [data, snapshots, groupKey, update, hasNextPage, isFetching, error, fetchNextPage]);
  return null;
}
