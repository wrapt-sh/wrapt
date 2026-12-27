import type { RunnerProfile } from '@wrapt/api-client/platform';
import {
  Button,
  Checkbox,
  Drawer,
  DrawerBody,
  DrawerContent,
  DrawerHeader,
  DrawerTitle,
  Icon,
  Pill,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info, Lock, Pencil } from 'lucide-react';
import { lazy, Suspense, useId, useState, type ReactNode } from 'react';
import { notify, PersonName, useShortcutScope, useStepUp } from '@/shell/sdk';
import { Section } from '../context/Section';
import { refreshThreads } from '../context/write';
import { toApiError } from '@wrapt/api-client/query';
import { runnerProjectsQuery } from './queries';
import {
  disableRunner,
  enableRunner,
  setDefaultRunner,
  setProjectDefaultRunner,
  unpairRunner,
} from './requests';
import { runnerRefusal } from './runner-copy';
import {
  allowedText,
  capabilityRows,
  drainNote,
  entriesOf,
  isShared,
  kindLabel,
  lastSeenClock,
  needsAcknowledgement,
  profileState,
  projectCount,
} from './runner-format';
import { PairingSection } from './PairingSection';
import { DrainRunnerDialog, UnpairRunnerDialog } from './RunnerDialogs';
import { Faint, Kv, Mono, Note } from './RunnerParts';
import { ServerSection } from './ServerSection';
import { StatePill, StatusPill } from './RunnerPills';
import { RunnerSecrets } from './RunnerSecrets';
import { useRunnerWrite } from './runner-write';
import { isWaiting, pairingOf, usePairings } from './use-pairings';
import { skillDay } from './skill-md';

const Destroy = lazy(() =>
  import('./DestroyServerDialog').then((m) => ({ default: m.DestroyServerDialog })),
);

const SELECT_CLASS =
  'h-control w-auto min-w-0 rounded-sm border border-line-control bg-surface px-2 text-md text-fg disabled:opacity-50';

/**
 * The state, when the control plane was last seen, and the running count against its cap. A new
 * machine waiting for its fingerprint (OV4b) says so instead of its state.
 */
function stateRows(runner: RunnerProfile, waiting: boolean): [string, ReactNode][] {
  const running =
    typeof runner.max_running === 'number'
      ? `${String(runner.running)}/${String(runner.max_running)}`
      : String(runner.running);
  const seen = lastSeenClock(runner);
  return [
    ['State', waiting ? 'Waiting for confirmation' : <StatePill runner={runner} />],
    ...(seen ? [['Last seen', seen] as [string, ReactNode]] : []),
    ['Running', <Mono>{running}</Mono>],
  ];
}

interface Failure {
  title: string;
  detail?: string;
}

/**
 * The runner drawer (OS4b-2, mockup `drawerRunner`): enable or disable, the shared-backend risk
 * and its acknowledgement, the capabilities, the configuration, the secret references and the
 * instance and project defaults.
 */
