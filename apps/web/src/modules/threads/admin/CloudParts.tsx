import type { RunnerPairing } from '@wrapt/api-client/platform';
import {
  Button,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { useEffect, useId, type ReactNode } from 'react';
import { Field } from './DialogParts';
import { Code } from './PairingParts';
import { runnerPairingsQuery, runnerServerOptionsQuery } from './queries';
import { Note } from './RunnerParts';

/*
 * The parts the cloud choices of Add a machine share (OV4d; mockup `cloud-runners.js`): the
 * steps list, the waiting step, the name field, a refusal note, the hint of the fingerprint step
 * and the watch for the machine's pending pairing.
 */

/** The four choices that make or wait for a server. */
export type CloudChoice = 'digitalocean' | 'aws' | 'other_provider' | 'kubernetes';

/** How a pairing was reached, so the fingerprint step can say how to read the machine's own. */
export interface Via {
  choice: CloudChoice;
  name: string;
  /** The server was made from Wrapt on a computer with no stable address (DigitalOcean's SSH is closed). */
  laptop?: boolean | undefined;
}

/**
 * Whether this Wrapt has no stable address (`stable_address` is false): servers are made with a
 * firewall that opens one port, and AWS and Kubernetes wait for a pasted address. The options are
 * read once for the dialog, so this adds no request.
 */
export function useOnLaptop(): boolean {
  const options = useQuery(runnerServerOptionsQuery());
  return options.data?.stable_address === false;
}

/** A runner name (the same rule as the server's). */
export const NAME_PATTERN = /^[a-z][a-z0-9-]{0,39}$/;
export const NAME_RULE =
  'Use lowercase letters, digits and dashes, starting with a letter (up to 40).';
export const NAME_TAKEN = 'A runner with that name exists. Choose another name.';

/** What the Name field of each choice shows as its placeholder (the mockup's `CR_DEF`). */
export const PLACEHOLDER: Record<CloudChoice, string> = {
  digitalocean: 'do-build-3',
  aws: 'aws-ci-2',
  other_provider: 'hetzner-1',
  kubernetes: 'k8s-build',
};

/** How often the pairings are read while a machine is expected to pair. */
export const PAIRING_POLL_MS = 3000;

export const isPendingOf = (pairing: RunnerPairing, name: string): boolean =>
  pairing.profile === name && pairing.state === 'pending';

/**
 * The pending pairing of the runner `name`, read every three seconds while `waiting` and until it
 * appears. `onPending` hears of it once, so the dialog moves to Check the fingerprint.
 */
export function useWhenPaired(
  via: Via,
  waiting: boolean,
  onPending: (pairing: RunnerPairing, via: Via) => void,
): void {
  const { choice, name, laptop } = via;
  const pairings = useQuery({
    ...runnerPairingsQuery(),
    enabled: waiting,
    // Read at once when the wait starts, not from the list an earlier screen left in the cache: the
    // machine may have paired while the person was copying the block or the command.
    staleTime: 0,
    refetchOnMount: 'always',
    refetchInterval: (query) =>
      query.state.data?.pairings.some((p) => isPendingOf(p, name)) === true
        ? false
        : PAIRING_POLL_MS,
  });
  const pending = waiting ? pairings.data?.pairings.find((p) => isPendingOf(p, name)) : undefined;
  useEffect(() => {
    if (pending) onPending(pending, { choice, name, laptop });
  }, [pending, choice, name, laptop, onPending]);
}

/** What to do on the machine to read its fingerprint, for the sentence of Check the fingerprint (`CR_HINT`). */
export function fingerprintHint({ choice, name, laptop }: Via): ReactNode {
  switch (choice) {
    case 'digitalocean':
      if (laptop === true)
        return (
          <>
            In DigitalOcean, open the droplet’s Recovery Console (the firewall closes SSH). The
            fingerprint is on the screen; or sign in and run{' '}
            <Code>sudo wrapt-sandbox runner status</Code>
          </>
        );
      return (
        <>
          In DigitalOcean, open the droplet’s Console and run{' '}
          <Code>sudo wrapt-sandbox runner status</Code>
        </>
      );
    case 'aws':
      return <>In AWS: the instance → Actions → Monitor and troubleshoot → Get system log</>;
    case 'other_provider':
      return (
        <>
          On the server, run <Code>sudo wrapt-sandbox runner status</Code>
        </>
      );
    case 'kubernetes':
      return (
        <>
          Run{' '}
          <Code>{`kubectl -n wrapt-runner-${name} exec deploy/wrapt-runner -- wrapt-sandbox runner status`}</Code>
        </>
      );
  }
}

/** The mockup's `.cr-steps`: the steps of a wait, the current one marked, the earlier ones done. */
export function StepList({ steps, current }: { steps: readonly string[]; current: number }) {
  return (
    <ol className="m-0 flex list-none flex-col gap-2.5 p-0">
      {steps.map((text, i) => {
        const done = i < current;
        const now = i === current;
        return (
          <li
            key={text}
            {...(now ? { 'aria-current': 'step' as const } : {})}
            className={`flex items-center gap-2.5 text-[13px] ${now ? 'font-medium text-fg' : done ? 'text-fg-2' : 'text-fg-3'}`}
          >
            <span
              aria-hidden="true"
              className={`inline-flex size-5 flex-none items-center justify-center rounded-full border text-[11px] ${done ? 'border-good bg-good text-bg' : now ? 'border-fg' : 'border-line-2'}`}
            >
              {done ? '✓' : String(i + 1)}
            </span>
            <span>{text}</span>
          </li>
        );
      })}
    </ol>
  );
}

/** The mockup's `crWait`: one step, "Waiting for it to pair", a line saying what is awaited, and Close. */
export function WaitStep({
  title,
  name,
  line,
  onClose,
  children,
}: {
  title: string;
  name: string;
  line: string;
  onClose: () => void;
  children?: ReactNode;
}) {
  return (
    <div className="flex flex-col">
      <DialogHeader>
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>{name}</DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-3 px-5 py-3">
        <StepList steps={['Waiting for it to pair']} current={0} />
        <div className="text-md">{line}</div>
        {children}
      </div>
      <DialogFooter>
        <Button type="button" onClick={onClose}>
          Close
        </Button>
      </DialogFooter>
    </div>
  );
}

/** The mockup's `crNameField`: the runner's name, with the placeholder of its choice. */
export function NameField({
  choice,
  value,
  onChange,
  hint,
  error,
  disabled,
  placeholder,
}: {
  choice: CloudChoice;
  value: string;
  onChange: (value: string) => void;
  hint: string;
  error?: string | undefined;
  disabled?: boolean;
  /** What the field shows when empty, and what is created then; the choice's own by default. */
  placeholder?: string;
}) {
  const id = useId();
  return (
    <Field label="Name" htmlFor={id} hint={hint} error={error}>
      <Input
        id={id}
        className="font-mono"
        value={value}
        disabled={disabled === true}
        autoComplete="off"
        spellCheck={false}
        placeholder={placeholder ?? PLACEHOLDER[choice]}
        aria-invalid={error !== undefined}
        onChange={(e) => {
          onChange(e.target.value);
        }}
      />
    </Field>
  );
}

/** A refusal as the mockup's warn note: the first line bold, what follows under it. */
export interface Failure {
  text: string;
  /** The second line, when the first is the headline. */
  rest?: string | undefined;
}

/** Splits a refusal after its first sentence, as the mockup's `CR_ERRS` shows it. */
export function headline(text: string): Failure {
  const cut = text.indexOf('. ');
  return cut > 0 ? { text: text.slice(0, cut + 1), rest: text.slice(cut + 2) } : { text };
}

export function FailureNote({ failure }: { failure: Failure }) {
  return (
    <Note icon={Info} alert warn>
      {failure.rest === undefined ? (
        failure.text
      ) : (
        <>
          <b>{failure.text}</b>
          <br />
          {failure.rest}
        </>
      )}
    </Note>
  );
}

/** Where the DigitalOcean sign-in came back to this screen with: the account, or that it failed. */
export interface DigitalOceanReturn {
  failed: boolean;
  /** The connection the sign-in made, when it did. */
  connection?: string | undefined;
  /** The sign-in was started from a temporary runner's form (OV5c): the form comes back in that mode. */
  burst?: boolean | undefined;
}

/** Where the redirect to DigitalOcean leaves a note that it started from a temporary runner. */
const BURST_RETURN_KEY = 'wrapt.threads.burstReturn';
/** A note older than this is not for the return that is arriving. */
const BURST_RETURN_MS = 30 * 60 * 1000;

/** Notes, before the redirect, that the sign-in belongs to a temporary runner. */
export function rememberBurstReturn(): void {
  try {
    sessionStorage.setItem(BURST_RETURN_KEY, String(Date.now()));
  } catch {
    // No storage: the form comes back as a permanent server's.
  }
}

/** Takes the note out, and says whether it was left lately. It is read once, so it never outlives a return. */
function takeBurstReturn(): boolean {
  try {
    const noted = Number(sessionStorage.getItem(BURST_RETURN_KEY));
    sessionStorage.removeItem(BURST_RETURN_KEY);
    return Number.isFinite(noted) && noted > 0 && Date.now() - noted < BURST_RETURN_MS;
  } catch {
    return false;
  }
}

const RETURN_PARAMS = ['oauth', 'provider', 'connection', 'reason', 'email'];

/**
 * What the integrations callback left in the address (`oauth`, `provider`, `connection` or
 * `reason`) when it is the DigitalOcean return; `null` for anything else. Read once, when
 * Admin > Runners opens.
 */
export function readDigitalOceanReturn(): DigitalOceanReturn | null {
  const burst = takeBurstReturn();
  const params = new URLSearchParams(window.location.search);
  if (params.get('provider') !== 'digitalocean') return null;
  const oauth = params.get('oauth');
  if (oauth === 'connected')
    return {
      failed: false,
      connection: params.get('connection') ?? undefined,
      ...(burst ? { burst: true } : {}),
    };
  if (oauth === 'failed') return { failed: true, ...(burst ? { burst: true } : {}) };
  return null;
}

/** Takes the sign-in return parameters out of the address, without a reload. */
export function clearReturnParams(): void {
  const params = new URLSearchParams(window.location.search);
  if (!RETURN_PARAMS.some((key) => params.has(key))) return;
  for (const key of RETURN_PARAMS) params.delete(key);
  const query = params.toString();
  const state: unknown = window.history.state;
  window.history.replaceState(
    state,
    '',
    `${window.location.pathname}${query === '' ? '' : `?${query}`}${window.location.hash}`,
  );
}
