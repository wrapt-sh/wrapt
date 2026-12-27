import type { LimaRunnerStatus, LimaStep, LimaStepId } from '@wrapt/api-client/platform';
import { Button, Icon, Pill } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Info, Plus } from 'lucide-react';
import { lazy, Suspense, useEffect, useRef, useState, type ReactNode } from 'react';
import { guardedMutationFn, invalidateQueries, useStepUp } from '@/shell/sdk';
import { errorDetail } from '../errors';
import {
  LIMA_IMAGE_LABEL,
  LIMA_STATE_TEXT,
  LIMA_STEP_LABEL,
  limaSizeText,
  limaStepText,
} from './lima-copy';
import { refreshLima } from './lima-refresh';
import { Code, Facts } from './PairingParts';
import { limaRunnerQuery, runnersQuery } from './queries';
import { disableLimaRunner } from './requests';
import { Note } from './RunnerParts';
import { StatePill } from './RunnerPills';

const SetupDialog = lazy(() =>
  import('./LimaSetupDialog').then((m) => ({ default: m.LimaSetupDialog })),
);

/** How often the status is read while a setup, a start or a turn-off is under way. */
export const LIMA_POLL_MS = 3000;

const QUIET = 'text-[12.5px] text-fg-2';

/** The mockup's `.conn-note.bad`: a refusal that needs a decision, announced to screen readers. */
function BadNote({ children }: { children: ReactNode }) {
  return (
    <div
      role="alert"
      className="flex items-start gap-2 rounded-[7px] bg-[color-mix(in_oklab,var(--bad)_10%,var(--surface))] px-3 py-2.25 text-[12.5px]"
    >
      <Icon icon={Info} size={14} className="mt-px shrink-0 text-bad-ink" />
      <span>{children}</span>
    </div>
  );
}

/** One row of the setup checklist (mockup `rnlSteps`, built on `.ob-checks`). */
function StepRow({ step, now }: { step: LimaStep; now: number }) {
  const idle = step.state === 'todo' || step.state === 'skipped';
  return (
    <li className={`flex items-center gap-2${idle ? ' text-fg-2' : ''}`}>
      {step.state === 'running' ? (
        <span
          role="status"
          aria-label="Running"
          className="m-0.5 size-3 flex-none animate-spin rounded-full border-2 border-line-2 border-t-accent motion-reduce:animate-none"
        />
      ) : (
        <span
          aria-hidden="true"
          className={`w-4 flex-none text-center font-bold ${
            step.state === 'done'
              ? 'text-good-ink'
              : step.state === 'failed'
                ? 'text-bad-ink'
                : 'text-fg-2'
          }`}
        >
          {step.state === 'done' ? '✓' : step.state === 'failed' ? '✕' : '·'}
        </span>
      )}
      {LIMA_STEP_LABEL[step.id]}
      <span className="ml-auto text-fg-2">{limaStepText(step, now)}</span>
    </li>
  );
}

/** `now` is when the status was read: it is read again every few seconds, so the minutes move on. */
function Steps({ steps, now }: { steps: readonly LimaStep[]; now: number }) {
  return (
    <ul
      aria-label="Setup steps"
      className="m-0 flex max-w-[520px] list-none flex-col gap-1.5 p-0 text-[12.5px]"
    >
      {steps.map((step) => (
        <StepRow key={step.id} step={step} now={now} />
      ))}
    </ul>
  );
}

/** The VM's facts (mockup `vmKv`); the runner's name comes first once it exists. */
function VmFacts({ status, runner }: { status: LimaRunnerStatus; runner: boolean }) {
  return (
    <Facts
      rows={[
        ...(runner ? [['Runner', <Code>{status.profile}</Code>] as [string, ReactNode]] : []),
        ['VM', <Code>{status.vm}</Code>],
        ['Size', limaSizeText(status.sizes)],
        ['Thread image', LIMA_IMAGE_LABEL[status.image_source]],
      ]}
    />
  );
}

/** The step that failed: the one the error names, else the first step marked failed. */
function failedStep(status: LimaRunnerStatus): LimaStepId | undefined {
  return status.last_error?.step ?? status.steps.find((s) => s.state === 'failed')?.id;
}

/**
 * The Lima VM on this computer (OV4i, mockup `rnLimaPanel`): set up a Linux VM on this Mac as a
 * runner from Admin > Runners, with no terminal step. It shows the state the server reports: why
 * it cannot be set up here, the setup steps, the failure, the running runner. The status is read
 * again every few seconds while the VM changes, and the runner list with it (the `managed-lima`
 * profile appears and leaves with the runner). Only this screen reads it.
 */
