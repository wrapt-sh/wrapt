import { toApiError } from '@wrapt/api-client/query';
import { Button, cn } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { useState } from 'react';
import { notify, useCurrentUser } from '@/shell/sdk';
import { campaignQuery, isProposed, lifecycleAction, partnersQuery, tasksQuery } from '../api';
import { useCampaignLive } from '../hooks/useCampaignLive';
import { useSearchPatch } from '../hooks/useSearchPatch';
import { ACTION_LABEL, canEdit } from '../model';
import { PAGE_TABS, type CampaignSearch, type PageTab } from '../search-params';
import type { Campaign, LifecycleAction, Proposed } from '../types';
import { actionErrorText } from './action-error';
import { ActionBar, visibleActions } from './ActionBar';
import { CampaignActivity } from './CampaignActivity';
import { EditCampaignDialog } from './EditCampaignDialog';
import { LeadsTab } from './LeadsTab';
import { OverviewTab } from './OverviewTab';
import { PageHeader, StatusNotes } from './PageHeader';
import { PartnersTab } from './PartnersTab';
import { PauseDialog } from './PauseDialog';
import { ReadoutTab } from './ReadoutTab';
import { ReopenDialog } from './ReopenDialog';
import { StopDialog } from './StopDialog';
import { WorkTab } from './WorkTab';

const TAB_LABEL: Readonly<Record<PageTab, string>> = {
  overview: 'Overview',
  leads: 'Leads',
  work: 'Tasks and links',
  partners: 'Partners',
  readout: 'Readout',
  activity: 'Activity',
};

/** The mockup's `.cp-tabs`: the section nav under the header; the active tab is a raised pill. */
function Tabs({
  active,
  counts,
  onPick,
}: {
  active: PageTab;
  counts: Partial<Record<PageTab, number>>;
  onPick: (tab: PageTab) => void;
}) {
  return (
    <nav
      aria-label="Campaign sections"
      className="-mt-0.5 flex gap-1 self-stretch overflow-x-auto border-b border-line"
    >
      {PAGE_TABS.map((tab) => {
        const on = tab === active;
        const count = counts[tab];
        return (
          <button
            key={tab}
            type="button"
            aria-current={on ? 'true' : undefined}
            className={cn(
              'inline-flex h-[34px] flex-none items-center gap-1.5 rounded-md border border-transparent px-2.5 text-[12.5px] font-medium whitespace-nowrap text-fg-2 hover:bg-hover hover:text-fg focus-visible:outline-2 focus-visible:outline-accent',
              on && 'border-line-2 bg-surface text-fg shadow-sm',
            )}
            onClick={() => {
              onPick(tab);
            }}
          >
            {TAB_LABEL[tab]}
            {count !== undefined ? ' ' : null}
            {count !== undefined ? (
              <span className="font-mono text-[11px] text-fg-3">{count}</span>
            ) : null}
          </button>
        );
      })}
    </nav>
  );
}

type Dialog = 'edit' | 'pause' | 'reopen' | undefined;

