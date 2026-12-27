import { cn, Icon, Meter } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { Panel } from '@/shell/sdk';
import { goalsQuery, measurementQuery, readoutsQuery } from '../api';
import { formatDay, formatDayYear } from '../model';
import {
  expectedTodayText,
  forecastText,
  formatCount,
  goalValue,
  pacingWords,
  PACING_TONE,
  progressRatio,
  rateText,
  windowLabel,
  windowStateLabel,
} from '../measure-model';
import { DIRECTION_LABEL } from '../page-model';
import type { Campaign, Goal, GoalProgress, Measurement, Pacing, ReadoutWindow } from '../types';

const TAG =
  'inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-[12px] text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

const number = (value: number): string => value.toLocaleString('en-US');

/** "Previous goal: Signups, 60 by Dec 18. Changed Oct 21 by Sofia Reyes: reason" (the mockup). */
function PreviousGoal({ old, by }: { old: Goal; by: Goal }) {
  return (
    <p className="flex items-start gap-1.5 text-[12.5px] text-fg-3">
      <Icon icon={Info} size={14} className="mt-0.5 flex-none" />
      <span>
        Previous goal: {old.metric_name}, {number(old.target)} by {formatDayYear(old.due_date)}.
        Changed {formatDay(by.set_at)} by {by.set_by.name}
        {by.reason ? `: ${by.reason}` : ''}
      </span>
    </p>
  );
}

const TONE_CLASS = { good: 'text-good-ink', bad: 'text-bad-ink', muted: 'text-fg-2' } as const;

/** The mockup's `cp-pace`: the meter with the expected-by-today tick over it. */
function GoalMeter({ goal, pacing }: { goal: GoalProgress; pacing: Pacing | null }) {
  const expected =
    pacing !== null && pacing.expected_today > 0 && goal.target > 0
      ? Math.min(100, (pacing.expected_today / goal.target) * 100)
      : undefined;
  return (
    <div className="relative">
      <Meter label="Goal progress" value={progressRatio(goal) * 100} className="[&>i]:bg-s1" />
      {expected === undefined ? null : (
        <u
          data-testid="expected-tick"
          title={expectedTodayText(pacing as Pacing)}
          style={{ left: `${String(expected)}%` }}
          className="absolute -top-[3px] -bottom-[3px] -ml-px w-0.5 rounded-[1px] bg-fg-2 no-underline"
        />
      )}
    </div>
  );
}

function windowTitle(w: ReadoutWindow): string {
  return `Results are read ${String(w.days)} days after the ${w.base === 'launch' ? 'start' : 'stop or completion'}`;
}

function WindowChips({ windows }: { windows: readonly ReadoutWindow[] }) {
  return (
    <>
      {windows.map((w) => (
        <span key={w.key} className={TAG} title={windowTitle(w)}>
          {windowLabel(w)} · {formatDay(w.due_date)} · {windowStateLabel(w.state)}
        </span>
      ))}
    </>
  );
}

/** Where the goal stands: the figure and the pacing, or why there is no figure. */
function Progress({
  goal,
  pacing,
  closed,
  dueDate,
}: {
  goal: GoalProgress;
  pacing: Pacing | null;
  closed: boolean;
  dueDate: string;
}) {
  const value = goalValue(goal);
  if (!value.measured)
    return (
      <p role="status" className="text-[12.5px] text-fg-3">
        {value.reason}
      </p>
    );
  const forecast = pacing === null ? undefined : forecastText(pacing, dueDate);
  return (
    <>
      <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
        <span className="text-[26px] leading-none font-semibold">{value.current}</span>
        <span className="text-fg-2">of {formatCount(goal.target)}</span>
        <span className="flex-1" />
        {pacing !== null && !closed ? (
          <span className="text-fg-3">
            {expectedTodayText(pacing)}
            {forecast === undefined ? '' : ` · ${forecast}`}
          </span>
        ) : null}
      </div>
      <GoalMeter goal={goal} pacing={pacing} />
    </>
  );
}

