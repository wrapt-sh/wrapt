import type { RunnerPairing, RunnerProfile } from '@wrapt/api-client/platform';
import { useMutation, useQuery } from '@tanstack/react-query';
import { guardedMutationFn } from '@/shell/sdk';
import { invalidateRunnerPairings } from './invalidation';
import { runnerPairingsQuery } from './queries';

/**
 * The pairings behind the runners shown (OV4b). A runner carries only a summary of its latest
 * pairing; whether it replaces a controller, its address and who paired it come from the list, so
 * the list is read only while a runner has a pairing.
 */
export function usePairings(runners: readonly RunnerProfile[]): readonly RunnerPairing[] {
  const wanted = runners.some((r) => r.pairing != null);
  const pairings = useQuery({ ...runnerPairingsQuery(), enabled: wanted });
  return wanted ? (pairings.data?.pairings ?? []) : [];
}

/** The pairing a runner's summary points at, once the list has it. */
export function pairingOf(
  pairings: readonly RunnerPairing[],
  runner: Pick<RunnerProfile, 'pairing'>,
): RunnerPairing | undefined {
  const id = runner.pairing?.id;
  return id === undefined ? undefined : pairings.find((p) => p.id === id);
}

/** A pending pairing of a brand-new machine: its runner cannot be enabled before it is confirmed. */
export const isWaiting = (pairing: RunnerPairing | undefined): boolean =>
  pairing?.state === 'pending' && !pairing.adopting;

/**
 * A pairing write: through the write guard, never retried, and only the runner list and the
 * pairings refetched after a success (ADR-0021 section 5a).
 */
export function usePairingWrite<V, R>(run: (vars: V) => Promise<R>, onDone?: (result: R) => void) {
  return useMutation<R, Error, V>({
    mutationFn: guardedMutationFn(run),
    retry: false,
    onSuccess: (result) => {
      void invalidateRunnerPairings();
      onDone?.(result);
    },
  });
}
