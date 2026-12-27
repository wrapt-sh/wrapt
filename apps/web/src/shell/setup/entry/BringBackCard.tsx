import { useEffect, useState, type ReactNode } from 'react';
import type { LocationAdapter } from '@/boot/location';
import type { PlatformApi } from '@/data/api';
import { AuthError } from '@/shell/onboarding/public/auth-api';
import { Steps, WaitBar, type StepItem } from '@/shell/settings/move/parts';
import { CopyButton, Field, Head, Line, Problem } from '../look/parts';
import { Nav, Shell } from '../look/Shell';
import {
  getMoveIn,
  groupedCode,
  moveInMessage,
  sourceFrom,
  startMoveIn,
  stopMoveIn,
  type MoveInView,
} from './move-in-api';

/** The page of this path, in the look of setup; it has no dots. */
function Card({ phase, children }: { phase: string; children: ReactNode }) {
  return (
    <Shell screen={`bring-back-${phase}`} progress={0.2}>
      {children}
    </Shell>
  );
}

/** How often the dialer is read while the card waits for the server. */
export const MOVE_IN_POLL_MS = 3_000;

type Phase = 'checking' | 'address' | 'code' | 'wait';

/** The states in which a dialer is under way. */
const ACTIVE: readonly MoveInView['state'][] = ['dialing', 'connected', 'receiving', 'ready'];

const NOTHING_SERVED =
  'Nothing is served here until the move finishes. To give up, stop this page.';
const FENCED =
  'Nothing is served here until the move finishes. To give up, the person moving Wrapt cancels the move on the server.';

/** The three steps of the wait, by where the dialer stands (mockup `#bring-back`). */
function stepsOf(state: MoveInView['state']): StepItem[] {
  const connected = state !== 'dialing' && state !== 'none';
  const sent = state === 'ready';
  return [
    {
      id: 'server',
      state: connected ? 'done' : 'now',
      title: 'Waiting for the server',
      text: connected
        ? 'The server connected.'
        : 'Type the code above on the server. This computer keeps asking it every few seconds.',
      extra: connected ? undefined : <WaitBar />,
    },
    {
      id: 'receiving',
      state: sent ? 'done' : connected ? 'now' : 'todo',
      title: 'Receiving',
      text:
        state === 'connected'
          ? 'The person moving Wrapt checks everything and starts the move on the server.'
          : 'The server sends its data here.',
      extra: connected && !sent ? <WaitBar /> : undefined,
    },
    {
      id: 'ready',
      state: sent ? 'done' : 'todo',
      title: 'Ready, waiting for the switch',
      text: 'The person moving Wrapt switches over from the server.',
    },
  ];
}

/**
 * "Bring Wrapt back from a server" (OV4g, mockup `#bring-back`): on a new local Wrapt whose setup
 * has not started, this computer asks a server to move its Wrapt here. The server's address, then
 * the code to type on the server (shown once), then the wait, with its own heading while the data
 * arrives and when everything is ready. The dialer is read every few seconds; when the move is
 * committed the page reloads and this address serves the moved Wrapt.
 */
