import type {
  DiscoveredMachine,
  RunnerPairing,
  RunnerPairingToken,
  RunnerProfile,
} from '@wrapt/api-client/platform';
import {
  Button,
  Checkbox,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Input,
  SegmentedControl,
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Info, Lock, Search } from 'lucide-react';
import { useCallback, useId, useRef, useState, type SyntheticEvent } from 'react';
import { guardedMutationFn, notify, useStepUp } from '@/shell/sdk';
import { AddMachineChoices, type Where } from './AddMachineChoices';
import { BurstProviderStep } from './BurstProviderStep';
import { CloudInitChoice } from './CloudInitChoice';
import { fingerprintHint, type DigitalOceanReturn, type Via } from './CloudParts';
import { AwsStep, DigitalOceanStep } from './CreateServerDialog';
import { BackButton, Field } from './DialogParts';
import { HelmChoice } from './HelmChoice';
import { minutesUntil, machineAddress } from './pairing-format';
import { Code, CopyBlock, Facts, Fingerprint } from './PairingParts';
import { runnerPairingInstallerQuery, runnersQuery } from './queries';
import { profileState } from './runner-format';
import {
  cancelPairing,
  confirmPairing,
  createPairingToken,
  discoverMachines,
  enableRunner,
  pairMachine,
} from './requests';
import { pairingRefusal, runnerRefusal, SHARED_RISK } from './runner-copy';
import { isShared, needsAcknowledgement } from './runner-format';
import { Note } from './RunnerParts';
import { usePairingWrite } from './use-pairings';

const SELECT_CLASS =
  'h-control w-full min-w-0 rounded-sm border border-line-control bg-surface px-2 text-md text-fg disabled:opacity-50';

type Mode = 'code' | 'cmd';

/** Where the dialog is: the choices, a machine you control, a cloud choice, or the fingerprint. */
type View =
  | { kind: 'choices' }
  | { kind: 'machine' }
  | { kind: 'burst' }
  | {
      kind: 'cloud';
      choice: 'digitalocean' | 'aws' | 'other_provider' | 'kubernetes';
      /** A temporary runner (OV5c): DigitalOcean or AWS, started from the provider step. */
      burst?: true;
    }
  | { kind: 'check'; pairing: RunnerPairing; via?: Via | undefined };

/**
 * Add a machine (OV4b, OV4d; mockup `MODALS.runnerpair`): where threads run, then the way to get a
 * machine there. The first step is six choices. "A machine you control" is OV4b's two ways in: the
 * machine shows a code Wrapt dials it with, or Wrapt shows a one-time token and a command for a
 * server the person sets up. The cloud choices make a server, or give a block or a command to run,
 * and wait for the machine to pair. The last step, "Check the fingerprint", is the same for all of
 * them, and is also the way back from a runner's drawer (`review`), so a pending pairing is
 * confirmed the same way wherever it is started from. "Advanced" is the hand-entered runner: the
 * screen opens its own dialog for it (`onAdvanced`) and comes back here with `initialPick`.
 */
