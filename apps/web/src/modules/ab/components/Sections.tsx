import { Button, Icon, cn } from '@wrapt/ui';
import { Calendar, Globe } from 'lucide-react';
import {
  EntityChip,
  PersonAvatar,
  PersonName,
  useCurrentUser,
  usePluginEnabled,
  useShortcut,
  Panel,
} from '@/shell/sdk';
import { fmtDate, fmtDay, outcomeOf, shippedVariant } from '../format';
import { healthItems, isDecisionGrade, type HealthItem } from '../results-model';
import type {
  DecisionOutcome,
  Experiment,
  ExperimentAlert,
  ExperimentResults,
  ResultSnapshot,
} from '../types';
import { StatusPill } from './StatusPill';

/** The header (mockup `.d-head`): key, status, surface, dates, owner; the title; the task. */
export function DetailHead({ e }: { e: Experiment }) {
  // Tasks off (PL7): the origin task is its key and title as text, not a link into Tasks.
  const tasksOn = usePluginEnabled('tasks');
  const surface = e.surface === 'web' ? 'Web' : 'Product';
  const where = e.property?.name ?? e.property?.slug;
  const start = e.started_at ?? e.start_at;
  const end = e.stopped_at ?? e.end_at;
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-x-3.5 gap-y-1.5 text-[12.5px] text-fg-2">
        <span className="font-mono text-xs font-medium text-fg-3">{e.key}</span>
        <StatusPill status={e.status} decision={outcomeOf(e)} variantKey={shippedVariant(e)} />
        <span className="inline-flex items-center gap-1.5">
          <Icon icon={Globe} size={13} />
          {where ? `${surface} · ${where}` : surface}
        </span>
        {start ? (
          <span className="inline-flex items-center gap-1.5">
            <Icon icon={Calendar} size={13} />
            {`${fmtDate(start)} → ${fmtDate(end)}`}
          </span>
        ) : (
          <span className="text-fg-3">Not scheduled</span>
        )}
        <span className="inline-flex items-center gap-1.5">
          <PersonAvatar userId={e.owner.id} size="sm" />
          <PersonName userId={e.owner.id} />
        </span>
      </div>
      <h2 className="text-[21px] leading-[1.25] font-semibold tracking-[-0.015em]">{e.title}</h2>
      <div className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-1.75 text-[12.5px]">
        <span className="text-fg-3">Proposed in</span>
        {tasksOn ? (
          <EntityChip refId={e.origin_task.key} title={e.origin_task.title} />
        ) : (
          <span>{`${e.origin_task.key} ${e.origin_task.title}`}</span>
        )}
        <span className="flex-1" />
        {e.origin_task.status ? (
          <span className="text-xs text-fg-3">{e.origin_task.status}</span>
        ) : null}
      </div>
    </div>
  );
}

const HEALTH_TONE: Record<HealthItem['tone'], string> = {
  good: 'text-good-ink',
  bad: 'text-bad-ink',
  warn: 'text-warn-ink',
  muted: 'text-fg',
};

/** The health strip (PRD-08 §6 change 3): progress, sample split, guardrails and freshness. */
export function HealthStrip({
  results,
  snapshot,
}: {
  results: ExperimentResults;
  snapshot: ResultSnapshot | undefined;
}) {
  const items = healthItems(results.health, results.alerts, snapshot, results.health_at);
  return (
    <dl
      aria-label="Health"
      className="m-0 grid grid-cols-[repeat(auto-fit,minmax(170px,1fr))] rounded-lg border border-line bg-surface shadow-sm"
    >
      {items.map((i) => (
        <div
          key={i.id}
          data-health={i.id}
          data-tone={i.tone}
          className="flex min-w-0 flex-col gap-0.5 border-l border-line px-4 py-2.5 first:border-l-0 max-[760px]:border-t max-[760px]:border-l-0 max-[760px]:first:border-t-0"
        >
          <dt className="text-xs text-fg-2">{i.label}</dt>
          <dd className={cn('m-0 text-md font-medium', HEALTH_TONE[i.tone])}>{i.value}</dd>
        </div>
      ))}
    </dl>
  );
}

