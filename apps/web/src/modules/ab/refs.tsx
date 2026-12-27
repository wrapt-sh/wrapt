import { buttonVariants } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import {
  EntityChip,
  PersonAvatar,
  PersonName,
  useEntity,
  usePluginEnabled,
  type RefComponentProps,
} from '@/shell/sdk';
import { ExperimentChipIcon, FlagChipIcon } from './components/ChipIcon';
import { StatusPill } from './components/StatusPill';
import { fmtDate, outcomeOf, shippedVariant, signedPct } from './format';
import type { Experiment, ExperimentSummary, Flag } from './types';

/*
 * The shell slots of the `AB` and `FF` refs: the chip glyphs, the hover cards and the peeks. One
 * entity query serves each ref (`['ab', 'entity', ref]`), so hovering a chip and then peeking it
 * reads the cache once. A cached list row is a good enough placeholder for the fields shown here.
 */

export { ExperimentChipIcon, FlagChipIcon };

type Summary = ExperimentSummary | Experiment;

const Loading = () => (
  <p role="status" className="text-sm text-fg-2">
    Loading…
  </p>
);

function resultLine(e: Summary): string | null {
  const primary = 'primary_result' in e ? e.primary_result : undefined;
  if (!primary) return null;
  const grade = primary.grade === 'decision_grade' ? 'Decision-grade' : 'Interim';
  return `Lift ${signedPct(primary.lift)}, 95% interval ${signedPct(primary.ci_low, 0)} to ${signedPct(primary.ci_high, 0)} · ${grade}`;
}

function ExperimentHover({ e }: { e: Summary }) {
  const line = resultLine(e);
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex min-w-0 items-center gap-2">
        <p className="min-w-0 flex-1 truncate text-md font-medium">{e.title}</p>
        <StatusPill status={e.status} decision={outcomeOf(e)} variantKey={shippedVariant(e)} />
      </div>
      <p className="text-sm text-fg-2">
        Proposed in <span className="font-mono text-xs">{e.origin_task.key}</span>{' '}
        {e.origin_task.title}
      </p>
      <p className="text-sm text-fg-2">
        Owner <PersonName userId={e.owner.id} />
      </p>
      {line ? <p className="text-sm text-fg-2">{line}</p> : null}
    </div>
  );
}

function FlagHover({ flag }: { flag: Flag }) {
  return (
    <div className="flex flex-col gap-1.5">
      <p className="min-w-0 truncate text-md font-medium">{flag.slug}</p>
      <p className="text-sm text-fg-2">
        {flag.killed ? 'Kill switch on' : flag.state === 'archived' ? 'Archived' : 'Active'}
        {' · '}
        {flag.flag_type}
      </p>
      {flag.description ? <p className="text-sm text-fg-2">{flag.description}</p> : null}
    </div>
  );
}

/** The hover card of an `AB-n` ref. */
export function ExperimentHoverCard({ refId }: RefComponentProps) {
  const query = useEntity(refId);
  if (query.isError) return <p className="text-sm text-fg-2">Could not load this test.</p>;
  if (!query.data) return <Loading />;
  return <ExperimentHover e={query.data as unknown as Summary} />;
}

/** The hover card of an `FF-n` ref. */
export function FlagHoverCard({ refId }: RefComponentProps) {
  const query = useEntity(refId);
  if (query.isError) return <p className="text-sm text-fg-2">Could not load this flag.</p>;
  if (!query.data || query.isPlaceholderData) return <Loading />;
  return <FlagHover flag={query.data as unknown as Flag} />;
}

/** The peek of an `AB-n` ref: header, task, owner, dates and the result in one line. */
export function ExperimentPeek({ refId }: RefComponentProps) {
  const query = useEntity(refId);
  // Tasks off (PL7): the origin task is text, not a link into Tasks.
  const tasksOn = usePluginEnabled('tasks');
  if (query.isError) return <p className="text-md text-fg-2">Could not load this test.</p>;
  if (!query.data) return <Loading />;
  const e = query.data as unknown as Summary;
  const full = 'hypothesis' in e ? e : undefined;
  const line = resultLine(e);
  return (
    <div role="group" aria-label="Test summary" className="flex flex-col gap-3">
      <div className="flex min-w-0 items-center gap-2">
        <h3 className="min-w-0 flex-1 text-md font-semibold">{e.title}</h3>
        <StatusPill status={e.status} decision={outcomeOf(e)} variantKey={shippedVariant(e)} />
      </div>
      <p className="flex flex-wrap items-center gap-1.5 text-sm text-fg-2">
        Proposed in{' '}
        {tasksOn ? (
          <EntityChip refId={e.origin_task.key} title={e.origin_task.title} />
        ) : (
          <span>{`${e.origin_task.key} ${e.origin_task.title}`}</span>
        )}
      </p>
      <p className="flex items-center gap-1.5 text-sm text-fg-2">
        <PersonAvatar userId={e.owner.id} size="sm" />
        <PersonName userId={e.owner.id} />
        {full?.started_at ? <span>{`· ${fmtDate(full.started_at)}`}</span> : null}
      </p>
      {line ? <p className="text-sm text-fg-2">{line}</p> : null}
      {full?.hypothesis ? <p className="text-md">{full.hypothesis}</p> : null}
      <div>
        <Link to="/ab/$ref" params={{ ref: e.key }} className={buttonVariants({ size: 'sm' })}>
          Open test
        </Link>
      </div>
    </div>
  );
}

/** The peek of an `FF-n` ref: state, type, kill switch and the tests it serves. */
export function FlagPeek({ refId }: RefComponentProps) {
  const query = useEntity(refId);
  if (query.isError) return <p className="text-md text-fg-2">Could not load this flag.</p>;
  if (!query.data || query.isPlaceholderData) return <Loading />;
  const flag = query.data as unknown as Flag;
  return (
    <div role="group" aria-label="Flag summary" className="flex flex-col gap-3">
      <h3 className="text-md font-semibold">{flag.slug}</h3>
      <FlagHover flag={flag} />
      {flag.experiments.length > 0 ? (
        <p className="flex flex-wrap items-center gap-1.5 text-sm text-fg-2">
          Serves{' '}
          {flag.experiments.map((k) => (
            <EntityChip key={k} refId={k} />
          ))}
        </p>
      ) : null}
      <div>
        <Link
          to="/ab/flags/$ref"
          params={{ ref: flag.key }}
          className={buttonVariants({ size: 'sm' })}
        >
          Open flag
        </Link>
      </div>
    </div>
  );
}
