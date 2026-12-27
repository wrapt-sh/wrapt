import type { RunnerHelmToken, RunnerPairing } from '@wrapt/api-client/platform';
import {
  Button,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Download, Lock } from 'lucide-react';
import { useState, type SyntheticEvent } from 'react';
import { downloadBlob } from '@/shell/sdk';
import {
  FailureNote,
  NAME_PATTERN,
  NAME_RULE,
  NAME_TAKEN,
  NameField,
  PLACEHOLDER,
  WaitStep,
  useOnLaptop,
  useWhenPaired,
  type Failure,
  type Via,
} from './CloudParts';
import { BackButton } from './DialogParts';
import { JoinAddressStep } from './JoinAddressStep';
import { Code, CopyBlock } from './PairingParts';
import { runnersQuery } from './queries';
import { createHelmToken } from './requests';
import { pairingRefusal } from './runner-copy';
import { Note } from './RunnerParts';
import { useServerWrite } from './use-servers';

/** The file the Helm line reads the token from (`--set-file pairingToken=`). */
const TOKEN_FILE = 'wrapt-pairing-token';

/**
 * A Kubernetes cluster (mockup `crK8sForm`, `crWait`): a Helm line for the runner's name, and its
 * one-time token as a file to download, so the token is never in the command. The line is made when
 * the person asks for it, because the token carries the name: the name is then fixed. "I have run
 * it" waits for the cluster to pair.
 */
export function HelmChoice({
  onBack,
  onClose,
  onPending,
}: {
  onBack: () => void;
  onClose: () => void;
  onPending: (pairing: RunnerPairing, via: Via) => void;
}) {
  const [name, setName] = useState('');
  const [local, setLocal] = useState<Failure | null>(null);
  const [issued, setIssued] = useState<{ name: string; token: RunnerHelmToken } | null>(null);
  const [waiting, setWaiting] = useState(false);
  const runners = useQuery(runnersQuery());
  const make = useServerWrite((chosen: string) => createHelmToken({ name: chosen }));
  // On a Wrapt with no stable address the cluster is dialled, at an address the person pastes for
  // the token's id; the address step watches for the pairing itself. The server names the token
  // in both modes, so the mode decides, not the id.
  const laptop = useOnLaptop();
  const tokenId = laptop ? (issued?.token.id ?? null) : null;
  useWhenPaired(
    { choice: 'kubernetes', name: issued?.name ?? '' },
    waiting && tokenId === null,
    onPending,
  );

  if (waiting && issued && tokenId !== null)
    return (
      <JoinAddressStep
        choice="kubernetes"
        name={issued.name}
        tokenId={tokenId}
        onClose={onClose}
        onPending={onPending}
      />
    );
  if (waiting && issued)
    return (
      <WaitStep
        title="A Kubernetes cluster"
        name={issued.name}
        line="Waiting for the cluster to pair. The token works once and expires in 60 minutes."
        onClose={onClose}
      />
    );

  const create = () => {
    setLocal(null);
    const typed = name.trim();
    const chosen = typed === '' ? PLACEHOLDER.kubernetes : typed;
    if (!NAME_PATTERN.test(chosen)) {
      setLocal({ text: NAME_RULE });
      return;
    }
    if (runners.data?.items.some((r) => r.name === chosen) === true) {
      setLocal({ text: NAME_TAKEN });
      return;
    }
    make.mutate(chosen, {
      onSuccess: (token) => {
        setIssued({ name: chosen, token });
      },
    });
  };
  const failure: Failure | null =
    local ??
    (make.isError && !make.stepUpRequired
      ? { text: pairingRefusal(make.error, 'Could not create the Helm command.') }
      : null);

  return (
    <form
      onSubmit={(event: SyntheticEvent) => {
        event.preventDefault();
        if (issued) setWaiting(true);
        else create();
      }}
      className="flex flex-col"
    >
      <DialogHeader>
        <DialogTitle>A Kubernetes cluster</DialogTitle>
        <DialogDescription>The runner lives in its own namespace.</DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-3 px-5 py-3">
        <NameField
          choice="kubernetes"
          value={issued?.name ?? name}
          onChange={setName}
          disabled={issued !== null}
          hint="Also the runner’s name and the namespace: wrapt-runner-NAME."
        />
        {failure ? <FailureNote failure={failure} /> : null}
        {make.stepUpPrompt}
        {issued === null ? (
          <span className="flex">
            <Button type="button" size="sm" disabled={make.isPending} onClick={create}>
              Create the Helm command
            </Button>
          </span>
        ) : (
          <>
            <CopyBlock label="Helm" text={issued.token.helm_command} />
            <span className="flex">
              <Button
                type="button"
                size="sm"
                onClick={() => {
                  downloadBlob(new Blob([issued.token.token], { type: 'text/plain' }), TOKEN_FILE);
                }}
              >
                <Icon icon={Download} size={14} />
                Download the token file
              </Button>
            </span>
            <p className="text-[12.5px] text-fg-2">
              {tokenId === null ? 'Run it' : 'Run it on this computer,'} in the folder with the
              token file <Code>{TOKEN_FILE}</Code>, then delete the file. The token is not in the
              command.
            </p>
            <Note icon={Lock}>The token works once and expires in 60 minutes.</Note>
          </>
        )}
      </div>
      <DialogFooter>
        <BackButton onClick={onBack} />
        <Button type="button" onClick={onClose}>
          Close
        </Button>
        <Button
          type="button"
          variant="primary"
          aria-disabled={issued === null ? true : undefined}
          onClick={() => {
            if (issued) setWaiting(true);
          }}
        >
          I have run it
        </Button>
      </DialogFooter>
    </form>
  );
}