export function PairMachineDialog({
  onClose,
  review,
  initialPick = 'machine',
  returned,
  onAdvanced,
}: {
  onClose: () => void;
  /** A pending pairing to confirm: the dialog opens at the fingerprint step. */
  review?: RunnerPairing | undefined;
  /** The card picked on the first step. */
  initialPick?: Where;
  /** The DigitalOcean sign-in coming back: the dialog opens on the DigitalOcean form. */
  returned?: DigitalOceanReturn | undefined;
  /** The person chose Advanced: the screen shows the runner form instead. */
  onAdvanced?: (() => void) | undefined;
}) {
  const [pick, setPick] = useState<Where>(
    returned ? (returned.burst === true ? 'burst' : 'digitalocean') : initialPick,
  );
  const [view, setView] = useState<View>(
    review
      ? { kind: 'check', pairing: review }
      : returned
        ? {
            kind: 'cloud',
            choice: 'digitalocean',
            ...(returned.burst === true ? { burst: true as const } : {}),
          }
        : { kind: 'choices' },
  );
  const toChoices = () => {
    setView({ kind: 'choices' });
  };
  const toBurst = () => {
    setView({ kind: 'burst' });
  };
  // A server's machine has paired: its pending pairing is confirmed on the fingerprint step.
  const paired = useCallback((pairing: RunnerPairing, via: Via) => {
    setView({ kind: 'check', pairing, via });
  }, []);
  const cont = () => {
    if (pick === 'advanced') onAdvanced?.();
    else if (pick === 'machine') setView({ kind: 'machine' });
    else if (pick === 'burst') setView({ kind: 'burst' });
    else setView({ kind: 'cloud', choice: pick });
  };
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        {view.kind === 'check' ? (
          <CheckStep pairing={view.pairing} via={view.via} onClose={onClose} />
        ) : view.kind === 'machine' ? (
          <AddStep
            onClose={onClose}
            onBack={toChoices}
            onPaired={(pairing) => {
              setView({ kind: 'check', pairing });
            }}
          />
        ) : view.kind === 'burst' ? (
          <BurstProviderStep
            onBack={toChoices}
            onClose={onClose}
            onContinue={(choice) => {
              setView({ kind: 'cloud', choice, burst: true });
            }}
          />
        ) : view.kind === 'cloud' ? (
          view.choice === 'digitalocean' ? (
            <DigitalOceanStep
              returned={returned}
              burst={view.burst === true}
              onBack={view.burst === true ? toBurst : toChoices}
              onClose={onClose}
              onPending={paired}
            />
          ) : view.choice === 'aws' ? (
            <AwsStep
              burst={view.burst === true}
              onBack={view.burst === true ? toBurst : toChoices}
              onClose={onClose}
              onPending={paired}
            />
          ) : view.choice === 'other_provider' ? (
            <CloudInitChoice onBack={toChoices} onClose={onClose} onPending={paired} />
          ) : (
            <HelmChoice onBack={toChoices} onClose={onClose} onPending={paired} />
          )
        ) : (
          <AddMachineChoices pick={pick} onPick={setPick} onContinue={cont} onClose={onClose} />
        )}
      </DialogContent>
    </Dialog>
  );
}

