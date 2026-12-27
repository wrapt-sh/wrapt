import { Button, Input } from '@wrapt/ui';
import { useQueries } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { Panel, TD, TH, usePluginEnabled } from '@/shell/sdk';
import { workspacesPageQuery } from '../api';
import { isStoreUnavailable } from '../errors';
import type { ProductSearch } from '../search-params';
import { useSetSearch } from '../use-set-search';
import { AccountDrawer } from './AccountDrawer';
import { CrmChip } from './CrmChip';
import { CsvButton } from './CsvButton';
import { LiveEvents } from './LiveEvents';
import { ProductFrame } from './ProductFrame';
import { StoreUnavailable } from './StoreUnavailable';
import { accountParam, metricOf, moneyText } from './WorkspaceParts';

const SEARCH_DELAY_MS = 200;

/**
 * `/product/workspaces`: the mockup's Workspaces tab (`vProduct`, PA-FR-37): accounts with their
 * CRM company chip and stage, weekly active users and the account metrics (MRR and plan only when
 * the server sends them, `dc:revenue`), next to the Live events stream. A row opens the account
 * drawer (`?account=`). Intentional differences from the mockup: a search box, "Show more", the
 * Export CSV button and the Event filter of the stream.
 */
export function WorkspacesTab({ search }: { search: ProductSearch }) {
  const setSearch = useSetSearch();
  const [text, setText] = useState(search.q ?? '');
  useEffect(() => {
    const wanted = text.trim() === '' ? undefined : text.trim();
    if (wanted === search.q) return;
    const timer = setTimeout(() => {
      setSearch({ q: wanted });
    }, SEARCH_DELAY_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [text, search.q, setSearch]);

  const controls = (
    <Input
      type="search"
      aria-label="Search workspaces"
      placeholder="Search workspaces"
      value={text}
      onChange={(e) => {
        setText(e.target.value);
      }}
      className="h-7 w-52"
    />
  );
  return (
    <ProductFrame actions={controls}>
      {/* A new search starts again from the first page. */}
      <Workspaces key={search.q ?? ''} search={search} />
    </ProductFrame>
  );
}

function Workspaces({ search }: { search: ProductSearch }) {
  const setSearch = useSetSearch();
  // The Company and Stage columns are the CRM's: hidden while that plugin is not enabled (PL7).
  const crm = usePluginEnabled('crm');
  const [cursors, setCursors] = useState<(string | undefined)[]>([undefined]);
  const pages = useQueries({
    queries: cursors.map((c) => workspacesPageQuery({ q: search.q }, c)),
  });
  const first = pages[0]?.data;
  const last = pages[pages.length - 1];
  const rows = pages.flatMap((p) => p.data?.items ?? []);
  const columns = first?.columns ?? [];
  const revenue = first?.revenue ?? false;
  const failed = pages.find((p) => p.isError);
  const namespace = rows[0]?.namespace;
  const names = new Map(rows.map((w) => [w.account_id, w.name]));
  const next = last?.data?.next_cursor ?? null;

  return (
    <>
      <div
        className={`grid items-start gap-4 ${
          revenue
            ? 'min-[1241px]:grid-cols-[minmax(0,2.3fr)_minmax(0,1fr)]'
            : 'min-[1241px]:grid-cols-[minmax(0,1.7fr)_minmax(0,1fr)]'
        }`}
      >
        <Panel
          title="Workspaces"
          {...(crm ? { note: 'Linked to CRM companies' } : {})}
          actions={
            <CsvButton
              name={['workspaces']}
              header={[
                'Workspace',
                'Company',
                'Stage',
                'Weekly active users',
                ...columns.map((c) => c.label),
                ...(revenue ? ['MRR', 'Plan'] : []),
              ]}
              rows={rows.map((w) => [
                w.name,
                w.company?.name ?? '',
                w.company?.stage?.label ?? '',
                String(w.weekly_active_users),
                ...columns.map((c) => metricOf(w, c)),
                ...(revenue
                  ? [
                      w.revenue ? moneyText(w.revenue.mrr_cents, w.revenue.currency) : '',
                      w.revenue?.plan ?? '',
                    ]
                  : []),
              ])}
            />
          }
        >
          {failed && isStoreUnavailable(failed.error) ? (
            <StoreUnavailable what="Workspaces" />
          ) : failed ? (
            <p role="alert" className="text-bad-ink">
              The workspaces could not be loaded.
            </p>
          ) : first === undefined ? (
            <p role="status" className="py-2 text-fg-3">
              Loading
            </p>
          ) : rows.length === 0 ? (
            <p className="py-2 text-fg-3">
              {search.q ? 'No workspaces match.' : 'No workspaces yet.'}
            </p>
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full border-collapse text-[12.5px]">
                <thead>
                  <tr>
                    <th className={TH}>Workspace</th>
                    {crm ? (
                      <>
                        <th className={TH}>Company</th>
                        <th className={TH}>Stage</th>
                      </>
                    ) : null}
                    <th className={`${TH} text-right`}>Weekly active users</th>
                    {columns.map((c) => (
                      <th key={c.key} className={`${TH} text-right`}>
                        {c.label}
                      </th>
                    ))}
                    {revenue ? (
                      <>
                        <th className={`${TH} text-right`}>MRR</th>
                        <th className={TH}>Plan</th>
                      </>
                    ) : null}
                  </tr>
                </thead>
                <tbody>
                  {rows.map((w) => (
                    <tr
                      key={accountParam(w)}
                      className="group/row cursor-pointer hover:[&>td]:bg-hover"
                      onClick={(event) => {
                        if ((event.target as HTMLElement).closest('a') !== null) return;
                        setSearch({ account: accountParam(w) });
                      }}
                    >
                      <td className={`${TD} font-mono`}>
                        <button
                          type="button"
                          className="cursor-pointer text-left font-mono whitespace-nowrap hover:underline focus-visible:outline-2 focus-visible:outline-accent"
                          onClick={(event) => {
                            event.stopPropagation();
                            setSearch({ account: accountParam(w) });
                          }}
                        >
                          {w.name}
                        </button>
                      </td>
                      {crm ? (
                        <>
                          <td className={TD}>
                            {w.company ? (
                              <CrmChip refId={w.company.key} title={w.company.name} />
                            ) : (
                              <span className="text-fg-3">–</span>
                            )}
                          </td>
                          <td className={`${TD} text-fg-2`}>{w.company?.stage?.label ?? '–'}</td>
                        </>
                      ) : null}
                      <td className={`${TD} text-right tabular-nums`}>{w.weekly_active_users}</td>
                      {columns.map((c) => (
                        <td key={c.key} className={`${TD} text-right tabular-nums`}>
                          {metricOf(w, c)}
                        </td>
                      ))}
                      {revenue ? (
                        <>
                          <td className={`${TD} text-right tabular-nums`}>
                            {w.revenue ? moneyText(w.revenue.mrr_cents, w.revenue.currency) : '–'}
                          </td>
                          <td className={`${TD} text-fg-2`}>{w.revenue?.plan ?? '–'}</td>
                        </>
                      ) : null}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          {next ? (
            <div className="mt-2 flex items-center gap-2">
              <Button
                size="sm"
                disabled={last?.isFetching === true}
                onClick={() => {
                  setCursors((c) => [...c, next]);
                }}
              >
                Show more workspaces
              </Button>
              <span className="text-[12px] text-fg-3">
                {rows.length} of {first?.total ?? rows.length}
              </span>
            </div>
          ) : null}
        </Panel>
        <LiveEvents
          namespace={namespace}
          names={names}
          ready={first !== undefined || failed !== undefined}
        />
      </div>
      <AccountDrawer search={search} names={names} />
    </>
  );
}