const ALERT_TEXT: Record<string, string> = {
  srm: 'Sample ratio mismatch: the arms are not splitting as planned, so the results may be biased.',
  guardrail: 'A guardrail moved against the plan.',
  exposure_gap: 'No exposures for 24 hours: check the flag, the targeting and the SDK.',
  end_date: 'The end date passed before the planned sample was reached.',
  sample_reached: 'The planned sample is reached: read the result and decide.',
  crossover: 'Some units saw more than one variant; they are left out of the numbers.',
  handoff_mismatch: 'The variant handed to the product does not match the one that was assigned.',
};

/** Open alerts as banners (the SRM banner of PRD-08 §6 change 3, and the others). */
export function AlertBanners({
  alerts,
  versionChanged,
}: {
  alerts: readonly ExperimentAlert[];
  versionChanged: boolean;
}) {
  const open = alerts.filter((a) => !a.resolved_at);
  if (open.length === 0 && !versionChanged) return null;
  return (
    <div className="flex flex-col gap-2">
      {open.map((a) => (
        <p
          key={a.id}
          role="alert"
          className={cn(
            'rounded-md border border-line bg-sunken px-3 py-2 text-md',
            a.kind === 'srm' || a.kind === 'guardrail' ? 'text-bad-ink' : 'text-warn-ink',
          )}
        >
          {ALERT_TEXT[a.kind] ?? a.kind}
          {a.ack_at ? ' Acknowledged.' : ''}
        </p>
      ))}
      {versionChanged ? (
        <p
          role="status"
          className="rounded-md border border-line bg-sunken px-3 py-2 text-md text-fg-2"
        >
          A metric changed version since this test started. Results stay on the version it was
          planned with.
        </p>
      ) : null}
    </div>
  );
}

/** Run-state hint under "Decision": when it is due and whether the result is decision-grade. */
function dueText(e: Experiment, snapshot: ResultSnapshot | undefined): string {
  if (e.status === 'stopped') return `Stopped ${fmtDay(e.stopped_at)}`;
  const graded = isDecisionGrade(snapshot)
    ? 'The result is decision-grade.'
    : 'Not decision-grade yet: deciding now asks for a reason.';
  const end = e.end_at ? `Due ${fmtDay(e.end_at)}, when the planned sample is reached. ` : '';
  return `${end}${graded}`;
}

/**
 * The decision box (mockup `decision`, PRD-08 §6 change 2): *Ship variant…*, *Roll back*,
 * *Iterate*, and *Extend / re-plan* while the test runs; once decided, what was decided, by whom
 * and why. The buttons call back; B4 builds the modals.
 */
export function DecisionBox({
  e,
  snapshot,
  onDecide,
  onExtend,
}: {
  e: Experiment;
  snapshot: ResultSnapshot | undefined;
  onDecide: (outcome: DecisionOutcome) => void;
  onExtend: () => void;
}) {
  const open = e.status === 'running' || (e.status === 'stopped' && !e.decision);
  const running = e.status === 'running';
  useShortcut({
    id: 'ab.decide',
    keys: 'd',
    scope: 'list:ab',
    group: 'A/B tests',
    label: 'Decide',
    when: () => open,
    run: () => {
      onDecide('ship');
    },
  });
  useShortcut({
    id: 'ab.extend',
    keys: 'e',
    scope: 'list:ab',
    group: 'A/B tests',
    label: 'Extend or re-plan',
    when: () => running,
    run: onExtend,
  });
  // The meeting a test was decided in is a Meetings entity: no chip while that plugin is off.
  const meetings = usePluginEnabled('meetings');
  if (e.decision) {
    const d = e.decision;
    const title =
      d.outcome === 'ship'
        ? `Shipped variant ${d.variant_key ?? ''}`.trim()
        : d.outcome === 'rollback'
          ? 'Rolled back to control'
          : 'Iterating';
    return (
      <div
        className={cn(
          'flex flex-col gap-2.5 rounded-lg border border-line border-l-3 bg-surface px-4 py-3.5 shadow-sm',
          d.outcome === 'ship' ? 'border-l-good' : 'border-l-fg-3',
        )}
      >
        <div className="flex flex-wrap items-center gap-2">
          <b>{title}</b>
          <span className="text-fg-3">
            <PersonName userId={d.decided_by.id} /> {`· ${fmtDay(d.decided_at)}`}
          </span>
          {d.meeting_ref && meetings ? (
            <>
              <span className="text-fg-3">in</span>
              <EntityChip refId={d.meeting_ref} />
            </>
          ) : null}
        </div>
        <p className="max-w-[68ch] leading-[1.6] whitespace-pre-wrap">{d.rationale}</p>
        {d.early_decision_reason ? (
          <p className="text-xs text-fg-3">{`Decided before decision-grade: ${d.early_decision_reason}`}</p>
        ) : null}
      </div>
    );
  }
  if (!open) return null;
  return (
    <div className="flex flex-col gap-2.5 rounded-lg border border-line bg-surface px-4 py-3.5 shadow-sm">
      <div>
        <b>Decision</b> <span className="text-fg-3">{dueText(e, snapshot)}</span>
      </div>
      <p className="text-[12.5px] text-fg-3">
        {meetings
          ? 'Record what you decide here. It stays on this test, its task and the meeting where you decided it.'
          : 'Record what you decide here. It stays on this test and its task.'}
      </p>
      <div className="flex flex-wrap gap-2">
        <Button
          variant="primary"
          onClick={() => {
            onDecide('ship');
          }}
        >
          Ship variant…
        </Button>
        <Button
          onClick={() => {
            onDecide('rollback');
          }}
        >
          Roll back
        </Button>
        <Button
          onClick={() => {
            onDecide('iterate');
          }}
        >
          Iterate
        </Button>
        {running ? <Button onClick={onExtend}>Extend / re-plan</Button> : null}
      </div>
    </div>
  );
}

