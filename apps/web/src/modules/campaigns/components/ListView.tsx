import { toApiError } from '@wrapt/api-client/query';
import { Button, cn } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useEffect, useState, type ReactNode } from 'react';
import {
  TableSpacer,
  useTableWindow,
  type TableWindowEntry,
  type TableWindowRowProps,
} from '@/shell/sdk';
import { campaignGroupedQuery, campaignListQuery } from '../api';
import { usePagedList } from '../hooks/usePagedList';
import {
  goalTarget,
  groupedBody,
  groupLabel,
  groupRows,
  listSubline,
  type Group,
  type ListRequest,
} from '../list-model';
import { moneyOrDash } from '../currency-model';
import { formatDay, formatMoney } from '../model';
import type { Campaign, GroupField } from '../types';
import { OwnerCell, StatusPill, TypeChip } from './CampaignParts';
import { TablePanel, TD, TH } from './ListParts';

const PAGE = 50;

/** "Oct 6 → Nov 20" (the mockup's `fmtDate(start) → fmtDate(end)`); an open end reads "open". */
export const datesText = (c: Pick<Campaign, 'start' | 'end'>): string =>
  `${c.start ? formatDay(c.start) : '–'} → ${c.end ? formatDay(c.end) : 'open'}`;

function GoalCell({ campaign }: { campaign: Campaign }) {
  const { goal } = campaign;
  return (
    <td className={cn(TD, 'min-w-[170px]')}>
      {goal ? (
        <>
          <div className="text-[11.5px] font-medium text-fg-2">Not measured yet</div>
          <div className="text-[11.5px] text-fg-3">{goalTarget(goal)}</div>
        </>
      ) : (
        <div className="text-[11.5px] font-medium text-fg-2">No goal set</div>
      )}
    </td>
  );
}

function Row({
  campaign,
  onOpen,
  rowProps,
}: {
  campaign: Campaign;
  onOpen: (key: string) => void;
  rowProps: TableWindowRowProps;
}) {
  return (
    <tr
      {...rowProps}
      data-campaign={campaign.key}
      tabIndex={0}
      aria-label={`${campaign.key} ${campaign.name}`}
      className="group/row cursor-pointer outline-offset-[-2px] hover:[&>td]:bg-hover focus-visible:outline-2 focus-visible:outline-accent"
      onClick={() => {
        onOpen(campaign.key);
      }}
      onKeyDown={(event) => {
        if (event.target !== event.currentTarget) return;
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault();
          onOpen(campaign.key);
        }
      }}
    >
      <td className={cn(TD, 'font-mono text-fg-3')}>{campaign.key}</td>
      <td className={cn(TD, 'max-w-[260px] font-medium')}>{campaign.name}</td>
      <td className={TD}>
        <TypeChip type={campaign.type} />
      </td>
      <td className={TD}>
        <StatusPill status={campaign.status} />
      </td>
      <td className={TD}>
        <OwnerCell owner={campaign.owner} />
      </td>
      <td className={cn(TD, 'whitespace-nowrap text-fg-2')}>{datesText(campaign)}</td>
      <GoalCell campaign={campaign} />
      <td className={cn(TD, 'text-right whitespace-nowrap tabular-nums')}>
        {moneyOrDash(campaign.spend_total)}
        {campaign.budget_planned ? (
          <span className="text-fg-3"> of {formatMoney(campaign.budget_planned)}</span>
        ) : null}
      </td>
    </tr>
  );
}

function LoadError({ message, retry }: { message: string; retry: () => void }) {
  return (
    <div role="alert" className="flex flex-col items-start gap-2 px-6 pt-5 text-md">
      <p className="text-bad-ink">Could not load campaigns. {message}</p>
      <Button size="sm" onClick={retry}>
        Try again
      </Button>
    </div>
  );
}

const Loading = () => (
  <p role="status" className="px-6 pt-5 text-md text-fg-3">
    Loading campaigns…
  </p>
);

/** One stop of the windowed table: a group heading or a campaign (the heading kept with its group). */
type Stop =
  | { kind: 'heading'; group: Group; at: number }
  | { kind: 'campaign'; campaign: Campaign; group: Group; at: number };

/** The groups as one stream: a heading (when grouped) and its campaigns, group after group. */
function streamOf(groups: Group[], grouped: boolean): Stop[] {
  const stops: Stop[] = [];
  for (const group of groups) {
    if (grouped) stops.push({ kind: 'heading', group, at: stops.length });
    for (const campaign of group.items)
      stops.push({ kind: 'campaign', campaign, group, at: stops.length });
  }
  return stops;
}

