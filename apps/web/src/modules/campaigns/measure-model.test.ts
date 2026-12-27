import { describe, expect, it } from 'vitest';
import {
  buildVerdict,
  canClose,
  canCorrectVerdict,
  canTakeWindow,
  canWaiveWindow,
  computedVerdictText,
  costCell,
  costPerResult,
  coverageLabel,
  expectedTodayText,
  followUpDraft,
  forecastText,
  formatCount,
  formatPercent,
  funnelRows,
  goalValue,
  moneyText,
  overrideText,
  NO_CONSENT_TEXT,
  pacingChartModel,
  pacingWords,
  pendingWindows,
  pipelinePerSpendText,
  progressRatio,
  provisionalText,
  reasonWords,
  unmeasuredCopy,
  windowLabel,
  windowStateLabel,
  windowTiming,
  type VerdictForm,
} from './measure-model';
import type { FunnelStage, GoalProgress, Pacing, ReadoutWindow, Verdict } from './types';

const usd = (dollars: number) => ({ amount_minor: dollars * 100, currency: 'USD' });
const eur = (euros: number) => ({ amount_minor: euros * 100, currency: 'EUR' });

const pacing = (over: Partial<Pacing> = {}): Pacing => ({
  label: 'on_pace',
  expected_today: 24,
  current: 25,
  ratio: 1.04,
  forecast: 72,
  forecast_label: 'projection',
  thresholds: { ahead_pct: 110, behind_pct: 90 },
  curve: 'linear',
  paused_days: 0,
  ...over,
});

const goal = (over: Partial<GoalProgress> = {}): GoalProgress => ({
  metric_key: 'MET-4',
  metric_name: 'Signups, qualified',
  metric_version: 3,
  model: 'first',
  target: 60,
  direction: 'up',
  due_date: '2026-12-18',
  window_days: 90,
  lookback_days: 90,
  current: 25,
  state: 'measured',
  unmeasured_reason: null,
  label: null,
  ...over,
});

const stage = (key: FunnelStage['key'], over: Partial<FunnelStage> = {}): FunnelStage => ({
  key,
  count: null,
  amount: null,
  cost_per: null,
  cost_reason: null,
  available: true,
  unavailable_reason: null,
  ...over,
});

describe('pacing words (the four labels)', () => {
  it('names each label', () => {
    expect(pacingWords('ahead')).toBe('Ahead');
    expect(pacingWords('on_pace')).toBe('On pace');
    expect(pacingWords('behind')).toBe('Behind');
    expect(pacingWords('no_data')).toBe('No data yet');
  });

  it('shows the expected value and labels the forecast as a projection', () => {
    expect(expectedTodayText(pacing())).toBe('Expected by today 24');
    expect(forecastText(pacing(), '2026-12-18')).toBe('Projection: 72 by Dec 18');
    expect(forecastText(pacing({ forecast: null }), '2026-12-18')).toBeUndefined();
  });

  it('keeps the meter between zero and one', () => {
    expect(progressRatio({ current: 30, target: 60 })).toBe(0.5);
    expect(progressRatio({ current: 90, target: 60 })).toBe(1);
    expect(progressRatio({ current: null, target: 60 })).toBe(0);
    expect(progressRatio({ current: 5, target: 0 })).toBe(0);
  });
});

describe('numbers and money', () => {
  it('formats counts with one decimal at most', () => {
    expect(formatCount(1250)).toBe('1,250');
    expect(formatCount(57.54)).toBe('57.5');
    expect(formatPercent(0.125)).toBe('12.5%');
  });

  it('shows the single figure in its own currency, never a sum or a breakdown', () => {
    expect(moneyText(usd(420))).toBe('$420');
    expect(moneyText(eur(80))).toBe('€80');
    expect(moneyText([eur(80)])).toBe('€80');
    expect(moneyText([])).toBe('–');
    expect(moneyText(null)).toBe('–');
  });

  it('turns a code into words', () => {
    expect(reasonWords('no_consent')).toBe('No consent');
    expect(reasonWords('')).toBe('');
  });
});

