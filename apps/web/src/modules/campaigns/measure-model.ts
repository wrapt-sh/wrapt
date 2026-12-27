import { moneyOrDash, singleMoney } from './currency-model';
import { formatDay, formatMoney, type Viewer } from './model';
import type {
  Campaign,
  CreateCampaign,
  Funnel,
  FunnelStage,
  FunnelStageKey,
  GoalProgress,
  Money,
  NewVerdict,
  Pacing,
  PacingLabel,
  PipelinePerSpend,
  ReadoutWindow,
  SpendValue,
  Verdict,
  WindowState,
} from './types';

/*
 * The pure helpers of the measurement screens (CM3b, plan sections 3 and 4): words for the
 * pacing labels, money as one company-currency figure, the funnel rows, the unmeasured reasons, the pacing chart's
 * points, the readout windows and the verdict form. Nothing here reads the network or the clock
 * (the reading time is `Measurement.as_of`); the screens only lay the results out.
 */

// ---- numbers and money -------------------------------------------------------------------

/** `1,250`, `57.5`: at most one decimal, no trailing zero. */
export const formatCount = (value: number): string =>
  value.toLocaleString('en-US', { maximumFractionDigits: 1 });

/** `12.5%` from a ratio (`0.125`). */
export const formatPercent = (ratio: number): string =>
  `${(ratio * 100).toLocaleString('en-US', { maximumFractionDigits: 1 })}%`;

/** The single figure as text in its own currency; no amount is a dash. */
export const moneyText = (amount: SpendValue | undefined): string => moneyOrDash(amount);

/** `dueDate - day` style helper: the `YYYY-MM-DD` of an ISO instant or date. */
export const dayOf = (iso: string): string => iso.slice(0, 10);

/** `no_spend` to "No spend" style words: the code with spaces, first letter up. */
export function reasonWords(reason: string): string {
  const text = reason.replaceAll('_', ' ').trim();
  return text === '' ? text : `${text.charAt(0).toUpperCase()}${text.slice(1)}`;
}

// ---- pacing ------------------------------------------------------------------------------

export const PACING_WORDS: Readonly<Record<PacingLabel, string>> = {
  ahead: 'Ahead',
  on_pace: 'On pace',
  behind: 'Behind',
  no_data: 'No data yet',
};

/** The tone class the mockup's `cp-lbl` uses: good, muted or bad. */
export const PACING_TONE: Readonly<Record<PacingLabel, 'good' | 'muted' | 'bad'>> = {
  ahead: 'good',
  on_pace: 'muted',
  behind: 'bad',
  no_data: 'muted',
};

export const pacingWords = (label: PacingLabel): string => PACING_WORDS[label];

/** "Expected by today 24". */
export const expectedTodayText = (pacing: Pacing): string =>
  `Expected by today ${formatCount(pacing.expected_today)}`;

/**
 * The forecast, always labelled as the projection it is ("Projection: 72 by Dec 18"), or
 * `undefined` when the API sent none (it is not made up).
 */
export function forecastText(pacing: Pacing, dueDate: string): string | undefined {
  if (pacing.forecast === null) return undefined;
  const label = pacing.forecast_label === '' ? 'projection' : pacing.forecast_label;
  return `${reasonWords(label)}: ${formatCount(pacing.forecast)} by ${formatDay(dueDate)}`;
}

/** The share of the target reached, 0 to 1 for the meter. */
export const progressRatio = (goal: Pick<GoalProgress, 'current' | 'target'>): number =>
  goal.current === null || goal.target <= 0
    ? 0
    : Math.min(1, Math.max(0, goal.current / goal.target));

// ---- unmeasured states -------------------------------------------------------------------

const UNMEASURED: Readonly<Record<string, string>> = {
  not_launched: 'Not measured yet: the campaign has not launched.',
  unavailable: 'Not measured: the analytics read is unavailable right now.',
};

/** Why a goal shows no number. Unknown reasons are shown as words, never hidden. */
export function unmeasuredCopy(reason: string | null): string {
  if (reason === null || reason === '') return 'Not measured.';
  return UNMEASURED[reason] ?? `Not measured: ${reasonWords(reason).toLowerCase()}.`;
}

