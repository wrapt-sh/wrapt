import { newIdempotencyKey, toApiError, type ApiError } from '@wrapt/api-client/query';
import { USER_TOPIC } from '@wrapt/api-client/realtime';
import { useOptionalRealtimeClient } from '@wrapt/api-client/realtime/react';
import { useQuery } from '@tanstack/react-query';
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { getDataLayer } from '@/data/current';
import { guardedMutationFn } from '@/data/write-guard';
import { useShellServices } from '@/shell/services';
import {
  askKey,
  askListKey,
  askQuery,
  cancelAsk,
  createAsk,
  followUpAsk,
  INTERRUPTED_AFTER_MS,
  lastTurn,
  MAX_TURNS,
  type Ask,
} from './api';

/** The kind-only `user:me` notice of a step or the end of a turn (ADR-0129 decision 8). */
export const ASK_NOTICE = 'shell.ask.updated';
/** While the socket is down and a turn runs, the ask is read this often (plan E6). */
export const DOWN_POLL_MS = 2_000;
/**
 * The once-only read of a turn shown as running is at `started_at` + 150 s, the server's own
 * threshold, plus this margin, so the server's answer already says `interrupted`.
 */
const INTERRUPTED_MARGIN_MS = 1_000;

/** Why a question was not taken; the answer card shows it under the question. */
export type AskRefusal =
  | { kind: 'rate'; question: string; until: number }
  | { kind: 'closed'; question: string }
  | { kind: 'other'; question: string; message: string };

export interface AskSession {
  /** The ask shown: the last question sent and its follow-ups; `undefined` before the first. */
  ask: Ask | undefined;
  /** The shown ask could not be read (the card offers Retry). */
  readFailed: boolean;
  /** The last send was refused; `null` otherwise. */
  refusal: AskRefusal | null;
  /** A question is being sent. */
  sending: boolean;
  /** A stop was asked for and is on its way. */
  stopping: boolean;
  /** The next question is a follow-up of the shown ask (the box says "Ask a follow-up"). */
  followUp: boolean;
  /** Whether a question cannot be sent now: a turn runs, the ask is closed, or the hour is used. */
  blocked: boolean;
  /** Sends a question (a follow-up when `followUp`); resolves `true` once the server took it. */
  send: (question: string, context: readonly string[]) => Promise<boolean>;
  /** Stops the running turn. */
  stop: () => void;
  /** Asks the last question again (*Try again*, *Ask again*). */
  retry: () => void;
  /** Forgets the shown ask (*New question*). */
  reset: () => void;
  /** Puts the shown ask away and shows the ask `id` instead (a recent question, HL7). */
  open: (id: string) => void;
  /** Reads the shown ask again. */
  refresh: () => void;
}

/** What a refused send says (ADR-0004 codes; ADR-0129 decisions 1 and 4; HL2 as built). */
function refusalOf(error: ApiError, question: string, now: number): AskRefusal {
  const extension = (name: string): unknown =>
    (error.problem as Record<string, unknown> | undefined)?.[name];
  if (error.status === 429) {
    const seconds = extension('retry_after');
    const wait =
      error.retryAfterMs ?? (typeof seconds === 'number' ? seconds * 1000 : 60 * 60 * 1000);
    return { kind: 'rate', question, until: now + wait };
  }
  if (error.code === 'ask_closed') return { kind: 'closed', question };
  if (error.code === 'ask_running')
    return {
      kind: 'other',
      question,
      message: 'Another of your questions is still being answered. Ask again when it ends.',
    };
  if (error.status === 503)
    return { kind: 'other', question, message: 'Ask is not available on this instance now.' };
  if (error.status === 403 && error.problem?.reason === 'agents_frozen')
    return {
      kind: 'other',
      question,
      message: 'Agents are paused on this instance, so Ask cannot answer now.',
    };
  if (error.status === 422) {
    const messages = (error.problem?.errors ?? []).flatMap((f) =>
      f.message === undefined ? [] : [f.message],
    );
    return {
      kind: 'other',
      question,
      message: messages.length > 0 ? messages.join(' ') : 'The question cannot be asked as sent.',
    };
  }
  if (error.kind === 'offline' || error.kind === 'network')
    return {
      kind: 'other',
      question,
      message: 'The question was not sent: you are offline. Send it again when you are back.',
    };
  if (error.kind === 'maintenance') return { kind: 'other', question, message: error.message };
  return { kind: 'other', question, message: 'The question could not be sent. Try again.' };
}