function MetricLines({ measurement }: { measurement: Measurement }) {
  // The lists are tolerated as missing: a reply without them shows no metric lines.
  const lists: Partial<Pick<Measurement, 'secondary' | 'guardrails'>> = measurement;
  const secondary = lists.secondary ?? [];
  const guardrails = lists.guardrails ?? [];
  return (
    <>
      {secondary.length > 0 ? (
        <ul aria-label="Secondary metrics" className="flex flex-wrap gap-1.5">
          {secondary.map((m) => (
            <li key={m.metric_key} className={TAG}>
              {rateText(m)}
            </li>
          ))}
        </ul>
      ) : null}
      {guardrails.length > 0 ? (
        <ul aria-label="Guardrails" className="flex flex-col gap-1">
          {guardrails.map((g) => (
            <li
              key={g.metric_key}
              className={cn(
                'flex items-start gap-1.5 text-[12.5px]',
                g.breached ? 'text-bad-ink' : 'text-fg-3',
              )}
            >
              <Icon icon={Info} size={14} className="mt-0.5 flex-none" />
              <span>
                Guardrail: {rateText(g)}, tolerance {formatCount(g.tolerance_pct)}%
                {g.breached ? '. Breached: worse than the tolerance' : ''}
              </span>
            </li>
          ))}
        </ul>
      ) : null}
    </>
  );
}

/**
 * The goal card (mockup `cpOverview`): the metric and due date, the figure against the target
 * with the pacing label, expected today and the forecast (labelled projection), the readout
 * windows, the primary window, secondary metrics and guardrails with breach, who set the goal and
 * the history. An unmeasured goal shows the reason and no number.
 */
export function GoalPanel({ campaign }: { campaign: Campaign }) {
  const goals = useQuery(goalsQuery(campaign.key));
  const measurement = useQuery(measurementQuery(campaign.key));
  const readouts = useQuery(readoutsQuery(campaign.key));
  const goal = campaign.goal;
  // Newest first: the goal on the page is the first; the rest are the history.
  const history = goals.data ?? [];
  const previous = history.length > 1 ? history.slice(1) : [];
  const m = measurement.data;
  const progress = m?.goal ?? null;
  const pacing = m?.pacing ?? null;
  const label = progress?.state === 'measured' && pacing !== null ? pacing.label : undefined;
  return (
    <Panel
      title="Goal"
      actions={
        label === undefined ? null : (
          <span className={cn('text-[11.5px] font-medium', TONE_CLASS[PACING_TONE[label]])}>
            {pacingWords(label)}
          </span>
        )
      }
    >
      <div className="flex flex-col gap-3">
        {goal ? (
          <>
            <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
              <span className="text-[13px] font-medium">{goal.metric_name}</span>
              <span className="font-mono text-[12.5px] text-fg-3">
                · due {formatDayYear(goal.due_date)}
              </span>
              {progress?.label ? <span className={TAG}>{progress.label}</span> : null}
            </div>
            {progress?.state === 'measured' ? (
              <Progress
                goal={progress}
                pacing={pacing}
                closed={campaign.status === 'closed'}
                dueDate={goal.due_date}
              />
            ) : (
              <>
                <div className="flex flex-wrap items-baseline gap-2">
                  <span className="text-[12.5px] text-fg-3">Target</span>
                  <span className="text-[26px] leading-none font-semibold">
                    {number(goal.target)}
                  </span>
                  <span className="text-fg-2">{DIRECTION_LABEL[goal.direction]}</span>
                </div>
                {progress ? (
                  <Progress goal={progress} pacing={null} closed={false} dueDate={goal.due_date} />
                ) : measurement.isPending ? (
                  <p role="status" className="text-[12.5px] text-fg-3">
                    Loading progress…
                  </p>
                ) : null}
              </>
            )}
            <div className="flex flex-wrap gap-1.5">
              {progress?.state === 'measured' ? (
                <span className={TAG}>{DIRECTION_LABEL[goal.direction]}</span>
              ) : null}
              <WindowChips windows={readouts.data ?? []} />
              <span className={TAG}>Primary window {goal.window_days} days</span>
              <span className={TAG}>Set by {goal.set_by.name}</span>
              <span className={TAG}>{formatDayYear(goal.set_at)}</span>
            </div>
            {goal.reason ? (
              <p className="text-[12.5px] text-fg-3">Reason for this goal: {goal.reason}</p>
            ) : null}
            {m ? <MetricLines measurement={m} /> : null}
          </>
        ) : (
          <p className="text-sm text-fg-3">No goal set yet. Set one with Edit.</p>
        )}
        {previous.length > 0 ? (
          <ul aria-label="Goal history" className="flex flex-col gap-1.5">
            {previous.map((old, i) => (
              <li key={old.version}>
                <PreviousGoal old={old} by={history[i] ?? old} />
              </li>
            ))}
          </ul>
        ) : null}
      </div>
    </Panel>
  );
}