describe('unmeasured goals say why and never show a number', () => {
  it('explains not_launched and unavailable, and others as words', () => {
    expect(unmeasuredCopy('not_launched')).toBe('Not measured yet: the campaign has not launched.');
    expect(unmeasuredCopy('unavailable')).toBe(
      'Not measured: the analytics read is unavailable right now.',
    );
    expect(unmeasuredCopy('metric_retired')).toBe('Not measured: metric retired.');
    expect(unmeasuredCopy(null)).toBe('Not measured.');
  });

  it('reads the value of a measured goal and the reason of an unmeasured one', () => {
    expect(goalValue(goal())).toEqual({ measured: true, current: '25' });
    expect(
      goalValue(goal({ state: 'unmeasured', current: null, unmeasured_reason: 'not_launched' })),
    ).toEqual({ measured: false, reason: 'Not measured yet: the campaign has not launched.' });
    // A measured state without a value is not shown as a number either.
    expect(goalValue(goal({ current: null }))).toMatchObject({ measured: false });
  });

  it('shows the coverage label as sent and the no-consent words', () => {
    expect(coverageLabel('coverage unknown')).toBe('coverage unknown');
    expect(coverageLabel(null)).toBeUndefined();
    expect(NO_CONSENT_TEXT).toBe('unknown – no consent');
  });
});

describe('funnel rows', () => {
  const stages: FunnelStage[] = [
    stage('spend', { amount: [usd(420)] }),
    stage('reach', { count: 12000 }),
    stage('engagement', { count: 600, cost_per: { amount_minor: 70, currency: 'USD' } }),
    stage('leads', { count: 60, cost_per: usd(7) }),
    stage('qualified', { count: 12, cost_per: usd(35) }),
    stage('pipeline', { amount: [usd(30000)] }),
    stage('won', { count: 3, amount: [usd(9000)] }),
  ];

  it('gives count, conversion from the stage before, and cost each', () => {
    const rows = funnelRows({ stages });
    const by = Object.fromEntries(rows.map((r) => [r.key, r]));
    expect(by['spend']?.value).toBe('$420');
    expect(by['reach']?.value).toBe('12,000');
    expect(by['reach']?.conversion).toBe('');
    expect(by['engagement']?.conversion).toBe('5%');
    expect(by['leads']?.conversion).toBe('10%');
    expect(by['qualified']?.conversion).toBe('20%');
    expect(by['won']?.conversion).toBe('25%');
    expect(by['engagement']?.cost).toBe('$0.70');
    expect(by['leads']?.cost).toBe('$7');
    expect(by['pipeline']?.value).toBe('$30,000');
    expect(by['won']?.value).toBe('3 · $9,000');
    expect(by['reach']?.bar).toBe(100);
    expect(by['spend']?.bar).toBe(0);
  });

  it('says "no spend entered" for spend and the cost, never zero', () => {
    const rows = funnelRows({
      stages: [
        stage('spend', { amount: [] }),
        stage('reach', { count: 100 }),
        stage('engagement', { count: 10, cost_reason: 'no_spend' }),
      ],
    });
    expect(rows[0]?.value).toBe('no spend entered');
    expect(rows[2]?.cost).toBe('no spend entered');
    expect(rows[2]?.value).not.toBe('0');
  });

  it('explains a cost that cannot be made and an unavailable stage', () => {
    expect(costCell({ cost_per: null, cost_reason: 'no_results' })).toBe('no results yet');
    expect(costCell({ cost_per: null, cost_reason: null })).toBe('');
    const rows = funnelRows({
      stages: [stage('reach', { available: false, unavailable_reason: 'no_web_data' })],
    });
    expect(rows[0]).toMatchObject({ value: 'No web data', unavailable: 'No web data', cost: '' });
  });

  it('shows won as counts only when the revenue is hidden', () => {
    const rows = funnelRows({
      stages: [stage('qualified', { count: 4 }), stage('won', { count: 2, amount: null })],
    });
    expect(rows[1]?.value).toBe('2');
    expect(rows[1]?.conversion).toBe('50%');
  });

  it('writes pipeline per spend and gives the reason when there is none', () => {
    expect(pipelinePerSpendText({ ratio: 3.24, reason: null })).toBe('Pipeline per spend: 3.2x');
    expect(pipelinePerSpendText({ ratio: null, reason: 'no_spend' })).toBe(
      'Pipeline per spend: no spend entered',
    );
    expect(pipelinePerSpendText({ ratio: null, reason: 'other' })).toBe(
      'Pipeline per spend: not available',
    );
  });
});

