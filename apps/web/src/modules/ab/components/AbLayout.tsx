import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link, useNavigate } from '@tanstack/react-router';
import { Plus } from 'lucide-react';
import { useCallback, useRef, type ReactNode } from 'react';
import { useRouter } from '@tanstack/react-router';
import { ViewBarSlot, useFillViewport, useShortcut, useShortcutScope } from '@/shell/sdk';
import { experimentQuery } from '../api';
import { useExperimentList } from '../hooks/useExperimentList';
import { abSubtitle, effectiveTab, neighbour, rowKeys } from '../list-model';
import type { AbSearch } from '../search-params';
import { TABS, type Tab } from '../types';
import { AbList } from './AbList';
import { NewTestDialog } from './dialogs';

const TAB_LABEL: Record<Tab, string> = {
  running: 'Running',
  drafts: 'Drafts',
  past: 'Past',
  all: 'All',
};

export const TAB_CLASS =
  'inline-flex h-6.5 cursor-pointer items-center rounded-sm border border-transparent px-2.5 text-md font-medium whitespace-nowrap text-fg-2 hover:bg-hover hover:text-fg aria-[current=page]:border-line-2 aria-[current=page]:bg-surface aria-[current=page]:text-fg aria-[current=page]:shadow-sm';

/**
 * The A/B frame (mockup `vExperiments`, `.split`): the Running, Drafts, Past and All tabs with
 * their counts in the view bar, the sub line and the *New test* button at its end, the list in a
 * column of 280 to 340 px and the detail beside it. `j` and `k` move the selection, `c` opens the
 * New A/B test modal (also `?new=1`).
 */
export function AbLayout({
  currentKey,
  search,
  children,
}: {
  currentKey?: string | undefined;
  search: AbSearch;
  children: ReactNode;
}) {
  const frame = useRef<HTMLDivElement>(null);
  useFillViewport(frame, '--ab-h');
  const navigate = useNavigate();
  const router = useRouter();
  // The open test's own read says which tab holds it; the list below is only one page of a tab.
  const open = useQuery({
    ...experimentQuery(currentKey ?? ''),
    enabled: currentKey !== undefined,
  });
  const tab = effectiveTab(search.tab, open.data?.status);
  const list = useExperimentList(tab);
  const rows = list.rows;
  const keys = rowKeys(rows);

  const patch = useCallback(
    (next: Partial<AbSearch>) => {
      void router.navigate({
        to: '.',
        search: (previous: Record<string, unknown>) => {
          const merged: Record<string, unknown> = { ...previous, ...next };
          for (const [k, v] of Object.entries(merged))
            if (v === undefined) Reflect.deleteProperty(merged, k);
          return merged;
        },
        replace: true,
      } as never);
    },
    [router],
  );

  useShortcutScope('list:ab');
  const move = (step: 1 | -1): void => {
    const next = neighbour(keys, currentKey, step);
    if (next !== undefined && next !== currentKey) {
      void navigate({
        to: '/ab/$ref',
        params: { ref: next },
        search: search.tab ? { tab: search.tab } : {},
      });
    }
  };
  useShortcut({
    id: 'ab.next',
    keys: 'j',
    scope: 'list:ab',
    group: 'A/B tests',
    label: 'Next test',
    run: () => {
      move(1);
    },
  });
  useShortcut({
    id: 'ab.previous',
    keys: 'k',
    scope: 'list:ab',
    group: 'A/B tests',
    label: 'Previous test',
    run: () => {
      move(-1);
    },
  });
  const openNew = (): void => {
    patch({ new: 1 });
  };
  useShortcut({
    id: 'ab.new',
    keys: 'c',
    scope: 'list:ab',
    group: 'A/B tests',
    label: 'New A/B test',
    run: openNew,
  });

  return (
    <div
      ref={frame}
      className="grid min-h-0 grid-cols-1 min-[860px]:h-(--ab-h) min-[860px]:grid-cols-[minmax(280px,340px)_minmax(0,1fr)]"
    >
      <ViewBarSlot placement="tabs">
        <nav aria-label="A/B test tabs" className="flex items-center gap-1 py-1">
          {TABS.map((id) => (
            <button
              key={id}
              type="button"
              className={TAB_CLASS}
              aria-current={tab === id ? 'page' : undefined}
              onClick={() => {
                // Running is kept explicit: a missing tab reads as All while a draft or past test is open.
                patch({ tab: id });
              }}
            >
              {TAB_LABEL[id]}
              {id !== 'all' && list.counts[id] !== undefined ? (
                <span className="ml-1.5 font-mono text-xs text-fg-3">{list.counts[id]}</span>
              ) : null}
            </button>
          ))}
          <Link to="/ab/flags" className={TAB_CLASS}>
            Flags
          </Link>
        </nav>
      </ViewBarSlot>
      <ViewBarSlot placement="end">
        <p className="min-w-0 max-w-[50vw] truncate text-sm text-fg-3 max-[1120px]:hidden">
          {list.counts.running === undefined ? '' : abSubtitle(list.counts.running)}
        </p>
        <Button variant="primary" onClick={openNew}>
          <Icon icon={Plus} size={14} />
          New test
        </Button>
      </ViewBarSlot>
      <AbList
        rows={rows}
        currentKey={currentKey}
        search={search}
        status={list.status}
        onRetry={list.refetch}
        hasMore={list.hasNextPage}
        loadingMore={list.isFetchingNextPage}
        onLoadMore={list.loadMore}
      />
      <div className="min-h-0 min-w-0 overflow-y-auto">{children}</div>
      {search.new === 1 ? (
        <NewTestDialog
          originTask={search.task}
          initialTitle={search.title}
          onClose={() => {
            patch({ new: undefined, task: undefined, title: undefined });
          }}
        />
      ) : null}
    </div>
  );
}
