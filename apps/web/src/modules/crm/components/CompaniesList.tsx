import { toApiError } from '@wrapt/api-client/query';
import { Button, cn, Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useMemo } from 'react';
import {
  EntityLink,
  TableSpacer,
  usePeek,
  useTableWindow,
  type TableWindowRowProps,
} from '@/shell/sdk';
import { companyRowsQuery, companyViewsQuery, fieldsQuery, pipelineQuery } from '../api';
import { dayDiff, fmtDay, moneyIn, perMonth, todayIso } from '../format';
import { snapshotCompanyList } from '../hooks/useCompanyContext';
import { usePagedList } from '../hooks/usePagedList';
import { useSearchPatch } from '../hooks/useSearchPatch';
import { filterText, type CrmSearch } from '../search-params';
import { COMPANY_VIEWS, type CompanyRow, type CompanyViewKey } from '../types';
import { useProjectCurrency } from '../use-project-currency';
import { mrrText, NEXT_ACTION_LABEL } from './deal-card-format';
import { Owner } from './DealCard';
import { ListFilter, type FilterField } from './ListFilter';
import { Page, Panel, TD, TH } from './ListParts';

/*
 * The Companies list (S5, CRM-FR-27), the mockup's `vCrm` `companies` table: Company (name over
 * its site in mono), Stage, Owner, Seats, Value (the open deal's value), Use cases, Next action,
 * Signals after Next action (CC5b P-D2), plus Last activity (CC4b's addition) at the end. The views, the filter and the order are
 * URL state; a row opens the company's drawer (`?peek=C-n`).
 */

const VIEW_LABEL: Record<CompanyViewKey, string> = {
  relevant: 'Relevant',
  all: 'All',
  hidden: 'Hidden',
  customers: 'Customers',
};

/** The three views of the list (`GET /companies/views`); the first is the default. */
export function ViewSwitcher({
  view,
  onChange,
}: {
  view: CompanyViewKey;
  onChange: (view: CompanyViewKey) => void;
}) {
  const views = useQuery(companyViewsQuery());
  const items = (views.data ?? COMPANY_VIEWS.map((key) => ({ key, name: VIEW_LABEL[key] }))).filter(
    (v): v is { key: CompanyViewKey; name: string } =>
      COMPANY_VIEWS.includes(v.key as CompanyViewKey),
  );
  return (
    <div
      role="group"
      aria-label="View"
      className="inline-flex items-center rounded-md border border-line-2 bg-surface p-0.5"
    >
      {items.map((v) => (
        <button
          key={v.key}
          type="button"
          aria-pressed={view === v.key}
          className="h-6 rounded-[5px] px-2.5 text-sm font-medium text-fg-2 hover:text-fg aria-pressed:bg-hover aria-pressed:text-fg focus-visible:outline-2 focus-visible:outline-accent"
          onClick={() => {
            onChange(v.key);
          }}
        >
          {v.name}
        </button>
      ))}
    </div>
  );
}

/** A sortable column head: the text of the mockup's `th`, a button inside it. */
function SortHead({
  children,
  sort,
  by,
  onSort,
  className,
}: {
  children: string;
  sort: string | undefined;
  by: string;
  onSort: (sort: string | undefined) => void;
  className?: string;
}) {
  const state = sort === by ? 'ascending' : sort === `-${by}` ? 'descending' : 'none';
  return (
    <th className={cn(TH, className)} aria-sort={state}>
      <button
        type="button"
        className="font-medium hover:text-fg focus-visible:outline-2 focus-visible:outline-accent"
        onClick={() => {
          onSort(state === 'none' ? by : state === 'ascending' ? `-${by}` : undefined);
        }}
      >
        {children}
        {state === 'none' ? null : <span aria-hidden> {state === 'ascending' ? '↑' : '↓'}</span>}
      </button>
    </th>
  );
}