/** What the goal card shows for the value: the figure, or `undefined` with the reason to read. */
export function goalValue(
  goal: GoalProgress,
): { measured: true; current: string } | { measured: false; reason: string } {
  if (goal.state === 'measured' && goal.current !== null)
    return { measured: true, current: formatCount(goal.current) };
  return { measured: false, reason: unmeasuredCopy(goal.unmeasured_reason) };
}

// ---- coverage ----------------------------------------------------------------------------

/** The coverage label as the API sends it ("coverage unknown"), or `undefined`. */
export const coverageLabel = (label: string | null): string | undefined =>
  label === null || label === '' ? undefined : label;

/** A person without consent is not a zero: "unknown – no consent". */
export const NO_CONSENT_TEXT = 'unknown – no consent';

// ---- funnel ------------------------------------------------------------------------------

export const FUNNEL_LABEL: Readonly<Record<FunnelStageKey, string>> = {
  spend: 'Spend',
  reach: 'Reach',
  engagement: 'Engagement',
  leads: 'Leads',
  qualified: 'Qualified (deal created)',
  pipeline: 'Pipeline',
  won: 'Won',
};

/** The stage each conversion is measured from (`cpFunnel`: engagement over reach, and so on). */
const CONVERSION_FROM: Readonly<Partial<Record<FunnelStageKey, FunnelStageKey>>> = {
  engagement: 'reach',
  leads: 'engagement',
  qualified: 'leads',
  won: 'qualified',
};

const COST_REASON: Readonly<Record<string, string>> = {
  no_spend: 'no spend entered',
  no_results: 'no results yet',
};

/** The cost of one result of a stage: the figure, or why there is none; empty when neither. */
export function costCell(stage: Pick<FunnelStage, 'cost_per' | 'cost_reason'>): string {
  if (stage.cost_per !== null) return formatMoney(stage.cost_per);
  if (stage.cost_reason === null || stage.cost_reason === '') return '';
  return COST_REASON[stage.cost_reason] ?? reasonWords(stage.cost_reason).toLowerCase();
}

export interface FunnelRow {
  key: FunnelStageKey;
  label: string;
  /** The count column ("1,200", money for spend and pipeline, "–" when there is none). */
  value: string;
  count: number | null;
  /** Conversion from the stage before, `''` when it has none. */
  conversion: string;
  cost: string;
  available: boolean;
  /** Why the stage is not shown; `''` when it is. */
  unavailable: string;
  /** The bar width in percent for count stages (square-root scale as the mockup), 0 for none. */
  bar: number;
}

function stageValue(stage: FunnelStage): string {
  if (!stage.available)
    return stage.unavailable_reason === null ? '–' : reasonWords(stage.unavailable_reason);
  if (stage.key === 'spend')
    return stage.amount === null || stage.amount.length === 0
      ? 'no spend entered'
      : moneyText(stage.amount);
  if (stage.key === 'pipeline') return moneyText(stage.amount);
  if (stage.key === 'won') {
    const count = stage.count === null ? '–' : formatCount(stage.count);
    // Revenue is shown only when the read is allowed: without it the stage is counts only.
    return stage.amount === null || stage.amount.length === 0
      ? count
      : `${count} · ${moneyText(stage.amount)}`;
  }
  return stage.count === null ? '–' : formatCount(stage.count);
}

