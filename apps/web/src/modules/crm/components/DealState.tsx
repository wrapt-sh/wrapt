import { Button, Icon, Menu, MenuContent, MenuItem, MenuTrigger } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { RotateCcw } from 'lucide-react';
import { EntityLink } from '@/shell/sdk';
import { existingOf } from '../api';
import { fmtDate } from '../format';
import {
  useDealTransition,
  useTransitionError,
  type SelectedDeal,
} from '../hooks/useDealTransition';
import { LostReasonDialog, WonNextActionDialog } from './LostReasonDialog';
import type { Company, Deal, DealSummary, Pipeline } from '../types';

interface DealProps {
  company: Company | undefined;
  /** The selected deal's row in the company. */
  summary: DealSummary | undefined;
  /** The selected deal in full; its `version` is the precondition of every change. */
  deal: Deal | undefined;
  pipeline: Pipeline | undefined;
}

/** What the drawer knows of the selected deal: the full deal once loaded, else its row. */
export const selectedOf = (summary: DealSummary, deal: Deal | undefined): SelectedDeal =>
  deal ?? summary;

/** The prompt a move to Won or Lost opens: reason (Lost) and the next-action task (ADR-0086). */
export function ClosePrompt({
  transition,
  pipeline,
  company,
}: {
  transition: ReturnType<typeof useDealTransition>;
  pipeline: Pipeline | undefined;
  company: Company | undefined;
}) {
  const { closing } = transition;
  const name = company?.name ?? '';
  return (
    <>
      <LostReasonDialog
        open={closing?.to.kind === 'lost'}
        company={name}
        reasons={pipeline?.lost_reasons ?? []}
        hasNextAction={transition.hasNextAction}
        onSubmit={transition.confirmClose}
        onOpenChange={(next) => {
          if (!next) transition.cancelClose();
        }}
      />
      <WonNextActionDialog
        open={closing?.to.kind === 'won'}
        company={name}
        onSubmit={(next) => {
          transition.confirmClose(null, next);
        }}
        onOpenChange={(next) => {
          if (!next) transition.cancelClose();
        }}
      />
    </>
  );
}

/** The failure of the last stage change, with a way to the other open deal on a `409`. */
export function TransitionNotice() {
  const error = useTransitionError();
  if (!error) return null;
  const other = existingOf(error);
  return (
    <p role="alert" className="text-sm text-bad-ink">
      {error.status === 409 && other
        ? 'This company already has an open deal. '
        : error.message || 'Could not change the stage. '}
      {other ? (
        <EntityLink refId={other} className="font-medium underline">
          Open it
        </EntityLink>
      ) : null}
    </p>
  );
}

/**
 * A won or lost deal: its outcome, the day, the reason, and Reopen into an open stage.
 * Nothing for an open deal.
 */
export function ClosedDealNotice(props: DealProps) {
  const { summary, deal, pipeline } = props;
  const transition = useDealTransition(props.company, deal);
  if (!summary) return null;
  const selected = selectedOf(summary, deal);
  if (selected.status !== 'won' && selected.status !== 'lost') return null;
  const closedAt = (deal ?? summary).closed_at;
  const reason = (deal ?? summary).lost_reason;
  return (
    <>
      <ClosePrompt transition={transition} pipeline={pipeline} company={props.company} />
      <div
        role="status"
        aria-label="Deal outcome"
        className="flex flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-[12.5px]"
      >
        <span className="grow">
          <b className="font-semibold">{selected.status === 'won' ? 'Won' : 'Lost'}</b>
          {closedAt ? ` on ${fmtDate(closedAt)}` : ''}
          {reason ? <span className="text-fg-3"> · {reason}</span> : null}
        </span>
        <Menu>
          <MenuTrigger
            render={<Button size="sm" disabled={transition.disabled || pipeline === undefined} />}
          >
            <Icon icon={RotateCcw} size={12} />
            Reopen
          </MenuTrigger>
          <MenuContent>
            {(pipeline?.stages ?? [])
              .filter((s) => s.kind === 'open')
              .map((stage) => (
                <MenuItem
                  key={stage.key}
                  onClick={() => {
                    transition.setStage(selected, stage);
                  }}
                >
                  Reopen in {stage.name}
                </MenuItem>
              ))}
          </MenuContent>
        </Menu>
      </div>
    </>
  );
}

/**
 * The other deals of the company, when it has more than one. In the drawer each opens that deal's
 * drawer; on the full page (`page`) each is that deal's page, so the selection stays in the address.
 */
export function DealList({
  deals,
  selected,
  page = false,
}: {
  deals: readonly DealSummary[];
  selected: string;
  page?: boolean;
}) {
  if (deals.length < 2) return null;
  return (
    <nav
      aria-label="Deals of this company"
      className="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm text-fg-3"
    >
      <span>Deals</span>
      {deals.map((d) => {
        const className =
          d.key === selected ? 'font-medium text-fg' : 'hover:text-fg hover:underline';
        const label = `${d.stage_name}${d.closed_at ? ` ${fmtDate(d.closed_at)}` : ''}`;
        return page ? (
          <Link
            key={d.key}
            to="/crm/deals/$key"
            params={{ key: d.key }}
            aria-current={d.key === selected ? 'true' : undefined}
            className={className}
          >
            {label}
          </Link>
        ) : (
          <EntityLink
            key={d.key}
            refId={d.key}
            aria-current={d.key === selected ? 'true' : undefined}
            className={className}
          >
            {label}
          </EntityLink>
        );
      })}
    </nav>
  );
}