/** The index of the heading that owns the stop at `index`. */
function headingOf(stops: Stop[], index: number): number | undefined {
  for (let i = index; i >= 0; i--) if (stops[i]?.kind === 'heading') return i;
  return undefined;
}

function Heading({
  group,
  rowProps,
}: {
  group: Group;
  rowProps?: TableWindowRowProps | undefined;
}) {
  return (
    <tr {...rowProps} data-group-heading={group.key}>
      <th
        scope="colgroup"
        colSpan={8}
        className="border-b border-line bg-sunken px-2.5 py-1.5 text-left text-[12px] font-medium"
      >
        {group.label}{' '}
        <span className="font-mono font-normal text-fg-3">{group.count ?? group.items.length}</span>
      </th>
    </tr>
  );
}

/** The table of the List view; `groups` are headed when `group` is set. */
export function ListTable({
  groups,
  group,
  empty,
  onOpen,
  footer,
}: {
  groups: Group[];
  group: GroupField | undefined;
  empty: boolean;
  onOpen: (key: string) => void;
  footer?: ReactNode;
}) {
  const grouped = group !== undefined;
  const stops = streamOf(groups, grouped);
  // The heading that owns the first mounted row stays mounted, so the group a reader is in keeps its label.
  const [pinnedHeading, setPinnedHeading] = useState<number | undefined>(undefined);
  const win = useTableWindow({
    count: stops.length,
    estimateSize: 49,
    getItemKey: (index) => {
      const stop = stops[index];
      if (!stop) return index;
      return stop.kind === 'heading' ? `group:${stop.group.key}` : stop.campaign.key;
    },
    ...(pinnedHeading !== undefined ? { pinned: [pinnedHeading] } : {}),
  });
  if (win.virtual && grouped) {
    const first = win.entries.find(
      (entry): entry is Extract<TableWindowEntry, { kind: 'row' }> =>
        entry.kind === 'row' && entry.index !== pinnedHeading,
    );
    const owner = first ? headingOf(stops, first.index) : undefined;
    if (owner !== pinnedHeading) setPinnedHeading(owner);
  } else if (pinnedHeading !== undefined) {
    setPinnedHeading(undefined);
  }

  const renderStop = (stop: Stop) =>
    stop.kind === 'heading' ? (
      <Heading
        key={`group:${stop.group.key}`}
        group={stop.group}
        rowProps={win.rowProps(stop.at)}
      />
    ) : (
      <Row
        key={stop.campaign.key}
        campaign={stop.campaign}
        onOpen={onOpen}
        rowProps={win.rowProps(stop.at)}
      />
    );

  // Above the threshold: consecutive stops of one group share a tbody; omitted intervals are spacer tbodies.
  const windowed = () => {
    interface Body {
      key: string;
      group?: Group;
      rows: ReactNode[];
    }
    const bodies: Body[] = [];
    for (const entry of win.entries) {
      if (entry.kind === 'spacer') {
        bodies.push({
          key: entry.key,
          rows: [<TableSpacer key={entry.key} height={entry.height} colSpan={8} />],
        });
        continue;
      }
      const stop = stops[entry.index];
      if (!stop) continue;
      let body = bodies[bodies.length - 1];
      if (body?.group !== stop.group) {
        body = {
          key: `${stop.group.key}:${stop.kind === 'heading' ? 'head' : 'body'}`,
          group: stop.group,
          rows: [],
        };
        bodies.push(body);
      }
      body.rows.push(renderStop(stop));
    }
    return bodies.map((body) => <tbody key={body.key}>{body.rows}</tbody>);
  };

  return (
    <div className="flex flex-col gap-3 px-6 pt-3 pb-8">
      <TablePanel>
        <table
          {...win.tableProps(stops.length + 1)}
          aria-label="Campaigns"
          className="w-full border-collapse text-[12.5px]"
        >
          <thead>
            <tr>
              <th className={TH}>Key</th>
              <th className={TH}>Campaign</th>
              <th className={TH}>Type</th>
              <th className={TH}>Status</th>
              <th className={TH}>Owner</th>
              <th className={TH}>Dates</th>
              <th className={TH}>Goal</th>
              <th className={cn(TH, 'text-right')}>Spend / budget</th>
            </tr>
          </thead>
          {empty ? (
            <tbody>
              <tr>
                <td colSpan={8} className="px-2.5 py-6 text-center text-fg-3">
                  No campaigns match these filters.
                </td>
              </tr>
            </tbody>
          ) : win.virtual ? (
            windowed()
          ) : (
            groups.map((g) => (
              <tbody key={g.key}>{stops.filter((stop) => stop.group === g).map(renderStop)}</tbody>
            ))
          )}
        </table>
      </TablePanel>
      {footer}
    </div>
  );
}