export function LimaPanel({ onOpenRunner }: { onOpenRunner: (name: string) => void }) {
  const status = useQuery({
    ...limaRunnerQuery(),
    refetchInterval: (query) => {
      const state = query.state.data?.state;
      return state === 'setting_up' || state === 'starting' || state === 'stopping'
        ? LIMA_POLL_MS
        : false;
    },
  });
  const runners = useQuery(runnersQuery());
  const stepUp = useStepUp();
  const [setting, setSetting] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const turnOff = useMutation({
    mutationFn: guardedMutationFn(() => disableLimaRunner()),
    retry: false,
    onSuccess: () => {
      void refreshLima();
    },
  });

  const onTurnOff = () => {
    setFailure(null);
    stepUp.dismiss();
    turnOff.mutate(undefined, {
      onError: (error) => {
        if (stepUp.handle(error)) return;
        setFailure(errorDetail(error, 'Could not turn the runner off.'));
      },
    });
  };

  // The runner list follows the VM: when the state changes, the profile has appeared or changed.
  const state = status.data?.state;
  const seen = useRef<typeof state>(undefined);
  useEffect(() => {
    if (state === undefined) return;
    if (seen.current !== undefined && seen.current !== state)
      void invalidateQueries({ queryKey: runnersQuery().queryKey, exact: true });
    seen.current = state;
  }, [state]);

  const data = status.data;
  if (status.isPending) return null;

  let pill: ReactNode = null;
  let body: ReactNode = null;
  if (data === undefined) {
    body = <div className={QUIET}>Could not load the Lima VM.</div>;
  } else {
    const profile = runners.data?.items.find((r) => r.name === data.profile);
    switch (data.state) {
      case 'setting_up':
      case 'stopping':
        pill = (
          <Pill variant="idle" className="text-warn-ink">
            {LIMA_STATE_TEXT[data.state]}
          </Pill>
        );
        break;
      case 'failed':
        pill = <Pill variant="idle">{LIMA_STATE_TEXT.failed}</Pill>;
        break;
      case 'starting':
        pill = <Pill variant="draft">{LIMA_STATE_TEXT.starting}</Pill>;
        break;
      case 'running':
        pill = profile ? (
          <StatePill runner={profile} />
        ) : (
          <Pill variant="run">{LIMA_STATE_TEXT.running}</Pill>
        );
        break;
      case 'off':
        break;
    }

    const reason = data.reasons[0];
    switch (data.state) {
      case 'off':
        if (!data.available && reason?.code === 'unsupported_os') {
          body = <div className={QUIET}>{reason.message}</div>;
        } else if (!data.available && reason !== undefined) {
          body = (
            <Note icon={Info} warn>
              {reason.message}
            </Note>
          );
        } else {
          body = (
            <>
              <div>
                A Linux virtual machine on this Mac. Threads run in containers inside it, apart from
                your files.
              </div>
              <VmFacts status={data} runner={false} />
              {data.available ? (
                <div>
                  <Button
                    size="sm"
                    variant="primary"
                    onClick={() => {
                      setSetting(true);
                    }}
                  >
                    <Icon icon={Plus} />
                    Set up Lima
                  </Button>
                </div>
              ) : null}
            </>
          );
        }
        break;
      case 'setting_up':
        body = (
          <>
            <Steps steps={data.steps} now={status.dataUpdatedAt} />
            <div className={QUIET}>
              This can take a while the first time: the thread image is built in the VM.
            </div>
          </>
        );
        break;
      case 'failed': {
        const step = failedStep(data);
        const message = data.last_error?.message;
        if (data.last_error?.code === 'controller') {
          // The runner stopped after a finished setup: the phase is still on, so setting up again
          // is refused until it is turned off.
          body = (
            <>
              <VmFacts status={data} runner />
              <BadNote>
                <b>The runner stopped.</b>
                {message === undefined ? null : ` ${message}`}
              </BadNote>
              <div className="flex flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-1.75 text-[12.5px]">
                <Button size="sm" disabled={turnOff.isPending} onClick={onTurnOff}>
                  Turn off
                </Button>
              </div>
              <div className={QUIET}>Turn it off, then set it up again.</div>
              {failure === null ? null : (
                <Note icon={Info} alert warn>
                  {failure}
                </Note>
              )}
              {stepUp.prompt}
            </>
          );
          break;
        }
        body = (
          <>
            <Steps steps={data.steps} now={status.dataUpdatedAt} />
            <BadNote>
              {step === undefined ? null : <b>{LIMA_STEP_LABEL[step]} did not finish.</b>}
              {step !== undefined && message !== undefined ? ' ' : null}
              {message}
            </BadNote>
            <div>
              <Button
                size="sm"
                variant="primary"
                onClick={() => {
                  setSetting(true);
                }}
              >
                Try again
              </Button>
            </div>
          </>
        );
        break;
      }
      case 'starting':
        body = (
          <>
            <div>The runner is starting. It shows as Online once it has connected.</div>
            <VmFacts status={data} runner />
          </>
        );
        break;
      case 'running':
        body = (
          <>
            <VmFacts status={data} runner />
            <div className="flex flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-1.75 text-[12.5px]">
              <Button
                size="sm"
                variant="primary"
                onClick={() => {
                  onOpenRunner(data.profile);
                }}
              >
                Open runner
              </Button>
              <Button size="sm" disabled={turnOff.isPending} onClick={onTurnOff}>
                Turn off
              </Button>
            </div>
            <div className={QUIET}>
              Turn off stops the runner. The VM keeps running, so suspended threads can resume.
            </div>
            {failure === null ? null : (
              <Note icon={Info} alert warn>
                {failure}
              </Note>
            )}
            {stepUp.prompt}
          </>
        );
        break;
      case 'stopping':
        body = (
          <>
            <div role="status">Stopping the runner…</div>
            <VmFacts status={data} runner={false} />
          </>
        );
        break;
    }
  }

  return (
    <section
      aria-label="Lima VM on this computer"
      className="mt-3 rounded-lg border border-line bg-surface"
    >
      <div className="flex flex-wrap items-center gap-2 px-3.5 pt-3 pb-2.5">
        <h2 className="text-base font-semibold">Lima VM on this computer</h2>
        {pill}
        <span className="flex-1" />
        <span className="text-sm text-fg-2">Threads in a Linux VM on this Mac</span>
      </div>
      <div className="flex flex-col gap-3 px-3.5 pb-3.5 text-[13px]">{body}</div>
      {setting && data !== undefined ? (
        <Suspense fallback={null}>
          <SetupDialog
            sizes={data.sizes}
            onClose={() => {
              setSetting(false);
            }}
          />
        </Suspense>
      ) : null}
    </section>
  );
}