/**
 * One Ask conversation (plan E5, E6, HL6): the shown ask, its question and follow-ups, and stop.
 *
 * The shown ask is read again (plan E6):
 * - on a kind-only `shell.ask.updated` notice on `user:me` (no id travels: the shown ask and the
 *   recent questions are read);
 * - on every reconnect (`welcome`) and on a `resync` of `user:me`;
 * - every 2 s while the socket is down and a turn runs;
 * - once at `started_at` + 150 s while a turn is shown as running, so a server that died never
 *   leaves the card running.
 *
 * Home keeps one session for its box (`AskSessionProvider`); HL7's ⌘J overlay keeps its own. The
 * session belongs to a project: a new `project` forgets the shown ask.
 */
export function useAsk(project: string | undefined): AskSession {
  const { api } = useShellServices();
  const realtime = useOptionalRealtimeClient();
  const [shown, setShown] = useState<string | undefined>();
  /**
   * When an ask was opened from the list (`open`): what the cache holds of it from before is not
   * shown; it is read again first, so a turn added elsewhere or an access change
   * while it was put away is what the person sees.
   */
  const [openedAt, setOpenedAt] = useState<number | null>(null);
  const [refusal, setRefusal] = useState<AskRefusal | null>(null);
  const [sending, setSending] = useState(false);
  /** The turn (`<ask>:<seq>`) a stop was asked for. */
  const [stopFor, setStopFor] = useState<string | null>(null);
  const [scope, setScope] = useState(project);
  if (scope !== project) {
    setScope(project);
    setShown(undefined);
    setRefusal(null);
  }
  const query = useQuery({ ...askQuery(api, shown ?? ''), enabled: shown !== undefined });
  const cachedOnly = openedAt !== null && query.dataUpdatedAt < openedAt;
  const ask = shown === undefined || cachedOnly ? undefined : query.data;
  const turn = lastTurn(ask);
  const running = turn?.state === 'running';

  const refresh = useCallback(() => {
    if (shown !== undefined) void invalidateQueries({ queryKey: askKey(shown) });
    void invalidateQueries({ queryKey: askListKey() });
  }, [shown]);

  /**
   * The conversation's generation: bumped when it is put away (`reset`, a new project, Home left).
   * A send that comes back in a later generation shows nothing and clears nothing.
   */
  const epoch = useRef(0);
  /** Stops a turn nobody can see any more, so it does not run on, nor block the next question. */
  const discard = useCallback(
    (id: string) => {
      void guardedMutationFn(() => cancelAsk(api, id))(undefined).catch(() => undefined);
    },
    [api],
  );
  // The running turn as last drawn, for the clean-up below.
  const runningId = running ? ask?.id : undefined;
  const live = useRef(runningId);
  useEffect(() => {
    live.current = runningId;
  });
  // A new project or leaving Home ends the conversation: a send on its way is fenced, and a turn
  // still running is stopped.
  useEffect(
    () => () => {
      epoch.current += 1;
      if (live.current !== undefined) discard(live.current);
    },
    [project, discard],
  );

  // Notices, reconnects and resyncs (plan E6).
  useEffect(() => {
    if (!realtime) return;
    const offs = [
      realtime.onFrame('notify', (frame, topics) => {
        if (frame.kind === ASK_NOTICE && topics.includes(USER_TOPIC)) refresh();
      }),
      realtime.onFrame('welcome', () => {
        refresh();
      }),
      realtime.onFrame('resync', (frame, topics) => {
        if (frame.subs === undefined || topics.includes(USER_TOPIC)) refresh();
      }),
    ];
    return () => {
      for (const off of offs) off();
    };
  }, [realtime, refresh]);

  // Every 2 s while the socket is down (or absent) and a turn runs.
  const subscribe = useCallback(
    (listener: () => void) => (realtime ? realtime.onState(listener) : () => undefined),
    [realtime],
  );
  const down = useSyncExternalStore(subscribe, () =>
    realtime ? realtime.getState().status !== 'open' : true,
  );
  useEffect(() => {
    if (!running || !down) return;
    const timer = setInterval(refresh, DOWN_POLL_MS);
    return () => {
      clearInterval(timer);
    };
  }, [running, down, refresh]);

  // Once at started_at + 150 s while the turn is shown as running.
  const runningSince = running ? Date.parse(turn.started_at) : undefined;
  useEffect(() => {
    if (runningSince === undefined || Number.isNaN(runningSince)) return;
    const delay = Math.max(
      0,
      runningSince + INTERRUPTED_AFTER_MS + INTERRUPTED_MARGIN_MS - Date.now(),
    );
    const timer = setTimeout(refresh, delay);
    return () => {
      clearTimeout(timer);
    };
  }, [runningSince, refresh]);

  // A stop is on its way until the turn it stopped ends.
  const turnKey = ask && turn ? `${ask.id}:${String(turn.seq)}` : undefined;
  const stopping = stopFor !== null && stopFor === turnKey && running;

  // A rate limit lifts at its time.
  const until = refusal?.kind === 'rate' ? refusal.until : undefined;
  const [lifted, setLifted] = useState<number | undefined>();
  useEffect(() => {
    if (until === undefined) return;
    const timer = setTimeout(
      () => {
        setLifted(until);
      },
      Math.max(0, until - Date.now()),
    );
    return () => {
      clearTimeout(timer);
    };
  }, [until]);
  const limited = until !== undefined && lifted !== until;

  const withheld = ask?.error != null;
  const followUp = ask !== undefined && turn?.state === 'answered' && !withheld;
  const closed = followUp && ask.turns.length >= MAX_TURNS;

  /** One idempotency key per question: a double send reuses it, another question gets a new one. */
  const attempt = useRef<{ key: string; payload: string } | null>(null);
  const keyFor = (payload: string): string => {
    if (attempt.current?.payload !== payload)
      attempt.current = { key: newIdempotencyKey(), payload };
    return attempt.current.key;
  };

  const show = (next: Ask): void => {
    setOpenedAt(null);
    getDataLayer().queryClient.setQueryData(askKey(next.id), next);
    setShown(next.id);
    // A notice sent before the page knew the ask's id refreshed nothing (a turn can end before
    // the `202` arrives): read it once more as the card mounts.
    void invalidateQueries({ queryKey: askKey(next.id) });
    void invalidateQueries({ queryKey: askListKey() });
  };

  const post = async (
    question: string,
    context: readonly string[],
    target: string | undefined,
  ): Promise<boolean> => {
    if (project === undefined) return false;
    const body = context.length > 0 ? { question, context: [...context] } : { question };
    const payload = JSON.stringify([target ?? null, project, body]);
    const mine = epoch.current;
    setSending(true);
    try {
      const sent = await guardedMutationFn(() =>
        target === undefined
          ? createAsk(api, { ...body, project }, keyFor(payload))
          : followUpAsk(api, target, body, keyFor(payload)),
      )(undefined);
      // Put away while it was on its way: the turn it started is stopped, and the box (which
      // may hold a card's text by now) is left alone.
      if (epoch.current !== mine) {
        discard(sent.id);
        return false;
      }
      attempt.current = null;
      setRefusal(null);
      show(sent);
      return true;
    } catch (error) {
      if (epoch.current !== mine) return false;
      const failure = toApiError(error);
      // A refusal is stored by the server: the same key would answer the same refusal again.
      if (failure.status !== 0) attempt.current = null;
      setRefusal(refusalOf(failure, question, Date.now()));
      return false;
    } finally {
      if (epoch.current === mine) setSending(false);
    }
  };

  const send = async (question: string, context: readonly string[]): Promise<boolean> => {
    if (sending || running || closed || limited) return false;
    return post(question, context, followUp ? ask.id : undefined);
  };

  const retry = (): void => {
    if (sending || running || !turn || !ask) return;
    // A first question, and an answer withheld after an access change, start a new question; a
    // follow-up that failed is asked again on the same ask.
    const fresh = turn.seq === 1 || withheld || turn.error?.code === 'ask_access_changed';
    void post(turn.question, turn.context, fresh ? undefined : ask.id);
  };

  const stop = (): void => {
    if (!ask || !running || stopping || turnKey === undefined) return;
    setStopFor(turnKey);
    void guardedMutationFn(() => cancelAsk(api, ask.id))(undefined).then(refresh, () => {
      setStopFor(null);
    });
  };

  /**
   * Puts the conversation away (*New question*, *Continue in a thread*, a suggestion card): a turn
   * still running is stopped, and a send still on its way is fenced (M1).
   */
  const reset = (): void => {
    epoch.current += 1;
    if (ask && running) discard(ask.id);
    setShown(undefined);
    setOpenedAt(null);
    setRefusal(null);
    setStopFor(null);
    setSending(false);
    attempt.current = null;
  };

  /**
   * A recent question (HL7): the shown conversation is put away as by `reset`, then `id` is read
   * again and shown once that read is back.
   */
  const open = (id: string): void => {
    reset();
    setOpenedAt(Date.now());
    setShown(id);
    void invalidateQueries({ queryKey: askKey(id) });
  };

  return {
    ask,
    readFailed: shown !== undefined && query.isError && (query.data === undefined || cachedOnly),
    refusal,
    sending,
    stopping,
    followUp,
    blocked: running || closed || limited,
    send,
    stop,
    retry,
    reset,
    open,
    refresh,
  };
}
