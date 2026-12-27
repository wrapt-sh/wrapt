import { Button, Icon } from '@wrapt/ui';
import { useRouter } from '@tanstack/react-router';
import { Plus } from 'lucide-react';
import { useCallback, useState } from 'react';
import { useCurrentUser, useShortcut, useShortcutScope, ViewBarSlot } from '@/shell/sdk';
import { useSearchPatch } from '../hooks/useSearchPatch';
import { listRequest } from '../list-model';
import {
  CAMPAIGN_VIEWS,
  isImportView,
  viewOf,
  type CampaignsSearch,
  type CampaignView,
} from '../search-params';
import { BoardView } from './BoardView';
import { CalendarView } from './CalendarView';
import { ImportPage } from './import/ImportPage';
import { ExtraFilters, PrimaryFilters } from './ListControls';
import { ListView } from './ListView';
import { NewCampaignDialog } from './NewCampaignDialog';
import { PortfolioView } from './PortfolioView';

const VIEW_LABEL: Readonly<Record<CampaignView, string>> = {
  list: 'List',
  board: 'Board',
  calendar: 'Calendar',
  portfolio: 'Portfolio',
};

/**
 * `/campaigns` (mockup `vCampaigns`): the view tabs (List, Board, Calendar, Portfolio) in the
 * shell's view bar, the filters, the primary "New campaign" button and the New campaign dialog
 * (`?new=1`, the `c` key). The extra controls of plan R6 (channel, text, sort, group by) sit in a
 * row under the bar on the list and the board. The Calendar and the Portfolio read their own
 * endpoints with the status, type and owner filters and the `from` and `to` range (CM7b).
 */
export function CampaignList({ search }: { search: CampaignsSearch }) {
  const router = useRouter();
  const user = useCurrentUser();
  const patch = useSearchPatch();
  const view = viewOf(search);
  const [subline, setSubline] = useState<string>();
  const onSubline = useCallback((text: string | undefined) => {
    setSubline(text);
  }, []);
  const openNew = (): void => {
    patch({ new: 1 });
  };
  useShortcutScope('list:campaigns');
  useShortcut({
    id: 'campaigns.new',
    keys: 'c',
    scope: 'list:campaigns',
    group: 'Campaigns',
    label: 'New campaign',
    run: openNew,
  });
  const open = useCallback(
    (key: string): void => {
      void router.navigate({ to: '/campaigns/$key', params: { key } } as never);
    },
    [router],
  );
  // `?view=import` is the Ad import screen (CM6d): it has no view bar, filters or list.
  if (isImportView(search)) return <ImportPage />;
  // Status, type and owner filter every view; channel, text, sort and group are list and board only.
  const extraFilters = view === 'list' || view === 'board';
  return (
    <div>
      <ViewBarSlot placement="tabs">
        <nav aria-label="Campaign views" className="flex items-center gap-1 py-1">
          {CAMPAIGN_VIEWS.map((v) => (
            <button
              key={v}
              type="button"
              aria-current={view === v ? 'page' : undefined}
              className="inline-flex h-6.5 items-center rounded-sm border border-transparent px-2.5 text-md font-medium whitespace-nowrap text-fg-2 hover:bg-hover hover:text-fg aria-[current=page]:border-line-2 aria-[current=page]:bg-surface aria-[current=page]:text-fg aria-[current=page]:shadow-sm"
              onClick={() => {
                patch({ view: v === 'list' ? undefined : v });
              }}
            >
              {VIEW_LABEL[v]}
            </button>
          ))}
        </nav>
      </ViewBarSlot>
      <ViewBarSlot placement="end">
        {subline && view === 'list' ? (
          <p className="text-sm whitespace-nowrap text-fg-3" aria-live="polite">
            {subline}
          </p>
        ) : null}
        <PrimaryFilters search={search} patch={patch} />
        <Button variant="primary" size="sm" onClick={openNew}>
          <Icon icon={Plus} size={14} />
          New campaign
        </Button>
      </ViewBarSlot>
      {extraFilters ? (
        <div className="px-6 pt-4">
          <ExtraFilters search={search} patch={patch} />
        </div>
      ) : null}
      {view === 'list' ? (
        <ListView request={listRequest(search, user.id)} onOpen={open} onSubline={onSubline} />
      ) : view === 'board' ? (
        <BoardView search={search} />
      ) : view === 'calendar' ? (
        <CalendarView search={search} onOpen={open} />
      ) : (
        <PortfolioView search={search} onOpen={open} />
      )}
      <NewCampaignDialog
        open={search.new === 1}
        onOpenChange={(next) => {
          if (!next) patch({ new: undefined });
        }}
      />
    </div>
  );
}
