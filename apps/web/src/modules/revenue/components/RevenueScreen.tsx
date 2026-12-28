import { useQuery } from '@tanstack/react-query';
import { useEffect, useRef, useState } from 'react';
import {
  ViewBarSlot,
  useAwaitsAdminSetup,
  useCurrentUser,
  useShortcut,
  useShortcutScope,
  type ShortcutBinding,
} from '@/shell/sdk';
import { connectedQuery, refreshReports, statusQuery, summaryQuery } from '../api';
import { effectiveSource, nextSource, sourcesCombine, subtitle } from '../format';
import { useSearchPatch } from '../hooks/useRevenueSearch';
import type { RevenueSearch } from '../search-params';
import { TABS, TAB_LABEL, type Tab } from '../types';
import { CashFlowTab } from './CashFlowTab';
import { ChecksBadge } from './ChecksBadge';
import { ChurnTab } from './ChurnTab';
import { CohortsTab } from './CohortsTab';
import { CustomersTab } from './CustomersTab';
import { MeteredTab } from './MeteredTab';
import { MoreMenu } from './MoreMenu';
import { MovementsTab } from './MovementsTab';
import { OverviewTab } from './OverviewTab';
import { SegmentsTab } from './SegmentsTab';
import { SourceSwitcher } from './SourceSwitcher';
import { AwaitsSetup, BackfillProgress, ConnectStripe, RevenueHidden } from './States';

const TAB_CLASS =
  'inline-flex h-6.5 cursor-pointer items-center rounded-sm border border-transparent px-2.5 text-md font-medium whitespace-nowrap text-fg-2 hover:bg-hover hover:text-fg aria-[current=page]:border-line-2 aria-[current=page]:bg-surface aria-[current=page]:text-fg aria-[current=page]:shadow-sm';

const BODY: Record<Tab, (props: { source: string; search: RevenueSearch }) => React.JSX.Element> = {
  overview: OverviewTab,
  movements: MovementsTab,
  cohorts: CohortsTab,
  customers: CustomersTab,
  cash: CashFlowTab,
  churn: ChurnTab,
  metered: MeteredTab,
  segments: SegmentsTab,
};

/** Whether the error is the server's refusal for a user without the revenue data class. */
const refused = (error: unknown): boolean =>
  typeof error === 'object' && error !== null && 'status' in error && error.status === 403;

/** "Now" for the badge's 60-minute rule; it ticks every 30 s so a build going stale turns it yellow. */
function useNow(): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => {
      setNow(Date.now());
    }, 30_000);
    return () => {
      clearInterval(timer);
    };
  }, []);
  return now;
}

/**
 * The Revenue frame (mockup `vRevenue`, DT7c-b S1): the view bar's tabs, the sub line with the
 * source switcher, the checks badge and the overflow menu; the tab body below. The title
 * "Revenue" is the route's `staticData.title`. The empty states of D24 (no data class, no
 * source, first import running) replace the body.
 */
