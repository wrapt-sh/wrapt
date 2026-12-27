import { ApiError, newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { useCallback, useLayoutEffect, useRef, useState, useSyncExternalStore } from 'react';
import { getDataLayer } from '@/data/current';
import { notify } from '@/data/notify';
import { guardedMutationFn } from '@/data/write-guard';
import { useShellServices } from '@/shell/services';
import {
  classifyDecisionError,
  decide,
  invalidateReview,
  type ApproveBody,
  type DecisionFailure,
  type ProposalAction,
  type RejectBody,
} from './api';
import { outcomeLabels } from './labels';
import { outcomeOf } from './model';

export interface DecisionRequest {
  key: string;
  generation: number;
  version: number;
  action: ProposalAction;
  body: ApproveBody | RejectBody;
  idempotencyKey: string;
}
export interface DecisionIssue {
  request: DecisionRequest;
  problem: DecisionFailure;
}

/**
 * Generation has no subscription. A quarantine changes the query cache, which the listener sees;
 * a slow interval is the backstop while a draft, dialog or recovery panel is open.
 */
export function useReviewGeneration(active: boolean) {
  const layer = getDataLayer();
  const subscribe = useCallback(
    (onChange: () => void) => {
      if (!active) return () => undefined;
      const off = layer.queryClient.getQueryCache().subscribe(onChange);
      const timer = setInterval(onChange, 250);
      return () => {
        off();
        clearInterval(timer);
      };
    },
    [layer, active],
  );
  return useSyncExternalStore(subscribe, layer.generation.current, layer.generation.current);
}

/** One entry point for every decision, including manual retries and stale recovery. */
export function useDecision(proposalKey: string) {
  const { api } = useShellServices();
  const layer = getDataLayer();
  const openKey = useRef(proposalKey);
  const alive = useRef(false);
  const inFlight = useRef(false);
  const [failure, setFailure] = useState<DecisionIssue>();
  useLayoutEffect(() => {
    openKey.current = proposalKey;
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, [proposalKey]);
  const current = (request: DecisionRequest) =>
    alive.current &&
    request.key === openKey.current &&
    request.generation === layer.generation.current();
  const mutation = useMutation<Awaited<ReturnType<typeof decide>>, Error, DecisionRequest>({
    retry: false,
    mutationFn: guardedMutationFn((request: DecisionRequest) => {
      if (request.generation !== layer.generation.current())
        throw new ApiError({ kind: 'forbidden', status: 403, message: 'Access changed' });
      return decide(api, request.key, request.action, {
        body: request.body,
        version: request.version,
        idempotencyKey: request.idempotencyKey,
      });
    }),
    onSuccess: (response, request) => {
      if (!current(request)) return;
      setFailure(undefined);
      void invalidateReview(layer);
      notify({ title: outcomeLabels[outcomeOf(response.proposal)] });
    },
    onError: (error, request) => {
      if (!current(request)) return;
      const problem = classifyDecisionError(error);
      setFailure({ request, problem });
      void invalidateReview(layer);
      switch (problem.kind) {
        // mail_not_enabled: the card shows the reconnect prompt; the proposal stays open.
        case 'stale':
        case 'revert_conflict':
        case 'validation':
        case 'mail_not_enabled':
          break;
        case 'version_conflict':
          notify({ title: 'This proposal changed while you were looking' });
          break;
        case 'retry_refused':
          notify({ title: 'This email is not retried: check your Sent folder first' });
          break;
        case 'conflict':
          notify({ title: 'Already decided' });
          break;
        case 'forbidden':
          notify({ title: "You can't make this decision" });
          break;
        case 'not_found':
          notify({ title: 'Proposal not found' });
          break;
        case 'blocked':
          notify({ title: toApiError(error).message });
          break;
        case 'retryable':
          notify({
            title: 'Could not make this decision',
            action: {
              label: 'Retry',
              onClick: () => {
                if (current(request)) void send(request);
              },
            },
          });
          break;
      }
    },
  });
  async function send(request: DecisionRequest): Promise<boolean> {
    if (inFlight.current || !current(request)) return false;
    inFlight.current = true;
    setFailure(undefined);
    try {
      await mutation.mutateAsync(request);
      return current(request);
    } catch {
      return false;
    } finally {
      inFlight.current = false;
    }
  }
  const generation = useReviewGeneration(!!failure);
  const visibleFailure =
    failure?.request.key === proposalKey && failure.request.generation === generation
      ? failure
      : undefined;
  if (failure && !visibleFailure) setFailure(undefined);
  return {
    pending: mutation.isPending,
    failure: visibleFailure,
    clearFailure: () => {
      setFailure(undefined);
    },
    run: (action: ProposalAction, body: ApproveBody | RejectBody, version: number) =>
      send({
        key: proposalKey,
        generation: layer.generation.current(),
        version,
        action,
        body: structuredClone(body),
        idempotencyKey: newIdempotencyKey(),
      }),
  };
}
