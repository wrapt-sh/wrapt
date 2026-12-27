import { screen, waitFor, within, queries, type BoundFunctions } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { mockAb } from '@/mocks/ab';
import { commitChange } from '@/mocks/realtime';
import { open, setupAbWorld, startRealtime } from './harness';

setupAbWorld();

const pane = async (key: string, session?: { user: number }) => {
  await open(`/ab/${key}`, session);
  const el = await waitFor(() => {
    const found = document.querySelector<HTMLElement>(`[data-ab-detail="${key}"]`);
    if (!found) throw new Error('the detail pane is not there yet');
    return found;
  });
  return within(el);
};
const tile = (p: BoundFunctions<typeof queries>, name: string) => p.getByRole('group', { name });

describe(
  'A/B detail, running (DT10b B3, mockup expDetail, PRD-08 section 6)',
  { timeout: 20_000 },
  () => {
    it('draws the header with names: status, surface, dates, owner, title and the task', async () => {
      const p = await pane('AB-14');
      expect(p.getByText('AB-14')).toBeVisible();
      expect(p.getByText('Running')).toBeVisible();
      expect(p.getByText('Oct 6 → Oct 20')).toBeVisible();
      expect(await p.findByText('Maya Lind')).toBeVisible();
      expect(
        p.getByRole('heading', { level: 2, name: 'Pricing page: annual billing as the default' }),
      ).toBeVisible();
      expect(p.getByText('Proposed in')).toBeVisible();
      expect(p.getByText('Test annual billing as the pricing default')).toBeVisible();
    });

    it('shows no raw id anywhere in the pane', async () => {
      const p = await pane('AB-14');
      await p.findByRole('group', { name: 'Lift, B vs A' });
      expect(document.body.textContent).not.toMatch(/[0-9a-f]{8}-[0-9a-f]{4}-7/);
      expect(await p.findByText('Maya Lind')).toBeVisible();
    });

    it('has the health strip: progress, sample split, guardrails and the update date', async () => {
      const p = await pane('AB-14');
      await p.findByLabelText('Health');
      const strip = within(p.getByLabelText('Health'));
      expect(strip.getByText('67% of the plan, 7,200 per arm')).toBeVisible();
      expect(strip.getByText('As planned, p = 0.43')).toBeVisible();
      expect(strip.getByText('All clear')).toBeVisible();
      expect(strip.getByText('Oct 19')).toBeVisible();
    });

    it('shows "Lift, B vs A" with its 95% interval and Interim, and no "Chance B beats A"', async () => {
      const p = await pane('AB-14');
      const lift = within(await p.findByRole('group', { name: 'Lift, B vs A' }));
      expect(lift.getByText('+13.3%')).toBeVisible();
      expect(lift.getByText('95% interval −2% to +31%')).toBeVisible();
      const result = within(tile(p, 'Result'));
      expect(result.getByText('Interim')).toBeVisible();
      expect(result.getByText('No verdict until the plan is reached')).toBeVisible();
      expect(p.queryByText(/Chance B beats A/)).toBeNull();
      const sample = within(tile(p, 'Sample'));
      expect(sample.getByText('67%')).toBeVisible();
      expect(sample.getByText('9,602 of 14,400 planned')).toBeVisible();
    });

    it('draws the variants table with the interval bar of the treatment arm', async () => {
      const p = await pane('AB-14');
      const table = within(await p.findByRole('table', { name: 'Variants' }));
      const rows = table.getAllByRole('row').slice(1);
      expect(
        rows.map((r) =>
          within(r)
            .getAllByRole('cell')
            .map((c) => c.textContent),
        ),
      ).toEqual([
        ['A Monthly default (control)', '4,812', '4.07%', 'Control'],
        ['B Annual default', '4,790', '4.61%', ''],
      ]);
      expect(
        within(rows[1] as HTMLElement).getByTitle('95% interval −2.0% to +31.0%'),
      ).toBeVisible();
      expect(table.getByRole('columnheader', { name: /Lift vs A/ })).toBeVisible();
    });

    it('draws the cumulative chart from the exposure series', async () => {
      const p = await pane('AB-14');
      expect(await p.findByRole('region', { name: 'Cumulative exposed units' })).toBeVisible();
    });

    it('lists the guardrails with their read', async () => {
      const p = await pane('AB-14');
      const table = within(await p.findByRole('table', { name: 'Guardrails' }));
      expect(table.getByText('Downgrade requests')).toBeVisible();
      expect(table.getByText('Refunds within 14 days')).toBeVisible();
      expect(table.getAllByText('No change')).toHaveLength(2);
    });

    it('keeps the revenue panel and says "Requires revenue access" to a member', async () => {
      const p = await pane('AB-14', { user: 1 });
      const panel = within(await p.findByRole('region', { name: 'Revenue from this test' }));
      expect(panel.getByText('Requires revenue access.')).toBeVisible();
    });

    it('says revenue is not available yet to someone with revenue access', async () => {
      const p = await pane('AB-14');
      const panel = within(await p.findByRole('region', { name: 'Revenue from this test' }));
      expect(panel.getByText(/Revenue per variant is not available yet/)).toBeVisible();
    });

    it('has the decision box with Ship variant, Roll back, Iterate and Extend / re-plan', async () => {
      const p = await pane('AB-14');
      await p.findByRole('group', { name: 'Lift, B vs A' });
      for (const name of ['Ship variant…', 'Roll back', 'Iterate', 'Extend / re-plan']) {
        expect(p.getByRole('button', { name })).toBeEnabled();
      }
      expect(p.getByText(/Due Oct 20, 2026/)).toBeVisible();
      expect(p.getByText(/Not decision-grade yet: deciding now asks for a reason/)).toBeVisible();
    });

    it('shows the hypothesis, metrics and split, and what links to the test', async () => {
      const p = await pane('AB-14');
      const hyp = within(await p.findByRole('region', { name: 'Hypothesis' }));
      expect(hyp.getByText(/If \/pricing shows annual billing first/)).toBeVisible();
      expect(hyp.getByText('Checkout started per pricing visitor')).toBeVisible();
      expect(hyp.getByText('Downgrade requests · Refunds within 14 days')).toBeVisible();
      expect(
        hyp.getByText(/50 \/ 50 · A: Monthly default \(control\) · B: Annual default/),
      ).toBeVisible();
      const linked = within(p.getByRole('region', { name: 'Linked' }));
      expect(linked.getByText('M-41')).toBeVisible();
      expect(linked.getByText('N-2')).toBeVisible();
    });

    it('shows the sample ratio mismatch banner and a bad health tone', async () => {
      const p = await pane('AB-13');
      expect(await p.findByRole('alert')).toHaveTextContent(/Sample ratio mismatch/);
      expect(document.querySelector('[data-health="srm"]')).toHaveAttribute('data-tone', 'bad');
      expect(p.getByText(/No results yet/)).toBeVisible();
    });

    it('says so when the results cannot be read', async () => {
      mockAb.failing = ['/api/v1/ab/{key}/results'];
      const p = await pane('AB-14');
      expect(await p.findByText('The results could not be loaded.')).toBeVisible();
    });
  },
);

