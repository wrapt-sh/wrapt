import { Button, cn, Icon, Meter, Pill } from '@wrapt/ui';
import { useRouter } from '@tanstack/react-router';
import { CalendarDays, Info } from 'lucide-react';
import type { ReactNode } from 'react';
import { EntityChip } from '@/shell/sdk';
import { budgetMeterClass, burnRatio, formatDay, formatMoney, stopReasonLabel } from '../model';
import { moneyOrDash, singleMoney } from '../currency-model';
import { percent } from '../page-model';
import type { Campaign, Proposed, TaskIndexRow } from '../types';
import { OwnerCell, StatusPill, TypeChip } from './CampaignParts';
import { datesText } from './ListView';

const NOTE = 'flex flex-wrap items-center gap-2 rounded-[7px] border px-2.5 py-[7px] text-[12.5px]';

/** The budget row of the mockup: a meter, spent against planned per currency, and task chips. */
function BudgetRow({ campaign, tasks }: { campaign: Campaign; tasks: readonly TaskIndexRow[] }) {
  const planned = campaign.budget_planned;
  const spent = singleMoney(campaign.spend_total);
  const ratio = burnRatio(spent, planned);
  const none = spent === undefined;
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-[12.5px]">
      <span className="text-fg-3">Budget</span>
      <span className="flex min-w-[180px] flex-1 items-center gap-2.5">
        <Meter
          label="Budget used"
          value={ratio === undefined ? (none ? 0 : null) : ratio * 100}
          className={cn('max-w-[260px] flex-1', budgetMeterClass(ratio))}
        />
        {none ? (
          <b className="font-medium">No spend entered</b>
        ) : (
          <b className="font-medium">{moneyOrDash(campaign.spend_total)}</b>
        )}
        {planned ? (
          <span className="text-fg-3">
            {none ? 'planned' : 'of'} {formatMoney(planned)}
            {ratio === undefined ? '' : ` (${percent(ratio)})`}
          </span>
        ) : (
          <span className="text-fg-3">No budget planned</span>
        )}
      </span>
      {tasks.slice(0, 3).map((t) => (
        <EntityChip key={t.task_key} refId={t.task_key} title={t.title} />
      ))}
    </div>
  );
}

/** The stopped and paused notes of the mockup, and the closed banner (read-only). */
export function StatusNotes({ campaign }: { campaign: Campaign }) {
  if (campaign.status === 'closed')
    return (
      <div role="note" className={`${NOTE} border-line`}>
        <Icon icon={Info} size={14} />
        <span className="min-w-0 flex-1">
          <b className="font-medium">Closed.</b> This campaign is read-only.
        </span>
      </div>
    );
  if (campaign.status === 'stopped' && campaign.stop) {
    const { stop } = campaign;
    return (
      <div role="note" className={`${NOTE} border-bad`}>
        <Icon icon={Info} size={14} />
        <span className="min-w-0 flex-1">
          <b className="font-medium">Stopped {formatDay(stop.at)}</b> by {stop.by.name}:{' '}
          {stopReasonLabel(stop.reason)}.{stop.note ? ` ${stop.note}.` : ''} Results keep arriving.
        </span>
      </div>
    );
  }
  if (campaign.status === 'paused' && campaign.paused_note)
    return (
      <div role="note" className={`${NOTE} border-warn`}>
        <Icon icon={Info} size={14} />
        <span className="min-w-0 flex-1">{campaign.paused_note}</span>
      </div>
    );
  return null;
}

/**
 * The header of `cpPage`: the back button, the meta row (key, status, type, owner, dates), the
 * name, the budget row and the action bar (children). A mutation that answered 202 shows the
 * "Needs review" pill with the proposal.
 */
export function PageHeader({
  campaign,
  tasks,
  proposal,
  children,
}: {
  campaign: Campaign;
  tasks: readonly TaskIndexRow[];
  proposal: Proposed | undefined;
  children: ReactNode;
}) {
  const router = useRouter();
  return (
    <header className="flex flex-col gap-2">
      <Button
        variant="ghost"
        size="sm"
        className="-ml-2 self-start"
        onClick={() => {
          void router.navigate({ to: '/campaigns' } as never);
        }}
      >
        ← All campaigns
      </Button>
      <div className="flex flex-wrap items-center gap-x-3.5 gap-y-1.5 text-[12.5px] text-fg-2">
        <span className="font-mono text-fg-3">{campaign.key}</span>
        <StatusPill status={campaign.status} />
        <TypeChip type={campaign.type} />
        <OwnerCell owner={campaign.owner} />
        <span className="inline-flex items-center gap-1.5">
          <Icon icon={CalendarDays} size={14} />
          {datesText(campaign)}
        </span>
        {proposal ? (
          <span role="status" className="inline-flex items-center gap-1.5">
            <Pill variant="accent">Needs review</Pill>
            <span className="text-fg-3">Proposed as {proposal.proposal}</span>
          </span>
        ) : null}
      </div>
      <h2 className="text-[21px] leading-[1.25] font-semibold tracking-[-0.015em]">
        {campaign.name}
      </h2>
      <BudgetRow campaign={campaign} tasks={tasks} />
      {children}
    </header>
  );
}
