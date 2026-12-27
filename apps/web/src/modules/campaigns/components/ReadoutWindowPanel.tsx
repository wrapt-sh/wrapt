import { Button, Input, Pill, Textarea } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { notify, Panel } from '@/shell/sdk';
import { takeReadout, waiveReadout } from '../api';
import { moneyOrDash, singleMoney } from '../currency-model';
import { formatDay } from '../model';
import {
  canTakeWindow,
  canWaiveWindow,
  formatCount,
  rateText,
  windowLabel,
  windowStateLabel,
  windowTiming,
} from '../measure-model';
import type { Campaign, Money, Readout, ReadoutWindow } from '../types';
import { readoutErrorText } from './readout-error';
import { Field } from './NewCampaignDialog';

/** `YYYY-MM-DD` shifted by `days` (UTC, no clock). */
export function shiftDay(day: string, days: number): string {
  const d = new Date(`${day}T00:00:00Z`);
  d.setUTCDate(d.getUTCDate() + days);
  return d.toISOString().slice(0, 10);
}

export interface FrozenMetric {
  key: string;
  name: string;
  current: number | null;
  baseline: number | null;
  tolerance: number | null;
  breached: boolean;
}

export interface Frozen {
  current: number | null;
  target: number | null;
  spend: Money | undefined;
  secondary: FrozenMetric[];
  guardrails: FrozenMetric[];
  /** "Signups v2": the definition versions the numbers were measured with (CMP-FR-14). */
  versions: string[];
}

const record = (v: unknown): Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : {};
const records = (v: unknown): Record<string, unknown>[] => (Array.isArray(v) ? v.map(record) : []);
const num = (v: unknown): number | null => (typeof v === 'number' ? v : null);
const str = (v: unknown): string | null => (typeof v === 'string' ? v : null);

/** The spend frozen with the window: CM7a's single money, or the older list of one per currency. */
function frozenSpend(value: unknown): Money | undefined {
  if (Array.isArray(value)) return singleMoney(value as Money[]);
  const money = record(value);
  const amount = num(money.amount_minor);
  const currency = str(money.currency);
  return amount === null || currency === null ? undefined : { amount_minor: amount, currency };
}

function frozenMetrics(list: unknown): FrozenMetric[] {
  return records(list).flatMap((m) => {
    const key = str(m.metric_key);
    if (key === null) return [];
    return [
      {
        key,
        name: str(m.name) ?? key,
        current: num(m.current),
        baseline: num(m.baseline),
        tolerance: num(m.tolerance_pct),
        breached: m.breached === true,
      },
    ];
  });
}

/**
 * What a taken window froze (CMP-FR-13, CMP-FR-14): the goal and spend, the secondary metrics,
 * the guardrails with their breach, and the metric versions. Read only from the snapshot, never
 * from the live measurement; anything the server left out is `null` or empty.
 */
export function frozenOf(numbers: unknown): Frozen {
  const n = record(numbers);
  const goal = record(n.goal);
  const secondary = frozenMetrics(n.secondary);
  const guardrails = frozenMetrics(n.guardrails);
  const names = new Map([...secondary, ...guardrails].map((m) => [m.key, m.name]));
  const versions: string[] = [];
  const pinned = record(record(n.metric_versions).goal);
  const goalKey = str(pinned.metric_key) ?? str(goal.metric_key);
  const goalVersion = num(pinned.version) ?? num(goal.metric_version);
  if (goalKey !== null && goalVersion !== null)
    versions.push(`${str(goal.metric_name) ?? goalKey} v${String(goalVersion)}`);
  for (const group of [record(n.metric_versions).secondary, record(n.metric_versions).guardrails])
    for (const v of records(group)) {
      const key = str(v.metric_key);
      const version = num(v.version);
      if (key !== null && version !== null)
        versions.push(`${names.get(key) ?? key} v${String(version)}`);
    }
  return {
    current: num(goal.current),
    target: num(goal.target),
    spend: frozenSpend(n.spend),
    secondary,
    guardrails,
    versions,
  };
}

const KV = 'grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px]';

/**
 * One window of the readout tab (mockup `cpReadout`): its state pill, the window dates, the frozen
 * numbers of a taken window, or what happens next. People take and waive; an agent user sees no
 * buttons (`canAct` false) and the server stays the authority (a 403 is shown as text).
 */