describe('A/B detail, decided and past', { timeout: 20_000 }, () => {
  it('keeps the full decision when the registry rows (decision: outcome string) merge in', async () => {
    await open('/ab/AB-12?tab=past');
    const el = await waitFor(() => {
      const found = document.querySelector<HTMLElement>('[data-ab-detail="AB-12"]');
      if (!found) throw new Error('the detail pane is not there yet');
      return found;
    });
    expect(await within(el).findByText('Shipped variant B')).toBeVisible();
    expect(within(el).getByText(/Decision-grade gain with no guardrail movement/)).toBeVisible();
  });

  it('keeps a completed plan Decision-grade with its verdict when a later snapshot is the newest', async () => {
    // The real endpoint's later look: decision_grade false, no comparison verdict, the post-grade
    // label and the frozen verdict repeated in stats.primary.verdict.
    const fx = mockAb.fixtures.find((f) => f.experiment.key === 'AB-14');
    const base = fx?.results.snapshots[0];
    if (!fx || !base) throw new Error('fixture AB-14 missing');
    const primary = base.stats.metrics.find((m) => m.role === 'primary');
    if (!primary || !base.stats.primary) throw new Error('fixture has no primary');
    fx.results.snapshots = [
      {
        ...base,
        decision_grade: false,
        stats: {
          ...base.stats,
          label: 'After the decision-grade result',
          metrics: base.stats.metrics.map((m) =>
            m === primary
              ? { ...m, comparisons: m.comparisons.map((c) => ({ ...c, verdict: null })) }
              : m,
          ),
          primary: { ...base.stats.primary, verdict: 'significant_positive' },
        },
      },
    ];
    const p = await pane('AB-14');
    const result = within(await p.findByRole('group', { name: 'Result' }));
    expect(result.getByText('Decision-grade')).toBeVisible();
    expect(result.getByText('Significant gain')).toBeVisible();
    expect(result.queryByText('Interim')).toBeNull();
  });

  it('shows insufficient data, not "All clear" or "No change", for a guardrail that could not be judged', async () => {
    const fx = mockAb.fixtures.find((f) => f.experiment.key === 'AB-14');
    if (!fx) throw new Error('fixture AB-14 missing');
    for (const snap of fx.results.snapshots)
      for (const m of snap.stats.metrics)
        if (m.role === 'guardrail')
          m.comparisons = m.comparisons.map((c) => ({
            ...c,
            guardrail: null,
            status: 'insufficient_data',
          }));
    const p = await pane('AB-14');
    const table = within(await p.findByRole('table', { name: 'Guardrails' }));
    expect(table.getAllByText('Insufficient data').length).toBe(2);
    expect(table.queryByText('No change')).toBeNull();
    expect(within(p.getByLabelText('Health')).queryByText('All clear')).toBeNull();
  });

  it('shows a mean metric as a number under "Mean per unit", not as a percentage', async () => {
    const fx = mockAb.fixtures.find((f) => f.experiment.key === 'AB-14');
    if (!fx) throw new Error('fixture AB-14 missing');
    const first = fx.results.snapshots[0];
    const primary = first?.stats.metrics.find((m) => m.role === 'primary');
    if (!primary) throw new Error('fixture has no primary');
    fx.experiment.metrics = fx.experiment.metrics.map((m) =>
      m.name === primary.metric ? { ...m, metric_type: 'mean' } : m,
    );
    primary.arms = primary.arms.map((a, i) => ({ ...a, mean: i === 0 ? 5 : 5.5 }));
    const p = await pane('AB-14');
    const table = within(await p.findByRole('table', { name: 'Variants' }));
    expect(table.getByRole('columnheader', { name: 'Mean per unit' })).toBeVisible();
    expect(table.getByText('5')).toBeVisible();
    expect(table.getByText('5.5')).toBeVisible();
    expect(table.queryByText(/%$/)).toBeNull();
  });

  it('keeps percentages for a conversion metric under "Rate"', async () => {
    const p = await pane('AB-14');
    const table = within(await p.findByRole('table', { name: 'Variants' }));
    expect(table.getByRole('columnheader', { name: 'Rate' })).toBeVisible();
  });

  it('shows a decided test: Decision-grade result, what was decided, by whom and why', async () => {
    const p = await pane('AB-12');
    expect(await p.findByText('Shipped B')).toBeVisible();
    const result = within(await p.findByRole('group', { name: 'Result' }));
    expect(result.getByText('Decision-grade')).toBeVisible();
    expect(result.getByText('Significant gain')).toBeVisible();
    expect(p.getByText('Shipped variant B')).toBeVisible();
    expect((await p.findAllByText('Maya Lind')).length).toBeGreaterThan(0);
    expect(p.getByText(/Decision-grade gain with no guardrail movement/)).toBeVisible();
    expect(p.queryByRole('button', { name: 'Roll back' })).toBeNull();
    expect(p.queryByRole('button', { name: 'Extend / re-plan' })).toBeNull();
  });

  it('shows a rollback as rolled back to control', async () => {
    const p = await pane('AB-11');
    expect(await p.findByText('Rolled back to control')).toBeVisible();
  });

  it('offers a decision on a stopped test that has none, but not Extend / re-plan', async () => {
    const p = await pane('AB-10');
    expect(await p.findByRole('button', { name: 'Ship variant…' })).toBeEnabled();
    expect(p.queryByRole('button', { name: 'Extend / re-plan' })).toBeNull();
  });
});

