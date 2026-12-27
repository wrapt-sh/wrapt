import { ApiError } from '@wrapt/api-client/query';
import { Button, Checkbox, buttonVariants } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link, useRouterState } from '@tanstack/react-router';
import { useEffect, useId, useState } from 'react';
import { isStepUpRequired, stepUpHref } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { WriteGate } from '@/shell/states/WriteGate';
import type { MovePairedMachine, MoveServer, MoveServerAddress } from './api';
import {
  clearPairedDraft,
  peekPairedDraft,
  savePairedDraft,
  type FlowContext,
  type PairedDraft,
} from './flow';
import { Chip, Field } from './parts';
import { PairedProgress, wordsOf } from './PairedProgress';
import { moveErrorMessage, movePairedMachinesQuery, useCreateServer } from './queries';
import { Fine, Note, Panel } from './ui';
import {
  AddressSection,
  addressOf,
  DEFAULT_ADDRESS,
  HOST,
  isIpv4,
  RadioCard,
  type AddressValue,
} from './Where';

/** Why a paired machine cannot be Wrapt's home, in plain words (mockup `MVS_PM`). */
export function reasonText(code: string | null | undefined): string {
  switch (code) {
    case 'update_runner':
    case 'no_helper':
      return 'Update this runner to make it Wrapt’s home';
    case 'kind':
    case 'not_linux':
    case 'not_offered':
      return 'Only a Linux machine with Docker can be Wrapt’s home. Coming later.';
    case 'image_store':
      return 'Its Docker uses the older image store';
    case 'ports_busy':
      return 'Something already uses port 443 on it';
    case 'cloud_aws':
      return 'A server created on AWS: coming later';
    case 'not_connected':
      return 'It is not connected right now';
    case 'other_process':
      return 'Connected to another Wrapt process';
    case 'compose_missing':
      return 'Docker Compose is missing or too old on it';
    case 'already_installed':
      return 'Wrapt is already installed on it';
    default:
      return 'It cannot be Wrapt’s home now';
  }
}

/** The host of the address Wrapt dials (it may carry a port), or null when it is not a name. */
export function hostOfAddress(address: string | null | undefined): string | null {
  if (address == null || address.trim() === '') return null;
  const text = address.trim();
  try {
    const host = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(text) ? text : `https://${text}`).hostname;
    return HOST.test(host) ? host.toLowerCase() : null;
  } catch {
    return null;
  }
}

const FINGERPRINT_CHANGED =
  'This machine, or its fingerprint, changed since it was paired. Pick it again and compare the fingerprint.';
const ALREADY =
  'Wrapt is already being installed on a machine, or already runs on one. Reload the page to see where it stands.';

/** The files host of a server that was reached by an address: the host part of its files address. */
function filesHostOf(server: MoveServer): string | null {
  return hostOfAddress(server.files_address);
}

/** The address a Try again sends: the files name goes along when the host is an IPv4 address. */
function addressOfServer(server: MoveServer, host: string): MoveServerAddress {
  const filesHost = filesHostOf(server);
  return server.address_kind === 'home_network' && isIpv4(host) && filesHost !== null
    ? { kind: 'home_network', host, files_host: filesHost }
    : { kind: server.address_kind, host };
}

/** The sentence for a refused create, and whether the person must pick the machine again. */
function createFailure(error: unknown): { text: string; repick: boolean } {
  if (error instanceof ApiError) {
    const reason = error.problem?.reason;
    if (reason === 'move_paired_fingerprint') return { text: FINGERPRINT_CHANGED, repick: true };
    if (reason === 'move_paired_unavailable')
      return { text: wordsOf(error) ?? 'This machine cannot be Wrapt’s home now.', repick: false };
    if (reason === 'move_server_state') return { text: wordsOf(error) ?? ALREADY, repick: false };
  }
  return { text: moveErrorMessage(error, 'install Wrapt on this machine'), repick: false };
}

