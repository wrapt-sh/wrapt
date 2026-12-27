import { ApiError, newIdempotencyKey } from '@wrapt/api-client/query';
import type {
  AiPayerChoice,
  AiPayerView,
  PooledAcceptance,
  SetAiPayer,
} from '@wrapt/api-client/platform';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState, type ReactNode } from 'react';
import { guardedMutationFn } from '@/data/write-guard';
import { isStepUpRequired, useStepUp } from '@/shell/auth/StepUp';
import { writeErrorMessage } from '@/shell/states/write-error';
import { PAYER_ACCEPT, PAYER_ACCEPT_REFERENCE } from './copy';
import { saveAiPayer } from './api';
import { aiPayerQuery, FIRST_INVITE_KEY, pooledAcceptancesQuery } from './queries';

/**
 * The acceptance of pooled seats the server already holds. The payer view carries it only while
 * the current choice is pooled (it joins through the choice), but the server reuses a recorded
 * acceptance for any later pooled choice, so the list of acceptances is read independently and
 * the newest one counts. `null` until one is recorded (or while the list loads).
 */
export function useRecordedAcceptance(view: AiPayerView | undefined): PooledAcceptance | null {
  const list = useQuery(pooledAcceptancesQuery());
  return view?.acceptance ?? list.data?.[0] ?? null;
}

/** What stops *Save choice*, in the mockup's words; `null` when the choice can be saved. */
export function payerProblem(
  view: AiPayerView,
  value: AiPayerChoice | null,
  accepted: boolean,
  recorded: PooledAcceptance | null,
): string | null {
  if (value === null || value === 'bring_your_own')
    return 'Choose Company account or Pooled seats.';
  const option = view.options.find((o) => o.choice === value);
  if (option && !option.selectable) return option.reason ?? 'This choice is not available.';
  if (value === 'pooled_seats' && !accepted && recorded === null)
    return 'Tick the acceptance to choose pooled seats.';
  return null;
}

/** The body of the patch: the acceptance goes along only when none is recorded yet. */
export function payerBody(
  value: AiPayerChoice,
  accepted: boolean,
  recorded: PooledAcceptance | null,
): SetAiPayer {
  if (value === 'pooled_seats' && accepted && recorded === null)
    return {
      choice: value,
      acceptance: { note: PAYER_ACCEPT, reference: PAYER_ACCEPT_REFERENCE },
    };
  return { choice: value };
}

/** The picked choice and the acceptance tick of one open choice; it starts from the stored choice. */
export function usePayerForm(view: AiPayerView | undefined) {
  const [picked, setPicked] = useState<AiPayerChoice | null | undefined>(undefined);
  const [accepted, setAccepted] = useState(false);
  const value = picked === undefined ? (view?.choice ?? null) : picked;
  return {
    value,
    accepted,
    pick: (next: AiPayerChoice) => {
      setPicked(next);
    },
    accept: setAccepted,
  };
}

/** The sentence for a refused save: the server's reason for a conflict, else the usual write error. */
function saveErrorMessage(error: unknown): string {
  if (error instanceof ApiError && error.kind === 'conflict' && error.problem?.detail)
    return error.problem.detail;
  return writeErrorMessage(error, 'save the choice');
}

/**
 * The write behind *Save choice* (the inline row and the Who pays dialog). Recording a first
 * pooled acceptance answers `step_up_required`: the shared prompt shows and the same button saves
 * again after the sign-in. A saved choice refreshes the card and the checklist.
 */
export function useSaveAiPayer(): {
  save: (body: SetAiPayer, onSaved: (view: AiPayerView) => void) => void;
  pending: boolean;
  error: string;
  stepUp: ReactNode;
  reset: () => void;
} {
  const queryClient = useQueryClient();
  const stepUp = useStepUp();
  const write = useMutation({
    gcTime: 0,
    retry: false,
    mutationFn: guardedMutationFn((v: { body: SetAiPayer; idempotencyKey: string }) =>
      saveAiPayer(v.body, v.idempotencyKey),
    ),
  });
  return {
    save: (body, onSaved) => {
      write.mutate(
        { body, idempotencyKey: newIdempotencyKey() },
        {
          onSuccess: (view) => {
            stepUp.dismiss();
            void queryClient.invalidateQueries({ queryKey: aiPayerQuery().queryKey });
            void queryClient.invalidateQueries({ queryKey: pooledAcceptancesQuery().queryKey });
            void queryClient.invalidateQueries({ queryKey: FIRST_INVITE_KEY });
            onSaved(view);
          },
          onError: (failure) => {
            stepUp.handle(failure);
          },
        },
      );
    },
    pending: write.isPending,
    error: write.isError && !isStepUpRequired(write.error) ? saveErrorMessage(write.error) : '',
    stepUp: stepUp.prompt,
    reset: () => {
      write.reset();
      stepUp.dismiss();
    },
  };
}