/** The revenue panel (PRD-08 §6 change 5): shown always, with its state in words. */
export function RevenuePanel() {
  const user = useCurrentUser();
  const allowed = user.dataClasses === undefined || user.dataClasses.includes('dc:revenue');
  return (
    <Panel title="Revenue from this test">
      <p className="text-md text-fg-2">
        {allowed
          ? 'Revenue per variant is not available yet. It arrives with the revenue attribution.'
          : 'Requires revenue access.'}
      </p>
    </Panel>
  );
}

/** Hypothesis, primary metric, guardrails and split (mockup `hyp`). */
export function Hypothesis({ e }: { e: Experiment }) {
  const primary = e.metrics.find((m) => m.role === 'primary');
  const guards = e.metrics.filter((m) => m.role === 'guardrail');
  const split = e.variants.map((v) => String(Math.round(v.weight * 100))).join(' / ');
  return (
    <section aria-label="Hypothesis" className="flex flex-col gap-2.5">
      <h3 className="text-[13px] font-semibold">Hypothesis</h3>
      <div className="max-w-[68ch] border-l-2 border-line-2 py-0.5 pl-3 text-[13.5px] leading-[1.6] text-fg">
        {e.hypothesis || 'Hypothesis not written yet.'}
      </div>
      <dl className="m-0 grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px] max-[760px]:grid-cols-[110px_minmax(0,1fr)]">
        <dt className="text-fg-3">Primary metric</dt>
        <dd className="m-0">{primary ? primary.name : '–'}</dd>
        <dt className="text-fg-3">Guardrails</dt>
        <dd className="m-0">{guards.length ? guards.map((g) => g.name).join(' · ') : '–'}</dd>
        <dt className="text-fg-3">Split</dt>
        <dd className="m-0">
          {`${split} · ${e.variants.map((v) => `${v.key}: ${v.name}`).join(' · ')}`}
        </dd>
      </dl>
    </section>
  );
}

/** What else links to the test: meetings, notes, threads and tasks (mockup `linked`). */
export function Linked({ e }: { e: Experiment }) {
  const tasksOn = usePluginEnabled('tasks');
  // Tasks off (PL7): a linked task shows as text, not a link into Tasks.
  const links = e.links.filter((l) => l.key !== e.origin_task.key);
  return (
    <section aria-label="Linked" className="flex flex-col gap-2.5">
      <h3 className="text-[13px] font-semibold">Linked</h3>
      <div className="flex flex-wrap gap-1.5">
        {links.length === 0 ? (
          <span className="text-fg-3">Nothing else links here</span>
        ) : (
          links.map((l) =>
            !tasksOn && l.key.startsWith('T-') ? (
              <span key={`${l.direction}:${l.key}`}>{`${l.key} ${l.title}`.trim()}</span>
            ) : (
              <EntityChip key={`${l.direction}:${l.key}`} refId={l.key} title={l.title} />
            ),
          )
        )}
      </div>
    </section>
  );
}
