import { SegmentedControl, cn } from '@wrapt/ui';
import { useQueries } from '@tanstack/react-query';
import { useState } from 'react';
import { TableSpacer, usePeek, useTableWindow } from '@/shell/sdk';
import { customersQuery, type CustomerFilters } from '../api';
import { billingLabel, countAvg, dayLabel, moneyFull } from '../format';
import { useSearchPatch } from '../hooks/useRevenueSearch';
import type { RevenueSearch } from '../search-params';
import type { CustomerList } from '../types';
import { CompanyLink } from './LargestMovements';
import { Panel, R, Table, TD, TH } from './Panel';
import { LoadError, Loading } from './parts';
import { SegmentBar } from './SegmentBar';
import { StatsGrid, Tile } from './SummaryTiles';

const ALL = 'all';

/** The drawer's ref of a customer: `stripe:<source>:<customer>` (D21). */
export const customerRef = (source: string, customer: string): string =>
  `stripe:${source}:${customer}`;

function SeatsSummary({ list }: { list: CustomerList }) {
  const { seats } = list;
  return (
    <StatsGrid>
      <Tile
        label="Seats"
        value={String(seats.total)}
        delta={`${String(seats.paid)} paid · ${String(seats.free)} free`}
      />
      <Tile
        label="Paid seats per customer"
        value={countAvg(seats.average_paid_per_customer)}
        {...(seats.unlimited_customers > 0
          ? { delta: `${String(seats.unlimited_customers)} with unlimited seats not counted` }
          : {})}
      />
    </StatsGrid>
  );
}

interface CustomerPages {
  /** The first page with every loaded page's rows, or undefined until the first page arrives. */
  list: CustomerList | undefined;
  failed: boolean;
  hasMore: boolean;
  loading: boolean;
  loadMore: () => void;
}

/**
 * The customers of one filter set, page after page: the first read, then one read per
 * `next_cursor` the person asked for ("Load more"). A change of source or filters starts over.
 */
function useCustomerPages(
  source: string,
  filters: CustomerFilters,
  enabled: boolean,
): CustomerPages {
  const key = JSON.stringify([source, filters]);
  const [loaded, setLoaded] = useState<{ key: string; cursors: string[] }>({ key, cursors: [] });
  const cursors = loaded.key === key ? loaded.cursors : [];
  const results = useQueries({
    queries: [undefined, ...cursors].map((cursor) => ({
      ...customersQuery(source, filters, cursor),
      enabled,
    })),
  });
  const first = results[0]?.data;
  const last = results[results.length - 1];
  const next = last?.data?.next_cursor ?? undefined;
  const pages = results.flatMap((r) => (r.data ? [r.data] : []));
  return {
    list: first
      ? { ...first, items: pages.flatMap((p) => p.items), next_cursor: next ?? null }
      : undefined,
    failed: results.some((r) => r.isError),
    hasMore: next !== undefined && !last?.isFetching,
    loading: last?.isFetching === true,
    loadMore: () => {
      if (next !== undefined) setLoaded({ key, cursors: [...cursors, next] });
    },
  };
}

