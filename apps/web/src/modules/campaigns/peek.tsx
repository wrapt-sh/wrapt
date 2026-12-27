import { toApiError } from '@wrapt/api-client/query';
import { Button, buttonVariants, Icon } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { CalendarDays } from 'lucide-react';
import { useState } from 'react';
import { notify, useCurrentUser, type PeekComponentProps } from '@/shell/sdk';
import { isProposed, lifecycleAction } from './api';
import { actionErrorText } from './components/action-error';
import { visibleActions } from './components/ActionBar';
import { OwnerCell, StatusPill, TypeChip } from './components/CampaignParts';
import { moneyOrDash } from './currency-model';
import { ACTION_LABEL, canEdit, formatDayYear, formatMoney, formatRange } from './model';
import { DIRECTION_LABEL } from './page-model';
import { useCampaign } from './refs';
import type { Campaign, LifecycleAction } from './types';

/*
 * The peek of `?peek=MC-n` (plan task 12): the header of the campaign page in a drawer. The
 * actions that need a form (Pause, Stop, Reopen) are links to the page, where the dialog is; the
 * others call the server at once. Who may act is the page's rule (`visibleActions`).
 */

const TITLE = 'text-[19px] leading-[1.3] font-semibold tracking-[-0.015em] outline-none';

/** Actions with a dialog on the page; the peek sends the viewer there. */
const NEEDS_DIALOG: readonly LifecycleAction[] = ['pause', 'stop', 'reopen'];

const PEEK_LABEL: Partial<Record<LifecycleAction, string>> = {
  stop: 'Stop…',
  pause: 'Pause…',
  measure: 'Start measuring',
};

const actionLabel = (action: LifecycleAction): string => PEEK_LABEL[action] ?? ACTION_LABEL[action];

/** "Signups: higher is better, target 120 by Nov 20, 2026", or undefined without a goal. */
export function goalLine(campaign: Pick<Campaign, 'goal'>): string | undefined {
  const goal = campaign.goal;
  if (!goal) return undefined;
  return `${goal.metric_name}: ${DIRECTION_LABEL[goal.direction].toLowerCase()}, target ${goal.target.toLocaleString('en-US')} by ${formatDayYear(goal.due_date)}`;
}

function PeekActions({ campaign }: { campaign: Campaign }) {
  const user = useCurrentUser();
  const [failure, setFailure] = useState<string>();
  const editable = canEdit(campaign, { id: user.id, role: user.role });
  const actions = visibleActions(campaign, editable, user.role === 'admin');
  const run = useMutation({
    mutationFn: (action: LifecycleAction) =>
      lifecycleAction(campaign.key, action, {}, campaign.version),
    onSuccess: (result, action) => {
      if (!isProposed(result)) notify({ title: `${campaign.key}: ${ACTION_LABEL[action]} done` });
      else notify({ title: `${campaign.key}: proposed as ${result.proposal}` });
    },
    onError: (error) => {
      if (toApiError(error).status === 403) notify({ title: actionErrorText(error) });
      else setFailure(actionErrorText(error));
    },
  });
  if (actions.length === 0) return null;
  return (
    <div className="flex flex-col gap-2">
      <div role="group" aria-label="Campaign actions" className="flex flex-wrap gap-2">
        {actions.map((action) =>
          NEEDS_DIALOG.includes(action) ? (
            <Link
              key={action}
              to="/campaigns/$key"
              params={{ key: campaign.key }}
              search={action === 'stop' ? ({ action: 'stop' } as const) : {}}
              className={buttonVariants({ size: 'sm' })}
            >
              {actionLabel(action)}
            </Link>
          ) : (
            <Button
              key={action}
              size="sm"
              variant={action === 'launch' || action === 'resume' ? 'primary' : 'default'}
              disabled={run.isPending}
              onClick={() => {
                setFailure(undefined);
                run.mutate(action);
              }}
            >
              {actionLabel(action)}
            </Button>
          ),
        )}
      </div>
      {failure ? (
        <p role="alert" className="text-[12.5px] text-bad-ink">
          {failure}
        </p>
      ) : null}
    </div>
  );
}

/** `?peek=MC-n`: name, meta row, budget, goal, the actions the viewer may press, a page link. */
export function CampaignPeek({ refId, titleProps }: PeekComponentProps) {
  const { campaign, failed } = useCampaign(refId);
  if (failed || !campaign)
    return (
      <>
        <h2 {...titleProps} className={TITLE}>
          Campaign
        </h2>
        {failed ? (
          <p className="text-md text-fg-2">Could not load this campaign.</p>
        ) : (
          <p role="status" className="text-md text-fg-2">
            Loading…
          </p>
        )}
      </>
    );
  const goal = goalLine(campaign);
  return (
    <section aria-label={`Campaign ${campaign.name}`} className="flex flex-col gap-3.5">
      <div>
        <h2 {...titleProps} className={TITLE}>
          {campaign.name}
        </h2>
        <p className="font-mono text-xs text-fg-3">{campaign.key}</p>
      </div>
      <div className="flex flex-wrap items-center gap-x-3.5 gap-y-1.5 text-[12.5px] text-fg-2">
        <StatusPill status={campaign.status} />
        <TypeChip type={campaign.type} />
        <OwnerCell owner={campaign.owner} />
        <span className="inline-flex items-center gap-1.5">
          <Icon icon={CalendarDays} size={14} />
          {formatRange(campaign.start, campaign.end)}
        </span>
      </div>
      <dl className="grid grid-cols-[auto_1fr] items-center gap-x-4 gap-y-1.5 text-sm">
        <dt className="text-fg-2">Spend</dt>
        <dd>
          {moneyOrDash(campaign.spend_total)}
          {campaign.budget_planned ? (
            <span className="text-fg-3"> of {formatMoney(campaign.budget_planned)}</span>
          ) : null}
        </dd>
        <dt className="text-fg-2">Goal</dt>
        <dd>{goal ?? <span className="text-fg-3">No goal set</span>}</dd>
      </dl>
      <PeekActions campaign={campaign} />
      <Link
        to="/campaigns/$key"
        params={{ key: campaign.key }}
        className="self-start text-sm text-accent-ink hover:underline focus-visible:outline-2 focus-visible:outline-accent"
      >
        Open campaign
      </Link>
    </section>
  );
}