export function BringBackCard({
  api,
  location,
  onBack,
}: {
  api: PlatformApi;
  location: LocationAdapter;
  /** Leaves the card for the Start screen. */
  onBack: () => void;
}) {
  const [phase, setPhase] = useState<Phase>('checking');
  const [address, setAddress] = useState('');
  const [code, setCode] = useState<string | null>(null);
  const [view, setView] = useState<MoveInView | null>(null);
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);

  // A dialer that was started before (the page was reloaded) comes back as the wait.
  useEffect(() => {
    const controller = new AbortController();
    getMoveIn(api, controller.signal)
      .then((now) => {
        if (ACTIVE.includes(now.state)) {
          setView(now);
          setPhase('wait');
        } else {
          setPhase('address');
        }
      })
      .catch((failure: unknown) => {
        if (controller.signal.aborted) return;
        setError(moveInMessage(failure));
        setPhase('address');
      });
    return () => {
      controller.abort();
    };
  }, [api]);

  // While the code is shown or the move is awaited, the dialer is read every few seconds.
  const waiting = phase === 'code' || phase === 'wait';
  useEffect(() => {
    if (!waiting) return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = () => {
      getMoveIn(api, controller.signal)
        .then((now) => {
          if (controller.signal.aborted) return;
          if (now.state === 'committed') {
            // The moved Wrapt serves normally from here on: this address opens it.
            location.reload();
            return;
          }
          if (now.state === 'stopped' || now.state === 'none') {
            setView(null);
            setCode(null);
            setError(now.error ?? 'The connection to the server stopped. Start again.');
            setPhase('address');
            return;
          }
          setView(now);
          setError(undefined);
          timer = setTimeout(tick, MOVE_IN_POLL_MS);
        })
        .catch((failure: unknown) => {
          if (controller.signal.aborted) return;
          // A failed read is not the end: the dialer keeps going, and the next read may work.
          if (failure instanceof AuthError && failure.kind === 'network') {
            timer = setTimeout(tick, MOVE_IN_POLL_MS);
            return;
          }
          setError(moveInMessage(failure));
          timer = setTimeout(tick, MOVE_IN_POLL_MS);
        });
    };
    timer = setTimeout(tick, MOVE_IN_POLL_MS);
    return () => {
      controller.abort();
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [api, waiting, location]);

  const start = async () => {
    const source = sourceFrom(address);
    if (source === null) {
      setError('Type the server’s address, such as https://wrapt.northwind.example.');
      return;
    }
    if (busy) return;
    setBusy(true);
    setError(undefined);
    try {
      setCode(await startMoveIn(api, source));
      setView({ state: 'dialing', source, error: null });
      setPhase('code');
    } catch (failure) {
      setError(moveInMessage(failure));
    }
    setBusy(false);
  };

  const stop = async () => {
    if (busy) return;
    setBusy(true);
    setError(undefined);
    try {
      await stopMoveIn(api);
      setView(null);
      setCode(null);
      setPhase('address');
    } catch (failure) {
      setError(moveInMessage(failure));
    }
    setBusy(false);
  };

  const state = view?.state ?? 'dialing';
  const source = view?.source ?? address;
  const dialing = state === 'dialing';
  // The code stays above the steps while the server has not connected (mockup `#bring-back`),
  // also after "I entered it". It is shown once: a page opened again no longer has it.
  const showCode = code !== null && dialing;
  const fenced = state === 'receiving' || state === 'ready';

  if (phase === 'checking') {
    return (
      <Card phase={phase}>
        <p role="status" className="ob3-note">
          Loading…
        </p>
      </Card>
    );
  }

  if (phase === 'address') {
    return (
      <Card phase={phase}>
        <form
          noValidate
          className="contents"
          onSubmit={(event) => {
            event.preventDefault();
            void start();
          }}
        >
          <Head title="Bring Wrapt back from a server">
            This computer asks the server to move its Wrapt here. Type the server’s address.
          </Head>
          <div className="ob3-panel center">
            <Field
              id="bring-back-address"
              label="Server address"
              mono
              value={address}
              placeholder="https://wrapt.northwind.example"
              error={error}
              onValue={(value) => {
                setAddress(value);
                setError(undefined);
              }}
            />
          </div>
          <Line tone="faint">Use this on a new Wrapt with nothing set up yet.</Line>
          <Nav onBack={onBack} disabled={busy} />
        </form>
      </Card>
    );
  }

  const title = showCode
    ? 'Enter this code on the server'
    : dialing
      ? 'Waiting for the server'
      : state === 'connected'
        ? 'Connected to the server'
        : state === 'receiving'
          ? 'Receiving Wrapt'
          : 'Ready to switch';
  const lead = showCode ? (
    <>
      On <span className="mono">{source}</span>, open Settings, Move Wrapt, To a computer and paste
      it. The code works once.
    </>
  ) : dialing ? (
    <>
      Type the code on <span className="mono">{source}</span>. It was shown once; to get a new one,
      stop and start again.
    </>
  ) : state === 'connected' ? (
    <>
      The person moving Wrapt checks everything and starts the move from{' '}
      <span className="mono">{source}</span>.
    </>
  ) : state === 'receiving' ? (
    <>
      The server at <span className="mono">{source}</span> is sending its data here. Leave this page
      open or come back later.
    </>
  ) : (
    'This computer has everything and checked every key. The person moving Wrapt switches over from the server.'
  );

  return (
    <Card phase={phase}>
      <Head title={title}>{lead}</Head>
      <div className="ob3-panel center">
        {showCode ? (
          <div className="ob3-copy">
            <code data-testid="move-in-code">{groupedCode(code)}</code>
            <CopyButton text={code} name="Copy the code" />
          </div>
        ) : null}
        {phase === 'code' && dialing ? null : <Steps steps={stepsOf(state)} />}
        {view?.error == null ? null : <Problem>{view.error}</Problem>}
        {error === undefined ? null : <Problem>{error}</Problem>}
      </div>
      <Line tone="faint">{fenced ? FENCED : NOTHING_SERVED}</Line>
      {phase === 'code' && dialing ? (
        <Nav
          next="I entered it"
          onNext={() => {
            setPhase('wait');
          }}
          skip={{ label: 'Stop', onSkip: () => void stop() }}
        />
      ) : fenced ? null : (
        <button type="button" className="ob3-skip" disabled={busy} onClick={() => void stop()}>
          Stop
        </button>
      )}
    </Card>
  );
}
