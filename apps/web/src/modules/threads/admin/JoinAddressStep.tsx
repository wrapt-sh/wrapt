import type { RunnerJoin, RunnerJoinState, RunnerPairing } from '@wrapt/api-client/platform';
import {
  Button,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { useId, useState, type ReactNode, type SyntheticEvent } from 'react';
import {
  FailureNote,
  PAIRING_POLL_MS,
  StepList,
  useWhenPaired,
  type Failure,
  type Via,
} from './CloudParts';
import { Field } from './DialogParts';
import { Code } from './PairingParts';
import { runnerJoinQuery } from './queries';
import { setJoinAddress } from './requests';
import { addressRefusal, joinLine } from './runner-copy';
import { Note } from './RunnerParts';
import { useServerWrite } from './use-servers';

/*
 * "Paste the server’s address" (mockup `lsAddrStep`): on a Wrapt with no stable address the server
 * cannot dial Wrapt, so Wrapt dials it. AWS and Kubernetes make a server whose address only the
 * person can read (the stack's `PublicIp`, the service's `EXTERNAL-IP`); the person pastes it, and
 * the step says where Wrapt's attempts to reach it stand until the machine pairs.
 */

/** The port Wrapt dials when the address names none. */
const LINK_PORT = '8097';
const STEPS = ['Paste the server’s address', 'Waiting for it to pair'] as const;
const STEP_TITLES: readonly string[] = STEPS;

interface ChoiceCopy {
  title: string;
  /** An example address, in the documentation range. */
  placeholder: string;
  /** The line saying where to find the address, for the runner `name`. */
  where: (name: string) => ReactNode;
}

/** What each choice shows: its title, the example address and the line saying where to find it. */
const CHOICES: Record<'aws' | 'kubernetes', ChoiceCopy> = {
  aws: {
    title: 'AWS',
    placeholder: '198.51.100.20',
    where: () => (
      <>
        When the stack is created, open its Outputs tab and copy <Code>PublicIp</Code>.
      </>
    ),
  },
  kubernetes: {
    title: 'A Kubernetes cluster',
    placeholder: '203.0.113.50',
    where: (name) => (
      <>
        Run <Code>{`kubectl -n wrapt-runner-${name} get service wrapt-runner-link`}</Code> and copy
        its <Code>EXTERNAL-IP</Code>.
      </>
    ),
  },
};

/** `host:port` as typed, with the default port when it names none. */
const withPort = (typed: string): string => (/:\d+$/.test(typed) ? typed : `${typed}:${LINK_PORT}`);

/** The mockup's `.linkrow`, the bordered row Open AWS again sits in (`CreateServerDialog`). */
const ROW_CLASS =
  'flex flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-1.75 text-[12.5px]';

/** Where Wrapt's dial stands, with its `host:port` in monospace as the mockup sets it. */
function StateLine({ state, address }: { state: RunnerJoinState; address: string }) {
  const line = joinLine(state, address);
  const at = line.indexOf(address);
  if (at < 0) return line;
  return (
    <>
      {line.slice(0, at)}
      <Code>{address}</Code>
      {line.slice(at + address.length)}
    </>
  );
}

/**
 * The address step of AWS and Kubernetes on a laptop. `tokenId` names the one-time token the
 * address belongs to. The pairing is watched once an address is set; the dialog moves on to Check
 * the fingerprint through `onPending`. `children` come under the state line (AWS: Open AWS again).
 */
export function JoinAddressStep({
  choice,
  name,
  tokenId,
  onClose,
  onPending,
  children,
}: {
  choice: 'aws' | 'kubernetes';
  name: string;
  tokenId: string;
  onClose: () => void;
  onPending: (pairing: RunnerPairing, via: Via) => void;
  children?: ReactNode;
}) {
  const id = useId();
  const queryClient = useQueryClient();
  const [typed, setTyped] = useState('');
  /** The join the server accepted; `null` while the person is typing the address. */
  const [accepted, setAccepted] = useState<RunnerJoin | null>(null);
  const copy = CHOICES[choice];

  const write = useServerWrite(
    (address: string) => setJoinAddress(tokenId, address),
    (join) => {
      // The answer is the join as it stands now, so a stale read of the old address never shows.
      queryClient.setQueryData(runnerJoinQuery(tokenId).queryKey, join);
      setAccepted(join);
    },
  );
  const polled = useQuery({
    ...runnerJoinQuery(tokenId),
    enabled: accepted !== null,
    staleTime: 0,
    refetchOnMount: 'always',
    refetchInterval: (query) => {
      const state = query.state.data?.state;
      return state === 'joined' || state === 'expired' ? false : PAIRING_POLL_MS;
    },
  });
  useWhenPaired({ choice, name }, accepted !== null, onPending);

  const join = accepted === null ? null : (polled.data ?? accepted);
  const address = typed.trim();
  const failure: Failure | null =
    write.isError && !write.stepUpRequired
      ? { text: addressRefusal(write.error, 'Could not use that address.') }
      : null;

  const submit = () => {
    if (accepted !== null || address === '') return;
    write.mutate(address);
  };

  return (
    <form
      onSubmit={(event: SyntheticEvent) => {
        event.preventDefault();
        submit();
      }}
      className="flex flex-col"
    >
      <DialogHeader>
        <DialogTitle>{copy.title}</DialogTitle>
        <DialogDescription>{name}</DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-3 px-5 py-3">
        <StepList steps={STEP_TITLES} current={join === null ? 0 : 1} />
        <p className="text-md">{copy.where(name)}</p>
        <Field label="Server address" htmlFor={id}>
          <Input
            id={id}
            className="font-mono"
            value={typed}
            readOnly={join !== null}
            autoComplete="off"
            spellCheck={false}
            placeholder={copy.placeholder}
            onChange={(e) => {
              setTyped(e.target.value);
            }}
          />
        </Field>
        {join === null ? (
          <>
            {failure ? <FailureNote failure={failure} /> : null}
            {write.stepUpPrompt}
            <div className={ROW_CLASS}>
              <span className="min-w-0 flex-1" />
              <Button
                type="submit"
                size="sm"
                variant="primary"
                disabled={write.isPending}
                aria-disabled={address === '' ? true : undefined}
              >
                Connect
              </Button>
            </div>
          </>
        ) : (
          <>
            <Note icon={Info} warn={join.state !== 'waiting' && join.state !== 'joined'}>
              <StateLine state={join.state} address={join.address ?? withPort(address)} />
            </Note>
            <div className={ROW_CLASS}>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                onClick={() => {
                  setAccepted(null);
                }}
              >
                Change the address
              </Button>
            </div>
          </>
        )}
        {children}
      </div>
      <DialogFooter>
        <Button type="button" onClick={onClose}>
          Close
        </Button>
      </DialogFooter>
    </form>
  );
}