describe('the pacing chart draws only what the API states', () => {
  const base = {
    launchedAt: '2026-10-20T08:00:00Z',
    asOf: '2026-11-02T10:00:00Z',
    goal: { target: 60, due_date: '2026-12-18', current: 25 },
  };

  it('draws target, expected, current and the projection on an axis from launch to due', () => {
    const model = pacingChartModel({ ...base, pacing: pacing() });
    expect(model).toMatchObject({ from: '2026-10-20', to: '2026-12-18', today: '2026-11-02' });
    expect(model?.points).toEqual([
      { kind: 'target', date: '2026-12-18', value: 60, label: 'Target' },
      { kind: 'expected', date: '2026-11-02', value: 24, label: 'Expected today' },
      { kind: 'current', date: '2026-11-02', value: 25, label: 'Current' },
      { kind: 'projection', date: '2026-12-18', value: 72, label: 'Projection' },
    ]);
    expect(model?.max).toBe(72);
  });

  it('starts the axis at the delayed launch, not the planned start', () => {
    const model = pacingChartModel({
      ...base,
      launchedAt: '2026-10-27T09:30:00Z',
      pacing: pacing(),
    });
    expect(model?.from).toBe('2026-10-27');
  });

  it('draws the straight expected line for a linear curve with no paused days only', () => {
    expect(pacingChartModel({ ...base, pacing: pacing() })?.expectedLine).toEqual({
      from: { date: '2026-10-20', value: 0 },
      to: { date: '2026-12-18', value: 60 },
    });
  });

  it('draws no line after a pause (paused days are left out of the curve)', () => {
    expect(
      pacingChartModel({ ...base, pacing: pacing({ paused_days: 3 }) })?.expectedLine,
    ).toBeNull();
  });

  it('draws no line for a weekly curve', () => {
    expect(
      pacingChartModel({ ...base, pacing: pacing({ curve: 'weekly' }) })?.expectedLine,
    ).toBeNull();
  });

  it('leaves out the projection when the API sent none, and draws nothing before launch', () => {
    const model = pacingChartModel({ ...base, pacing: pacing({ forecast: null }) });
    expect(model?.points.map((p) => p.kind)).toEqual(['target', 'expected', 'current']);
    expect(pacingChartModel({ ...base, launchedAt: null, pacing: pacing() })).toBeNull();
    expect(pacingChartModel({ ...base, pacing: null })).toBeNull();
  });
});

describe('readout windows', () => {
  const window = (over: Partial<ReadoutWindow> = {}): ReadoutWindow => ({
    key: 'launch_30',
    base: 'launch',
    days: 30,
    due_date: '2026-11-12',
    state: 'scheduled',
    readout_id: null,
    taken_at: null,
    waiver: null,
    numbers: null,
    draft_verdict: null,
    data_through: null,
    ...over,
  });

  it('labels a window by its base and days', () => {
    expect(windowLabel({ base: 'launch', days: 30 })).toBe('Launch + 30');
    expect(windowLabel({ base: 'stop', days: 90 })).toBe('Stop + 90');
    expect(windowLabel({ base: 'completion', days: 30 })).toBe('Completion + 30');
  });

  it('names the four states', () => {
    expect(windowStateLabel('scheduled')).toBe('Scheduled');
    expect(windowStateLabel('ready')).toBe('Ready to write');
    expect(windowStateLabel('taken')).toBe('Done');
    expect(windowStateLabel('waived')).toBe('Waived');
  });

  it('takes only a ready window and waives any open one', () => {
    expect(canTakeWindow({ state: 'ready' })).toBe(true);
    expect(canTakeWindow({ state: 'scheduled' })).toBe(false);
    expect(canTakeWindow({ state: 'taken' })).toBe(false);
    expect(canWaiveWindow({ state: 'scheduled' })).toBe(true);
    expect(canWaiveWindow({ state: 'ready' })).toBe(true);
    expect(canWaiveWindow({ state: 'waived' })).toBe(false);
    expect(
      pendingWindows([
        window({ state: 'taken' }),
        window({ key: 'launch_90', state: 'scheduled' }),
        window({ key: 'stop_30', state: 'ready' }),
        window({ key: 'stop_90', state: 'waived' }),
      ]).map((w) => w.key),
    ).toEqual(['launch_90', 'stop_30']);
  });

  it('says when a scheduled window is ready and the date of the others', () => {
    expect(windowTiming(window(), '2026-11-02')).toBe('in 10 days');
    expect(windowTiming(window({ due_date: '2026-11-03' }), '2026-11-02')).toBe('in 1 day');
    expect(windowTiming(window({ state: 'ready' }), '2026-11-12')).toBe('Nov 12');
  });
});

