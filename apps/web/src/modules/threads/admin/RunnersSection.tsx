import type { RunnerProfile } from '@wrapt/api-client/platform';
import { Button, Icon, Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info, Plus } from 'lucide-react';
import { lazy, Suspense, useEffect, useState, type ReactNode } from 'react';
import { ViewBarSlot } from '@/shell/sdk';
import { RUNNER_STARTING_MS } from '../slot-data';
import type { Where } from './AddMachineChoices';
import { clearReturnParams, readDigitalOceanReturn, type DigitalOceanReturn } from './CloudParts';
import { AdminPanel, TH } from './Frame';
import { LimaPanel } from './LimaPanel';
import { runnersQuery } from './queries';
import { linkProblem } from './link-format';
import { isShared, kindLabel, profileState, stateSub } from './runner-format';
import { EgressTag, StatusPill } from './RunnerPills';
import { TemporaryRunners } from './TemporaryRunners';
import { UnpairedServers } from './UnpairedServers';
import { pairingOf, usePairings } from './use-pairings';

const Drawer = lazy(() => import('./RunnerDrawer').then((m) => ({ default: m.RunnerDrawer })));
const EditRunner = lazy(() =>
  import('./RunnerDialogs').then((m) => ({ default: m.EditRunnerDialog })),
);
const NewRunner = lazy(() =>
  import('./RunnerDialogs').then((m) => ({ default: m.NewRunnerDialog })),
);
const PairMachine = lazy(() =>
  import('./PairMachineDialog').then((m) => ({ default: m.PairMachineDialog })),
);

/** What the Add a machine dialog opens with: a card picked, or the DigitalOcean sign-in coming back. */
interface Adding {
  pick?: Where;
  returned?: DigitalOceanReturn;
}

const Faint = ({ children }: { children: ReactNode }) => (
  <span className="text-fg-2">{children}</span>
);
const cell = (value: string | null | undefined): ReactNode => (value ? value : <Faint>–</Faint>);

/*
 * The link line's ink (mockup `.rn-link-sub`): `--warn-ink`, a touch darker on a hovered, focused or
 * open row, where `--warn-ink` on `--hover` is under 4.5:1 in the light theme. The classes are
 * written out whole so Tailwind generates them.
 */
const LINK_INK_ON_ROW = 'text-[color-mix(in_oklab,var(--warn-ink)_90%,var(--fg))]';
const LINK_INK =
  'text-warn-ink group-hover:text-[color-mix(in_oklab,var(--warn-ink)_90%,var(--fg))] group-focus-visible:text-[color-mix(in_oklab,var(--warn-ink)_90%,var(--fg))]';

/** The mockup's `.conn-note`; inside the panel it is inset, `alert` is the warning variant. */
function Note({ children, alert }: { children: ReactNode; alert?: boolean }) {
  return (
    <div
      {...(alert ? { role: 'alert' } : {})}
      className={`flex items-start gap-2 rounded-[7px] bg-sunken px-3 py-2.25 text-[12.5px]${alert ? ' mx-3.5 mb-3.5' : ' mt-3'}`}
    >
      <Icon
        icon={Info}
        size={14}
        className={alert ? 'mt-px shrink-0 text-warn-ink' : 'mt-px shrink-0 text-fg-2'}
      />
      <span>{children}</span>
    </div>
  );
}

/**
 * Admin > Runners (OS4b-2, ADR-0117 section 5, mockup `runnersBody`): the runner profiles with
 * their capability matrix and egress badge. A row opens the drawer; *Add a machine* is the one
 * button in the view bar (the hand-entered runner is its Advanced choice). The screen is for
 * administrators (the manifest entry carries the role).
 */