function NextAction({ row, today }: { row: CompanyRow; today: string }) {
  const action = row.next_action;
  if (!action) return <span className="text-fg-2">–</span>;
  const late = action.due ? dayDiff(action.due, today) < 0 : false;
  return (
    <span className={late ? 'text-bad-ink' : 'text-fg-2'}>
      {NEXT_ACTION_LABEL[action.kind]}
      {action.due ? ` · ${fmtDay(action.due, today)}` : ''}
    </span>
  );
}

/** The open deal's value from the API (monthly, else one-time); a dash when it has none. */
function dealValue(
  row: Pick<CompanyRow, 'value_cents' | 'value_one_time_cents'>,
  currency: string,
) {
  if (row.value_cents != null) return perMonth(row.value_cents, currency);
  if (row.value_one_time_cents != null)
    return `${moneyIn(row.value_one_time_cents, currency)} one-time`;
  return '–';
}

function Row({
  row,
  stages,
  today,
  currency,
  onOpen,
  onLink,
  rowProps,
}: {
  row: CompanyRow;
  stages: ReadonlyMap<string, string>;
  today: string;
  /** The project's currency, for the deal's value. */
  currency: string;
  onOpen: (row: CompanyRow, invoker: HTMLElement) => void;
  /** The name link was used: the page it leads to should know this list. */
  onLink: (row: CompanyRow) => void;
  /** Windowing attributes of the row (aria-rowindex, and the measuring ref above 200 rows). */
  rowProps: TableWindowRowProps;
}) {
  const seats = row.seats ?? null;
  // The open deal's stage, else the latest closed deal's (Won or Lost).
  const stage = row.stage ?? row.closed_stage;
  return (
    <tr
      {...rowProps}
      className="group/row cursor-default hover:[&>td]:bg-hover"
      data-company={row.key}
      onClick={(event) => {
        const control = (event.target as HTMLElement).closest('a,button');
        if (control) {
          if (control.tagName === 'A') onLink(row);
          return;
        }
        onOpen(row, event.currentTarget);
      }}
    >
      <td className={TD}>
        <EntityLink
          refId={row.key}
          className="block font-medium text-fg outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent"
        >
          {row.name}
        </EntityLink>
        {row.primary_domain ? (
          <div className="font-mono text-[11px] text-fg-3">{row.primary_domain}</div>
        ) : null}
      </td>
      <td className={TD}>{stage ? (stages.get(stage) ?? stage) : '–'}</td>
      <td className={TD}>
        <Owner ownerId={row.owner_id} />
      </td>
      <td className={cn(TD, 'text-right tabular-nums')}>{seats ? seats : '–'}</td>
      <td className={cn(TD, 'text-right tabular-nums')}>
        {row.revenue ? (
          <>
            {mrrText(row.revenue)} <span className="text-fg-3">MRR</span>
          </>
        ) : (
          dealValue(row, currency)
        )}
      </td>
      <td className={cn(TD, 'text-fg-2')}>
        {row.use_cases.length > 0 ? row.use_cases.join(', ') : '–'}
      </td>
      <td className={TD}>
        <NextAction row={row} today={today} />
      </td>
      <td className={TD}>
        {row.signals.new > 0 ? (
          <Pill variant="accent">New</Pill>
        ) : row.signals.total > 0 ? (
          <span className="text-fg-3">{row.signals.total}</span>
        ) : null}
      </td>
      <td className={cn(TD, 'text-fg-3')}>
        {row.last_activity_at ? (
          <span title={row.last_activity_at}>{fmtDay(row.last_activity_at, today)}</span>
        ) : (
          '–'
        )}
      </td>
    </tr>
  );
}

/** The company filters the box offers: the fixed ones and every profile question. */
function useFilterFields(): FilterField[] {
  const fields = useQuery(fieldsQuery('company'));
  return useMemo(
    () => [
      { label: 'Stage', name: 'stage' },
      { label: 'Source', name: 'source' },
      { label: 'Relationship', name: 'relationship' },
      ...(fields.data ?? []).map((f) => ({ label: f.label, name: `custom.${f.key}` })),
    ],
    [fields.data],
  );
}

