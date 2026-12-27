import type { RunnerPairing, RunnerPairingToken } from '@wrapt/api-client/platform';
import { Button, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Lock } from 'lucide-react';
import { useState, type SyntheticEvent } from 'react';
import {
  FailureNote,
  NAME_PATTERN,
  NAME_RULE,
  NAME_TAKEN,
  NameField,
  PLACEHOLDER,
  WaitStep,
  useWhenPaired,
  type Failure,
  type Via,
} from './CloudParts';
import { BackButton } from './DialogParts';
import { Code, CopyBlock } from './PairingParts';
import { runnersQuery } from './queries';
import { createPairingToken } from './requests';
import { pairingRefusal } from './runner-copy';
import { Note } from './RunnerParts';
import { useServerWrite } from './use-servers';

/**
 * Another cloud provider (mockup `crOtherForm`, `crWait`): a one-time token for the runner's name,
 * made into a cloud-init block to paste where the provider asks for a new server's user data. The
 * block is made when the person asks for it, because the token carries the name: the name is then
 * fixed. "I have pasted it" waits for the server to pair.
 */
export function CloudInitChoice({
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
  const [issued, setIssued] = useState<{ name: string; token: RunnerPairingToken } | null>(null);
  const [waiting, setWaiting] = useState(false);
  const runners = useQuery(runnersQuery());
  const make = useServerWrite((chosen: string) => createPairingToken({ name: chosen }));
  useWhenPaired({ choice: 'other_provider', name: issued?.name ?? '' }, waiting, onPending);

  if (waiting && issued)
    return (
      <WaitStep
        title="Another cloud provider"
        name={issued.name}
        line="Waiting for the server to pair. The setup block works once and expires in 60 minutes."
        onClose={onClose}
      />
    );

  const create = () => {
    setLocal(null);
    const typed = name.trim();
    const chosen = typed === '' ? PLACEHOLDER.other_provider : typed;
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
      ? { text: pairingRefusal(make.error, 'Could not create the setup block.') }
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
        <DialogTitle>Another cloud provider</DialogTitle>
        <DialogDescription>Any provider that supports cloud-init.</DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-3 px-5 py-3">
        <NameField
          choice="other_provider"
          value={issued?.name ?? name}
          onChange={setName}
          disabled={issued !== null}
          hint="Also the runner’s name. Used for the thread’s machine name."
        />
        {failure ? <FailureNote failure={failure} /> : null}
        {make.stepUpPrompt}
        {issued === null ? (
          <span className="flex">
            <Button type="button" size="sm" disabled={make.isPending} onClick={create}>
              Create the setup block
            </Button>
          </span>
        ) : (
          <>
            <CopyBlock label="Cloud-init" text={issued.token.cloud_init} />
            <p className="text-[12.5px] text-fg-2">
              Create a server at your provider and paste this block where it asks for startup data:{' '}
              <b>User data</b> on Hetzner, Vultr, Linode and Scaleway, or any cloud-init box. Use a
              Linux server with at least 2 vCPUs and 4 GB of memory. Name it{' '}
              <Code>{issued.name}</Code> if you like.
            </p>
            <Note icon={Lock}>
              This one-time token works once and expires in 60 minutes. It is shown only now.
            </Note>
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
          I have pasted it
        </Button>
      </DialogFooter>
    </form>
  );
}