describe('the verdict', () => {
  it('writes the computed result in words, and the provisional figure as provisional', () => {
    expect(
      computedVerdictText({
        met: true,
        value: 72,
        target: 60,
        direction: 'up',
        model: 'first',
        metric_version: 3,
        data_through: null,
      }),
    ).toBe('Goal met: 72 against a target of 60');
    expect(
      computedVerdictText({
        met: false,
        value: 41,
        target: 60,
        direction: 'up',
        model: 'first',
        metric_version: 3,
        data_through: null,
      }),
    ).toBe('Goal missed: 41 against a target of 60');
    expect(computedVerdictText(null)).toContain('could not be measured');
    expect(provisionalText({ current: 25, target: 60 })).toBe('Now: 25 of 60 (provisional)');
    expect(provisionalText({ current: null, target: 60 })).toBe('Now: not measured (provisional)');
  });

  describe('cost per result', () => {
    it('divides one currency of spend by the results, rounded to minor units', () => {
      expect(costPerResult(usd(420), 60)).toEqual({
        money: { amount_minor: 700, currency: 'USD' },
        reason: null,
      });
      expect(costPerResult(eur(420), 60)).toEqual({
        money: { amount_minor: 700, currency: 'EUR' },
        reason: null,
      });
      expect(costPerResult([{ amount_minor: 1000, currency: 'USD' }], 3).money).toEqual({
        amount_minor: 333,
        currency: 'USD',
      });
    });

    it('is not computed without spend or without results, never zero', () => {
      expect(costPerResult([], 10)).toEqual({
        money: null,
        reason: 'not computed: no spend entered',
      });
      expect(costPerResult(null, 10).money).toBeNull();
      expect(costPerResult(usd(10), 0).reason).toContain('no results');
      expect(costPerResult(usd(10), null).money).toBeNull();
    });
  });

  describe('the form', () => {
    const form = (over: Partial<VerdictForm> = {}): VerdictForm => ({
      decision: 'scale',
      learn: '  Customer-problem posts convert  ',
      result: 'computed',
      computable: true,
      overrideReason: '',
      waiveReason: '',
      pending: 0,
      costPerResult: null,
      ...over,
    });

    it('omits met, so the server uses the computed value', () => {
      const result = buildVerdict(form());
      expect(result).toEqual({
        ok: true,
        body: { decision: 'scale', learn: 'Customer-problem posts convert' },
      });
      if (result.ok) expect(result.body).not.toHaveProperty('met');
    });

    it('sends met with the override and its reason when the closer sets the result', () => {
      const missing = buildVerdict(form({ result: 'missed' }));
      expect(missing).toMatchObject({
        ok: false,
        errors: ['Overriding the computed result needs a reason.'],
      });
      expect(buildVerdict(form({ result: 'missed', overrideReason: ' Budget cut ' }))).toEqual({
        ok: true,
        body: {
          decision: 'scale',
          learn: 'Customer-problem posts convert',
          met: false,
          override: { to: 'scale', reason: 'Budget cut' },
        },
      });
      expect(buildVerdict(form({ result: 'met', overrideReason: 'Late wins' }))).toMatchObject({
        ok: true,
        body: { met: true, override: { reason: 'Late wins' } },
      });
    });

    it('needs an explicit result when the goal could not be measured', () => {
      const blocked = buildVerdict(form({ computable: false }));
      expect(blocked).toEqual({
        ok: false,
        errors: ['The goal could not be measured. Choose Goal met or Goal missed.'],
      });
      expect(buildVerdict(form({ computable: false, result: 'met' }))).toMatchObject({
        ok: false,
        errors: ['Setting the result needs a reason.'],
      });
      expect(
        buildVerdict(form({ computable: false, result: 'met', overrideReason: 'Counted by hand' })),
      ).toMatchObject({ ok: true, body: { met: true } });
    });

    it('needs a waive reason while windows are pending and sends it', () => {
      const blocked = buildVerdict(form({ pending: 2 }));
      expect(blocked).toMatchObject({ ok: false });
      if (!blocked.ok) expect(blocked.errors.join(' ')).toContain('2 readout windows are');
      expect(buildVerdict(form({ pending: 1 }))).toMatchObject({ ok: false });
      expect(buildVerdict(form({ pending: 2, waiveReason: 'Met by a wide margin' }))).toMatchObject(
        { ok: true, body: { waive: { reason: 'Met by a wide margin' } } },
      );
    });

    it('needs a decision and a learning, and carries the cost per result when there is one', () => {
      expect(buildVerdict(form({ decision: null, learn: ' ' }))).toMatchObject({
        ok: false,
        errors: expect.arrayContaining([
          'Pick a decision: scale, iterate or stop.',
          'Write what you learned.',
        ]) as string[],
      });
      expect(buildVerdict(form({ costPerResult: usd(7) }))).toMatchObject({
        ok: true,
        body: { cost_per_result: usd(7) },
      });
    });
  });
});

