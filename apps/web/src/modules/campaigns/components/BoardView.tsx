import { Button, Icon, Menu, MenuContent, MenuItem, MenuTrigger } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { MoreHorizontal } from 'lucide-react';
import { notify, useCurrentUser } from '@/shell/sdk';
import { campaignListQuery, lifecycleAction } from '../api';
import { moneyOrDash } from '../currency-model';
import { usePagedList } from '../hooks/usePagedList';
import { columnRequest } from '../list-model';
import {
  ACTION_LABEL,
  BOARD_COLUMNS,
  canEdit,
  formatMoney,
  lifecycleActions,
  type BoardColumnDef,
} from '../model';
import type { CampaignsSearch } from '../search-params';
import type { Campaign, LifecycleAction } from '../types';
import { actionErrorText } from './action-error';
import { OwnerCell, StatusPill, TypeChip } from './CampaignParts';

const PAGE = 20;

/** Actions a card can run itself; Stop needs its dialog, so it opens the page instead. */
const DIRECT: readonly LifecycleAction[] = ['plan', 'launch', 'pause', 'resume'];

export { actionErrorText } from './action-error';

/** The card's actions menu: Open, the direct lifecycle actions and Stop (which opens the page). */
function CardMenu({ campaign, onOpen }: { campaign: Campaign; onOpen: (stop?: boolean) => void }) {
  const user = useCurrentUser();
  const run = useMutation({
    mutationFn: (action: LifecycleAction) =>
      lifecycleAction(campaign.key, action, {}, campaign.version),
    onSuccess: (_result, action) => {
      notify({ title: `${campaign.key}: ${ACTION_LABEL[action]} done` });
    },
    onError: (error) => {
      notify({ title: actionErrorText(error) });
    },
  });
  const editable = canEdit(campaign, { id: user.id, role: user.role });
  const actions = editable ? lifecycleActions(campaign) : [];
  return (
    <Menu>
      <MenuTrigger
        render={<Button size="icon-sm" variant="ghost" className="relative z-10" />}
        aria-label={`Actions for ${campaign.name}`}
      >
        <Icon icon={MoreHorizontal} size={16} />
      </MenuTrigger>
      <MenuContent align="end">
        <MenuItem
          onClick={() => {
            onOpen();
          }}
        >
          Open
        </MenuItem>
        {actions
          .filter((a) => DIRECT.includes(a) || a === 'stop')
          .map((action) => (
            <MenuItem
              key={action}
              disabled={run.isPending}
              onClick={() => {
                if (action === 'stop') onOpen(true);
                else run.mutate(action);
              }}
            >
              {ACTION_LABEL[action]}
            </MenuItem>
          ))}
      </MenuContent>
    </Menu>
  );
}

/** A card (mockup `.kcard`): key, status, owner, name, type and the budget line. */
function Card({ campaign }: { campaign: Campaign }) {
  const router = useRouter();
  const open = (stop?: boolean): void => {
    void router.navigate({
      to: '/campaigns/$key',
      params: { key: campaign.key },
      ...(stop ? { search: { action: 'stop' } } : {}),
    } as never);
  };
  return (
    <article
      data-campaign={campaign.key}
      aria-label={campaign.name}
      className="relative flex flex-col gap-2 rounded-lg border border-line bg-surface px-3 py-2.5 text-left shadow-sm hover:border-line-2"
    >
      <div className="flex items-center gap-2 text-[11.5px] text-fg-3">
        <span className="font-mono">{campaign.key}</span>
        <StatusPill status={campaign.status} />
        <span className="flex-1" />
        <CardMenu campaign={campaign} onOpen={open} />
      </div>
      <button
        type="button"
        className="text-left font-medium leading-snug outline-offset-2 after:absolute after:inset-0 hover:underline focus-visible:outline-2 focus-visible:outline-accent"
        onClick={() => {
          open();
        }}
      >
        {campaign.name}
      </button>
      <div className="flex items-center gap-2 text-[11.5px] text-fg-3">
        <TypeChip type={campaign.type} />
        <span className="flex-1" />
        <OwnerCell owner={campaign.owner} />
      </div>
      <div className="text-[11.5px] text-fg-3">
        {moneyOrDash(campaign.spend_total)}
        {campaign.budget_planned ? ` of ${formatMoney(campaign.budget_planned)}` : ''}
      </div>
    </article>
  );
}

function Column({
  column,
  search,
  viewerId,
}: {
  column: BoardColumnDef;
  search: CampaignsSearch;
  viewerId: string;
}) {
  const { q, sort, statuses } = columnRequest(column, search, viewerId);
  const empty = statuses.length === 0;
  const list = usePagedList(
    (cursor) => campaignListQuery({ q, sort, limit: PAGE, cursor, include_total: true }),
    `${q ?? ''}|${sort ?? ''}`,
    !empty,
  );
  const cards = list.pages.flatMap((p) => p.items);
  const total = empty ? 0 : (list.pages[0]?.total ?? cards.length);
  return (
    <section aria-label={column.label} className="flex min-w-0 flex-col gap-2 rounded-[10px] p-1">
      <h2 className="flex h-7.5 items-center gap-2 px-1.5 text-[13px] font-medium">
        {column.label}
        <span className="font-mono text-[11px] font-normal text-fg-3">{total}</span>
      </h2>
      {list.isPending ? (
        <p role="status" className="px-2 py-4 text-sm text-fg-3">
          Loading…
        </p>
      ) : list.isError ? (
        <div role="alert" className="flex flex-col items-start gap-2 px-1 text-sm text-bad-ink">
          Could not load this column.
          <Button
            size="sm"
            onClick={() => {
              void list.refetch();
            }}
          >
            Try again
          </Button>
        </div>
      ) : cards.length === 0 ? (
        <p className="px-2 py-4 text-center text-sm text-fg-3">No campaigns</p>
      ) : (
        cards.map((c) => <Card key={c.key} campaign={c} />)
      )}
      {list.moreFailed ? (
        <div role="alert" className="flex flex-col items-start gap-2 px-1 text-sm text-bad-ink">
          Could not load more.
          <Button
            size="sm"
            onClick={() => {
              void list.retryMore();
            }}
          >
            Try again
          </Button>
        </div>
      ) : null}
      {list.hasMore ? (
        <Button
          size="sm"
          className="w-full"
          disabled={list.loadingMore}
          aria-label={`Load more in ${column.label}`}
          onClick={list.loadMore}
        >
          {list.loadingMore ? 'Loading…' : 'Load more'}
        </Button>
      ) : null}
    </section>
  );
}

/**
 * The Board view (mockup `cpBoardTab`): five columns, one query per column with its own cursor
 * and total (plan R4), so a column never hides a campaign on another page.
 */
export function BoardView({ search }: { search: CampaignsSearch }) {
  const user = useCurrentUser();
  return (
    <div className="overflow-x-auto">
      <div className="grid auto-cols-[minmax(250px,1fr)] grid-flow-col items-start gap-3.5 px-6 pt-4 pb-6">
        {BOARD_COLUMNS.map((column) => (
          <Column key={column.key} column={column} search={search} viewerId={user.id} />
        ))}
      </div>
    </div>
  );
}