export function RunnersSection() {
  // No event says that a runner that starts again is ready.
  const runners = useQuery({
    ...runnersQuery(),
    refetchInterval: (query) =>
      query.state.data?.items.some((runner) => runner.starting_until) ? RUNNER_STARTING_MS : false,
  });
  // Unpaired runners come last (mockup `runnersBody`); the sort is stable.
  const rows: RunnerProfile[] = [...(runners.data?.items ?? [])].sort(
    (a, b) => Number(profileState(a) === 'retired') - Number(profileState(b) === 'retired'),
  );
  const live = rows.filter((r) => profileState(r) !== 'retired');
  const enabled = live.filter((r) => r.enabled).length;
  const noDefault = runners.data !== undefined && !runners.data.instance_default;
  // A chosen default that is disabled, unpaired or draining stays the default, but no thread can
  // start on it.
  const defaultRunner = rows.find((r) => r.is_default);
  const defaultState = defaultRunner ? profileState(defaultRunner) : undefined;
  const [openName, setOpenName] = useState<string | null>(null);
  // The DigitalOcean sign-in returns here with `oauth`, `provider` and `connection` in the address:
  // read once when the section opens, then taken out of the address.
  const [adding, setAdding] = useState<Adding | null>(() => {
    const returned = readDigitalOceanReturn();
    return returned ? { returned } : null;
  });
  const [advanced, setAdvanced] = useState(false);
  const pairings = usePairings(rows);
  const [editing, setEditing] = useState<string | null>(null);
  const opened = openName === null ? undefined : rows.find((r) => r.name === openName);
  useEffect(() => {
    clearReturnParams();
  }, []);

  return (
    <>
      <ViewBarSlot placement="end">
        <Button
          size="sm"
          variant="primary"
          onClick={() => {
            setAdding({});
          }}
        >
          <Icon icon={Plus} />
          Add a machine
        </Button>
      </ViewBarSlot>
      <TemporaryRunners onOpenRunner={setOpenName} />
      <AdminPanel
        title="Runners"
        aside={
          <span className="text-sm text-fg-2">
            {`${String(enabled)} enabled of ${String(live.length)} · where a thread's sandbox runs`}
          </span>
        }
      >
        {noDefault ? (
          <Note alert>
            <b>No default runner.</b> Threads cannot start until you choose one. Open a runner and
            make it the default.
          </Note>
        ) : null}
        {defaultState === 'retired' ? (
          <Note alert>
            <b>The default runner was unpaired.</b> Threads cannot start until you choose another
            default.
          </Note>
        ) : defaultState === 'draining' ? (
          <Note alert>
            <b>The default runner is draining.</b> Threads cannot start until you stop draining it
            or choose another default.
          </Note>
        ) : defaultRunner && !defaultRunner.enabled ? (
          <Note alert>
            <b>The default runner is disabled.</b> Threads cannot start until you enable it or
            choose another default.
          </Note>
        ) : null}
        <UnpairedServers />
        {runners.isPending ? (
          <p className="px-3.5 py-3 text-md text-fg-2">Loading runners…</p>
        ) : null}
        {runners.isError ? (
          <p className="px-3.5 py-3 text-md text-fg-2">Could not load the runners.</p>
        ) : null}
        {runners.data ? (
          <div className="overflow-x-auto px-3.5 pb-3.5">
            <table className="w-full border-collapse text-md">
              <thead>
                <tr className="border-b border-line text-left text-[11.5px] text-fg-2">
                  <th className={TH}>Runner</th>
                  <th className={TH}>Kind</th>
                  <th className={TH}>Status</th>
                  <th className={TH}>Overrides</th>
                  <th className={TH}>Isolation</th>
                  <th className={TH}>Persistence</th>
                  <th className={TH}>Snapshots</th>
                  <th className={TH}>Docker</th>
                  <th className={TH}>Egress</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((r) => {
                  const sub = stateSub(r);
                  const pairing = pairingOf(pairings, r);
                  // The link line is for a confirmed pairing (mockup: none while a machine waits
                  // for its fingerprint or a new controller waits); the summary has it before the
                  // pairings list loads.
                  const problem =
                    r.pairing?.state === 'confirmed' ? linkProblem(r.pairing.link) : null;
                  return (
                    <tr
                      key={r.name}
                      tabIndex={0}
                      aria-label={`Open ${r.name}`}
                      className={`group cursor-pointer border-b border-line align-middle last:border-b-0 hover:bg-hover focus-visible:bg-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent${openName === r.name ? ' bg-hover' : ''}`}
                      onClick={() => {
                        setOpenName(r.name);
                      }}
                      onKeyDown={(event) => {
                        if (
                          event.target === event.currentTarget &&
                          (event.key === 'Enter' || event.key === ' ')
                        ) {
                          event.preventDefault();
                          setOpenName(r.name);
                        }
                      }}
                    >
                      <td className="px-2.5 py-2">
                        <div className="flex items-center gap-1.5 font-mono font-medium">
                          {r.name}
                          {r.is_default ? <Pill variant="accent">Default</Pill> : null}
                          {r.server?.burst === true ? (
                            <Pill variant="accent">Temporary</Pill>
                          ) : null}
                          {r.implicit ? <Pill variant="neutral">Announced</Pill> : null}
                          {r.name === 'managed-lima' ? (
                            <Pill variant="neutral">This Mac</Pill>
                          ) : null}
                        </div>
                        <div className="text-[11.5px] text-fg-2">
                          {isShared(r) ? 'Shared backend' : 'Isolated per thread'}
                        </div>
                      </td>
                      <td className="px-2.5 py-2 whitespace-nowrap">{kindLabel(r.kind)}</td>
                      <td className="px-2.5 py-2">
                        <StatusPill runner={r} pairing={pairing} showAcknowledgement />
                        {sub ? <div className="text-[11.5px] text-fg-2">{sub}</div> : null}
                        {problem ? (
                          <div
                            className={`mt-0.75 flex max-w-65 items-start gap-1 text-[11.5px] ${openName === r.name ? LINK_INK_ON_ROW : LINK_INK}`}
                          >
                            <Icon icon={Info} size={14} className="mt-px shrink-0" />
                            <span>{problem}</span>
                          </div>
                        ) : null}
                      </td>
                      <td className="px-2.5 py-2 whitespace-nowrap">
                        {r.project_override_count > 0 ? (
                          <>
                            <span className="font-mono">{String(r.project_override_count)}</span>
                            <Faint>
                              {r.project_override_count === 1 ? ' project' : ' projects'}
                            </Faint>
                          </>
                        ) : (
                          <Faint>–</Faint>
                        )}
                      </td>
                      <td className="px-2.5 py-2">{cell(r.capabilities.isolation)}</td>
                      <td className="px-2.5 py-2">{cell(r.capabilities.persistence)}</td>
                      <td className="px-2.5 py-2">
                        {r.capabilities.snapshots == null ? (
                          <Faint>–</Faint>
                        ) : r.capabilities.snapshots ? (
                          'Yes'
                        ) : (
                          'No'
                        )}
                      </td>
                      <td className="px-2.5 py-2">{cell(r.capabilities.docker_in_thread)}</td>
                      <td className="px-2.5 py-2">
                        <EgressTag badge={r.egress_badge} />
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        ) : null}
      </AdminPanel>
      <Note>
        A thread keeps the runner it started on. Draining a runner stops new starts while its
        threads finish and suspended ones resume there; disabling it stops new starts too, and
        running sandboxes keep being served. Unpairing retires a runner for good, signs its account
        out and cannot be undone: drain it first. Capabilities appear once a control plane has
        announced the runner.
      </Note>
      <LimaPanel onOpenRunner={setOpenName} />
      {opened ? (
        <Suspense fallback={null}>
          <Drawer
            key={opened.name}
            runner={opened}
            onClose={() => {
              setOpenName(null);
            }}
            onEdit={() => {
              setEditing(opened.name);
            }}
          />
        </Suspense>
      ) : null}
      {editing !== null && opened?.name === editing ? (
        <Suspense fallback={null}>
          <EditRunner
            runner={opened}
            onClose={() => {
              setEditing(null);
            }}
          />
        </Suspense>
      ) : null}
      {adding ? (
        <Suspense fallback={null}>
          <PairMachine
            {...(adding.pick ? { initialPick: adding.pick } : {})}
            returned={adding.returned}
            onClose={() => {
              setAdding(null);
            }}
            onAdvanced={() => {
              setAdding(null);
              setAdvanced(true);
            }}
          />
        </Suspense>
      ) : null}
      {advanced ? (
        <Suspense fallback={null}>
          <NewRunner
            onClose={() => {
              setAdvanced(false);
            }}
            onBack={() => {
              setAdvanced(false);
              setAdding({ pick: 'advanced' });
            }}
            onCreated={(created) => {
              setAdvanced(false);
              setOpenName(created.name);
            }}
          />
        </Suspense>
      ) : null}
    </>
  );
}
