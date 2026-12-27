import { parseRef } from '@wrapt/api-client/refs';
import { buttonVariants } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import {
  EntityChip,
  PersonAvatar,
  PersonName,
  useEntity,
  type RefComponentProps,
} from '@/shell/sdk';
import { LoopChipIcon } from './components/ChipIcon';
import { RefText } from './components/RefText';
import { RunPill } from './components/RunPill';
import { Stats } from './components/Stats';
import { LoopStatusPill } from './components/StatusPill';
import { fmtWhen, formatDuration, nextText, runStatusLabel, triggersText } from './format';
import { loopRunsQuery } from './requests';
import type { LoopEntity, Run, RunEntity } from './types';

/*
 * The shell slots of a loop ref (D13): the chip glyph, the hover card and the peek. One entity
 * query serves all three (`['loops', 'entity', ref]`, a loop or a run), so hovering a chip and then
 * peeking it reads the cache once.
 */

const isRunRef = (refId: string): boolean => {
  const parsed = parseRef(refId);
  return parsed.ok && parsed.value.type === 'key' && parsed.value.child?.kind === 'run';
};

export { LoopChipIcon };

/** The entity behind the ref once it is complete: a cached list row is only a placeholder. */
function useFull(refId: string): { data: unknown; failed: boolean } {
  const query = useEntity(refId);
  return {
    data: query.isPlaceholderData ? undefined : query.data,
    failed: query.isError,
  };
}

const Loading = () => (
  <p role="status" className="text-sm text-fg-2">
    Loading…
  </p>
);

const triggerLine = (loop: LoopEntity): { text: string; scheduled: boolean } => {
  const definition = (loop.detail.current ?? loop.detail.draft)?.definition;
  const scheduled = (definition?.triggers ?? []).some((t) => t.kind === 'cron');
  return { text: triggersText(definition?.triggers), scheduled };
};

const lastRunText = (loop: LoopEntity): string =>
  loop.last_run
    ? `Last run ${runStatusLabel(loop.last_run.status)}, ${fmtWhen(loop.last_run.at)}`
    : 'No runs yet';

const tookOf = (run: Run): string | undefined =>
  run.started_at && run.finished_at
    ? formatDuration(Date.parse(run.finished_at) - Date.parse(run.started_at))
    : undefined;

function LoopHover({ loop }: { loop: LoopEntity }) {
  const trigger = triggerLine(loop);
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex min-w-0 items-center gap-2">
        <p className="min-w-0 flex-1 truncate text-md font-medium">{loop.name}</p>
        <LoopStatusPill status={loop.status} />
      </div>
      <p className="text-sm text-fg-2">{trigger.text}</p>
      <p className="text-sm text-fg-2">
        Owner <PersonName userId={loop.owner_id} />
      </p>
      <p className="text-sm text-fg-2">{lastRunText(loop)}</p>
    </div>
  );
}

/** "Run of <name>": the loop's name from the entity cache, its key until it has loaded. */
function useLoopName(loopKey: string): string {
  const loop = useEntity(loopKey);
  return (loop.data as Partial<LoopEntity> | undefined)?.name ?? loopKey;
}

function RunHover({ run }: { run: Run }) {
  const name = useLoopName(run.loop_key);
  const took = tookOf(run);
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex min-w-0 items-center gap-2">
        <p className="min-w-0 flex-1 truncate text-md font-medium">{`Run of ${name}`}</p>
        <RunPill status={run.status} />
      </div>
      <p className="text-sm text-fg-2">{fmtWhen(run.started_at ?? run.queued_at)}</p>
      {took ? <p className="text-sm text-fg-2">{`Took ${took}`}</p> : null}
    </div>
  );
}

/** The hover card of a loop ref or of a run ref (D13). */
export function LoopHoverCard({ refId }: RefComponentProps) {
  const run = isRunRef(refId);
  const { data, failed } = useFull(refId);
  if (failed) return <p className="text-sm text-fg-2">Could not load this loop.</p>;
  if (!data) return <Loading />;
  return run ? <RunHover run={(data as RunEntity).run} /> : <LoopHover loop={data as LoopEntity} />;
}

