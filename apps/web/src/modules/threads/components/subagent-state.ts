import { useNavigate } from '@tanstack/react-router';
import { useCallback, useSyncExternalStore } from 'react';
import { formatDuration } from '../format';
import type { SubagentStatus, SubagentView, ThreadSummary } from '../types';

/*
 * What the subagent screens share (TC7): the words of each state, the glyph it maps to, the fold
 * of the nested rows, and the route helpers. Mockup `SUB_TIP`, `subState` and `S.thFold`.
 */

/** The three glyphs of the mockup's `.th-st`, plus the red one of a failed subagent. */
export type GlyphState = 'working' | 'waiting' | 'idle' | 'failed';

export const GLYPH: Record<SubagentStatus, GlyphState> = {
  running: 'working',
  waiting: 'waiting',
  done: 'idle',
  stopped: 'idle',
  failed: 'failed',
};

/** The tooltip and accessible name of the glyph. */
export const SUBAGENT_TIP: Record<SubagentStatus, string> = {
  running: 'Working',
  waiting: 'Waiting for your approval',
  done: 'Done',
  failed: 'Failed',
  stopped: 'Stopped',
};

/** The pill of the subagent view's header. */
export const SUBAGENT_PILL: Record<SubagentStatus, string> = {
  running: 'Working',
  waiting: 'Waiting for you',
  done: 'Done',
  failed: 'Failed',
  stopped: 'Stopped',
};

/** "41 s": how long a finished subagent worked; `undefined` while it runs or without times. */
export function subagentDuration(
  startedAt: string,
  finishedAt: string | null | undefined,
): string | undefined {
  if (!finishedAt) return undefined;
  const ms = Date.parse(finishedAt) - Date.parse(startedAt);
  return Number.isNaN(ms) ? undefined : formatDuration(ms / 1000);
}

/** The state line of the card in the chat. */
export function subagentLine(status: SubagentStatus, duration: string | undefined): string {
  switch (status) {
    case 'running':
      return 'Working…';
    case 'waiting':
      return 'Waiting for your approval';
    case 'done':
      return duration ? `Done in ${duration}` : 'Done';
    case 'failed':
      return 'Failed';
    case 'stopped':
      return 'Stopped';
  }
}

type Nested = Pick<ThreadSummary, 'subagents' | 'subagent_count'>;
type Foldable = Pick<ThreadSummary, 'key' | 'status'> & Nested;

/** The subagents of a thread, by start, oldest first. */
export const sortedSubagents = (thread: Nested): SubagentView[] =>
  [...(thread.subagents ?? [])].sort((a, b) => a.started_at.localeCompare(b.started_at));

/** How many subagents the thread has: the server's count (the list is capped), else the list. */
export const subagentCount = (thread: Nested): number =>
  thread.subagent_count ?? thread.subagents?.length ?? 0;

/** A subagent waits for an approval: the parent row shows waiting too (mockup `thState`). */
export const hasWaitingSubagent = (thread: Pick<ThreadSummary, 'subagents'>): boolean =>
  (thread.subagents ?? []).some((s) => s.status === 'waiting');

// A person's fold choice per thread, for the session (mockup `S.thFold`).
const choices = new Map<string, boolean>();
const listeners = new Set<() => void>();
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
};

/** Shows a thread's subagents in the list: opening one unfolds its thread (mockup `th-sub`). */
export function unfoldSubagents(key: string): void {
  if (choices.get(key) === false) return;
  choices.set(key, false);
  for (const listener of listeners) listener();
}

export interface SubagentFold {
  folded: boolean;
  toggle: () => void;
}

/**
 * Whether the nested rows are folded: by default once the thread is done or failed, until a
 * person toggles them. The choice is kept per thread for the session and shared by the chevron,
 * the count and the rows.
 */
export function useSubagentFold(thread: Foldable): SubagentFold {
  const byDefault = thread.status === 'done' || thread.status === 'failed';
  const folded = useSyncExternalStore(subscribe, () => choices.get(thread.key) ?? byDefault);
  const key = thread.key;
  const toggle = useCallback(() => {
    choices.set(key, !(choices.get(key) ?? byDefault));
    for (const listener of listeners) listener();
  }, [key, byDefault]);
  return { folded, toggle };
}

/** Opens a subagent of the thread, or closes the view, keeping the rest of the search. */
export function useSubagentNav(threadKey: string) {
  const navigate = useNavigate();
  const open = useCallback(
    (id: string) => {
      unfoldSubagents(threadKey);
      // The screen-wide keys survive, as when a list row opens a thread; dialogs do not.
      void navigate({
        to: '/threads/$key',
        params: { key: threadKey },
        search: (previous) => ({
          mode: previous.mode,
          info: previous.info,
          owner: previous.owner,
          agent: previous.agent,
          subagent: id,
        }),
      });
    },
    [navigate, threadKey],
  );
  const close = useCallback(() => {
    void navigate({
      to: '/threads/$key',
      params: { key: threadKey },
      search: (previous: Record<string, unknown>) => {
        const rest = { ...previous };
        delete rest['subagent'];
        return rest;
      },
    });
  }, [navigate, threadKey]);
  return { open, close };
}