/** The funnel as rows with count, conversion, cost each and a bar (`cpFunnel`). */
export function funnelRows(funnel: Pick<Funnel, 'stages'>): FunnelRow[] {
  const counts = new Map<FunnelStageKey, number>();
  for (const s of funnel.stages) if (s.available && s.count !== null) counts.set(s.key, s.count);
  const widest = Math.max(1, counts.get('reach') ?? 0, counts.get('engagement') ?? 0);
  return funnel.stages.map((s) => {
    const from = CONVERSION_FROM[s.key];
    const before = from === undefined ? undefined : counts.get(from);
    const count = s.available ? s.count : null;
    return {
      key: s.key,
      label: FUNNEL_LABEL[s.key],
      value: stageValue(s),
      count,
      conversion:
        count !== null && count > 0 && before !== undefined && before > 0
          ? formatPercent(count / before)
          : '',
      cost: s.available ? costCell(s) : '',
      available: s.available,
      unavailable:
        s.available || s.unavailable_reason === null ? '' : reasonWords(s.unavailable_reason),
      bar:
        s.key !== 'spend' && s.key !== 'pipeline' && count !== null && count > 0
          ? Math.max(3, Math.sqrt(count / widest) * 100)
          : 0,
    };
  });
}

/** "Pipeline per spend: 3.2x", or the reason there is none. */
export function pipelinePerSpendText(p: Pick<PipelinePerSpend, 'ratio' | 'reason'>): string {
  if (p.ratio === null)
    return p.reason === 'no_spend'
      ? 'Pipeline per spend: no spend entered'
      : 'Pipeline per spend: not available';
  return `Pipeline per spend: ${p.ratio.toLocaleString('en-US', { maximumFractionDigits: 1 })}x`;
}

// ---- pacing chart ------------------------------------------------------------------------

export type ChartPointKind = 'target' | 'expected' | 'current' | 'projection';

export interface ChartPoint {
  kind: ChartPointKind;
  /** `YYYY-MM-DD`. */
  date: string;
  value: number;
  label: string;
}

export interface PacingChartModel {
  /** The axis, from the launch day to the due date. */
  from: string;
  to: string;
  /** The day of the reading. */
  today: string;
  /** The highest value drawn (target, current, forecast), for the y scale. */
  max: number;
  /** Only the points the API states; nothing is interpolated (plan decision 2). */
  points: ChartPoint[];
  /**
   * The straight expected line from launch to due: only for a linear curve with no paused days,
   * where it is the curve itself. Otherwise `null` (the path cannot be rebuilt from totals).
   */
  expectedLine: {
    from: { date: string; value: number };
    to: { date: string; value: number };
  } | null;
}

/**
 * The chart's model from authoritative values only. `launchedAt` is the instant the campaign went
 * live (the backend clock runs from it, not from the planned start). A campaign that has not
 * launched, or has no pacing, has no chart.
 */
export function pacingChartModel(input: {
  launchedAt: string | null;
  asOf: string;
  goal: Pick<GoalProgress, 'target' | 'due_date' | 'current'>;
  pacing: Pacing | null;
}): PacingChartModel | null {
  const { launchedAt, asOf, goal, pacing } = input;
  if (launchedAt === null || pacing === null) return null;
  const from = dayOf(launchedAt);
  const to = goal.due_date;
  const today = dayOf(asOf);
  const points: ChartPoint[] = [
    { kind: 'target', date: to, value: goal.target, label: 'Target' },
    { kind: 'expected', date: today, value: pacing.expected_today, label: 'Expected today' },
    { kind: 'current', date: today, value: pacing.current, label: 'Current' },
  ];
  if (pacing.forecast !== null)
    points.push({ kind: 'projection', date: to, value: pacing.forecast, label: 'Projection' });
  const linear = pacing.curve === 'linear' && pacing.paused_days === 0;
  return {
    from,
    to,
    today,
    max: Math.max(...points.map((p) => p.value), 1),
    points,
    expectedLine: linear
      ? { from: { date: from, value: 0 }, to: { date: to, value: goal.target } }
      : null,
  };
}

// ---- readout windows ---------------------------------------------------------------------

/** "Launch + 30", "Stop + 90", "Completion + 30" (`cpWinLabel`). */
export function windowLabel(w: Pick<ReadoutWindow, 'base' | 'days'>): string {
  const base = w.base === 'launch' ? 'Launch' : w.base === 'stop' ? 'Stop' : 'Completion';
  return `${base} + ${String(w.days)}`;
}

export const WINDOW_STATE_LABEL: Readonly<Record<WindowState, string>> = {
  scheduled: 'Scheduled',
  ready: 'Ready to write',
  taken: 'Done',
  waived: 'Waived',
};

