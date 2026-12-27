import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { guardedMutationFn } from '@/data/write-guard';
import { useShellServices } from '@/shell/services';
import type { SetupStep } from '@/shell/setup/api';
import { invalidateSetup } from '@/shell/setup/queries';
import { changeStep } from './api';

/** The variable of `useChangeStep`. */
export interface StepChange {
  step: Pick<SetupStep, 'id'>;
  action: 'dismiss' | 'reopen';
}

/**
 * Dismisses or reopens a setup step, then reads the steps, the instance and the checklist again.
 * The reads themselves are setup's (`setupStepsQuery` and friends): this screen, the Home
 * card and setup show one list.
 */
export function useChangeStep() {
  const { api } = useShellServices();
  return useMutation<SetupStep, Error, StepChange>({
    mutationFn: guardedMutationFn((change: StepChange) =>
      changeStep(api, change.step.id, change.action, newIdempotencyKey()),
    ),
    retry: false,
    onSettled: () => {
      void invalidateSetup(api);
    },
  });
}
