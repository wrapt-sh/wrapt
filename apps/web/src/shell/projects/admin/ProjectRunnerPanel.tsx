import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Pill,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Check } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { notify } from '@/data/notify';
import { useWriteState } from '@/data/write-guard';
import { useShellServices } from '@/shell/services';
import type { RunnerOption, RunnerRef, RunnerState, WorkspaceProject } from '../api';
import { refreshProjectData, runnerChoicesQuery } from './queries';
import { setProjectRunner } from './requests';
import { ConnNote, ErrorLine, Panel } from './ui';
import { useProjectWrite } from './use-write';

/*
 * "Runner for threads" on the Repos tab (OV4e, plan D4, mockup `prjRunnerPanel` and
 * `MODALS.projectrunner`): the project's default runner, or the instance default, with its state.
 * Only workspace administrators change it. The state words are the ones of the Threads module
 * (`modules/threads/runner-state.ts`); the shell may not import a module, so they are repeated
 * here, and everyone reads "Turned off" (the mockup's member wording).
 */

const WORD: Record<RunnerState, string> = {
  online: 'Online',
  full: 'Full',
  offline: 'Offline',
  never_seen: 'Never connected',
  disabled: 'Turned off',
  draining: 'Draining',
  retired: 'Unpaired',
};

/** The pill: `run` is green, `idle` has the warning dot, `draft` is the outlined pill. */
const TONE: Record<RunnerState, { variant: 'run' | 'idle' | 'draft'; warn: boolean }> = {
  online: { variant: 'run', warn: false },
  full: { variant: 'idle', warn: true },
  offline: { variant: 'idle', warn: false },
  never_seen: { variant: 'draft', warn: false },
  disabled: { variant: 'idle', warn: false },
  draining: { variant: 'idle', warn: true },
  retired: { variant: 'draft', warn: false },
};

/** Why a default cannot take new threads, after its name; absent when its state takes them. */
const WHY: Partial<Record<RunnerState, string>> = {
  draining: 'is draining',
  disabled: 'is turned off',
  retired: 'was unpaired',
};

const clock = (iso: string): string => {
  const d = new Date(iso);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
};

/** "2/4" beside an Online or Full pill when the runner announced a cap. */
function slotsOf(runner: RunnerOption): string | null {
  if (runner.state !== 'online' && runner.state !== 'full') return null;
  return runner.max_running === undefined || runner.max_running === null
    ? null
    : `${String(runner.running)}/${String(runner.max_running)}`;
}

function StatePill({ state, slots }: { state: RunnerState; slots?: string | null }) {
  const tone = TONE[state];
  return (
    <Pill variant={tone.variant} className={tone.warn ? 'text-warn-ink' : ''}>
      {WORD[state]}
      {slots ? (
        <>
          {' '}
          <span className="font-mono">{slots}</span>
        </>
      ) : null}
    </Pill>
  );
}

const Mono = ({ children }: { children: ReactNode }) => (
  <span className="font-mono">{children}</span>
);

/** One choice of the dialog (the mockup's `.rn-opt`); a draining runner is shown, not choosable. */
function Choice({
  selected,
  disabled,
  onPick,
  children,
}: {
  selected: boolean;
  disabled?: boolean;
  onPick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      role="option"
      aria-selected={selected}
      {...(disabled ? { 'aria-disabled': true } : {})}
      className={`flex min-h-8 w-full items-center gap-2 rounded-lg border px-2.5 py-1 text-left text-md ${
        selected
          ? 'border-accent bg-accent-soft [box-shadow:0_0_0_1px_var(--accent)]'
          : 'border-line-2 hover:bg-hover'
      }${disabled ? ' opacity-55 hover:bg-transparent' : ''}`}
      onClick={() => {
        if (!disabled) onPick();
      }}
    >
      {children}
      {selected ? (
        <Check aria-hidden="true" className="size-3.5 flex-none text-accent-ink" />
      ) : null}
    </button>
  );
}