describe('after the verdict', () => {
  const closed = (over: object = {}) => ({
    status: 'closed' as const,
    allowed_actions: ['correct_verdict' as const],
    name: 'Launch email',
    type: 'launch' as const,
    owner: { id: 'u-1', name: 'Maya Chen', handle: '@mchen' },
    channels: ['Email', 'Changelog'],
    audience: 'Existing workspaces',
    verdict: { decision: 'scale' as const },
    ...over,
  });

  it('lets the owner or an admin correct a closed campaign, as the action list says', () => {
    expect(canCorrectVerdict(closed(), { id: 'u-1', role: 'member' })).toBe(true);
    expect(canCorrectVerdict(closed({ allowed_actions: [] }), { id: 'u-2', role: 'member' })).toBe(
      false,
    );
    expect(canCorrectVerdict(closed(), { id: 'u-3', role: 'guest' })).toBe(false);
    expect(canCorrectVerdict(closed({ status: 'measuring' }), { id: 'u-1', role: 'admin' })).toBe(
      false,
    );
  });

  it('knows when the campaign can be closed', () => {
    expect(canClose({ allowed_actions: ['close'] })).toBe(true);
    expect(canClose({ allowed_actions: ['measure'] })).toBe(false);
  });

  it('offers a follow-up draft for scale and iterate only', () => {
    expect(followUpDraft(closed() as never)).toEqual({
      name: 'Follow-up: Launch email',
      type: 'launch',
      owner: 'u-1',
      channels: ['Email', 'Changelog'],
      audience: 'Existing workspaces',
    });
    expect(followUpDraft(closed({ verdict: { decision: 'iterate' } }) as never)).not.toBeNull();
    expect(followUpDraft(closed({ verdict: { decision: 'stop' } }) as never)).toBeNull();
    expect(followUpDraft(closed({ verdict: null }) as never)).toBeNull();
    expect(followUpDraft(closed({ status: 'measuring' }) as never)).toBeNull();
  });
});

describe('overrideText', () => {
  const computed = (met: boolean) =>
    ({ met, value: 52, target: 60 }) as unknown as Verdict['computed'];
  const override = { to: 'scale' as const, reason: 'Late conversions' };

  it('judges the stored result against the computed one', () => {
    expect(overrideText({ met: true, computed: computed(false), override })).toBe(
      'Overridden to Goal met: Late conversions',
    );
    expect(overrideText({ met: false, computed: null, override })).toBe(
      'Result set to Goal missed: Late conversions',
    );
    expect(overrideText({ met: true, computed: computed(true), override })).toBe(
      'Result confirmed as Goal met: Late conversions',
    );
    expect(overrideText({ met: true, computed: computed(true), override: null })).toBe('');
  });
});