function AddStep({
  onClose,
  onBack,
  onPaired,
}: {
  onClose: () => void;
  /** Back to the choices. */
  onBack?: (() => void) | undefined;
  onPaired: (pairing: RunnerPairing) => void;
}) {
  const ids = useId();
  const stepUp = useStepUp();
  const [mode, setMode] = useState<Mode>('code');
  const [address, setAddress] = useState('');
  const [code, setCode] = useState('');
  const [name, setName] = useState('');
  const [adopt, setAdopt] = useState('');
  const [failure, setFailure] = useState<string | null>(null);
  const [found, setFound] = useState<readonly DiscoveredMachine[] | null>(null);
  const [findFailure, setFindFailure] = useState<string | null>(null);
  const [token, setToken] = useState<RunnerPairingToken | null>(null);
  const [minutes, setMinutes] = useState(60);
  const [tokenFailure, setTokenFailure] = useState<string | null>(null);
  const runners = useQuery(runnersQuery());
  // A profile to replace: docker, not unpaired (OV4e), and not already waiting for a machine to
  // be confirmed.
  const replaceable: RunnerProfile[] = (runners.data?.items ?? []).filter(
    (r) => r.kind === 'docker' && profileState(r) !== 'retired' && r.pairing?.state !== 'pending',
  );

  const refused = (error: unknown, fallback: string, show: (text: string) => void) => {
    if (stepUp.handle(error)) return;
    show(pairingRefusal(error, fallback));
  };

  const find = useMutation({
    mutationFn: guardedMutationFn(discoverMachines),
    retry: false,
  });
  const pair = usePairingWrite(pairMachine, (created) => {
    onPaired(created);
  });
  const makeToken = usePairingWrite(
    () => createPairingToken({}),
    (made) => {
      setToken(made);
      setMinutes(minutesUntil(made.expires_at));
    },
  );

  const submit = () => {
    setFailure(null);
    stepUp.dismiss();
    if (address.trim() === '' || code.trim() === '') {
      setFailure('Enter the address and the code the machine shows.');
      return;
    }
    pair.mutate(
      {
        address: address.trim(),
        code: code.trim(),
        // A replacement is named by the runner it replaces; the server refuses both together.
        ...(adopt !== '' ? { adopt } : name.trim() === '' ? {} : { name: name.trim() }),
      },
      {
        onError: (error) => {
          refused(error, 'Could not pair the machine.', setFailure);
        },
      },
    );
  };
  const search = () => {
    setFindFailure(null);
    find.mutate(undefined, {
      onSuccess: (result) => {
        setFound(result.machines);
      },
      onError: (error) => {
        setFound(null);
        setFindFailure(runnerRefusal(error, 'Could not look for machines.'));
      },
    });
  };
  const pick = (machine: DiscoveredMachine) => {
    setAddress(machineAddress(machine));
    if (name.trim() === '') setName(machine.hostname);
    setFound(null);
  };
  const startToken = () => {
    setTokenFailure(null);
    stepUp.dismiss();
    makeToken.mutate(undefined, {
      onError: (error) => {
        refused(error, 'Could not create the token.', setTokenFailure);
      },
    });
  };
  const chooseMode = (next: Mode) => {
    setMode(next);
    stepUp.dismiss();
    // The token is made when its tab is first opened, and kept while the dialog is open.
    if (next === 'cmd' && token === null && !makeToken.isPending) startToken();
  };

  return (
    <form
      onSubmit={(event: SyntheticEvent) => {
        event.preventDefault();
        if (mode === 'code') submit();
      }}
      className="flex flex-col"
    >
      <DialogHeader>
        <DialogTitle>Add a machine</DialogTitle>
        <DialogDescription>Pair a machine that runs threads.</DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-3 px-5 py-3">
        <SegmentedControl
          className="self-start"
          label="How to add it"
          value={mode}
          onValueChange={chooseMode}
          options={[
            { value: 'code', label: 'It shows a code' },
            { value: 'cmd', label: 'Set it up with a command' },
          ]}
        />
        {mode === 'code' ? (
          <>
            <p className="text-[12.5px] text-fg-2">
              On the machine, run the Wrapt installer in runner mode; it shows an address, a code
              and a fingerprint:
            </p>
            <InstallerCommand />
            <Field
              label="Address"
              htmlFor={`${ids}-addr`}
              hint="If it is the machine Wrapt itself runs on in Docker, type host.docker.internal."
            >
              <Input
                id={`${ids}-addr`}
                className="font-mono"
                value={address}
                autoComplete="off"
                spellCheck={false}
                placeholder="192.168.1.40 or runner.example:8097"
                onChange={(e) => {
                  setAddress(e.target.value);
                }}
              />
              <span className="mt-1 flex">
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  disabled={find.isPending}
                  onClick={search}
                >
                  <Icon icon={Search} size={14} />
                  Find machines on this network
                </Button>
              </span>
            </Field>
            {found !== null && found.length > 0 ? (
              <ul
                aria-label="Machines found"
                className="m-0 flex list-none flex-col overflow-hidden rounded-[7px] border border-line p-0"
              >
                {found.map((machine) => (
                  <li
                    key={`${machine.address}:${String(machine.port)}`}
                    className="border-b border-line last:border-b-0"
                  >
                    <button
                      type="button"
                      className="flex w-full cursor-pointer items-center gap-2 px-2.5 py-1.75 text-left hover:bg-sunken"
                      onClick={() => {
                        pick(machine);
                      }}
                    >
                      <span className="min-w-0 flex-1">
                        <span className="font-mono font-medium">{machine.hostname}</span>{' '}
                        <span className="font-mono text-xs text-fg-2">{machine.address}</span>
                      </span>
                      <span className="font-mono text-[11.5px] text-fg-2">
                        {machine.fingerprint_hint}…
                      </span>
                    </button>
                  </li>
                ))}
              </ul>
            ) : null}
            {found !== null && found.length === 0 ? (
              <p role="status" className="text-sm text-fg-2">
                No machines answered. Type the address the machine shows.
              </p>
            ) : null}
            {findFailure ? (
              <p role="alert" className="text-sm text-bad-ink">
                {findFailure}
              </p>
            ) : null}
            <Field label="Pairing code" htmlFor={`${ids}-code`}>
              <Input
                id={`${ids}-code`}
                className="font-mono"
                value={code}
                autoComplete="off"
                autoCapitalize="characters"
                spellCheck={false}
                placeholder="XXXXX-XXXXX"
                onChange={(e) => {
                  setCode(e.target.value);
                }}
              />
            </Field>
            {failure ? (
              <Note icon={Info} alert warn>
                {failure}
              </Note>
            ) : null}
            {stepUp.prompt}
            <Field
              label="Name"
              htmlFor={`${ids}-name`}
              hint="Taken from the machine’s hostname. Change it if you like."
            >
              <Input
                id={`${ids}-name`}
                className="font-mono"
                value={name}
                autoComplete="off"
                spellCheck={false}
                placeholder="build-box"
                onChange={(e) => {
                  setName(e.target.value);
                }}
              />
            </Field>
            <Field
              label="Replace an existing runner"
              htmlFor={`${ids}-adopt`}
              hint="The machine must serve the same Docker daemon; its threads keep running here."
            >
              <select
                id={`${ids}-adopt`}
                className={SELECT_CLASS}
                value={adopt}
                onChange={(e) => {
                  setAdopt(e.target.value);
                }}
              >
                <option value="">Keep as a new runner</option>
                {replaceable.map((r) => (
                  <option key={r.name} value={r.name}>
                    {r.name}
                  </option>
                ))}
              </select>
            </Field>
          </>
        ) : (
          <>
            <p className="text-[12.5px] text-fg-2">
              For a server you create yourself. Paste this into its cloud-init, or run the command
              on it.
            </p>
            {tokenFailure ? (
              <Note icon={Info} alert warn>
                {tokenFailure}
              </Note>
            ) : null}
            {stepUp.prompt}
            {makeToken.isPending ? (
              <p role="status" className="text-sm text-fg-2">
                Creating a one-time token…
              </p>
            ) : null}
            {token ? (
              <>
                <CopyBlock label="Cloud-init" text={token.cloud_init} />
                <CopyBlock label="Installer command" text={token.install_command} />
                <Note icon={Lock}>
                  This one-time token works once and expires in {String(minutes)} minutes. It is
                  shown only now.
                </Note>
              </>
            ) : null}
            {token === null && !makeToken.isPending ? (
              <span className="flex">
                <Button type="button" size="sm" onClick={startToken}>
                  Create a token
                </Button>
              </span>
            ) : null}
          </>
        )}
      </div>
      <DialogFooter>
        {onBack ? <BackButton onClick={onBack} /> : null}
        <Button type="button" onClick={onClose}>
          {mode === 'cmd' ? 'Close' : 'Cancel'}
        </Button>
        {mode === 'code' ? (
          <Button type="submit" variant="primary" disabled={pair.isPending}>
            Pair
          </Button>
        ) : null}
      </DialogFooter>
    </form>
  );
}

