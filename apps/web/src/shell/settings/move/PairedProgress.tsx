import { ApiError } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { isStepUpRequired } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import { WriteGate } from '@/shell/states/WriteGate';
import type { MoveServer } from './api';
import type { FlowContext } from './flow';
import { Steps, WaitBar, type StepItem } from './parts';
import { moveErrorMessage, moveServerQuery, useServerAction } from './queries';
import { Note, Panel } from './ui';

/** The plain words a refused write (`409`) carries in its `detail`, or null. */
export function wordsOf(error: unknown): string | null {
  if (!(error instanceof ApiError) || error.kind !== 'conflict') return null;
  const detail = error.problem?.detail;
  return detail !== undefined && detail !== '' ? detail : null;
}

/** The step the machine reported last, as an index into the six steps. */
const AT_STEP: Readonly<Partial<Record<string, number>>> = {
  queued: 0,
  checking: 0,
  pulling: 1,
  starting: 2,
  opening_port: 3,
  ready: 4,
};

/** Where the install stands, as an index into the six steps; `6` is all of them done. */
export function installAt(server: MoveServer): number {
  if (server.state === 'connected') return 6;
  if (server.state === 'waiting_tls' || server.state === 'answering') return 4;
  return (server.install_step == null ? undefined : AT_STEP[server.install_step]) ?? 0;
}

const STEPS: readonly (readonly [string, string])[] = [
  ['Checking the machine', 'Docker, the image store and the ports.'],
  ['Downloading Wrapt', 'The Wrapt images, checked against their digests.'],
  ['Starting Wrapt', 'Wrapt runs next to the runner.'],
  ['Opening port 443', 'Wrapt listens for browsers and runners.'],
  ['', 'Wrapt checks every few seconds.'],
  ['Ready to receive', 'The new Wrapt is empty and waits for the move.'],
];

/**
 * "Installing on <runner>" (mockup `mvsInstalling`): the six steps of the install on a paired
 * machine, read every few seconds until it settles. Running: Back and Start over. Ready: Review
 * the move. Failed: the step it reached, Try again and Start over (which removes what was
 * installed on the machine; the machine's own words show when it cannot be reached).
 */
export function PairedProgress({
  initial,
  runner,
  ctx,
  error,
  retrying,
  onBack,
  onReview,
  onForget,
  onTryAgain,
  onStartOver,
}: {
  initial: MoveServer;
  runner: string;
  ctx: FlowContext;
  /** What the last Try again answered, in plain words. */
  error: string | null;
  retrying: boolean;
  onBack: (server: MoveServer) => void;
  onReview: () => void;
  /** The server is finished with: stop looking for it when the page opens again. */
  onForget: () => void;
  onTryAgain: (server: MoveServer) => void;
  /** After `:release`: back to Check it. */
  onStartOver: (server: MoveServer) => void;
}) {
  const { api } = useShellServices();
  const poll = useQuery(moveServerQuery(api, initial.id));
  const server = poll.data ?? initial;
  const release = useServerAction();
  const [local, setLocal] = useState<string | null>(null);
  const failed = server.state === 'failed';
  const ready = server.state === 'connected';
  // The machine has accepted the removal and has not finished it: the install stays on screen.
  const [asked, setAsked] = useState(false);
  const removing = !failed && !ready && (asked || server.state === 'destroying');
  const left = useRef(false);
  const leave = (done: MoveServer) => {
    if (left.current) return;
    left.current = true;
    onForget();
    onStartOver(done);
  };
  const released = server.state === 'released';
  useEffect(() => {
    if (released && !left.current) {
      left.current = true;
      onForget();
      onStartOver(server);
    }
  }, [released, server, onForget, onStartOver]);
  const at = installAt(server);

  const items = STEPS.map(([title, text], i): StepItem => {
    const done = i < at;
    const bad = failed && i === at;
    const now = !failed && i === at;
    return {
      id: `install-${String(i)}`,
      state: done ? 'done' : bad ? 'bad' : now ? 'now' : 'todo',
      title: i === 4 ? `Waiting for ${server.address} to answer` : title,
      text: done ? 'Done' : text,
      extra: bad ? (
        <Note tone="bad">
          <b>
            {server.error != null && server.error !== ''
              ? server.error
              : 'Wrapt could not be installed on this machine.'}
          </b>
        </Note>
      ) : now ? (
        <WaitBar />
      ) : undefined,
    };
  });

  const startOver = () => {
    setLocal(null);
    release.mutate(
      { id: server.id, action: 'release' },
      {
        onSuccess: (answer) => {
          ctx.ok();
          if (answer.state === 'destroying') setAsked(true);
          else leave(server);
        },
        onError: (e) => {
          if (isStepUpRequired(e)) {
            ctx.fail('start over')(e);
            return;
          }
          setLocal(wordsOf(e) ?? moveErrorMessage(e, 'start over'));
        },
      },
    );
  };
  const shown = local ?? error;
  const busy = ctx.busy || release.isPending || retrying;

  return (
    <Panel title={`Installing on ${runner}`} hint={server.address}>
      <Steps steps={items} />
      {failed ? (
        <p role="status" className="m-0 flex items-start gap-1.5 text-[12.5px] text-fg-2">
          <Info aria-hidden="true" className="mt-px size-3.5 flex-none text-fg-3" />
          Nothing changed here. Its runner is still paired and working.
        </p>
      ) : null}
      {removing ? (
        <Note>
          <span className="flex flex-col gap-2">
            <span>Removing what was installed on the machine. This takes a minute.</span>
            <WaitBar />
          </span>
        </Note>
      ) : null}
      {failed || ready || removing ? null : (
        <Note>
          You can leave this page. Wrapt keeps installing, and this step comes back when you return.
        </Note>
      )}
      {shown === null ? null : <Note tone="bad">{shown}</Note>}
      {removing ? null : (
        <div className="flex flex-wrap items-center gap-2">
          {failed ? null : (
            <Button
              onClick={() => {
                onBack(server);
              }}
            >
              Back
            </Button>
          )}
          {failed ? (
            <WriteGate>
              {(disabled) => (
                <Button
                  variant="primary"
                  disabled={disabled || busy}
                  onClick={() => {
                    onTryAgain(server);
                  }}
                >
                  Try again
                </Button>
              )}
            </WriteGate>
          ) : null}
          {ready ? null : (
            <WriteGate>
              {(disabled) => (
                <Button
                  title="Removes what was installed on the machine"
                  disabled={disabled || busy}
                  onClick={startOver}
                >
                  Start over
                </Button>
              )}
            </WriteGate>
          )}
          {failed ? (
            <span className="text-[12.5px] text-fg-2">
              Start over removes what was installed on the machine.
            </span>
          ) : null}
          {ready ? (
            <Button
              variant="primary"
              onClick={() => {
                onForget();
                onReview();
              }}
            >
              Review the move
            </Button>
          ) : null}
        </div>
      )}
    </Panel>
  );
}