function ChangeDialog({
  project,
  runners,
  instance,
  current,
  onClose,
}: {
  project: WorkspaceProject;
  runners: RunnerOption[];
  instance: RunnerRef | null;
  current: RunnerRef | null;
  onClose: () => void;
}) {
  const { api } = useShellServices();
  const write = useWriteState();
  // A default that is turned off or unpaired is not listed: the choice starts at the instance default.
  const [picked, setPicked] = useState(() =>
    current && runners.some((r) => r.name === current.name) ? current.name : '',
  );
  const save = useProjectWrite(
    'save the runner',
    (name: string | null) => setProjectRunner(api, project.slug, name),
    async (_result, name) => {
      notify({
        title:
          name === null
            ? `${project.name} uses the instance default runner`
            : `${project.name} runs threads on ${name} by default`,
      });
      await refreshProjectData(api);
      onClose();
    },
  );
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !save.pending) onClose();
      }}
    >
      <DialogContent>
        <form
          noValidate
          onSubmit={(event) => {
            event.preventDefault();
            if (!write.disabled) save.run(picked === '' ? null : picked);
          }}
        >
          <DialogHeader>
            <DialogTitle>Runner for threads in {project.name}</DialogTitle>
            <DialogDescription>
              The default for new threads here. A person can pick another runner when they start a
              thread.
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-2">
            <div role="listbox" aria-label="Runner" className="flex flex-col gap-1">
              <Choice
                selected={picked === ''}
                onPick={() => {
                  setPicked('');
                }}
              >
                <span className="min-w-0 flex-1">
                  Use the instance default
                  {instance ? (
                    <>
                      {' ('}
                      <Mono>{instance.name}</Mono>
                      {')'}
                    </>
                  ) : null}
                </span>
                {instance ? <StatePill state={instance.state} /> : null}
              </Choice>
              {runners.map((r) => (
                <Choice
                  key={r.name}
                  selected={picked === r.name}
                  disabled={r.state === 'draining'}
                  onPick={() => {
                    setPicked(r.name);
                  }}
                >
                  <span className="min-w-0 flex-1 font-mono">{r.name}</span>
                  {instance?.name === r.name ? <Pill variant="accent">Default</Pill> : null}
                  {r.state === 'offline' && r.last_seen ? (
                    <span className="text-[11.5px] text-fg-3">{`Last seen ${clock(r.last_seen)}`}</span>
                  ) : null}
                  <StatePill state={r.state} slots={slotsOf(r)} />
                </Choice>
              ))}
            </div>
            <span className="text-xs text-fg-3">
              Draining runners take no new threads, so they cannot be chosen. Turned-off and
              unpaired runners are not listed.
            </span>
            <ErrorLine>{save.error}</ErrorLine>
          </DialogBody>
          <DialogFooter>
            <Button type="button" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={write.disabled || save.pending}>
              Save
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

/**
 * The panel: "Threads in this project run on k8s-prod [Online] (project default)", or "Instance
 * default: default [Online]", and a warning when the runner it names takes no new threads. A
 * workspace administrator gets Change; everyone else reads it.
 */
export function ProjectRunnerPanel({ project }: { project: WorkspaceProject }) {
  const { api, user } = useShellServices();
  const choices = useQuery(runnerChoicesQuery(api, project.slug));
  const [changing, setChanging] = useState(false);
  const isAdmin = user.role === 'admin';
  const mayChange = isAdmin && project.status === 'active';
  const data = choices.data;
  const own = data?.project_default ?? null;
  const instance = data?.instance_default ?? null;
  const effective = own ?? instance;

  let line: ReactNode = null;
  let bad: ReactNode = null;
  if (data) {
    if (own)
      line = (
        <>
          {'Threads in this project run on '}
          <Mono>{own.name}</Mono> <StatePill state={own.state} />{' '}
          <span className="text-fg-3">(project default)</span>
        </>
      );
    else if (instance)
      line = (
        <>
          <span className="text-fg-3">Instance default:</span> <Mono>{instance.name}</Mono>{' '}
          <StatePill state={instance.state} />
        </>
      );
    else line = <span className="text-fg-3">No instance default.</span>;
    const why = effective ? WHY[effective.state] : undefined;
    if (!effective)
      bad = (
        <>
          <b>No runner is set.</b>
          {` Threads cannot start in this project until ${isAdmin ? 'you choose one' : 'an administrator chooses one'}.`}
        </>
      );
    else if (why)
      bad = (
        <>
          <b>{`${effective.name} ${why}.`}</b>
          {` New threads cannot start in this project until ${isAdmin ? 'you choose another runner' : 'an administrator chooses another runner'}; a person can still pick a runner when starting a thread.`}
        </>
      );
  }

  return (
    <Panel
      title="Runner for threads"
      aside={
        <span className="flex items-center gap-2">
          Where a thread runs unless its starter picks another runner
          {mayChange && data ? (
            <Button
              size="sm"
              onClick={() => {
                setChanging(true);
              }}
            >
              Change
            </Button>
          ) : null}
        </span>
      }
    >
      <div className="flex flex-col gap-2.5 px-3.5 pb-3.5">
        {choices.isPending ? <p className="text-md text-fg-3">Loading the runner…</p> : null}
        {choices.isError ? <ErrorLine>Couldn’t load the runner for threads.</ErrorLine> : null}
        {line ? <div className="flex flex-wrap items-center gap-1.5 text-md">{line}</div> : null}
        {bad ? (
          <div role="alert">
            <ConnNote tone="warn">{bad}</ConnNote>
          </div>
        ) : null}
        {data && !isAdmin ? (
          <div className="text-xs text-fg-3">Only workspace administrators change it.</div>
        ) : null}
      </div>
      {changing && data ? (
        <ChangeDialog
          project={project}
          runners={data.items}
          instance={instance}
          current={own}
          onClose={() => {
            setChanging(false);
          }}
        />
      ) : null}
    </Panel>
  );
}
