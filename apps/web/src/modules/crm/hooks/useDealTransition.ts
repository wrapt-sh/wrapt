import { toApiError, type ApiError } from '@wrapt/api-client/query';
import { useMutation, useMutationState } from '@tanstack/react-query';
import { useEffect, useRef, useState } from 'react';
import { closeDeal, invalidateCrm, reopenDeal, useDealPatch } from '../api';
import type { NextActionsChoice } from '../components/LostReasonDialog';
import type { Company, Deal, DealSummary, Stage } from '../types';

const KEY = ['crm', 'deal-transition'] as const;

/** The deal the drawer shows: the full deal when it has loaded, else its row in the company. */
export type SelectedDeal = Pick<DealSummary, 'key' | 'status' | 'stage'>;

/**
 * The stage changes of the selected deal (S3):
 * - open to another open stage is a patch of `stage` (the deal goes on top of that column);
 * - Won and Lost go through `:close`, and a closed deal changes outcome through `:close` too;
 * - a closed deal returns to an open stage through `:reopen` (a `409` names the other open deal).
 * Failures are kept under one mutation key so the notice anywhere in the drawer can show them.
 */
export function useDealTransition(company: Company | undefined, deal: Deal | undefined) {
  const patch = useDealPatch(deal?.key ?? '');
  const transition = useMutation({
    mutationKey: KEY,
    mutationFn: async ({
      to,
      from,
      reason,
      next,
    }: {
      to: Stage;
      from: SelectedDeal;
      reason?: string | null;
      next?: NextActionsChoice | undefined;
    }) => {
      const version = deal?.version;
      if (to.kind === 'open') return reopenDeal(from.key, { stage: to.key }, version);
      return closeDeal(
        from.key,
        {
          outcome: to.kind,
          ...(to.kind === 'lost' && reason ? { reason } : {}),
          ...(next ? { next_actions: next } : {}),
        },
        version,
      );
    },
    onSettled: () => invalidateCrm(company ? [company.key] : []),
  });

  // Closing asks first (CRM-FR-05 reason on Lost, ADR-0086 next-action task): the prompt is open
  // while `closing` is set.
  const [closing, setClosing] = useState<{ from: SelectedDeal; to: Stage } | undefined>();

  // The optimistic patch settles apart from the mutation above: refresh the company's deal list
  // (the company entity embeds every deal) when it does.
  const pending = useRef(false);
  useEffect(() => {
    if (pending.current && !patch.isPending && company) void invalidateCrm([company.key]);
    pending.current = patch.isPending;
  }, [patch.isPending, company]);

  return {
    /** Move the selected deal to `to` (any stage of the pipeline). */
    setStage: (from: SelectedDeal, to: Stage): void => {
      if (from.stage === to.key) return;
      if (from.status === 'open' && to.kind === 'open') patch.mutate({ stage: to.key });
      else if (to.kind === 'lost' || (to.kind === 'won' && deal?.next_action))
        setClosing({ from, to });
      else transition.mutate({ from, to });
    },
    /** The stage change waiting for an answer in the close prompt. */
    closing,
    hasNextAction: deal?.next_action != null,
    confirmClose: (reason: string | null, next?: NextActionsChoice): void => {
      if (!closing) return;
      transition.mutate({ ...closing, reason, next });
      setClosing(undefined);
    },
    cancelClose: (): void => {
      setClosing(undefined);
    },
    isPending: transition.isPending || patch.isPending,
    disabled: deal === undefined || patch.writeState.disabled,
  };
}

/** The latest failure of a stage change, from whichever control raised it. */
export function useTransitionError(): ApiError | undefined {
  const latest = useMutationState({
    filters: { mutationKey: KEY },
    select: (m) => ({ at: m.state.submittedAt, status: m.state.status, error: m.state.error }),
  })
    .sort((a, b) => a.at - b.at)
    .at(-1);
  return latest?.status === 'error' && latest.error ? toApiError(latest.error) : undefined;
}