export function RevenueScreen({ search }: { search: RevenueSearch }) {
  const user = useCurrentUser();
  const patch = useSearchPatch<RevenueSearch>();
  const hiddenByClass = user.dataClasses !== undefined && !user.dataClasses.includes('dc:revenue');
  // Not set up says more than "hidden" to somebody who could not see numbers either way.
  const awaitsSetup = useAwaitsAdminSetup('revenue');
  const connected = useQuery({ ...connectedQuery(), enabled: awaitsSetup });
  const status = useQuery({ ...statusQuery(), enabled: !hiddenByClass });
  const now = useNow();

  const data = status.data;
  // A new published build changes every report: reload them when the status shows one.
  const buildId = data?.current_build?.id;
  const seenBuild = useRef(buildId);
  useEffect(() => {
    if (buildId !== undefined && seenBuild.current !== undefined && buildId !== seenBuild.current) {
      void refreshReports();
    }
    seenBuild.current = buildId;
  }, [buildId]);
  const keys = (data?.sources ?? []).map((s) => s.key);
  const allowAll = sourcesCombine(data?.sources ?? []);
  const source = effectiveSource(search.source, keys, allowAll);
  // The Customers tab carries the active-customer count, as in the mockup (`Customers 131`); the
  // Overview tiles read the same cached summary.
  const summary = useQuery({
    ...summaryQuery(source),
    enabled: !hiddenByClass && data?.current_build != null,
  });
  const customerCount = summary.data?.tiles.active_customers;
  const tab: Tab = search.tab ?? 'overview';

  if (awaitsSetup && connected.data?.sources.length === 0) return <AwaitsSetup />;
  if (awaitsSetup && connected.isPending)
    return (
      <p role="status" className="px-6 pt-5 text-fg-3">
        Loading
      </p>
    );
  if (hiddenByClass || refused(status.error))
    return <RevenueHidden admin={user.role === 'admin'} />;
  if (!data) {
    return status.isError ? (
      <p role="alert" className="px-6 pt-5 text-bad-ink">
        Revenue could not be loaded.
      </p>
    ) : (
      <p role="status" className="px-6 pt-5 text-fg-3">
        Loading
      </p>
    );
  }
  if (data.sources.length === 0) return <ConnectStripe admin={user.role === 'admin'} />;
  if (!data.current_build) {
    return <BackfillProgress status={data} />;
  }

  const Body = BODY[tab];
  return (
    <>
      <RevenueShortcuts keys={keys} allowAll={allowAll} source={source} tab={tab} patch={patch} />
      <ViewBarSlot placement="tabs">
        <nav aria-label="Revenue sections" className="flex items-center gap-1 py-1">
          {TABS.map((id) => (
            <button
              key={id}
              type="button"
              className={TAB_CLASS}
              aria-current={tab === id ? 'page' : undefined}
              onClick={() => {
                patch({ tab: id === 'overview' ? undefined : id });
              }}
            >
              {TAB_LABEL[id]}
              {id === 'customers' && customerCount !== undefined ? (
                <span className="ml-1.5 font-mono text-xs text-fg-3">{String(customerCount)}</span>
              ) : null}
            </button>
          ))}
        </nav>
      </ViewBarSlot>
      <ViewBarSlot placement="end">
        <p className="min-w-0 max-w-[40vw] truncate text-sm text-fg-3 max-[1120px]:hidden">
          {subtitle(data.data_through)}
        </p>
        {data.sources.length > 1 ? (
          <SourceSwitcher
            sources={data.sources}
            current={source}
            allowAll={allowAll}
            onChange={(next) => {
              patch({ source: next });
            }}
          />
        ) : null}
        <ChecksBadge status={data} now={now} />
        <MoreMenu source={search.source} />
      </ViewBarSlot>
      <div className="px-6 pt-5 pb-8">
        <Body source={source} search={search} />
      </div>
    </>
  );
}

function Shortcut(binding: ShortcutBinding) {
  useShortcut(binding);
  return null;
}

/**
 * `1`-`8` tabs, `/` customer search, `s` cycles the source (D24). Mounted only while the page
 * shows its tabs, so the keys do nothing on an empty state.
 */
function RevenueShortcuts({
  keys,
  allowAll,
  source,
  tab,
  patch,
}: {
  keys: readonly string[];
  allowAll: boolean;
  source: string;
  tab: Tab;
  patch: (patch: Partial<RevenueSearch>) => void;
}) {
  useShortcutScope('list:revenue');
  const focus = () => {
    document.querySelector<HTMLInputElement>('[data-revenue-search]')?.focus();
  };
  return (
    <>
      {TABS.map((id, index) => (
        <Shortcut
          key={id}
          id={`revenue.tab.${String(index + 1)}`}
          keys={String(index + 1)}
          scope="list:revenue"
          group="Revenue"
          label={`Show ${TAB_LABEL[id]}`}
          run={() => {
            patch({ tab: id === 'overview' ? undefined : id });
          }}
        />
      ))}
      <Shortcut
        id="revenue.search"
        keys="/"
        scope="list:revenue"
        group="Revenue"
        label="Search customers"
        run={(event) => {
          event.preventDefault();
          if (tab === 'customers') {
            focus();
            return;
          }
          patch({ tab: 'customers' });
          // The Customers tab mounts after the navigation settles.
          setTimeout(focus, 50);
        }}
      />
      <Shortcut
        id="revenue.source"
        keys="s"
        scope="list:revenue"
        group="Revenue"
        label="Next source"
        when={() => keys.length > 1}
        run={() => {
          patch({ source: nextSource(source, keys, allowAll) });
        }}
      />
    </>
  );
}
