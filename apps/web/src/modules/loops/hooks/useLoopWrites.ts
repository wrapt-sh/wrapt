import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useQueryClient } from '@tanstack/react-query';
import { useRef, useState } from 'react';
import { guardedMutationFn } from '@/shell/sdk';
import { pauseBanner, reasonSentence } from '../format';
import { invalidateLoopDefinitions, invalidateLoopRunCommand } from '../invalidation';
import {
  archiveLoop,
  cancelRun,
  loopEntityQuery,
  pauseLoop,
  publishLoop,
  resumeLoop,
  runLoop,
  saveDraft,
} from '../requests';
import type { LoopDefinition, LoopEntity } from '../types';

/** A message about the last write: shown under the header, dismissible. */
export interface Notice {
  title: string;
  text: string;
}

/** The result of saving instructions (D4: a 412 keeps the person's text and shows the server's). */
export type SaveResult =
  { status: 'saved' } | { status: 'conflict'; theirs: string } | { status: 'failed' };

export type PublishResult = 'ok' | 'access_changed' | 'conflict' | 'failed';

const reasonOf = (error: unknown): string | undefined => {
  const problem = toApiError(error).problem as { reason?: unknown } | undefined;
  return typeof problem?.reason === 'string' ? problem.reason : undefined;
};
const detailOf = (error: unknown): string | undefined => {
  const detail = toApiError(error).problem?.detail;
  return typeof detail === 'string' ? detail : undefined;
};

/**
 * The writes of one loop (D4). Not optimistic: after a write the loop, the list, the runs and the
 * reviews are read again. Every write sends its own `Idempotency-Key`; loop writes send the loop's
 * latest version from the cache at send time. A 412 on a state action refetches and says what
 * changed; it leaves the action to the person. Reasons map to sentences (`reasonSentence`).
 */
export function useLoopWrites(key: string) {
  const queryClient = useQueryClient();
  const [pending, setPending] = useState(0);
  const [notice, setNotice] = useState<Notice | null>(null);
  /** The sentence of a refused class, so the actions stay disabled with its reason. */
  const [refusal, setRefusal] = useState<string | undefined>(undefined);
  const busy = useRef(false);

  const entityOf = (): LoopEntity | undefined =>
    queryClient.getQueryData<LoopEntity>(loopEntityQuery(key).queryKey);
  /** A run command also reads the runs and their logs again; a definition write does not. */
  const refresh = (command: boolean): Promise<void> =>
    command ? invalidateLoopRunCommand(key) : invalidateLoopDefinitions(key);

  const fail = async (
    error: unknown,
    what: string,
    command: boolean,
  ): Promise<'conflict' | 'failed' | 'access_changed'> => {
    const api = toApiError(error);
    const reason = reasonOf(error);
    if (reason === 'access_changed') return 'access_changed';
    if (api.kind === 'version_conflict') {
      await refresh(command);
      const now = entityOf();
      const state =
        now === undefined
          ? 'It was changed by someone else.'
          : now.status === 'paused' && now.paused
            ? pauseBanner(now.paused)
            : `It is now ${now.status}.`;
      setNotice({
        title: 'This loop changed',
        text: `${state} Check it, then try again.`,
      });
      return 'conflict';
    }
    const sentence = reasonSentence(reason, detailOf(error));
    if (reason === 'class_unavailable') {
      // The Unavailable banner says it and keeps the actions disabled with the same sentence.
      setRefusal(sentence);
      return 'failed';
    }
    setNotice({
      title: `Could not ${what}`,
      text: sentence ?? detailOf(error) ?? 'Try again in a moment.',
    });
    return 'failed';
  };

  /** Runs one write; false when it failed (the notice says why). */
  async function perform(
    what: string,
    fn: (idem: string) => Promise<unknown>,
    /** True for Run now, Test, Cancel run and Pause with cancel_running. */
    command = false,
  ) {
    if (busy.current) return 'failed' as const;
    busy.current = true;
    setPending((n) => n + 1);
    setNotice(null);
    try {
      await guardedMutationFn(fn)(newIdempotencyKey());
      await refresh(command);
      return 'ok' as const;
    } catch (error) {
      return await fail(error, what, command);
    } finally {
      busy.current = false;
      setPending((n) => n - 1);
    }
  }

  const version = (): number => entityOf()?.version ?? 0;

  return {
    pending: pending > 0,
    notice,
    refusal,
    dismissNotice: () => {
      setNotice(null);
    },
    runNow: () =>
      perform(
        'start the run',
        (idem) => runLoop(key, { mode: 'normal', version: 'current' }, idem),
        true,
      ),
    test: (draft: boolean) =>
      perform(
        'start the test run',
        (idem) => runLoop(key, { mode: 'test', version: draft ? 'draft' : 'current' }, idem),
        true,
      ),
    pause: (reason: string, cancelRunning: boolean) =>
      perform(
        'pause the loop',
        (idem) => pauseLoop(key, { reason, cancel_running: cancelRunning }, version(), idem),
        cancelRunning,
      ),
    resume: () => perform('resume the loop', (idem) => resumeLoop(key, version(), idem)),
    archive: () => perform('archive the loop', (idem) => archiveLoop(key, version(), idem)),
    cancelRun: (run: number) =>
      perform('cancel the run', (idem) => cancelRun(key, run, idem), true),
    /** Confirms a publish with the digest the person reviewed. */
    publish: async (digest: string): Promise<PublishResult> => {
      return perform('publish the loop', (idem) => publishLoop(key, digest, version(), idem));
    },
    /** The loop's version now: an edit notes it when it starts (ADR-0021). */
    currentVersion: version,
    /**
     * Saves the draft with these instructions on the full definition of the draft or the current
     * version. `expected` is the version the edit started from: a loop that moved since answers
     * 412 and the person decides. Without it the latest version is used.
     */
    saveInstructions: async (text: string, expected?: number): Promise<SaveResult> => {
      const base = (e: LoopEntity | undefined): LoopDefinition | undefined =>
        e?.detail.draft?.definition ?? e?.detail.current?.definition;
      const definition = base(entityOf());
      if (!definition) return { status: 'failed' };
      const result = await perform('save the instructions', (idem) =>
        // Only the instructions change: references the plugin catalog lacks stay as stored.
        saveDraft(key, { ...definition, instructions: text }, expected ?? version(), idem, true),
      );
      if (result === 'ok') return { status: 'saved' };
      if (result === 'conflict') {
        const theirs = base(entityOf())?.instructions ?? '';
        setNotice(null);
        return { status: 'conflict', theirs };
      }
      return { status: 'failed' };
    },
  };
}

export type LoopWrites = ReturnType<typeof useLoopWrites>;
