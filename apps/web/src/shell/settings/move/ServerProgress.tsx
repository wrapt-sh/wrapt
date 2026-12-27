import {
  Button,
  Dialog,
  Input,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { ApiError } from '@wrapt/api-client/query';
import { useQuery } from '@tanstack/react-query';
import { useId, useState, type ReactNode } from 'react';
import { notify } from '@/data/notify';
import { useShellServices } from '@/shell/services';
import { WriteGate } from '@/shell/states/WriteGate';
import type { MoveServer } from './api';
import { Field, Mono, Steps, WaitBar, type StepItem } from './parts';
import { moveErrorMessage, moveServerQuery, useServerAction, useServerConnect } from './queries';
import type { FlowContext } from './flow';
import { DESTRUCTIVE, Fine, Note, Panel } from './ui';

/** The server states in which nothing more will happen on its own. */
const SETTLED = ['connected', 'failed', 'gone', 'destroyed', 'released'];

/** Where the server stands, as an index into the five steps; `5` is all of them done. */
function stepAt(server: MoveServer): number {
  switch (server.state) {
    case 'requested':
    case 'creating':
      return 0;
    case 'installing':
      return 1;
    case 'waiting_dns':
      return 2;
    case 'waiting_tls':
      return 3;
    case 'answering':
      return 4;
    default:
      return 5;
  }
}

/**
 * Which step a failed server stopped at, and what to say. The server gives only its plain
 * sentence: a server with no address yet never got created; one that answered but already holds
 * a Wrapt is not new; anything else stopped while installing.
 */
function failureOf(server: MoveServer): {
  at: number;
  headline: string;
  rest?: string;
  /** The rest follows the headline on its line (mockup: not fresh), not under it (size). */
  sameLine?: boolean;
} {
  const text = server.error ?? '';
  if (server.public_ipv4 == null) {
    if (/size|region/i.test(text) || text === '') {
      return {
        at: 0,
        headline: /size|region/i.test(text)
          ? text
          : 'DigitalOcean does not offer this size in this region.',
        rest: 'Choose another size or region. Nothing was created.',
      };
    }
    return { at: 0, headline: text, rest: 'Nothing was created.' };
  }
  if (/not new|already|empty|fresh/i.test(text)) {
    return {
      at: 4,
      headline: 'This server already has a Wrapt with data or an administrator.',
      rest: 'Moving needs a new, empty one.',
      sameLine: true,
    };
  }
  return { at: 1, headline: text === '' ? 'The server could not be set up.' : text };
}

/** Whether the server can still be destroyed from here. */
export function canDestroy(server: MoveServer): boolean {
  if (server.provider !== 'digitalocean') return false;
  if (server.state === 'failed') return server.public_ipv4 != null;
  return !['gone', 'destroying', 'destroyed', 'released', 'requested'].includes(server.state);
}

function bad(headline: string, rest?: string, sameLine = false): ReactNode {
  return (
    <Note tone="bad">
      <b>{headline}</b>
      {rest === undefined ? null : sameLine ? (
        ` ${rest}`
      ) : (
        <>
          <br />
          {rest}
        </>
      )}
    </Note>
  );
}

/** "Company account: Northwind (…)": the account a server was created with (mockup `MVS_ACC`). */
function accountOf(server: MoveServer): string | undefined {
  const connection = server.connection;
  if (connection == null) return undefined;
  const whose = connection.scope === 'org' ? 'Company account' : 'Your account';
  return connection.label == null || connection.label === ''
    ? whose
    : `${whose}: ${connection.label}`;
}

/**
 * The five steps of a DigitalOcean server (mockup `mvsCreating`). While the server is set up,
 * every step says what it does, done or still to come. Once it failed or is gone, a finished step
 * says Done (the names: Points there), the step that stopped says what happened, and a step not
 * reached says no more than the install's time.
 */
export function doSteps(server: MoveServer, host: string): StepItem[] {
  const at = stepAt(server);
  const names = server.dns?.names ?? [host, `files.${host}`];
  const [app, files] = [names[0] ?? host, names[1] ?? `files.${host}`];
  const ip = server.public_ipv4 ?? '';
  const failed = server.state === 'failed';
  const gone = server.state === 'gone' || server.state === 'destroyed';
  const fail = failed ? failureOf(server) : null;
  const stopped = fail !== null || gone;
  const goneAt = 1;
  const stateOf = (i: number): StepItem['state'] => {
    if (fail !== null) return i < fail.at ? 'done' : i === fail.at ? 'bad' : 'todo';
    if (gone) return i < goneAt ? 'done' : i === goneAt ? 'bad' : 'todo';
    return i < at ? 'done' : i === at ? 'now' : 'todo';
  };
  /** A stopped server's line for a step that did not fail: Done, or nothing when not reached. */
  const after = (i: number, done = 'Done'): string | undefined =>
    stateOf(i) === 'done' ? done : undefined;
  const now = (i: number): ReactNode => (stateOf(i) === 'now' ? <WaitBar /> : undefined);
  const dnsLine: ReactNode =
    stopped || at < 2 ? undefined : at > 2 ? (
      <p role="status" className="m-0 text-[12.5px] text-fg-2">
        <span aria-hidden="true" className="mr-1.5 font-bold text-good-ink">
          {'✓'}
        </span>
        Points there
      </p>
    ) : (
      <>
        <p role="status" className="m-0 text-[12.5px] text-fg-2">
          Not pointing there yet
          {server.waiting_for == null || server.waiting_for === '' ? '' : `: ${server.waiting_for}`}
        </p>
        {now(2)}
      </>
    );
  return [
    {
      id: 'creating',
      state: stateOf(0),
      title: 'Creating the server',
      text:
        stateOf(0) === 'bad'
          ? 'DigitalOcean did not create it.'
          : stopped
            ? after(0)
            : `DigitalOcean is creating a server named ${server.name}.`,
      extra:
        stateOf(0) === 'bad' && fail !== null
          ? bad(fail.headline, fail.rest, fail.sameLine)
          : now(0),
    },
    {
      id: 'installing',
      state: stateOf(1),
      title: 'Installing Wrapt',
      text:
        stateOf(1) === 'bad'
          ? gone
            ? 'The server is gone.'
            : 'The server could not be set up.'
          : stopped
            ? (after(1) ?? 'A few minutes.')
            : 'Docker and Wrapt are installed on it. A few minutes.',
      extra: gone ? (
        <Note tone="warn">
          <b>This server was deleted outside Wrapt</b> (in DigitalOcean). Nothing is left to
          destroy. Create another one.
        </Note>
      ) : stateOf(1) === 'bad' && fail !== null ? (
        bad(fail.headline, fail.rest, fail.sameLine)
      ) : (
        now(1)
      ),
    },
    {
      id: 'dns',
      state: stateOf(2),
      title: (
        <>
          Point <Mono>{app}</Mono> and <Mono>{files}</Mono> to <Mono>{ip}</Mono>
        </>
      ),
      text: stopped
        ? after(2, 'Points there')
        : 'Add an A record for each name at your DNS provider; the second name serves files. Wrapt checks them every few seconds.',
      extra: dnsLine,
    },
    {
      id: 'tls',
      state: stateOf(3),
      title: 'Getting a certificate',
      text: stopped ? after(3) : `The server asks for a certificate for ${app}.`,
      extra: now(3),
    },
    {
      id: 'ready',
      state: server.state === 'connected' ? 'done' : stateOf(4),
      title: 'Ready to receive',
      text:
        server.state === 'connected'
          ? `The server is new and empty, and answers at ${server.address}.`
          : stateOf(4) === 'bad'
            ? 'The server answered, but it is not new.'
            : stopped
              ? undefined
              : 'The server checks that it is new and empty.',
      extra:
        stateOf(4) === 'bad' && fail !== null ? (
          bad(fail.headline, fail.rest, fail.sameLine)
        ) : stateOf(4) === 'now' && server.waiting_for != null && server.waiting_for !== '' ? (
          <Note>{server.waiting_for}</Note>
        ) : undefined,
    },
  ];
}

/** Whether the admin connects `server` with the fingerprint it printed (ADR-0125 R1). */
export function asksFingerprint(server: MoveServer): boolean {
  return server.provider === 'own' && server.address_kind === 'home_network';
}

/** The refusals of `:connect` said under the field; the others go where every write's go. */
const FINGERPRINT_REFUSALS = [
  'fingerprint_mismatch',
  'fingerprint_unavailable',
  'move_fingerprint_invalid',
];

/** A sentence's first sentence as the headline and the rest under it (mockup `MVS_FP_BAD`). */
function headlineOf(text: string): [string, string | undefined] {
  const at = text.indexOf('. ');
  return at < 0 ? [text, undefined] : [text.slice(0, at + 1), text.slice(at + 2)];
}

/**
 * "Type the fingerprint the new server printed" (mockup `mvsHomeWait`): the field and Connect.
 * Nothing is sent to the server before the fingerprint matches.
 */
function FingerprintForm({
  server,
  ctx,
  refused,
  setRefused,
  onConnected,
}: {
  server: MoveServer;
  ctx: FlowContext;
  /** What the last Connect was refused with, said under the field (the step shows it failed). */
  refused: string | null;
  setRefused: (refused: string | null) => void;
  onConnected: () => void;
}) {
  const id = useId();
  const [typed, setTyped] = useState('');
  const connect = useServerConnect();
  const submit = () => {
    setRefused(null);
    connect.mutate(
      { id: server.id, fingerprint: typed.trim() },
      {
        onSuccess: () => {
          ctx.ok();
          onConnected();
        },
        onError: (e) => {
          const reason = e instanceof ApiError ? e.problem?.reason : undefined;
          if (reason !== undefined && FINGERPRINT_REFUSALS.includes(reason)) {
            ctx.ok();
            setRefused(moveErrorMessage(e, 'connect the server'));
          } else {
            ctx.fail('connect the server')(e);
          }
        },
      },
    );
  };
  return (
    <form
      className="flex flex-col gap-2.5"
      onSubmit={(event) => {
        event.preventDefault();
        submit();
      }}
    >
      <div className="max-w-80">
        <Field label="Fingerprint" htmlFor={id}>
          <Input
            id={id}
            className="font-mono"
            value={typed}
            placeholder="XXXX-XXXX-XXXX"
            autoComplete="off"
            spellCheck={false}
            onChange={(event) => {
              setTyped(event.target.value);
            }}
          />
        </Field>
      </div>
      <Fine>
        The install command printed it on the server, after <Mono>fingerprint:</Mono>. Run{' '}
        <code>wrapt server status</code> there to see it again.
      </Fine>
      {refused === null ? null : bad(...headlineOf(refused))}
      <div className="flex flex-wrap items-center gap-2">
        <WriteGate>
          {(disabled) => (
            <Button
              type="submit"
              variant="primary"
              disabled={disabled || ctx.busy || connect.isPending || typed.trim() === ''}
            >
              Connect
            </Button>
          )}
        </WriteGate>
      </div>
    </form>
  );
}

/** Whether the server can be forgotten from here: not a DigitalOcean one (Destroy), not done. */
export function canRelease(server: MoveServer): boolean {
  return (
    server.provider !== 'digitalocean' &&
    !['connected', 'released', 'destroyed'].includes(server.state)
  );
}

/** "Forget this server?": Wrapt stops waiting for a server it did not create. */
function ReleaseDialog({
  busy,
  onConfirm,
  onClose,
}: {
  busy: boolean;
  onConfirm: () => void;
  onClose: () => void;
}) {
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Forget this server?</DialogTitle>
          <DialogDescription>
            Wrapt stops waiting for it. Delete the stack or the server yourself.
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button onClick={onClose}>Keep waiting</Button>
          <Button className={DESTRUCTIVE} disabled={busy} onClick={onConfirm}>
            Forget this server
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** "Destroy <name>?" (mockup `mvs-destroy`). */
function DestroyDialog({
  name,
  busy,
  onConfirm,
  onClose,
}: {
  name: string;
  busy: boolean;
  onConfirm: () => void;
  onClose: () => void;
}) {
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Destroy {name}?</DialogTitle>
          <DialogDescription>
            The droplet and everything on it is deleted. Nothing on this computer changes.
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button onClick={onClose}>Keep it</Button>
          <Button className={DESTRUCTIVE} disabled={busy} onClick={onConfirm}>
            Destroy {name}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/**
 * The progress of a server Wrapt created or waits for. The server is read every three seconds
 * until it settles. A DigitalOcean server shows its five steps with Destroy server; the others
 * show the one step "Waiting for <address> to answer" and the `extra` of their choice. When the
 * server is connected, Review the move goes on to the checks.
 */
export function ServerProgress({
  initial,
  account,
  extra,
  ctx,
  onBack,
  onForget,
  onReview,
  onStartOver,
}: {
  initial: MoveServer;
  account?: string | undefined;
  extra?: ReactNode;
  ctx: FlowContext;
  onBack: () => void;
  /** The server is finished with: stop looking for it when the page opens again. */
  onForget: () => void;
  onReview: () => void;
  /** After the server was forgotten (`:release`): back to "Where should Wrapt go?". */
  onStartOver?: () => void;
}) {
  const { api } = useShellServices();
  const poll = useQuery(moveServerQuery(api, initial.id));
  const server = poll.data ?? initial;
  const action = useServerAction();
  const [asking, setAsking] = useState(false);
  const [forgetting, setForgetting] = useState(false);
  const [refused, setRefused] = useState<string | null>(null);
  const host = server.address.replace(/^https?:\/\//, '');
  const ready = server.state === 'connected';
  const lost =
    server.state === 'gone' || server.state === 'destroyed' || server.state === 'released';
  const doing = server.provider === 'digitalocean';

  let steps: StepItem[];
  if (doing) {
    steps = doSteps(server, host);
  } else if (asksFingerprint(server)) {
    const failed = server.state === 'failed' || lost;
    const answered = server.state === 'answering' || ready;
    steps = [
      {
        id: 'wait',
        state: answered ? 'done' : failed ? 'bad' : 'now',
        title: answered ? `${server.address} answered` : `Waiting for ${server.address} to answer`,
        text: answered ? 'This computer can reach it.' : 'Wrapt checks every few seconds.',
        extra: answered ? undefined : failed ? (
          bad(
            server.error != null && server.error !== ''
              ? server.error
              : 'The server could not be reached.',
          )
        ) : (
          <WaitBar />
        ),
      },
      {
        id: 'fingerprint',
        state: ready
          ? 'done'
          : server.state !== 'answering'
            ? 'todo'
            : refused === null
              ? 'now'
              : 'bad',
        title: 'Type the fingerprint the new server printed',
        text: ready ? (
          <>
            It matched: <Mono>{server.fingerprint ?? ''}</Mono>
          </>
        ) : (
          'Wrapt connects only to the server that shows it. Nothing is sent before it matches.'
        ),
        extra:
          server.state === 'answering' ? (
            <FingerprintForm
              server={server}
              ctx={ctx}
              refused={refused}
              setRefused={setRefused}
              onConnected={() => {
                void poll.refetch();
              }}
            />
          ) : undefined,
      },
    ];
  } else {
    const failed = server.state === 'failed' || lost;
    steps = [
      {
        id: 'wait',
        state: ready ? 'done' : failed ? 'bad' : 'now',
        title: ready ? `${server.address} answered` : `Waiting for ${server.address} to answer`,
        text: ready
          ? 'The server is new and empty.'
          : 'Wrapt checks every few seconds and connects as soon as the server answers.',
        extra: ready ? undefined : failed ? (
          bad(
            server.error != null && server.error !== ''
              ? server.error
              : 'The server could not be reached.',
          )
        ) : (
          <WaitBar />
        ),
      },
    ];
  }
  const title = doing
    ? ready
      ? `${server.name} is ready`
      : `Creating ${server.name}`
    : server.provider === 'aws'
      ? 'AWS'
      : server.provider === 'kubernetes'
        ? 'Kubernetes'
        : 'Your own server';
  const settled = SETTLED.includes(server.state);

  return (
    <Panel title={title} hint={doing ? (account ?? accountOf(server) ?? host) : host}>
      <Steps steps={steps} />
      {!doing || ready || settled || server.state === 'destroying' ? null : (
        <Note>
          You can leave this page. The server keeps setting up, and this step comes back when you
          return.
        </Note>
      )}
      {!doing && !ready ? extra : null}
      {server.state === 'destroying' ? <Note>Destroying the server.</Note> : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button
          onClick={() => {
            if (settled && !ready) onForget();
            onBack();
          }}
        >
          Back
        </Button>
        {canDestroy(server) ? (
          <WriteGate>
            {(disabled) => (
              <Button
                disabled={disabled || ctx.busy || action.isPending}
                onClick={() => {
                  setAsking(true);
                }}
              >
                Destroy server
              </Button>
            )}
          </WriteGate>
        ) : null}
        {onStartOver !== undefined && canRelease(server) ? (
          <WriteGate>
            {(disabled) => (
              <Button
                disabled={disabled || ctx.busy || action.isPending}
                onClick={() => {
                  setForgetting(true);
                }}
              >
                Start over
              </Button>
            )}
          </WriteGate>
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
      {forgetting && onStartOver !== undefined ? (
        <ReleaseDialog
          busy={action.isPending}
          onClose={() => {
            setForgetting(false);
          }}
          onConfirm={() => {
            action.mutate(
              { id: server.id, action: 'release' },
              {
                onSuccess: () => {
                  ctx.ok();
                  setForgetting(false);
                  onForget();
                  onStartOver();
                },
                onError: (e) => {
                  setForgetting(false);
                  ctx.fail('forget the server')(e);
                },
              },
            );
          }}
        />
      ) : null}
      {asking ? (
        <DestroyDialog
          name={server.name}
          busy={action.isPending}
          onClose={() => {
            setAsking(false);
          }}
          onConfirm={() => {
            action.mutate(
              { id: server.id, action: 'destroy' },
              {
                onSuccess: () => {
                  ctx.ok();
                  setAsking(false);
                  notify({ title: `${server.name} destroyed` });
                  onForget();
                  onBack();
                },
                onError: (e) => {
                  setAsking(false);
                  ctx.fail('destroy the server')(e);
                },
              },
            );
          }}
        />
      ) : null}
    </Panel>
  );
}