/** "Pick the machine" (mockup `mvsPairedPick`): one radio row per paired machine. */
function PickStep({
  machines,
  picked,
  notice,
  onPick,
  onBack,
  onContinue,
}: {
  machines: readonly MovePairedMachine[];
  picked: string | null;
  notice: string | null;
  onPick: (pairing: string) => void;
  onBack: () => void;
  onContinue: () => void;
}) {
  return (
    <Panel title="Pick the machine" hint="A machine already paired as a runner">
      {notice === null ? null : <Note tone="warn">{notice}</Note>}
      {machines.length === 0 ? (
        <Fine>
          No paired machine yet. Pair one in{' '}
          <Link
            to="/admin/$section"
            params={{ section: 'runners' }}
            className="text-accent-ink underline underline-offset-2"
          >
            Admin → Runners → Add a machine
          </Link>
          .
        </Fine>
      ) : (
        <div role="radiogroup" aria-label="Pick the machine" className="flex flex-col gap-2">
          {machines.map((machine) => (
            <RadioCard
              key={machine.pairing}
              title={<span className="font-mono">{machine.runner}</span>}
              description={
                machine.available ? (
                  <>
                    <span className="font-mono">{machine.hostname}</span> · Linux · Docker
                  </>
                ) : (
                  <>
                    <span className="font-mono">{machine.hostname}</span>
                    <br />
                    <span className="text-fg-3">{reasonText(machine.reason)}</span>
                  </>
                )
              }
              checked={machine.available && picked === machine.pairing}
              disabled={!machine.available}
              chip={
                machine.link?.state === 'connected' ? (
                  <Chip tone="good">Connected</Chip>
                ) : (
                  <Chip tone="warn">Not connected</Chip>
                )
              }
              onSelect={() => {
                onPick(machine.pairing);
              }}
            />
          ))}
        </div>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <Button onClick={onBack}>Back</Button>
        <Button variant="primary" disabled={picked === null} onClick={onContinue}>
          Continue
        </Button>
      </div>
    </Panel>
  );
}

/** "Check it" (mockup `mvsPairedCheck`): the fingerprint, the address, and Install. */
function CheckStep({
  machine,
  machineHost,
  ticked,
  address,
  stepUp,
  signInHref,
  problem,
  busy,
  onTick,
  onAddress,
  onLeave,
  onNotNow,
  onBack,
  onInstall,
}: {
  machine: MovePairedMachine;
  machineHost: string | null;
  ticked: boolean;
  address: AddressValue;
  stepUp: boolean;
  signInHref: string;
  problem: string | null;
  busy: boolean;
  onTick: (ticked: boolean) => void;
  onAddress: (address: AddressValue) => void;
  /** The person goes to sign in again: keep what the form holds. */
  onLeave: () => void;
  onNotNow: () => void;
  onBack: () => void;
  onInstall: () => void;
}) {
  const tickId = useId();
  return (
    <Panel
      title="Check it"
      hint={
        <>
          <span className="font-mono">{machine.runner}</span> · {machine.hostname}
        </>
      }
    >
      <Field label="Fingerprint recorded when this machine was paired">
        <div className="rounded-[7px] border border-line bg-sunken px-3 py-2">
          <code className="font-mono text-[12.5px] [overflow-wrap:anywhere]">
            {machine.fingerprint}
          </code>
        </div>
      </Field>
      <div className="flex items-center gap-2 text-md">
        <Checkbox
          aria-labelledby={tickId}
          checked={ticked}
          onCheckedChange={(next) => {
            onTick(next);
          }}
        />
        <span id={tickId}>This is the machine I mean: it shows this fingerprint</span>
      </div>
      <AddressSection
        value={{ ...address, home: machineHost ?? address.home }}
        onChange={onAddress}
        allowHome
        machine={{ host: machineHost }}
      />
      <Note>
        Wrapt installs itself on this machine as an administrator (root). Its runner keeps working.
      </Note>
      {problem === null ? null : <Note tone="warn">{problem}</Note>}
      {stepUp ? (
        <>
          <Note tone="warn" alert>
            <b>Sign in again to continue.</b> Installing Wrapt on a machine needs a recent sign-in.
          </Note>
          <div className="flex flex-wrap items-center gap-2">
            <a
              href={signInHref}
              className={buttonVariants({ variant: 'primary', size: 'sm' })}
              onClick={onLeave}
            >
              Continue
            </a>
            <Button size="sm" onClick={onNotNow}>
              Not now
            </Button>
          </div>
        </>
      ) : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button onClick={onBack}>Back</Button>
        <WriteGate>
          {(disabled) => (
            <Button
              variant="primary"
              disabled={disabled || busy || !ticked || stepUp}
              onClick={onInstall}
            >
              Install Wrapt on {machine.runner}
            </Button>
          )}
        </WriteGate>
      </div>
    </Panel>
  );
}

/**
 * A paired machine becomes Wrapt's home (OV4g2; mockup `mvsPairedPick`, `mvsPairedCheck`,
 * `mvsInstalling`): pick the machine, check its fingerprint and the address, install, and watch
 * the install. A write that needs a fresh sign-in asks for it inside the card and the form comes
 * back filled after the sign-in (`onCheck` opens the flow again at Check it from the saved draft).
 * `resumed` is the server of a page that was left while it installed.
 */
export function PairedFlow({
  ctx,
  resumed,
  onBack,
  onReview,
  onForget,
  onCreated,
  onCheck,
}: {
  ctx: FlowContext;
  resumed?: MoveServer;
  /** Back to "Where should Wrapt go?". */
  onBack: () => void;
  onReview: () => void;
  onForget: () => void;
  onCreated: (server: MoveServer) => void;
  /** Open this flow again at Check it, from the draft saved with `savePairedDraft`. */
  onCheck: () => void;
}) {
  const { api } = useShellServices();
  const here = useRouterState({ select: (s) => s.location.publicHref });
  const machinesQuery = useQuery(movePairedMachinesQuery(api));
  const create = useCreateServer();
  const [draft] = useState<PairedDraft | null>(() =>
    resumed === undefined ? peekPairedDraft() : null,
  );
  useEffect(() => {
    clearPairedDraft();
  }, []);
  const [step, setStep] = useState<'pick' | 'check'>(draft === null ? 'pick' : 'check');
  const [pairing, setPairing] = useState<string | null>(draft === null ? null : draft.pairing);
  const [ticked, setTicked] = useState(draft === null ? false : draft.ticked);
  const [address, setAddress] = useState<AddressValue>(() =>
    draft === null
      ? { ...DEFAULT_ADDRESS, home: '' }
      : {
          kind: draft.kind,
          domain: draft.domain,
          home: draft.home,
          filesHost: draft.filesHost,
        },
  );
  const [stepUp, setStepUp] = useState(draft === null ? false : draft.stepUp);
  const [notice, setNotice] = useState<string | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [retryError, setRetryError] = useState<string | null>(null);
  const [created, setCreated] = useState<MoveServer | null>(resumed ?? null);

  const machines = machinesQuery.data;
  const machine = machines?.find((m) => m.pairing === pairing);
  const machineHost = machine === undefined ? null : hostOfAddress(machine.address);

  /** Back to Check it from a server (Start over, or Try again that needs a sign-in). */
  const toCheck = (server: MoveServer, prompt: boolean) => {
    const host = hostOfAddress(server.address) ?? '';
    const kind = server.address_kind;
    savePairedDraft({
      pairing: server.pairing ?? pairing ?? '',
      ticked: true,
      kind,
      domain: kind === 'domain' ? host : '',
      home: kind === 'home_network' ? host : '',
      filesHost: kind === 'home_network' ? (filesHostOf(server) ?? '') : '',
      stepUp: prompt,
    });
    onCheck();
  };

  if (created !== null) {
    return (
      <PairedProgress
        initial={created}
        runner={machines?.find((m) => m.pairing === created.pairing)?.runner ?? created.name}
        ctx={ctx}
        error={retryError}
        retrying={create.isPending || machinesQuery.isPending}
        onBack={(server) => {
          toCheck(server, false);
        }}
        onReview={onReview}
        onForget={onForget}
        onStartOver={(server) => {
          toCheck(server, false);
        }}
        onTryAgain={(server) => {
          setRetryError(null);
          const known = machines?.find((m) => m.pairing === server.pairing);
          const host = hostOfAddress(server.address);
          if (known === undefined || host === null) {
            toCheck(server, false);
            return;
          }
          create.mutate(
            {
              provider: 'paired',
              pairing: known.pairing,
              fingerprint: known.fingerprint,
              address: addressOfServer(server, host),
            },
            {
              onSuccess: (result) => {
                ctx.ok();
                onCreated(result);
                setCreated(result);
              },
              onError: (e) => {
                // A sign-in that has gone stale brings the person back to Check it, with the prompt.
                if (isStepUpRequired(e)) toCheck(server, true);
                else setRetryError(createFailure(e).text);
              },
            },
          );
        }}
      />
    );
  }
  if (machinesQuery.isPending) return <LoadingState label="Loading the machines" />;
  if (machinesQuery.isError) {
    return (
      <ErrorState
        title="Couldn't load the machines"
        onRetry={() => {
          void machinesQuery.refetch();
        }}
      >
        Check your connection and try again.
      </ErrorState>
    );
  }

  if (step === 'check' && machine?.available === true) {
    const submit = () => {
      setProblem(null);
      const where = addressOf({ ...address, home: machineHost ?? address.home }, true);
      if (typeof where === 'string') {
        setProblem(where);
        return;
      }
      create.mutate(
        {
          provider: 'paired',
          pairing: machine.pairing,
          fingerprint: machine.fingerprint,
          address: where,
        },
        {
          onSuccess: (result) => {
            ctx.ok();
            clearPairedDraft();
            setStepUp(false);
            onCreated(result);
            setCreated(result);
          },
          onError: (e) => {
            if (isStepUpRequired(e)) {
              setStepUp(true);
              return;
            }
            const failure = createFailure(e);
            void machinesQuery.refetch();
            if (failure.repick) {
              clearPairedDraft();
              setTicked(false);
              setStepUp(false);
              setNotice(failure.text);
              setStep('pick');
            } else {
              setProblem(failure.text);
            }
          },
        },
      );
    };
    return (
      <CheckStep
        machine={machine}
        machineHost={machineHost}
        ticked={ticked}
        address={address}
        stepUp={stepUp}
        signInHref={stepUpHref(here)}
        problem={problem}
        busy={ctx.busy || create.isPending}
        onTick={setTicked}
        onAddress={setAddress}
        onLeave={() => {
          savePairedDraft({
            pairing: machine.pairing,
            ticked,
            kind: address.kind,
            domain: address.domain,
            home: machineHost ?? address.home,
            filesHost: address.filesHost,
            stepUp: false,
          });
        }}
        onNotNow={() => {
          setStepUp(false);
        }}
        onBack={() => {
          clearPairedDraft();
          setStepUp(false);
          setProblem(null);
          setStep('pick');
        }}
        onInstall={submit}
      />
    );
  }

  return (
    <PickStep
      machines={machinesQuery.data}
      picked={machine?.available === true ? machine.pairing : null}
      notice={notice}
      onPick={(next) => {
        setPairing(next);
        setTicked(false);
        setNotice(null);
      }}
      onBack={() => {
        clearPairedDraft();
        onBack();
      }}
      onContinue={() => {
        setProblem(null);
        setStep('check');
      }}
    />
  );
}
