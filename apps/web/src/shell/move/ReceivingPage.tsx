import { Icon } from '@wrapt/ui';
import { Check } from 'lucide-react';
import { useEffect, useState } from 'react';
import type { LocationAdapter } from '@/boot/location';
import { AuthCard, AuthNote, AuthPage, AuthText } from '@/shell/onboarding/public/AuthCard';

/** What `GET /api/move/v1/status` answers (not in OpenAPI: the target's own protocol). */
export type ReceivingState =
  | 'claimed'
  | 'receiving'
  | 'restoring'
  | 'verifying'
  | 'ready'
  | 'committed'
  | 'failed'
  | 'released'
  | 'aborted';

export const STATUS_PATH = '/api/move/v1/status';
export const POLL_MS = 3_000;

/** The anonymous status, by a plain `fetch`: a state, or `null` while nothing answers yet. */
export async function fetchReceivingState(signal?: AbortSignal): Promise<ReceivingState | null> {
  const response = await fetch(STATUS_PATH, {
    headers: { Accept: 'application/json' },
    cache: 'no-store',
    ...(signal === undefined ? {} : { signal }),
  });
  if (!response.ok) return null;
  const body: unknown = await response.json().catch(() => null);
  const state =
    typeof body === 'object' && body !== null ? (body as { state?: unknown }).state : undefined;
  return typeof state === 'string' ? (state as ReceivingState) : null;
}

const STEPS: readonly (readonly [string, string])[] = [
  ['Waiting for the data', 'The old computer sends its data here.'],
  ['Restoring', 'Rebuilding the database and files.'],
  ['Checking keys', 'Reading every key that came with the data.'],
  ['Ready, waiting for the switch', 'The person moving Wrapt switches over from the old computer.'],
];

/** The step the state is at; `4` once every step is done. */
function stepOf(state: ReceivingState | null): number {
  switch (state) {
    case 'restoring':
      return 1;
    case 'verifying':
      return 2;
    case 'ready':
      return 4;
    default:
      return 0;
  }
}

export interface ReceivingPageProps {
  location: LocationAdapter;
  /** Tests: replaces the poll. */
  fetchState?: (signal: AbortSignal) => Promise<ReceivingState | null>;
  pollMs?: number;
}

/**
 * "This Wrapt is receiving a move" (mockup `VIEWS.receiving`): the target answers 503 `receiving`
 * to everything while it holds a move it has not switched to. The page polls the anonymous status
 * and reloads when the move commits (the server then serves normally) or is given up.
 */
export function ReceivingPage({
  location,
  fetchState = fetchReceivingState,
  pollMs = POLL_MS,
}: ReceivingPageProps) {
  const [state, setState] = useState<ReceivingState | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = () => {
      fetchState(controller.signal)
        .then((next) => {
          setState(next);
          if (next === 'committed') {
            // The server left its fence and serves normally: this address now opens the app.
            location.reload();
            return;
          }
          if (next === 'released' || next === 'aborted') return; // given up: nothing more to wait for
          timer = setTimeout(tick, pollMs);
        })
        .catch(() => {
          if (!controller.signal.aborted) timer = setTimeout(tick, pollMs);
        });
    };
    tick();
    return () => {
      controller.abort();
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [fetchState, location, pollMs]);

  const at = stepOf(state);
  return (
    <AuthPage>
      <AuthCard wide>
        <AuthText title="This Wrapt is receiving a move">
          Leave this page open or come back later.
        </AuthText>
        <ol className="m-0 flex list-none flex-col gap-2.5 p-0">
          {STEPS.map(([title, text], i) => {
            const done = i < at;
            const active = i === at && state !== 'failed';
            return (
              <li
                key={title}
                data-status={done ? 'done' : active ? 'running' : 'pending'}
                className="flex gap-3 rounded-lg border border-line p-3.5"
              >
                {done ? (
                  <span
                    aria-hidden="true"
                    className="inline-grid size-[22px] flex-none place-items-center rounded-full border border-good bg-good text-on-glyph"
                  >
                    <Icon icon={Check} size={12} />
                  </span>
                ) : (
                  <span
                    aria-hidden="true"
                    className="inline-grid size-[22px] flex-none place-items-center rounded-full border border-line-2 text-[11.5px] text-fg-2"
                  >
                    {i + 1}
                  </span>
                )}
                <div className="flex min-w-0 flex-1 flex-col gap-2">
                  <h2 className="m-0 text-[13.5px] font-medium">
                    {title}
                    <span className="sr-only">
                      {done ? ', done' : active ? ', in progress' : ', waiting'}
                    </span>
                  </h2>
                  <div className="text-[13px] text-fg-2">{text}</div>
                  {active && i < 3 ? (
                    <div
                      role="progressbar"
                      aria-label="Working"
                      className="h-1.5 w-full rounded-full bg-sunken"
                    >
                      <i className="block h-full w-2/5 animate-pulse rounded-full bg-accent motion-reduce:animate-none" />
                    </div>
                  ) : null}
                </div>
              </li>
            );
          })}
        </ol>
        {state === 'released' || state === 'aborted' ? (
          <AuthNote role="status">The move was given up. Reload this page to continue.</AuthNote>
        ) : null}
        {state === 'failed' ? (
          <AuthNote tone="warn" role="alert">
            The move stopped. The old computer shows why and can retry it.
          </AuthNote>
        ) : null}
        <p className="m-0 text-center text-sm text-fg-2">
          It serves nothing until the move finishes. To give up the move on this server, run{' '}
          <code>wrapt-server move discard</code>.
        </p>
      </AuthCard>
    </AuthPage>
  );
}