export const windowStateLabel = (state: WindowState): string => WINDOW_STATE_LABEL[state];

/** Windows still open: neither taken nor waived. */
export const pendingWindows = (windows: readonly ReadoutWindow[]): ReadoutWindow[] =>
  windows.filter((w) => w.state === 'scheduled' || w.state === 'ready');

/** Only a ready window is taken; the server answers 409 `campaigns.window_not_ready` otherwise. */
export const canTakeWindow = (w: Pick<ReadoutWindow, 'state'>): boolean => w.state === 'ready';

/** A window can be waived until it is taken or waived. */
export const canWaiveWindow = (w: Pick<ReadoutWindow, 'state'>): boolean =>
  w.state === 'scheduled' || w.state === 'ready';

/** The windows a verdict is closed over; a window that cannot be read yet reads "in N days". */
export function windowTiming(w: Pick<ReadoutWindow, 'state' | 'due_date'>, today: string): string {
  if (w.state === 'scheduled') {
    const days = Math.max(
      0,
      Math.round(
        (Date.parse(`${w.due_date}T00:00:00Z`) - Date.parse(`${today}T00:00:00Z`)) / 86_400_000,
      ),
    );
    return `in ${String(days)} ${days === 1 ? 'day' : 'days'}`;
  }
  return formatDay(w.due_date);
}

/** "Signups: 4.2/day (before launch 3/day)": a per-day rate since launch against the 28 days before. */
export function rateText(m: {
  name: string;
  current: number | null;
  baseline: number | null;
}): string {
  const now = m.current === null ? 'not measured' : `${formatCount(m.current)}/day`;
  const before = m.baseline === null ? '' : ` (before launch ${formatCount(m.baseline)}/day)`;
  return `${m.name}: ${now}${before}`;
}

// ---- verdict -----------------------------------------------------------------------------

/**
 * The computed part of a recorded verdict in words: "Goal met: 72 against a target of 60" (the
 * value and target as the server computed them from the primary window when it closed).
 */
export function computedVerdictText(computed: Verdict['computed']): string {
  if (computed === null) return 'Not computed: the goal could not be measured.';
  const verdict = computed.met ? 'Goal met' : 'Goal missed';
  return `${verdict}: ${formatCount(computed.value)} against a target of ${formatCount(computed.target)}`;
}

/** The live figure shown on the form: always marked provisional (plan decision 8). */
export function provisionalText(goal: Pick<GoalProgress, 'current' | 'target'>): string {
  return goal.current === null
    ? 'Now: not measured (provisional)'
    : `Now: ${formatCount(goal.current)} of ${formatCount(goal.target)} (provisional)`;
}

export const COMPUTED_ON_CLOSE_NOTE = 'Computed from the primary window when you close.';

/** The spend and the result the cost per result is made of (plan decision 9). */
export type CostPerResult = { money: Money; reason: null } | { money: null; reason: string };

/**
 * Spend (the single total, in the company currency) divided by results, rounded to minor units,
 * when spend exists and the goal's current value is known and above zero. Otherwise it is not
 * sent, and the reason says why; it is never zero.
 */
export function costPerResult(
  total: SpendValue | undefined,
  current: number | null,
): CostPerResult {
  const spend = singleMoney(total);
  if (spend === undefined) return { money: null, reason: 'not computed: no spend entered' };
  if (current === null || current <= 0)
    return { money: null, reason: 'not computed: no results yet' };
  return {
    money: { amount_minor: Math.round(spend.amount_minor / current), currency: spend.currency },
    reason: null,
  };
}

/** How the closer treats the computed result: keep it, or set the goal to met or missed. */
export type ResultChoice = 'computed' | 'met' | 'missed';

export interface VerdictForm {
  decision: 'scale' | 'iterate' | 'stop' | null;
  learn: string;
  /** `computed` accepts the server's result; `met` and `missed` override it (or set it). */
  result: ResultChoice;
  /** The goal has a computed value, so the server can decide `met` without the closer. */
  computable: boolean;
  overrideReason: string;
  waiveReason: string;
  /** The windows still pending when the form is read. */
  pending: number;
  costPerResult: Money | null;
}

