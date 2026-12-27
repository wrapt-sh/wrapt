import { useEffect, useRef, useState } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { fetchEventRange, outputTopic, useOptionalStream } from '../chat/use-thread-events';
import { isEvent } from '../chat/events';
import { hasConsole, type ThreadMode } from '../components/ThreadHeader';
import type { Thread } from '../types';
import { useThreadActions } from './use-thread-actions';

/*
 * Chat | Console (OS5c-3 D1). For the thread's owner the switch is the handoff: a click shows the view
 * at once and asks the agent to move there (`to`, never `interrupt`: a running turn ends first).
 * The view stays on the request until the agent is there, and goes back to where the agent is when
 * the move is refused, fails or ends up elsewhere. The owner opens on the view where the agent is.
 * For anyone else a click only changes what they watch, and they open on the chat.
 */

/** The owner's request while the agent has not moved yet. */
interface Pending {
  id: number;
  to: ThreadMode;
  /** The driver when the request was made. */
  from: Thread['driver'];
  /** The driver let go of the agent (`none`) since: coming back to `from` means it failed. */
  moved: boolean;
}

/** Whether the owner's click moves the agent: a live machine with a console. */
const follows = (thread: Thread, owner: boolean): boolean =>
  owner && hasConsole(thread) && (thread.status === 'idle' || thread.status === 'running');

const agentView = (driver: Thread['driver']): ThreadMode =>
  driver === 'console' ? 'console' : 'chat';

/** The request after the driver changed: kept while the agent is on its way, else dropped. */
function settle(pending: Pending | null, driver: Thread['driver']): Pending | null {
  if (pending === null || driver === pending.to) return null;
  if (driver === 'none') return pending.moved ? pending : { ...pending, moved: true };
  // Elsewhere, or back where it was after letting go: the move did not happen.
  return driver !== pending.from || pending.moved ? null : pending;
}

export function useThreadMode(
  thread: Thread,
  /** The view the address asks for (`?mode`), if any. */
  asked: ThreadMode | undefined,
  /** Writes the view to the address. */
  show: (mode: ThreadMode) => void,
) {
  const viewer = useCurrentUser();
  const actions = useThreadActions(thread);
  const owner = thread.owner_id === viewer.id;
  const moves = follows(thread, owner);
  const [pending, setPending] = useState<Pending | null>(null);
  const ids = useRef(0);

  // The agent arrived, or did not: the view goes back to where it is (state adjusted while
  // rendering, as React advises for state derived from a prop).
  // Another thread opened in the same view starts without the previous one's request.
  const { driver, key } = thread;
  const [seen, setSeen] = useState({ key, driver });
  if (seen.key !== key || seen.driver !== driver) {
    setSeen({ key, driver });
    setPending(seen.key === key ? settle(pending, driver) : null);
  }

  const live = moves ? pending : null;
  const mode: ThreadMode = !moves
    ? (asked ?? (owner ? agentView(driver) : 'chat'))
    : (live?.to ?? (driver === 'none' ? (asked ?? 'chat') : agentView(driver)));

  const clear = (id: number) => {
    setPending((current) => (current?.id === id ? null : current));
  };

  return {
    mode,
    change: (to: ThreadMode) => {
      show(to);
      if (!moves) return;
      ids.current += 1;
      const id = ids.current;
      // The last click wins: one back to where the agent is cancels a switch that waits.
      setPending(driver === to ? null : { id, to, from: driver, moved: false });
      actions.switchDriver(
        { to },
        {
          onFailed: () => {
            clear(id);
          },
        },
      );
    },
    /** Watches the chat for a refused switch (`driver.switch.failed`) while the owner's request waits. */
    watch:
      live === null ? null : (
        <SwitchFailureWatch
          key={live.id}
          threadKey={thread.key}
          onFailed={() => {
            clear(live.id);
          }}
        />
      ),
  };
}

/**
 * threadd could not move the agent (D5): it writes `driver.switch.failed`, and `driver` stays.
 * Only an event after the request counts.
 */
function SwitchFailureWatch({ threadKey, onFailed }: { threadKey: string; onFailed: () => void }) {
  const stream = useOptionalStream(outputTopic(threadKey), {
    fetchRange: async (a, b) =>
      (await fetchEventRange(threadKey, a, b)).map((event) => ({ offset: event.seq, data: event })),
  });
  const [baseline] = useState(() => stream.chunks.at(-1)?.offset ?? 0);
  const failed = stream.chunks.some(
    (chunk) =>
      chunk.offset > baseline &&
      isEvent(chunk.data) &&
      chunk.data.kind === 'system' &&
      chunk.data.data.code === 'driver.switch.failed',
  );
  useEffect(() => {
    if (failed) onFailed();
  }, [failed, onFailed]);
  return null;
}
