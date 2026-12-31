import { EntityChip, usePluginEnabled } from '@/shell/sdk';
import { errorClassText, fmtStamp, formatDuration, formatTokens } from '../format';
import { skipReasonText, tokenParts } from '../run-model';
import type { Run } from '../types';

function Fact({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <>
      <dt className="text-fg-3">{label}</dt>
      <dd className="min-w-0 break-words">{children}</dd>
    </>
  );
}

/**
 * The key-value block of a run (mockup `.kv`, D12): when it was queued, started and finished, how
 * long it took, the counters, the tokens, why it was skipped or failed in words, and the thread of a
 * run on a machine. The error message is run content: it is there only for the owner.
 */
export function RunFacts({ run }: { run: Run }) {
  const took =
    run.started_at && run.finished_at
      ? formatDuration(Date.parse(run.finished_at) - Date.parse(run.started_at))
      : '–';
  const tasksOn = usePluginEnabled('tasks');
  const tokens = tokenParts(run.usage);
  const failed = run.status === 'failed' || run.status === 'timed_out';
  return (
    <div role="group" aria-label="Run facts">
      <dl className="grid grid-cols-[130px_minmax(0,1fr)] items-baseline gap-x-3.5 gap-y-2 text-[12.5px] max-[860px]:grid-cols-[110px_minmax(0,1fr)]">
        <Fact label="Queued">{fmtStamp(run.queued_at)}</Fact>
        <Fact label="Started">{run.started_at ? fmtStamp(run.started_at) : '–'}</Fact>
        <Fact label="Finished">{run.finished_at ? fmtStamp(run.finished_at) : '–'}</Fact>
        <Fact label="Took">{took}</Fact>
        {run.status === 'skipped' ? (
          <Fact label="Skipped">{skipReasonText(run.skip_reason)}</Fact>
        ) : null}
        <Fact label="Attempt">{String(run.attempt)}</Fact>
        <Fact label="Tool calls">{String(run.tool_calls)}</Fact>
        <Fact label="Writes">{String(run.writes)}</Fact>
        <Fact label="Proposals">{String(run.proposals)}</Fact>
        {tasksOn || run.task_creates > 0 ? (
          <Fact label="Task suggestions">{String(run.task_creates)}</Fact>
        ) : null}
        <Fact label="Turns">{String(run.turns)}</Fact>
        <Fact label="Tokens">
          {tokens.total > 0 ? (
            <>
              {formatTokens(tokens.total)}
              {tokens.parts.length > 0 ? (
                <span className="text-fg-3">{` (${tokens.parts.join(', ')})`}</span>
              ) : null}
            </>
          ) : (
            '–'
          )}
        </Fact>
        {run.thread_ref ? (
          <Fact label="Thread">
            <EntityChip refId={run.thread_ref} />
          </Fact>
        ) : null}
        {failed || run.error_class ? (
          <Fact label="Error">
            <span>{errorClassText(run.error_class)}</span>
            {run.error_message ? (
              <span className="block text-fg-2">{run.error_message}</span>
            ) : null}
          </Fact>
        ) : null}
      </dl>
    </div>
  );
}