export function CompaniesList({ search }: { search: CrmSearch }) {
  const patch = useSearchPatch();
  const peek = usePeek();
  const view = search.view ?? 'relevant';
  const q = filterText(search);
  const list = usePagedList(
    (cursor) =>
      companyRowsQuery({
        q,
        view,
        sort: search.sort,
        limit: 50,
        cursor,
      }),
    `${q ?? ''}|${view}|${search.sort ?? ''}`,
  );
  const pipeline = useQuery(pipelineQuery());
  const currency = useProjectCurrency();
  const fields = useFilterFields();
  const stages = useMemo(
    () => new Map((pipeline.data?.stages ?? []).map((s) => [s.key, s.name])),
    [pipeline.data],
  );
  const rows = list.pages.flatMap((page) => page.items);
  const opened = rows.findIndex((row) => row.key === peek.ref);
  const win = useTableWindow({
    count: rows.length,
    estimateSize: 53,
    getItemKey: (index) => rows[index]?.key ?? index,
    ...(opened >= 0 ? { activeIndex: opened } : {}),
  });
  /** The displayed order, for "n / total" and J/K on the page this row leads to. */
  const remember = (key: string) =>
    snapshotCompanyList(
      rows.map((row) => row.key),
      'list',
      'Companies',
      key,
    );
  const today = todayIso();
  return (
    <Page>
      <div className="flex flex-wrap items-start gap-3">
        <ViewSwitcher
          view={view}
          onChange={(next) => {
            patch({ view: next === 'relevant' ? undefined : next });
          }}
        />
        <ListFilter
          label="Filter companies"
          value={search.q ?? ''}
          onChange={(value) => {
            patch({ q: value === '' ? undefined : value });
          }}
          fields={fields}
          error={list.isError ? `Check the filter: ${toApiError(list.error).message}` : undefined}
        />
      </div>
      {list.isPending ? (
        <p role="status" className="text-md text-fg-3">
          Loading companies…
        </p>
      ) : list.isError ? null : (
        <Panel>
          <table
            {...win.tableProps()}
            aria-label="Companies"
            className="w-full border-collapse text-[12.5px]"
          >
            <thead>
              <tr>
                <SortHead
                  sort={search.sort}
                  by="name"
                  onSort={(sort) => {
                    patch({ sort });
                  }}
                >
                  Company
                </SortHead>
                <th className={TH}>Stage</th>
                <th className={TH}>Owner</th>
                <SortHead
                  sort={search.sort}
                  by="custom.seats"
                  className="text-right"
                  onSort={(sort) => {
                    patch({ sort });
                  }}
                >
                  Seats
                </SortHead>
                <th className={cn(TH, 'text-right')}>Value</th>
                <th className={TH}>Use cases</th>
                <th className={TH}>Next action</th>
                <th className={TH}>Signals</th>
                <SortHead
                  sort={search.sort}
                  by="last_activity_at"
                  onSort={(sort) => {
                    patch({ sort });
                  }}
                >
                  Last activity
                </SortHead>
              </tr>
            </thead>
            <tbody>
              {win.entries.map((entry) => {
                if (entry.kind === 'spacer')
                  return <TableSpacer key={entry.key} height={entry.height} colSpan={9} />;
                const row = rows[entry.index];
                if (!row) return null;
                return (
                  <Row
                    key={row.key}
                    row={row}
                    stages={stages}
                    today={today}
                    currency={currency}
                    rowProps={win.rowProps(entry.index)}
                    onOpen={(r, invoker) => {
                      remember(r.key);
                      void peek.open(r.key, { invoker });
                    }}
                    onLink={(r) => {
                      remember(r.key);
                    }}
                  />
                );
              })}
            </tbody>
          </table>
        </Panel>
      )}
      {!list.isPending && !list.isError && rows.length === 0 ? (
        <p className="text-md text-fg-3">No companies match.</p>
      ) : null}
      {list.hasMore ? (
        <div>
          <Button size="sm" onClick={list.loadMore}>
            Load more
          </Button>
        </div>
      ) : null}
    </Page>
  );
}