/** Flat list: `GET /campaigns` over `next_cursor` ("Load more", plan R4). */
function FlatList({
  request,
  onOpen,
  onSubline,
}: {
  request: ListRequest;
  onOpen: (key: string) => void;
  onSubline: (text: string | undefined) => void;
}) {
  const { q, sort } = request;
  const list = usePagedList(
    (cursor) => campaignListQuery({ q, sort, limit: PAGE, cursor, include_total: true }),
    `${q ?? ''}|${sort ?? ''}`,
  );
  const rows = list.pages.flatMap((p) => p.items);
  const total = list.pages[0]?.total;
  const ready = !list.isPending && !list.isError;
  const subline = ready ? listSubline(rows, total, !list.hasMore) : undefined;
  useEffect(() => {
    onSubline(subline);
  }, [subline, onSubline]);

  if (list.isPending) return <Loading />;
  if (list.isError)
    return (
      <LoadError
        message={toApiError(list.error).message}
        retry={() => {
          void list.refetch();
        }}
      />
    );
  return (
    <ListTable
      groups={groupRows(rows, undefined)}
      group={undefined}
      empty={rows.length === 0}
      onOpen={onOpen}
      footer={
        <>
          {list.moreFailed ? (
            <p role="alert" className="text-md text-bad-ink">
              Could not load more.{' '}
              <Button
                size="sm"
                onClick={() => {
                  void list.retryMore();
                }}
              >
                Try again
              </Button>
            </p>
          ) : null}
          {list.hasMore ? (
            <div>
              <Button size="sm" disabled={list.loadingMore} onClick={list.loadMore}>
                {list.loadingMore ? 'Loading…' : 'Load more'}
              </Button>
            </div>
          ) : null}
        </>
      }
    />
  );
}

/**
 * Grouped list: one `POST /campaigns:query` with `group_by` (a `GET /campaigns` refuses
 * `group`). Each group arrives whole, up to the per-group maximum, with its own count.
 */
function GroupedList({
  request,
  group,
  onOpen,
  onSubline,
}: {
  request: ListRequest;
  group: GroupField;
  onOpen: (key: string) => void;
  onSubline: (text: string | undefined) => void;
}) {
  const result = useQuery(campaignGroupedQuery(groupedBody(request, group)));
  const groups: Group[] = (result.data?.groups ?? []).map((g) => ({
    key: String(g.key ?? ''),
    label: groupLabel(group, String(g.key ?? '')),
    count: g.count,
    items: g.items,
  }));
  const rows = groups.flatMap((g) => g.items);
  const total = groups.reduce((n, g) => n + (g.count ?? g.items.length), 0);
  const complete = (result.data?.groups ?? []).every((g) => g.next_cursor === null);
  const subline = result.data ? listSubline(rows, total, complete) : undefined;
  useEffect(() => {
    onSubline(subline);
  }, [subline, onSubline]);

  if (result.isPending) return <Loading />;
  if (result.isError)
    return (
      <LoadError
        message={toApiError(result.error).message}
        retry={() => {
          void result.refetch();
        }}
      />
    );
  return (
    <ListTable
      groups={groups}
      group={group}
      empty={rows.length === 0}
      onOpen={onOpen}
      footer={
        complete ? null : (
          <p className="text-sm text-fg-3">
            Showing the first {rows.length} campaigns; narrow the filters to see the rest.
          </p>
        )
      }
    />
  );
}

/**
 * The List view (mockup `cpListTab`): the table of campaigns, flat over `next_cursor` or, with
 * a group by status or type (plan R6), through the structured query. `onSubline` reports the
 * page sub line, which only the loaded rows can prove.
 */
export function ListView({
  request,
  onOpen,
  onSubline,
}: {
  request: ListRequest;
  onOpen: (key: string) => void;
  onSubline: (text: string | undefined) => void;
}) {
  return request.group === undefined ? (
    <FlatList request={request} onOpen={onOpen} onSubline={onSubline} />
  ) : (
    <GroupedList request={request} group={request.group} onOpen={onOpen} onSubline={onSubline} />
  );
}
