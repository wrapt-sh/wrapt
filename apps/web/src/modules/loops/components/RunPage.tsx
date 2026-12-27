import { Button, Pill } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { useState } from 'react';
import { useCurrentUser, useWriteState } from '@/shell/sdk';
import { useLoopWrites } from '../hooks/useLoopWrites';
import { useRunLog } from '../hooks/useRunLog';
import { canManage } from '../permissions';
import { triggerText } from '../run-model';
import type { LoopEntity, RunEntity } from '../types';
import { NoticeBanner } from './Banners';
import { ConfirmDialog } from './LazyDialogs';
import { RefText } from './RefText';
import { RunFacts } from './RunFacts';
import { RunLog } from './RunLog';
import { RunOutputs } from './RunOutputs';
import { RunPill } from './RunPill';

const LIVE = new Set(['queued', 'running']);

/**
 * One run in the loop's detail pane (D12; the mockup has no run page, so it reuses the detail's
 * parts): a way back, the header, the facts, the summary, the outputs and the log. Content is the
 * owner's: for a restricted run it says so and never asks for the log.
 */
export function RunPage({
  loopKey,
  entity,
  loop,
  changed,
}: {
  loopKey: string;
  entity: RunEntity;
  loop: LoopEntity | undefined;
  /** Moves when the run was read again (a change frame), so the log reads what came after. */
  changed: number;
}) {
  const me = useCurrentUser();
  const write = useWriteState();
  const writes = useLoopWrites(loopKey);
  const [confirming, setConfirming] = useState(false);
  const { run, outputs } = entity;
  const restricted = run.content_restricted;
  const log = useRunLog(loopKey, run.number, !restricted, changed);
  const mayCancel = loop !== undefined && canManage(loop, me) && LIVE.has(run.status);

  return (
    <section
      aria-label="Run"
      className="flex max-w-[980px] flex-col gap-5.5 px-7 pt-5.5 pb-10 max-[860px]:px-4 max-[860px]:pt-4.5 max-[860px]:pb-8"
    >
      <div role="group" aria-label="Run header" className="flex flex-col gap-2">
        <Link
          to="/loops/$key"
          params={{ key: loopKey }}
          aria-label={loop ? `Back to ${loop.name}` : 'Back to the loop'}
          className="w-fit text-sm text-fg-2 hover:text-fg hover:underline"
        >
          {`← ${loop?.name ?? 'The loop'}`}
        </Link>
        <div className="flex flex-wrap items-center gap-x-3.5 gap-y-1.5 text-[12.5px] text-fg-2">
          <span className="font-mono text-[11.5px] font-medium text-fg-3">{run.ref}</span>
          <RunPill status={run.status} />
          {run.mode === 'test' ? <Pill variant="draft">Test run</Pill> : null}
          <span>{triggerText(run)}</span>
          <span>{`v${String(run.version)}`}</span>
        </div>
        <h2 className="text-[21px] leading-tight font-semibold tracking-[-0.015em]">{`Run ${String(run.number)}`}</h2>
        {mayCancel ? (
          <div className="flex flex-wrap items-center gap-2">
            <Button
              disabled={write.disabled || writes.pending}
              {...(write.label ? { title: write.label } : {})}
              onClick={() => {
                setConfirming(true);
              }}
            >
              Cancel run
            </Button>
          </div>
        ) : null}
      </div>
      {writes.notice ? (
        <NoticeBanner notice={writes.notice} onDismiss={writes.dismissNotice} />
      ) : null}
      <RunFacts run={run} />
      <section aria-label="Summary" className="flex flex-col gap-2">
        <h3 className="text-md font-semibold">Summary</h3>
        {restricted ? (
          <p className="text-sm text-fg-3">Content is visible to the owner only</p>
        ) : run.summary ? (
          <p className="text-md">
            <RefText text={run.summary} />
          </p>
        ) : (
          <p className="text-sm text-fg-3">No summary</p>
        )}
      </section>
      {outputs.length > 0 ? (
        <section aria-label="Outputs" className="flex flex-col gap-2.5">
          <h3 className="text-md font-semibold">Outputs</h3>
          <RunOutputs outputs={outputs} />
        </section>
      ) : null}
      {restricted ? null : (
        <section aria-label="Log" className="flex flex-col gap-2.5">
          <h3 className="text-md font-semibold">Log</h3>
          <RunLog log={log} />
        </section>
      )}
      {confirming ? (
        <ConfirmDialog
          title="Cancel this run"
          description="The run stops where it is. Anything it already did stays done."
          confirm="Cancel run"
          busy={writes.pending}
          onClose={() => {
            setConfirming(false);
          }}
          onConfirm={() => {
            void writes.cancelRun(run.number).then(() => {
              setConfirming(false);
            });
          }}
        />
      ) : null}
    </section>
  );
}