function CampaignView({ campaign, search }: { campaign: Campaign; search: CampaignSearch }) {
  useCampaignLive(campaign.key);
  const user = useCurrentUser();
  const patchSearch = useSearchPatch<CampaignSearch>();
  const tasks = useQuery(tasksQuery(campaign.key));
  const partners = useQuery(partnersQuery(campaign.key));
  const [dialog, setDialog] = useState<Dialog>();
  const [stopClicked, setStopClicked] = useState(false);
  const [stopDismissed, setStopDismissed] = useState(false);
  const [proposal, setProposal] = useState<Proposed>();
  const [failure, setFailure] = useState<string>();

  const viewer = { id: user.id, role: user.role };
  const editable = canEdit(campaign, viewer);
  const admin = user.role === 'admin';
  const canStop = visibleActions(campaign, editable, admin).includes('stop');

  // A link from the board (`?action=stop`) opens the stop dialog once the page is ready; the
  // button opens it too. Both are derived, with no state copied from the URL.
  const stopRequested = stopClicked || (search.action === 'stop' && !stopDismissed);

  const closeStop = (open: boolean): void => {
    if (open) return;
    setStopClicked(false);
    setStopDismissed(true);
    if (search.action !== undefined) patchSearch({ action: undefined });
  };

  const run = useMutation({
    mutationFn: (action: LifecycleAction) =>
      lifecycleAction(campaign.key, action, {}, campaign.version),
    onSuccess: (result, action) => {
      if (isProposed(result)) setProposal(result);
      else notify({ title: `${campaign.key}: ${ACTION_LABEL[action]} done` });
    },
    onError: (error) => {
      // A 403 is the server saying this person may only read: a toast, not a guard line.
      if (toApiError(error).status === 403) notify({ title: actionErrorText(error) });
      else setFailure(actionErrorText(error));
    },
  });

  const onAction = (action: LifecycleAction): void => {
    setFailure(undefined);
    if (action === 'stop') setStopClicked(true);
    else if (action === 'pause') setDialog('pause');
    else if (action === 'reopen') setDialog('reopen');
    else run.mutate(action);
  };

  const tab = search.tab ?? 'overview';
  const counts: Partial<Record<PageTab, number>> = {
    ...(tasks.data ? { work: tasks.data.length } : {}),
    ...(partners.data ? { partners: partners.data.items.length } : {}),
  };
  const closeDialog = (open: boolean): void => {
    if (!open) setDialog(undefined);
  };

  return (
    <div className="h-full overflow-auto">
      <article
        aria-label={`Campaign ${campaign.name}`}
        className="mx-auto flex max-w-[980px] flex-col gap-[22px] px-7 pt-[22px] pb-10 max-[900px]:px-4"
      >
        <PageHeader campaign={campaign} tasks={tasks.data ?? []} proposal={proposal}>
          <ActionBar
            campaign={campaign}
            editable={editable}
            admin={admin}
            pending={run.isPending}
            onEdit={() => {
              setDialog('edit');
            }}
            onAction={onAction}
          />
          {failure ? (
            <p role="alert" className="text-[12.5px] text-bad-ink">
              {failure}
            </p>
          ) : null}
        </PageHeader>
        <StatusNotes campaign={campaign} />
        <Tabs
          active={tab}
          counts={counts}
          onPick={(next) => {
            patchSearch({ tab: next === 'overview' ? undefined : next });
          }}
        />
        {tab === 'overview' ? <OverviewTab campaign={campaign} editable={editable} /> : null}
        {tab === 'leads' ? <LeadsTab campaign={campaign} editable={editable} /> : null}
        {tab === 'work' ? <WorkTab campaign={campaign} editable={editable} /> : null}
        {tab === 'partners' ? (
          <PartnersTab campaign={campaign} editable={editable} partnerId={search.partner} />
        ) : null}
        {tab === 'readout' ? <ReadoutTab campaign={campaign} editable={editable} /> : null}
        {tab === 'activity' ? <CampaignActivity campaign={campaign} /> : null}
      </article>
      {dialog === 'edit' ? (
        <EditCampaignDialog
          campaign={campaign}
          open
          onOpenChange={closeDialog}
          onProposed={setProposal}
        />
      ) : null}
      {dialog === 'pause' ? (
        <PauseDialog campaign={campaign} open onOpenChange={closeDialog} onProposed={setProposal} />
      ) : null}
      {dialog === 'reopen' ? (
        <ReopenDialog
          campaign={campaign}
          open
          onOpenChange={closeDialog}
          onProposed={setProposal}
        />
      ) : null}
      {stopRequested && canStop ? (
        <StopDialog campaign={campaign} open onOpenChange={closeStop} onProposed={setProposal} />
      ) : null}
    </div>
  );
}

/**
 * The campaign page of `/campaigns/MC-n` (mockup `cpPage`): header, action bar, notes, tabs and
 * the dialogs. Who may edit is derived from the viewer and the campaign (plan R5); the server
 * stays the authority.
 */
export function CampaignPage({
  campaignKey,
  search = {},
}: {
  campaignKey: string;
  search?: CampaignSearch;
}) {
  const router = useRouter();
  const query = useQuery(campaignQuery(campaignKey));
  if (query.isPending)
    return (
      <p role="status" className="px-7 pt-[22px] text-md text-fg-3">
        Loading…
      </p>
    );
  if (query.isError) {
    const missing = toApiError(query.error).status === 404;
    return (
      <div role="alert" className="flex flex-col items-start gap-2 px-7 pt-[22px] text-md">
        <p className={missing ? 'text-fg-2' : 'text-bad-ink'}>
          {missing ? `No campaign ${campaignKey} was found.` : 'Could not load this campaign.'}
        </p>
        <div className="flex gap-2">
          {missing ? null : (
            <Button
              size="sm"
              onClick={() => {
                void query.refetch();
              }}
            >
              Try again
            </Button>
          )}
          <Button
            size="sm"
            onClick={() => {
              void router.navigate({ to: '/campaigns' } as never);
            }}
          >
            ← All campaigns
          </Button>
        </div>
      </div>
    );
  }
  return <CampaignView campaign={query.data} search={search} />;
}
