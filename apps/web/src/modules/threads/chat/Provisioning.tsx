import { Icon, Spinner } from '@wrapt/ui';
import { Check, ChevronDown, Server, X } from 'lucide-react';
import { useEffect, useState } from 'react';
import { clockTime, provisionDuration, queueLine, stepDuration } from '../format';
import type { StepView, Thread } from '../types';
import { Gutter, MsgShell } from './parts';

function StepMark({ state }: { state: StepView['state'] }) {
  if (state === 'done') return <Icon icon={Check} size={14} className="text-good-ink" />;
  if (state === 'running') return <Spinner label="In progress" />;
  if (state === 'failed') return <Icon icon={X} size={14} className="text-bad-ink" />;
  return (
    <span
      aria-hidden="true"
      className="size-3.5 flex-none rounded-full border-[1.5px] border-dashed border-line-2"
    />
  );
}

/**
 * The resume time the server gave a queued thread, when it has one. Why it queues (the reason
 * sentence and the pool link) is the composer's queue line (D16.2).
 */
function resumesLine(thread: Thread): string | null {
  return thread.status === 'queued' && thread.capacity_resumes_at
    ? `Waiting for capacity; resumes at ${clockTime(thread.capacity_resumes_at)}`
    : null;
}

/** The queued thread's card (queue position and, when known, the resume time); it stays at the end. */
export function Provisioning({ thread }: { thread: Thread }) {
  const reason = resumesLine(thread);
  if (thread.status !== 'queued') return null;
  return (
    <MsgShell lead={<Gutter />}>
      <p
        role="status"
        className="rounded-md border border-line bg-surface px-3.5 py-3 text-md text-fg-2"
      >
        {queueLine(thread.queue_position, thread.queue_estimate)}
        {reason ? <span className="mt-0.5 block text-fg-3">{reason}</span> : null}
      </p>
    </MsgShell>
  );
}

const storeKey = (threadKey: string): string => `wrapt.threads.provisioning.${threadKey}`;
const readOpen = (threadKey: string): boolean | null => {
  try {
    const stored = sessionStorage.getItem(storeKey(threadKey));
    return stored === null ? null : stored === '1';
  } catch {
    return null;
  }
};
const writeOpen = (threadKey: string, open: boolean): void => {
  try {
    sessionStorage.setItem(storeKey(threadKey), open ? '1' : '0');
  } catch {
    // Without storage the choice lasts until the block unmounts.
  }
};

/** From the first step's start to the last step's end; `null` while a step is unfinished. */
export function provisionSeconds(steps: readonly StepView[]): number | null {
  const first = steps[0]?.started_at;
  const last = steps.at(-1)?.finished_at;
  if (!first || !last) return null;
  return (Date.parse(last) - Date.parse(first)) / 1000;
}

/**
 * The provisioning block (mockup `provBlock`): one collapsed line at the start of every thread
 * that has, or had, a machine. While the machine starts it shows the running step; afterwards
 * the time it took. A click opens the steps; a failed step opens them. The choice is kept per
 * thread for the session.
 */
export function ProvisionBlock({ thread }: { thread: Thread }) {
  const { key, steps } = thread;
  const failedStep = steps.find((s) => s.state === 'failed');
  const [open, setOpen] = useState(() => readOpen(key) ?? failedStep !== undefined);
  const failed = failedStep !== undefined;
  // A failed step opens the list, and it stays open after the failure is gone.
  if (failed && !open) setOpen(true);
  useEffect(() => {
    if (failed) writeOpen(key, true);
  }, [failed, key]);
  if (thread.status === 'queued' || steps.length === 0) return null;
  const starting = thread.status === 'provisioning' || thread.status === 'resuming';
  const current =
    steps.find((s) => s.state === 'running') ?? steps.find((s) => s.state === 'pending');
  const seconds = provisionSeconds(steps);
  return (
    <div data-slot="provisioning" className="flex flex-col gap-1.5">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={`prov-${key}`}
        onClick={() => {
          // A failed step keeps the list open (PRD-04 section 6): nothing to toggle or store.
          if (failed) return;
          writeOpen(key, !open);
          setOpen(!open);
        }}
        className="-ml-1 inline-flex cursor-pointer items-center gap-1.5 self-start rounded-md px-1 py-0.5 text-base text-fg-3 outline-offset-2 hover:bg-hover hover:text-fg focus-visible:outline-2 focus-visible:outline-accent"
      >
        {failed ? (
          <>
            <Icon icon={X} size={13} className="text-bad-ink" />
            <span>Provisioning thread failed</span>
            <span>· {failedStep.label}</span>
          </>
        ) : starting ? (
          <>
            <Spinner label="Provisioning" />
            <span>Provisioning thread</span>
            {current ? <span>· {current.label}</span> : null}
          </>
        ) : (
          <>
            <Icon icon={Server} size={13} />
            <span>Provisioned thread</span>
            {seconds !== null ? <span>· {provisionDuration(seconds)}</span> : null}
          </>
        )}
        <Icon
          icon={ChevronDown}
          size={13}
          className={`transition-transform ${open ? '' : '-rotate-90'}`}
        />
      </button>
      {open ? (
        <ol
          id={`prov-${key}`}
          aria-label="Starting the machine"
          className="flex max-w-130 flex-col gap-1.5 rounded-lg border border-line bg-surface px-3.5 py-3"
        >
          {steps.map((step) => {
            const duration = stepDuration(step);
            return (
              <li
                key={step.key}
                data-state={step.state}
                className={`flex items-center gap-2.5 text-[12.5px] ${
                  step.state === 'done' || step.state === 'running' ? 'text-fg' : 'text-fg-3'
                }`}
              >
                <StepMark state={step.state} />
                <span>{step.label}</span>
                {duration && step.state !== 'pending' ? (
                  <span className="ml-auto text-fg-3">{duration}</span>
                ) : null}
                {step.state === 'failed' && step.detail ? (
                  <span className="text-bad-ink">{step.detail}</span>
                ) : null}
              </li>
            );
          })}
        </ol>
      ) : null}
    </div>
  );
}