function LastRuns({ loopKey }: { loopKey: string }) {
  const query = useQuery(loopRunsQuery(loopKey));
  if (query.isError) return <p className="text-sm text-fg-2">Could not load the runs.</p>;
  if (!query.data) return <Loading />;
  const runs = query.data.items.slice(0, 5);
  if (runs.length === 0) return <p className="text-sm text-fg-3">No runs yet</p>;
  return (
    <ul aria-label="Last runs" className="m-0 flex list-none flex-col gap-1.5 p-0">
      {runs.map((run) => (
        <li key={run.number} className="flex min-w-0 items-center gap-2 text-sm">
          <EntityChip refId={run.ref} title={fmtWhen(run.started_at ?? run.queued_at)} />
          <RunPill status={run.status} />
        </li>
      ))}
    </ul>
  );
}

function LoopPeekBody({ loop }: { loop: LoopEntity }) {
  const trigger = triggerLine(loop);
  return (
    <div role="group" aria-label="Loop summary" className="flex flex-col gap-3">
      <div className="flex min-w-0 items-center gap-2">
        <h3 className="min-w-0 flex-1 text-md font-semibold">{loop.name}</h3>
        <LoopStatusPill status={loop.status} />
      </div>
      <p className="text-sm text-fg-2">
        {trigger.text}
        {' · '}
        {nextText({
          status: loop.status,
          nextFire: loop.detail.next_fires[0],
          scheduled: trigger.scheduled,
        })}
      </p>
      <p className="flex items-center gap-1.5 text-sm text-fg-2">
        <PersonAvatar userId={loop.owner_id} size="sm" />
        <PersonName userId={loop.owner_id} />
      </p>
      <Stats stats={loop.detail.stats} />
      <section aria-label="Recent runs" className="flex flex-col gap-2">
        <h4 className="text-sm font-semibold">Last runs</h4>
        <LastRuns loopKey={loop.key} />
      </section>
      <div>
        <Link
          to="/loops/$key"
          params={{ key: loop.key }}
          className={buttonVariants({ size: 'sm' })}
        >
          Open loop
        </Link>
      </div>
    </div>
  );
}

function RunPeekBody({ entity }: { entity: RunEntity }) {
  const { run } = entity;
  const name = useLoopName(run.loop_key);
  const took = tookOf(run);
  return (
    <div role="group" aria-label="Run summary" className="flex flex-col gap-3">
      <div className="flex min-w-0 items-center gap-2">
        <h3 className="min-w-0 flex-1 text-md font-semibold">{`Run of ${name}`}</h3>
        <RunPill status={run.status} />
      </div>
      <p className="text-sm text-fg-2">
        {fmtWhen(run.started_at ?? run.queued_at)}
        {took ? ` · Took ${took}` : ''}
      </p>
      {run.content_restricted ? (
        <p className="text-sm text-fg-3">The summary is only for the loop's owner.</p>
      ) : run.summary ? (
        <p className="text-md">
          <RefText text={run.summary} />
        </p>
      ) : null}
      <div>
        <Link
          to="/loops/$key/runs/$run"
          params={{ key: run.loop_key, run: String(run.number) }}
          className={buttonVariants({ size: 'sm' })}
        >
          Open run
        </Link>
      </div>
    </div>
  );
}

/** The peek of a loop (header, stats, last five runs) or of a run (header and summary). */
export function LoopPeek({ refId }: RefComponentProps) {
  const run = isRunRef(refId);
  const { data, failed } = useFull(refId);
  if (failed) return <p className="text-md text-fg-2">Could not load this loop.</p>;
  if (!data) return <Loading />;
  return run ? (
    <RunPeekBody entity={data as RunEntity} />
  ) : (
    <LoopPeekBody loop={data as LoopEntity} />
  );
}
