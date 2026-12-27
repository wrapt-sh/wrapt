import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useEffect, useRef, useState } from 'react';
import { guardedMutationFn, invalidateQueries, notify } from '@/shell/sdk';
import {
  approveProposal,
  rejectProposal,
  type CurrentTarget,
  type DecisionFailure,
  type DecisionResult,
  type RejectReasonCode,
} from '../proposals';
import { decisionText, type Shown } from '../review-model';
import { LIST_RECOUNT_MS, refreshListCounts } from './useReviews';

/** What a `409 proposal_stale` left: the target now, the proposal's version, and the edit. */
export interface StaleState {
  current: CurrentTarget | undefined;
  /** The version the stale response says the proposal has now (its `ETag`). */
  proposalVersion: number | undefined;
  edits: Record<string, unknown> | undefined;
}

/** Shell proposals (the reviews, each proposal read) read again. */
const proposalsFilter = () => ({
  predicate: (q: { queryKey: readonly unknown[] }): boolean => {
    const [scope, kind, name] = q.queryKey;
    return (
      scope === 'shell' &&
      ((kind === 'list' && name === 'proposals') || (kind === 'aux' && name === 'proposal'))
    );
  },
});

const FAILURE_TEXT: Partial<Record<DecisionFailure['kind'], string>> = {
  changed: 'This proposal changed while you were looking',
  decided: 'Already decided',
  forbidden: "You can't make this decision",
  not_found: 'Proposal not found',
};

/**
 * The decisions of the *Waiting for review* section (D8). Each sends the proposal's `version` as
 * `If-Match` and its own `Idempotency-Key`. On success the proposal is hidden at once, the reads
 * are refreshed and Loops' own counts are read again now and once more after `LIST_RECOUNT_MS`.
 * A `412` reads the proposal again and keeps what was typed; a `409 proposal_stale` keeps the
 * edit and holds the target's current value for *Review again*, which approves with the target
 * version, the refreshed proposal version and a new key.
 */
export function useDecisions() {
  const [hidden, setHidden] = useState<ReadonlySet<string>>(new Set());
  const [busy, setBusy] = useState<ReadonlySet<string>>(new Set());
  const [stale, setStale] = useState<ReadonlyMap<string, StaleState>>(new Map());
  const timers = useRef<number[]>([]);
  useEffect(
    () => () => {
      for (const t of timers.current) window.clearTimeout(t);
    },
    [],
  );

  const mark = (key: string, on: boolean): void => {
    setBusy((set) => {
      const next = new Set(set);
      if (on) next.add(key);
      else next.delete(key);
      return next;
    });
  };
  const afterDecision = (): void => {
    void invalidateQueries(proposalsFilter());
    void refreshListCounts();
    timers.current.push(
      window.setTimeout(() => {
        // The page may be gone and its data layer with it; the recount is only a refresh.
        refreshListCounts().catch(() => undefined);
      }, LIST_RECOUNT_MS),
    );
  };

  /** Sends one decision; true when it was made. */
  async function run(
    shown: Shown,
    action: 'approve' | 'reject',
    send: (version: number) => Promise<DecisionResult>,
    version: number = shown.proposal.version,
    edits?: Record<string, unknown>,
  ): Promise<boolean> {
    const key = shown.proposal.key;
    mark(key, true);
    try {
      const result = await guardedMutationFn(send)(version);
      if (result.ok) {
        setHidden((set) => new Set(set).add(key));
        setStale((map) => {
          const next = new Map(map);
          next.delete(key);
          return next;
        });
        notify({ title: decisionText(shown.proposal, action) });
        afterDecision();
        return true;
      }
      const failure = result.failure;
      if (failure.kind === 'stale') {
        setStale((map) =>
          new Map(map).set(key, {
            current: failure.current,
            proposalVersion: failure.proposalVersion,
            edits,
          }),
        );
        void invalidateQueries(proposalsFilter());
      } else {
        if (failure.kind === 'decided' || failure.kind === 'not_found') {
          setHidden((set) => new Set(set).add(key));
        }
        // Read the proposal again before saying so, so the next try carries the version it read.
        await invalidateQueries(proposalsFilter());
        notify({ title: FAILURE_TEXT[failure.kind] ?? 'Could not make this decision' });
      }
      return false;
    } catch (error) {
      notify({ title: toApiError(error).message });
      return false;
    } finally {
      mark(key, false);
    }
  }

  return {
    hidden,
    busy,
    stale,
    approve: (shown: Shown, edits?: Record<string, unknown>) =>
      run(
        shown,
        'approve',
        (version) =>
          approveProposal({
            key: shown.proposal.key,
            version,
            idempotencyKey: newIdempotencyKey(),
            edits,
          }),
        shown.proposal.version,
        edits,
      ),
    /** *Review again*: the target version, the refreshed proposal version, a new key. */
    approveAgain: (shown: Shown) => {
      const state = stale.get(shown.proposal.key);
      const targetVersion = state?.current?.version;
      const version = state?.proposalVersion ?? shown.proposal.version;
      return run(
        shown,
        'approve',
        (v) =>
          approveProposal({
            key: shown.proposal.key,
            version: v,
            idempotencyKey: newIdempotencyKey(),
            edits: state?.edits,
            targetVersion,
          }),
        version,
        state?.edits,
      );
    },
    reject: (shown: Shown, reason: RejectReasonCode, note: string) =>
      run(shown, 'reject', (version) =>
        rejectProposal({
          key: shown.proposal.key,
          version,
          idempotencyKey: newIdempotencyKey(),
          reason,
          note,
        }),
      ),
  };
}

export type Decisions = ReturnType<typeof useDecisions>;