/**
 * The command that installs the runner on the machine (mockup `rnpCode`), built by the server from
 * the release it is, or from its configured artifacts. While it loads, or if the read fails,
 * nothing is shown.
 */
function InstallerCommand() {
  const installer = useQuery(runnerPairingInstallerQuery());
  if (!installer.data) return null;
  const command = installer.data.install_command ?? null;
  if (command === null || command === '')
    return (
      <Note icon={Info} warn>
        This server has no runner to offer yet. A release of Wrapt brings its own. For a build from
        source, set <Code>[threads.pairing] runner_binary_url</Code>,{' '}
        <Code>runner_binary_sha256</Code> and <Code>thread_image</Code> on the server.
      </Note>
    );
  return <CopyBlock label="Runner installer" text={command} />;
}

/**
 * The last step, "Check the fingerprint": confirm what the machine itself shows, then enable the
 * runner. `via` is how a cloud choice reached it: it says how to read the machine's own
 * fingerprint, and a cluster is shown as Kubernetes.
 */
function CheckStep({
  pairing,
  via,
  onClose,
}: {
  pairing: RunnerPairing;
  via?: Via | undefined;
  onClose: () => void;
}) {
  const ackId = useId();
  const stepUp = useStepUp();
  // What was shown is what is confirmed: a refetch behind the open dialog never changes it.
  const [shown] = useState(pairing.fingerprint);
  const [ack, setAck] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const confirmed = useRef(false);
  const runners = useQuery(runnersQuery());
  const runner = runners.data?.items.find((r) => r.name === pairing.profile);
  const need = runner !== undefined && needsAcknowledgement(runner) && !pairing.adopting;
  const isolated = runner !== undefined && !isShared(runner);
  const cluster = via?.choice === 'kubernetes';

  const fail = (error: unknown, fallback: string) => {
    if (stepUp.handle(error)) return;
    setFailure(pairingRefusal(error, fallback));
  };
  const confirm = usePairingWrite(
    async () => {
      // A retry after the enable was refused must not confirm a second time.
      if (!confirmed.current) {
        await confirmPairing(pairing.id, shown);
        confirmed.current = true;
      }
      // A machine that replaces a controller leaves the runner as it was; only a new one is enabled.
      if (runner && !pairing.adopting && !runner.enabled)
        await enableRunner(runner.name, need && ack);
    },
    () => {
      notify({ title: `${pairing.hostname} is paired` });
      onClose();
    },
  );
  const cancel = usePairingWrite(
    () => cancelPairing(pairing.id),
    () => {
      notify({ title: 'Pairing cancelled' });
      onClose();
    },
  );

  const onConfirm = () => {
    setFailure(null);
    stepUp.dismiss();
    if (need && !ack) {
      setFailure('Acknowledge the risk first.');
      return;
    }
    confirm.mutate(undefined, {
      onError: (error) => {
        fail(error, 'Could not confirm the pairing.');
      },
    });
  };
  const onCancel = () => {
    setFailure(null);
    stepUp.dismiss();
    cancel.mutate(undefined, {
      onError: (error) => {
        fail(error, 'Could not cancel the pairing.');
      },
    });
  };

  return (
    <div className="flex flex-col">
      <DialogHeader>
        <DialogTitle>Check the fingerprint</DialogTitle>
        <DialogDescription>{pairing.hostname} is paired but not enabled.</DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-3 px-5 py-3">
        <div className="rounded-[8px] border border-line bg-sunken px-4 py-3.5">
          <Fingerprint value={shown} />
        </div>
        <Facts
          rows={[
            ['Hostname', <Code>{pairing.hostname}</Code>],
            ['Address', <Code>{pairing.address ?? (cluster ? 'A pod in the cluster' : '')}</Code>],
            ['Kind', cluster ? 'Kubernetes' : 'Docker'],
            ['Isolation', isolated ? 'Isolated per thread' : 'Shared daemon'],
          ]}
        />
        <p className="text-[12.5px] text-fg-2">
          {via ? (
            fingerprintHint(via)
          ) : (
            <>
              On the machine, run <Code>sudo wrapt-sandbox runner status</Code>
            </>
          )}{' '}
          and check it shows exactly this fingerprint. Confirming needs a recent sign-in.
        </p>
        {stepUp.prompt}
        {need ? (
          <>
            <Note icon={Info} warn>
              {SHARED_RISK}
            </Note>
            <div className="flex items-center gap-2 text-md">
              <Checkbox
                id={ackId}
                aria-label="I understand the risk and accept it for this runner"
                checked={ack}
                onCheckedChange={(on) => {
                  setAck(on);
                }}
              />
              <label htmlFor={ackId}>I understand the risk and accept it for this runner</label>
            </div>
          </>
        ) : null}
        {failure ? (
          <Note icon={Info} alert warn>
            {failure}
          </Note>
        ) : null}
      </div>
      <DialogFooter>
        <Button type="button" disabled={cancel.isPending || confirm.isPending} onClick={onCancel}>
          Cancel pairing
        </Button>
        <Button
          type="button"
          variant="primary"
          aria-disabled={need && !ack ? true : undefined}
          disabled={runner === undefined || confirm.isPending || cancel.isPending}
          onClick={onConfirm}
        >
          Confirm and enable
        </Button>
      </DialogFooter>
    </div>
  );
}