function CustomerTable({
  list,
  total,
  more,
}: {
  list: CustomerList;
  total: number;
  more: Pick<CustomerPages, 'hasMore' | 'loading' | 'loadMore'>;
}) {
  const peek = usePeek();
  const { items } = list;
  const opened = items.findIndex(
    (row) => customerRef(row.customer.source, row.customer.customer_id) === peek.ref,
  );
  const win = useTableWindow({
    count: items.length,
    estimateSize: 41,
    getItemKey: (index) => {
      const row = items[index];
      return row ? `${row.customer.source}:${row.customer.customer_id}` : index;
    },
    ...(opened >= 0 ? { activeIndex: opened } : {}),
  });
  return (
    <Panel
      title="Customers by MRR"
      note={`Showing ${String(list.items.length)} of ${String(total)}`}
    >
      {list.items.length === 0 ? (
        <p className="text-fg-3">No customers match.</p>
      ) : (
        <Table tableProps={win.tableProps()}>
          <thead>
            <tr>
              <th className={TH}>Customer</th>
              <th className={TH}>Plan</th>
              <th className={TH}>Billing</th>
              <th className={cn(TH, R)}>Seats</th>
              <th className={cn(TH, R)}>MRR</th>
              <th className={TH}>Paying since</th>
              <th className={TH}>Linked</th>
            </tr>
          </thead>
          <tbody>
            {win.entries.map((entry) => {
              if (entry.kind === 'spacer')
                return <TableSpacer key={entry.key} height={entry.height} colSpan={7} />;
              const row = items[entry.index];
              if (!row) return null;
              return (
                <tr
                  key={`${row.customer.source}:${row.customer.customer_id}`}
                  {...win.rowProps(entry.index)}
                  className="group/row"
                >
                  <td className={TD}>
                    <button
                      type="button"
                      className="cursor-pointer text-left text-fg hover:underline"
                      onClick={(event) => {
                        void peek.open(customerRef(row.customer.source, row.customer.customer_id), {
                          invoker: event.currentTarget,
                        });
                      }}
                    >
                      {row.customer.name}
                    </button>
                  </td>
                  <td className={TD}>{row.plan ?? '–'}</td>
                  <td className={cn(TD, 'text-fg-2')}>{billingLabel(row.billing_interval)}</td>
                  <td className={cn(TD, R)}>{String(row.seats)}</td>
                  <td className={cn(TD, R)}>{moneyFull(row.mrr_cents, row.currency)}</td>
                  <td className={cn(TD, 'text-fg-2')}>
                    {row.paying_since ? dayLabel(row.paying_since) : '–'}
                  </td>
                  <td className={TD}>
                    <CompanyLink customer={row.customer} />
                  </td>
                </tr>
              );
            })}
          </tbody>
        </Table>
      )}
      {more.hasMore || more.loading ? (
        <div className="pt-3">
          <button
            type="button"
            disabled={more.loading}
            className="h-control cursor-pointer rounded-sm border border-line-2 bg-surface px-3 text-md text-fg-2 hover:text-fg disabled:cursor-default disabled:opacity-60"
            onClick={more.loadMore}
          >
            Load more customers
          </button>
        </div>
      ) : null}
    </Panel>
  );
}

/**
 * The Customers tab (mockup `vRevenue` customers, D22): the plan segment control, the customer
 * search (S1's box, `/` focuses it), the saved-segment chips, the seats summary and the table by
 * MRR. The mockup's Industry and Size columns come from a Loops enrichment the API does not carry;
 * the Linked column (company chip or "Unmapped → map") takes their place.
 */
export function CustomersTab({ source, search }: { source: string; search: RevenueSearch }) {
  const patch = useSearchPatch<RevenueSearch>();
  const filters = { q: search.q, segment: search.segment };
  // The plan options come from the list without the plan filter, so choosing one keeps the others.
  // The API has no plans read: they are the plans of the pages loaded so far, so a plan that only
  // occurs on a later page appears once "Load more" reaches it (the selected plan always shows).
  const everyPlan = useCustomerPages(source, filters, true);
  const filtered = useCustomerPages(source, { ...filters, plan: search.plan }, search.plan != null);
  const known = (everyPlan.list?.items ?? []).flatMap((c) => (c.plan ? [c.plan] : []));
  const plans = [...new Set(search.plan ? [...known, search.plan] : known)]
    .sort()
    .map((plan) => ({ value: plan, label: plan }));
  const shown = search.plan ? filtered : everyPlan;
  const list = shown.list;
  const failed = shown.failed;
  return (
    <div className="grid gap-3" data-revenue-tab="customers" data-revenue-source={source}>
      <div className="flex flex-wrap items-center gap-3">
        <input
          type="search"
          data-revenue-search=""
          aria-label="Search customers"
          placeholder="Search customers"
          className="h-control w-64 rounded-sm border border-line-2 bg-surface px-2 text-md"
          value={search.q ?? ''}
          onChange={(event) => {
            patch({ q: event.target.value === '' ? undefined : event.target.value });
          }}
        />
        <SegmentedControl
          label="Plan"
          value={search.plan ?? ALL}
          options={[{ value: ALL, label: 'All plans' }, ...plans]}
          onValueChange={(value) => {
            patch({ plan: value === ALL ? undefined : value });
          }}
        />
        <SegmentBar segment={search.segment} />
      </div>
      {list ? (
        <>
          <SeatsSummary list={list} />
          <CustomerTable list={list} total={everyPlan.list?.total ?? list.total} more={shown} />
        </>
      ) : (
        <Panel title="Customers by MRR">
          {failed ? <LoadError what="Customers" /> : <Loading />}
        </Panel>
      )}
    </div>
  );
}