export function RunnerDrawer({
  runner,
  onClose,
  onEdit,
}: {
  runner: RunnerProfile;
  onClose: () => void;
  onEdit: () => void;
}) {
  const ackId = useId();
  const [invoker] = useState(() =>
    document.activeElement instanceof HTMLElement ? document.activeElement : null,
  );
  const [ack, setAck] = useState(false);
  const [failure, setFailure] = useState<Failure | null>(null);
  const [chosenProject, setChosenProject] = useState('');
  const [dialog, setDialog] = useState<'drain' | 'unpair' | 'destroy' | null>(null);
  const stepUp = useStepUp();
  useShortcutScope('overlay:admin-runner', true);
  const projects = useQuery(runnerProjectsQuery());
  const projectRows = projects.data ?? [];
  const project = projectRows.find((p) => p.slug === chosenProject) ?? projectRows[0];
  const need = needsAcknowledgement(runner);
  const shared = isShared(runner);
  const state = profileState(runner);
  // A new machine waits for its fingerprint (OV4b): the runner cannot be enabled before.
  const pairing = pairingOf(usePairings([runner]), runner);
  const waiting = isWaiting(pairing);

  const fail = (error: unknown, fallback: string) => {
    if (stepUp.handle(error)) return;
    if (toApiError(error).kind === 'version_conflict') refreshThreads();
    setFailure({ title: runnerRefusal(error, fallback) });
  };
  const ok = (title: string) => () => {
    setFailure(null);
    notify({ title });
  };
  const before = () => {
    setFailure(null);
    stepUp.dismiss();
  };

  const enable = useRunnerWrite(
    () => enableRunner(runner.name, need && ack),
    ok(`${runner.name} is enabled`),
  );
  // `:enable` on a draining runner ends the drain (plan D5).
  const stopDraining = useRunnerWrite(
    () => enableRunner(runner.name, need && ack),
    ok(`${runner.name} takes new threads again`),
  );
  // `:unpair` on an unpaired runner only retries a sign-out that failed (plan D8).
  const retrySignout = useRunnerWrite(
    () => unpairRunner(runner.name),
    (result) => {
      if (result.signout_pending === true) {
        setFailure({
          title: 'Sign-out is still pending',
          detail:
            'Wrapt could not sign this runner’s account out again. The runner stays unpaired; try once more in a moment.',
        });
        return;
      }
      setFailure(null);
      notify({ title: `${runner.name}: the account is signed out` });
    },
  );
  const disable = useRunnerWrite(
    () => disableRunner(runner.name),
    ok(`${runner.name} is disabled. Running sandboxes keep being served.`),
  );
  const makeDefault = useRunnerWrite(
    () => setDefaultRunner(runner.name),
    ok(`${runner.name} is the default runner`),
  );
  const clearDefault = useRunnerWrite(
    () => setDefaultRunner(null),
    ok('No default runner. Threads cannot start until one is chosen.'),
  );
  const projectDefault = useRunnerWrite(
    (slug: string) => setProjectDefaultRunner(slug, runner.name),
    ok(`${project?.name ?? 'The project'} uses ${runner.name} by default`),
  );

  /** Clears the last failure and the step-up prompt, starts a write and words a refusal. */
  const run = (start: (options: { onError: (error: Error) => void }) => void, fallback: string) => {
    before();
    start({
      onError: (error) => {
        fail(error, fallback);
      },
    });
  };

  const onEnable = () => {
    if (waiting) {
      setFailure({
        title: 'Confirm the fingerprint first',
        detail: 'Confirm the machine’s fingerprint first.',
      });
      return;
    }
    if (need && !ack) {
      setFailure({
        title: 'Acknowledge the risk first',
        detail:
          'A runner whose threads share a backend needs an administrator’s acknowledgement before it is enabled.',
      });
      return;
    }
    run((options) => {
      enable.mutate(undefined, options);
    }, 'Could not enable the runner.');
  };
  const openDestroy = () => {
    before();
    setDialog('destroy');
  };
  const config = entriesOf(runner.config);
  if (state === 'retired') {
    return (
      <Drawer
        open
        onOpenChange={(open) => {
          if (!open) onClose();
        }}
      >
        <DrawerContent finalFocus={() => invoker} aria-label={runner.name}>
          <DrawerHeader>
            <div className="flex items-center gap-2">
              <DrawerTitle className="font-mono text-md font-normal text-fg-2">
                {runner.name}
              </DrawerTitle>
              <StatePill runner={runner} />
            </div>
          </DrawerHeader>
          <DrawerBody className="flex flex-col gap-5">
            <div>
              <div className="flex items-center gap-2">
                <h2 className="font-mono text-xl font-semibold">{runner.name}</h2>
                {runner.server?.burst === true ? <Pill variant="accent">Temporary</Pill> : null}
              </div>
              <p className="mt-1 text-md text-fg-2">{`${kindLabel(runner.kind)} runner · read only`}</p>
            </div>
            {stepUp.prompt}
            <Note icon={Lock}>
              <b>
                {runner.retired_at ? `Unpaired on ${skillDay(runner.retired_at)}.` : 'Unpaired.'}
              </b>{' '}
              Threads cannot use it and it cannot be turned on again. Suspended threads that were on
              it can be continued on another runner by their owners.
            </Note>
            {failure ? (
              <Note icon={Info} alert warn>
                <b>{failure.title}</b>
                {failure.detail ? (
                  <>
                    <br />
                    {failure.detail}
                  </>
                ) : null}
              </Note>
            ) : null}
            {runner.signout_pending === true ? (
              <>
                <Note icon={Info} alert warn>
                  <b>Sign-out is pending.</b> Wrapt could not sign this runner’s account out the
                  last time. The runner stays unpaired; try the sign-out again.
                </Note>
                <div>
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={retrySignout.isPending}
                    onClick={() => {
                      run((options) => {
                        retrySignout.mutate(undefined, options);
                      }, 'Could not sign the runner out.');
                    }}
                  >
                    Retry sign-out
                  </Button>
                </div>
              </>
            ) : null}
            <Kv
              rows={[
                ['State', 'Unpaired'],
                ...(runner.retired_at
                  ? [['Unpaired', skillDay(runner.retired_at)] as [string, ReactNode]]
                  : []),
                ['Allowed for', allowedText(runner.allowed_for)],
                [
                  'Backend',
                  runner.backend_identity ? (
                    <Mono>{runner.backend_identity}</Mono>
                  ) : (
                    <Faint>Not announced</Faint>
                  ),
                ],
                ['Version', <Mono>{String(runner.version)}</Mono>],
              ]}
            />
            {runner.server ? (
              <ServerSection server={runner.server} onDestroy={openDestroy} />
            ) : null}
            {dialog === 'destroy' && runner.server ? (
              <Suspense fallback={null}>
                <Destroy
                  serverId={runner.server.id}
                  onClose={() => {
                    setDialog(null);
                  }}
                />
              </Suspense>
            ) : null}
          </DrawerBody>
        </DrawerContent>
      </Drawer>
    );
  }
  return (
    <Drawer
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DrawerContent finalFocus={() => invoker} aria-label={runner.name}>
        <DrawerHeader>
          <div className="flex items-center gap-2">
            <DrawerTitle className="font-mono text-md font-normal text-fg-2">
              {runner.name}
            </DrawerTitle>
            <StatusPill runner={runner} pairing={pairing} showAcknowledgement={false} />
            {runner.is_default ? <Pill variant="accent">Default</Pill> : null}
            <span className="flex-1" />
            <Button size="sm" onClick={onEdit}>
              <Icon icon={Pencil} size={14} />
              Edit
            </Button>
            {runner.enabled ? (
              <>
                {state === 'draining' ? (
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={stopDraining.isPending}
                    onClick={() => {
                      run((options) => {
                        stopDraining.mutate(undefined, options);
                      }, 'Could not stop draining the runner.');
                    }}
                  >
                    Stop draining
                  </Button>
                ) : (
                  <Button
                    size="sm"
                    onClick={() => {
                      before();
                      setDialog('drain');
                    }}
                  >
                    Drain
                  </Button>
                )}
                <Button
                  size="sm"
                  disabled={disable.isPending}
                  onClick={() => {
                    run((options) => {
                      disable.mutate(undefined, options);
                    }, 'Could not disable the runner.');
                  }}
                >
                  Disable
                </Button>
              </>
            ) : (
              <Button
                size="sm"
                variant="primary"
                aria-disabled={(need && !ack) || waiting ? true : undefined}
                disabled={enable.isPending}
                onClick={onEnable}
              >
                Enable
              </Button>
            )}
          </div>
        </DrawerHeader>
        <DrawerBody className="flex flex-col gap-5">
          <div>
            <div className="flex items-center gap-2">
              <h2 className="font-mono text-xl font-semibold">{runner.name}</h2>
              {runner.server?.burst === true ? <Pill variant="accent">Temporary</Pill> : null}
            </div>
            <p className="mt-1 text-md text-fg-2">
              {`${kindLabel(runner.kind)} runner${runner.implicit ? ' · announced by the control plane' : ''}`}
            </p>
          </div>
          {failure ? (
            <Note icon={Info} alert warn>
              <b>{failure.title}</b>
              {failure.detail ? (
                <>
                  <br />
                  {failure.detail}
                </>
              ) : null}
            </Note>
          ) : null}
          {stepUp.prompt}
          <PairingSection runner={runner} pairing={pairing} />
          {state === 'draining' ? (
            <Note icon={Info} warn>
              <b>{drainNote(runner).lead}</b> {drainNote(runner).rest}
            </Note>
          ) : null}
          <Kv
            rows={[
              ...stateRows(runner, waiting),
              ['Allowed for', allowedText(runner.allowed_for)],
              [
                'Backend',
                runner.backend_identity ? (
                  <Mono>{runner.backend_identity}</Mono>
                ) : (
                  <Faint>Not announced yet</Faint>
                ),
              ],
              ['Threads', shared ? 'Share the backend' : 'Isolated per thread'],
              ['Version', <Mono>{String(runner.version)}</Mono>],
              ['Updated', skillDay(runner.updated_at)],
            ]}
          />
          {shared ? (
            <Section title="Shared-backend risk">
              <div className="flex flex-col gap-2">
                {runner.acknowledged ? (
                  <Note icon={Lock}>
                    {'Acknowledged by '}
                    {runner.acknowledged_by ? (
                      <PersonName userId={runner.acknowledged_by} />
                    ) : (
                      'an administrator'
                    )}
                    {runner.acknowledged_at ? ` on ${skillDay(runner.acknowledged_at)}` : ''}
                    {
                      '. Threads of different people can reach each other’s data through this backend.'
                    }
                  </Note>
                ) : (
                  <>
                    <Note icon={Info} warn>
                      Threads of different people share this backend, so one can reach another’s
                      data. An administrator must acknowledge that before it is enabled.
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
                      <label htmlFor={ackId}>
                        I understand the risk and accept it for this runner
                      </label>
                    </div>
                  </>
                )}
              </div>
            </Section>
          ) : null}
          {runner.server ? <ServerSection server={runner.server} onDestroy={openDestroy} /> : null}
          <Section title="Capabilities">
            <Kv
              rows={capabilityRows(runner).map(([label, value]): [string, ReactNode] => [
                label,
                value === null ? <Faint>–</Faint> : value,
              ])}
            />
          </Section>
          <Section title="Configuration">
            {config.length > 0 ? (
              <Kv rows={config.map(([k, v]): [string, ReactNode] => [k, <Mono>{v}</Mono>])} />
            ) : (
              <p className="text-sm text-fg-2">No settings. The control plane supplies them.</p>
            )}
          </Section>
          <RunnerSecrets runner={runner} />
          <Section title="Defaults">
            <div className="flex flex-col gap-2">
              <div className="flex items-center gap-2 text-md">
                <span className="min-w-0 flex-1">
                  Instance default
                  {runner.is_default ? <Faint> (this runner)</Faint> : null}
                </span>
                {runner.is_default ? (
                  <Button
                    size="sm"
                    disabled={clearDefault.isPending}
                    onClick={() => {
                      run((options) => {
                        clearDefault.mutate(undefined, options);
                      }, 'Could not clear the default.');
                    }}
                  >
                    Clear
                  </Button>
                ) : (
                  <Button
                    size="sm"
                    disabled={!runner.enabled || makeDefault.isPending}
                    onClick={() => {
                      run((options) => {
                        makeDefault.mutate(undefined, options);
                      }, 'Could not make this the default.');
                    }}
                  >
                    Make default
                  </Button>
                )}
              </div>
              <div className="text-md">
                {runner.project_override_count > 0
                  ? `${projectCount(runner.project_override_count)} ${runner.project_override_count === 1 ? 'uses' : 'use'} it as their default`
                  : 'No project uses it as their default'}
              </div>
              <div className="flex items-center gap-2 text-md">
                <select
                  aria-label="Project"
                  className={SELECT_CLASS}
                  value={project?.slug ?? ''}
                  onChange={(event) => {
                    setChosenProject(event.target.value);
                  }}
                >
                  {projectRows.map((p) => (
                    <option key={p.slug} value={p.slug}>
                      {p.name}
                    </option>
                  ))}
                </select>
                <span className="flex-1" />
                <Button
                  size="sm"
                  disabled={!runner.enabled || project === undefined || projectDefault.isPending}
                  onClick={() => {
                    if (project)
                      run((options) => {
                        projectDefault.mutate(project.slug, options);
                      }, 'Could not set the project default.');
                  }}
                >
                  Use for project
                </Button>
              </div>
            </div>
          </Section>
          <Section title="Unpair">
            {runner.name === 'managed-local' || runner.name === 'managed-lima' ? (
              <div className="text-[12.5px] text-fg-2">
                Wrapt manages this runner on this computer, so it cannot be unpaired.
                {runner.name === 'managed-lima' ? ' Turn it off from the Lima VM panel.' : ''}
              </div>
            ) : (
              <div className="flex items-center gap-2 text-md">
                <span className="min-w-0 flex-1">
                  Retire this runner for good. It stops serving threads and its account is signed
                  out.
                </span>
                <Button
                  size="sm"
                  className="text-bad-ink"
                  onClick={() => {
                    before();
                    setDialog('unpair');
                  }}
                >
                  Unpair
                </Button>
              </div>
            )}
          </Section>
          {dialog === 'drain' ? (
            <DrainRunnerDialog
              runner={runner}
              onClose={() => {
                setDialog(null);
              }}
            />
          ) : null}
          {dialog === 'unpair' ? (
            <UnpairRunnerDialog
              runner={runner}
              server={runner.server}
              onOpenDestroy={openDestroy}
              onClose={() => {
                setDialog(null);
              }}
            />
          ) : null}
          {dialog === 'destroy' && runner.server ? (
            <Suspense fallback={null}>
              <Destroy
                serverId={runner.server.id}
                onClose={() => {
                  setDialog(null);
                }}
              />
            </Suspense>
          ) : null}
        </DrawerBody>
      </DrawerContent>
    </Drawer>
  );
}