export function ReadoutWindowPanel({
  campaign,
  window: w,
  today,
  canAct,
}: {
  campaign: Campaign;
  window: ReadoutWindow;
  /** `YYYY-MM-DD`, the day of the measurement reading. */
  today: string;
  canAct: boolean;
}) {
  const id = useId();
  const title = `${windowLabel(w)} days readout`;
  const [text, setText] = useState('');
  const [reason, setReason] = useState('');
  const [waiving, setWaiving] = useState(false);
  const [error, setError] = useState<string>();
  const [taken, setTaken] = useState<Readout>();

  const fail = (e: unknown): void => {
    const words = readoutErrorText(e);
    notify({ title: words });
    setError(words);
  };
  const take = useMutation({
    mutationFn: () =>
      takeReadout(
        campaign.key,
        w.key,
        text.trim() === '' ? {} : { text: { markdown: text.trim() } },
      ),
    onSuccess: (readout) => {
      setError(undefined);
      setTaken(readout);
      notify({ title: `${windowLabel(w)} readout taken` });
    },
    onError: fail,
  });
  const waive = useMutation({
    mutationFn: () => waiveReadout(campaign.key, w.key, reason.trim()),
    onSuccess: () => {
      setError(undefined);
      setWaiving(false);
      notify({ title: `${windowLabel(w)} readout waived` });
    },
    onError: fail,
  });

  const frozen = w.state === 'taken' ? frozenOf(w.numbers) : undefined;
  const dates = `Window: ${formatDay(shiftDay(w.due_date, -w.days))} to ${formatDay(w.due_date)}`;
  const savedText =
    taken && typeof taken.text === 'object' && taken.text !== null
      ? (taken.text as { markdown?: unknown }).markdown
      : undefined;
  return (
    <Panel
      title={title}
      actions={
        <>
          <Pill variant={w.state === 'taken' ? 'ship' : w.state === 'ready' ? 'accent' : 'neutral'}>
            {windowStateLabel(w.state)}
          </Pill>
          <span className="text-[12.5px] text-fg-3">
            {dates} · {windowTiming(w, today)}
          </span>
        </>
      }
    >
      <div className="flex flex-col gap-2.5">
        {w.state === 'taken' && frozen ? (
          <div className={KV}>
            <span className="text-fg-3">Goal when taken</span>
            <span>
              {frozen.current === null
                ? 'Not measured'
                : `${formatCount(frozen.current)}${frozen.target === null ? '' : ` of ${formatCount(frozen.target)}`}`}
            </span>
            <span className="text-fg-3">Spend when taken</span>
            <span>{frozen.spend ? moneyOrDash(frozen.spend) : 'No spend entered'}</span>
            {frozen.secondary.length > 0 ? (
              <>
                <span className="text-fg-3">Secondary when taken</span>
                <ul aria-label="Secondary metrics when taken" className="flex flex-col gap-0.5">
                  {frozen.secondary.map((m) => (
                    <li key={m.key}>{rateText(m)}</li>
                  ))}
                </ul>
              </>
            ) : null}
            {frozen.guardrails.length > 0 ? (
              <>
                <span className="text-fg-3">Guardrails when taken</span>
                <ul aria-label="Guardrails when taken" className="flex flex-col gap-0.5">
                  {frozen.guardrails.map((g) => (
                    <li key={g.key} className={g.breached ? 'text-bad-ink' : undefined}>
                      {rateText(g)}
                      {g.tolerance === null ? '' : `, tolerance ${formatCount(g.tolerance)}%`}
                      {g.breached ? '. Breached: worse than the tolerance' : ''}
                    </li>
                  ))}
                </ul>
              </>
            ) : null}
            {frozen.versions.length > 0 ? (
              <>
                <span className="text-fg-3">Metric versions</span>
                <span>{frozen.versions.join(', ')}</span>
              </>
            ) : null}
            {w.taken_at ? (
              <>
                <span className="text-fg-3">Taken</span>
                <span>{formatDay(w.taken_at)}</span>
              </>
            ) : null}
            {w.data_through ? (
              <>
                <span className="text-fg-3">Data through</span>
                <span>{formatDay(w.data_through)}</span>
              </>
            ) : null}
          </div>
        ) : null}
        {savedText !== undefined && typeof savedText === 'string' ? (
          <p className="max-w-[68ch] leading-[1.6]">{savedText}</p>
        ) : null}
        {w.state === 'waived' && w.waiver ? (
          <p className="text-fg-3">
            Waived by {w.waiver.by.name}: {w.waiver.reason}
          </p>
        ) : null}
        {w.state === 'scheduled' ? (
          <p className="text-fg-3">
            An agent drafts this readout on {formatDay(w.due_date)}. Results keep arriving until
            then.
          </p>
        ) : null}
        {w.state === 'ready' ? (
          <p className="text-fg-3">
            The agent has the numbers. Write the readout or ask it for a draft.
          </p>
        ) : null}
        {canAct && canTakeWindow(w) ? (
          <Field label="Readout text (optional)" id={`${id}-text`}>
            <Textarea
              id={`${id}-text`}
              rows={3}
              value={text}
              onChange={(event) => {
                setText(event.target.value);
              }}
            />
          </Field>
        ) : null}
        {canAct && canWaiveWindow(w) && waiving ? (
          <Field label="Reason for waiving" id={`${id}-reason`} hint="Recorded with the window.">
            <Input
              id={`${id}-reason`}
              value={reason}
              placeholder="Waive with reason"
              onChange={(event) => {
                setReason(event.target.value);
              }}
            />
          </Field>
        ) : null}
        {error ? (
          <p role="alert" className="text-[12.5px] text-bad-ink">
            {error}
          </p>
        ) : null}
        {canAct && (canTakeWindow(w) || canWaiveWindow(w)) ? (
          <div className="flex flex-wrap gap-2">
            {canTakeWindow(w) ? (
              <Button
                size="sm"
                disabled={take.isPending}
                onClick={() => {
                  setError(undefined);
                  take.mutate();
                }}
              >
                Mark readout taken
              </Button>
            ) : null}
            {canWaiveWindow(w) && !waiving ? (
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  setWaiving(true);
                }}
              >
                Waive…
              </Button>
            ) : null}
            {canWaiveWindow(w) && waiving ? (
              <>
                <Button
                  size="sm"
                  disabled={reason.trim() === '' || waive.isPending}
                  onClick={() => {
                    setError(undefined);
                    waive.mutate();
                  }}
                >
                  Waive window
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => {
                    setWaiving(false);
                    setReason('');
                  }}
                >
                  Cancel
                </Button>
              </>
            ) : null}
          </div>
        ) : null}
      </div>
    </Panel>
  );
}