/**
 * The `NewVerdict` of a form, or the messages that stop it. `met` is sent only when the closer
 * chooses Goal met or Goal missed, always with the override and its reason (the server resolves
 * `met` from the body only then); a goal that could not be measured needs that choice.
 */
export function buildVerdict(
  form: VerdictForm,
): { ok: true; body: NewVerdict } | { ok: false; errors: string[] } {
  const errors: string[] = [];
  if (form.decision === null) errors.push('Pick a decision: scale, iterate or stop.');
  if (form.learn.trim() === '') errors.push('Write what you learned.');
  if (form.result === 'computed' && !form.computable)
    errors.push('The goal could not be measured. Choose Goal met or Goal missed.');
  if (form.result !== 'computed' && form.overrideReason.trim() === '')
    errors.push(
      form.computable
        ? 'Overriding the computed result needs a reason.'
        : 'Setting the result needs a reason.',
    );
  if (form.pending > 0 && form.waiveReason.trim() === '')
    errors.push(
      `${String(form.pending)} readout ${form.pending === 1 ? 'window is' : 'windows are'} still pending. Take ${form.pending === 1 ? 'it' : 'them'} or waive with a reason.`,
    );
  if (errors.length > 0 || form.decision === null) return { ok: false, errors };
  const body: NewVerdict = { decision: form.decision, learn: form.learn.trim() };
  if (form.result !== 'computed') {
    body.met = form.result === 'met';
    // The generated schema types `override.to` as a decision: it carries the form's decision.
    body.override = { to: form.decision, reason: form.overrideReason.trim() };
  }
  if (form.pending > 0) body.waive = { reason: form.waiveReason.trim() };
  if (form.costPerResult !== null) body.cost_per_result = form.costPerResult;
  return { ok: true, body };
}

/** The recorded override in words, judged by the stored result against the computed one. */
export function overrideText(v: Pick<Verdict, 'met' | 'computed' | 'override'>): string {
  if (!v.override) return '';
  const result = v.met ? 'Goal met' : 'Goal missed';
  const lead =
    v.computed === null
      ? 'Result set to'
      : v.computed.met === v.met
        ? 'Result confirmed as'
        : 'Overridden to';
  return `${lead} ${result}: ${v.override.reason}`;
}

// ---- after the verdict -------------------------------------------------------------------

/** The campaign can be closed now (the action list is the guide; the server stays the authority). */
export const canClose = (campaign: Pick<Campaign, 'allowed_actions'>): boolean =>
  campaign.allowed_actions.includes('close');

/**
 * Who may correct a closed campaign's verdict: the owner or an admin, as the server's
 * `allowed_actions` says. Separate from `canEdit`, which rejects closed campaigns.
 */
export function canCorrectVerdict(
  campaign: Pick<Campaign, 'status' | 'allowed_actions'>,
  viewer: Viewer,
): boolean {
  return (
    campaign.status === 'closed' &&
    viewer.role !== 'guest' &&
    campaign.allowed_actions.includes('correct_verdict')
  );
}

export type FollowUpDraft = {
  [K in 'name' | 'type' | 'owner' | 'channels' | 'audience']-?: NonNullable<CreateCampaign[K]>;
};

/**
 * The offer after a recorded decision of scale or iterate: the New campaign dialog prefilled
 * from this campaign. A stop (or no verdict) offers nothing.
 */
export function followUpDraft(
  campaign: Pick<
    Campaign,
    'status' | 'verdict' | 'name' | 'type' | 'owner' | 'channels' | 'audience'
  >,
): FollowUpDraft | null {
  const decision = campaign.verdict?.decision;
  if (campaign.status !== 'closed' || (decision !== 'scale' && decision !== 'iterate')) return null;
  return {
    name: `Follow-up: ${campaign.name}`,
    type: campaign.type,
    owner: campaign.owner.id,
    channels: [...campaign.channels],
    audience: campaign.audience,
  };
}
