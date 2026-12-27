import { TimeSeriesChart } from '@wrapt/charts';
import { toApiError } from '@wrapt/api-client/query';
import { Button, Drawer, DrawerBody, DrawerContent, DrawerHeader, DrawerTitle } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import type { ReactNode } from 'react';
import { Panel, TD, TH, usePluginEnabled } from '@/shell/sdk';
import { workspaceQuery } from '../api';
import { useLiveFeed } from '../live-feed';
import type { ProductSearch } from '../search-params';
import type { WorkspaceDetail } from '../types';
import { useSetSearch } from '../use-set-search';
import { CrmChip } from './CrmChip';
import { useCanListUsers } from './DropoffDrawer';
import { clock } from './LiveEvents';
import { UserTimelineDrawer } from './UserTimelineDrawer';
import { metricOf, moneyText, parseAccount } from './WorkspaceParts';

/**
 * The account drawer (PA-FR-38, `?account=<namespace>/<account>`): name, CRM company chip and
 * stage, the weekly active users, the account metrics and, only when the server sends them, MRR
 * and plan; the active users of the last 28 days; and the account's latest events. With
 * `dc:analytics.pii` an event links to the timeline of its user (`?user=`, PA-FR-51), shown in this
 * same drawer.
 */
export function AccountDrawer({
  search,
  names,
}: {
  search: ProductSearch;
  names: ReadonlyMap<string, string>;
}) {
  const setSearch = useSetSearch();
  const account = parseAccount(search.account);
  if (!account) return null;
  const close = (): void => {
    setSearch({ account: undefined, user: undefined, uname: undefined });
  };
  return (
    <Drawer
      open
      onOpenChange={(next) => {
        if (!next) close();
      }}
    >
      {search.user ? (
        <UserTimelineDrawer
          userId={search.user}
          name={search.uname}
          namespace={account.namespace}
          accountNames={names}
          onBack={() => {
            setSearch({ user: undefined, uname: undefined });
          }}
        />
      ) : (
        <Content namespace={account.namespace} accountId={account.accountId} />
      )}
    </Drawer>
  );
}

function Content({ namespace, accountId }: { namespace: string; accountId: string }) {
  const query = useQuery(workspaceQuery(namespace, accountId));
  const detail = query.data;
  return (
    <DrawerContent aria-label={detail?.workspace.name ?? 'Workspace'}>
      <DrawerHeader>
        <DrawerTitle>{detail?.workspace.name ?? 'Workspace'}</DrawerTitle>
      </DrawerHeader>
      <DrawerBody>
        {query.isError ? (
          <div role="alert" className="flex items-center gap-3 text-bad-ink">
            <span>
              {toApiError(query.error).kind === 'not_found'
                ? 'This workspace was not found or you cannot see it.'
                : 'The workspace could not be loaded.'}
            </span>
            <Button
              size="sm"
              onClick={() => {
                void query.refetch();
              }}
            >
              Retry
            </Button>
          </div>
        ) : detail === undefined ? (
          <p role="status" className="text-fg-3">
            Loading
          </p>
        ) : (
          <Detail detail={detail} />
        )}
      </DrawerBody>
    </DrawerContent>
  );
}

function Tile({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div
      role="group"
      aria-label={label}
      className="flex min-w-[150px] flex-1 flex-col gap-0.5 bg-surface px-4 pt-[13px] pb-3"
    >
      <span className="text-[12px] text-fg-3">{label}</span>
      <span className="text-[19px] font-semibold tabular-nums">{children}</span>
    </div>
  );
}

function Detail({ detail }: { detail: WorkspaceDetail }) {
  // The company chip and its stage are the CRM's: hidden while that plugin is not enabled (PL7).
  const crm = usePluginEnabled('crm');
  const { workspace: w, columns, activity } = detail;
  const tiles: [string, string][] = [
    ['Weekly active users', String(w.weekly_active_users)],
    ...columns.map((c): [string, string] => [c.label, metricOf(w, c)]),
    ...(w.revenue
      ? ([
          ['MRR', moneyText(w.revenue.mrr_cents, w.revenue.currency)],
          ['Plan', w.revenue.plan ?? '–'],
        ] as [string, string][])
      : []),
  ];
  return (
    <>
      {crm ? (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
          {w.company ? (
            <>
              <CrmChip refId={w.company.key} title={w.company.name} />
              {w.company.stage ? <span className="text-fg-2">{w.company.stage.label}</span> : null}
            </>
          ) : (
            <span className="text-fg-3">Not linked to a CRM company</span>
          )}
        </div>
      ) : null}
      <div className="flex flex-wrap gap-px overflow-hidden rounded-lg border border-line bg-line shadow-sm">
        {tiles.map(([label, value]) => (
          <Tile key={label} label={label}>
            {value}
          </Tile>
        ))}
      </div>
      <Panel title="Active users, last 28 days">
        <TimeSeriesChart
          title="Active users, last 28 days"
          hideTitle
          height={160}
          series={[
            {
              id: 'active_users',
              label: 'Active users',
              slot: 1,
              data: activity.map((d) => ({ x: d.date, y: d.active_users })),
            },
          ]}
        />
      </Panel>
      <RecentEvents namespace={w.namespace} accountId={w.account_id} />
    </>
  );
}

function RecentEvents({ namespace, accountId }: { namespace: string; accountId: string }) {
  const canListUsers = useCanListUsers();
  const setSearch = useSetSearch();
  const feed = useLiveFeed({
    namespace,
    filters: [{ field: 'account_id', op: 'eq', value: accountId }],
    limit: 20,
    poll: false,
  });
  return (
    <Panel title="Recent events">
      {feed.isError ? (
        <p role="alert" className="text-bad-ink">
          The recent events could not be loaded.
        </p>
      ) : feed.isPending ? (
        <p role="status" className="text-fg-3">
          Loading
        </p>
      ) : feed.events.length === 0 ? (
        <p className="text-fg-3">No events yet</p>
      ) : (
        <table className="w-full border-collapse text-[12.5px]">
          <thead>
            <tr>
              <th className={TH}>Time</th>
              <th className={TH}>Event</th>
              {canListUsers ? <th className={TH}>User</th> : null}
            </tr>
          </thead>
          <tbody>
            {feed.events.map((e) => (
              <tr key={e.uuid} className="group/row">
                <td className={`${TD} whitespace-nowrap tabular-nums text-fg-2`}>
                  {clock(e.timestamp)}
                </td>
                <td className={`${TD} font-mono text-[12px]`}>{e.event}</td>
                {canListUsers ? (
                  <td className={TD}>
                    {e.user_id ? (
                      <button
                        type="button"
                        className="cursor-pointer text-accent-ink hover:underline"
                        onClick={() => {
                          setSearch({ user: e.user_id });
                        }}
                      >
                        Timeline
                      </button>
                    ) : null}
                  </td>
                ) : null}
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </Panel>
  );
}