describe('A/B detail, drafts (checklist first)', { timeout: 20_000 }, () => {
  it('asks "Ready to launch?" with the checklist and a disabled Launch test', async () => {
    const p = await pane('AB-15');
    expect(await p.findByText('Ready to launch?')).toBeVisible();
    const items = within(await p.findByRole('list', { name: 'Launch checklist' })).getAllByRole(
      'listitem',
    );
    expect(items.map((i) => [i.textContent, i.getAttribute('data-state')])).toEqual([
      ['Hypothesis written', 'done'],
      ['Primary metric and guardrail chosen', 'done'],
      ['Sample size and end date plannedUse the power calculator.', 'missing'],
      ['Waits until AB-13 concludes on Oct 28', 'warning'],
    ]);
    expect(p.getByRole('button', { name: 'Launch test' })).toBeDisabled();
    expect(p.getByText('Launch opens when the checklist is complete.')).toBeVisible();
    expect(p.queryByRole('group', { name: /^Lift/ })).toBeNull();
    expect(p.getByText('Draft')).toBeVisible();
  });

  it('puts the hypothesis before the checklist (mockup order)', async () => {
    const p = await pane('AB-15');
    const ready = await p.findByText('Ready to launch?');
    const hyp = p.getByRole('region', { name: 'Hypothesis' });
    expect(hyp.compareDocumentPosition(ready) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('keeps Launch test disabled while nothing can launch it, even with a complete checklist', async () => {
    const p = await pane('AB-16');
    expect(await p.findByText('The checklist is complete.')).toBeVisible();
    expect(p.getByText('In review')).toBeVisible();
    expect(p.getByRole('button', { name: 'Launch test' })).toBeDisabled();
  });
});

describe('A/B detail, missing', { timeout: 20_000 }, () => {
  it('says the test does not exist or cannot be seen', async () => {
    await open('/ab/AB-99');
    expect(
      await screen.findByText('This test does not exist, or you cannot see it.'),
    ).toBeVisible();
  });
});

describe('A/B detail, live results', { timeout: 20_000 }, () => {
  it('shows a new snapshot and an SRM alert when result and alert events arrive', async () => {
    const fx = mockAb.fixtures.find((f) => f.experiment.key === 'AB-14');
    if (!fx) throw new Error('fixture AB-14 missing');
    startRealtime();
    const p = await pane('AB-14');
    expect(await p.findByText('Interim')).toBeVisible();
    expect(p.queryByText(/the arms are not splitting as planned/)).toBeNull();

    // The server writes a decision-grade snapshot and opens an SRM alert; the experiment's
    // version does not move.
    const base = fx.results.snapshots[0];
    if (!base) throw new Error('no snapshot');
    fx.results.snapshots = [{ ...base, decision_grade: true, kind: 'decision_grade' }];
    fx.results.alerts = [
      { id: fx.results.alerts[0]?.id ?? base.id, kind: 'srm', opened_at: base.computed_at },
    ];
    await waitFor(() => {
      commitChange(['entity:AB-14'], {
        ref: 'AB-14',
        event_type: 'ab.result.refreshed',
        op: 'updated',
      });
      commitChange(['entity:AB-14'], {
        ref: 'AB-14',
        event_type: 'ab.alert.opened',
        op: 'updated',
      });
      expect(p.getByText('Decision-grade')).toBeVisible();
    });
    expect(await p.findByText(/the arms are not splitting as planned/)).toBeVisible();
  });
});
