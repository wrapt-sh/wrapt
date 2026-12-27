import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockAb } from '@/mocks/ab';
import { open, server, setupAbWorld } from './harness';

setupAbWorld();

const newDialog = async () => screen.findByRole('dialog', { name: 'New A/B test' });
const writes = (path: string) => mockAb.writes.filter((w) => w.path === path);

describe('New A/B test modal (DT10b B4, mockup modal exp)', { timeout: 20_000 }, () => {
  it('says a test starts from an A/B test task, and links to a new one, when there is none', async () => {
    server.use(
      http.get('/api/v1/tasks', () =>
        HttpResponse.json({ items: [], next_cursor: null, has_more: false }),
      ),
    );
    await open('/ab?new=1');
    const dialog = within(await newDialog());
    expect(await dialog.findByText(/There is no open A\/B test task yet/)).toBeVisible();
    expect(dialog.getByRole('link', { name: 'New A/B test task' })).toHaveAttribute(
      'href',
      expect.stringMatching(/^\/tasks\?.*type=ab/),
    );
  });

  it('asks for the origin task and sends nothing without one', async () => {
    const user = userEvent.setup();
    await open('/ab?new=1');
    const dialog = within(await newDialog());
    await user.type(dialog.getByLabelText('Name'), 'Trial banner');
    await user.click(dialog.getByRole('button', { name: 'Create draft' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      'Pick the task where this test was proposed. Every test needs one.',
    );
    expect(writes('/api/v1/ab')).toHaveLength(0);
  });

  it('creates another experiment from a task that already has one (ABT-FR-08)', async () => {
    const user = userEvent.setup();
    // T-2 is a task of type A/B that already has an experiment.
    const used = mockAb.fixtures[0];
    if (!used) throw new Error('fixtures missing');
    used.experiment.origin_task = { key: 'T-2', title: 'Used task', status: 'To do' };
    const { router } = await open('/ab?new=1');
    const dialog = within(await newDialog());
    const key = 'T-2';
    await dialog.findByRole('option', { name: new RegExp(`^${key} `) });
    await user.selectOptions(dialog.getByLabelText('Proposed in task'), key);
    await user.type(dialog.getByLabelText('Name'), 'A second take');
    await user.click(dialog.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/ab/AB-17');
    });
    expect(writes('/api/v1/ab')[0]?.body).toMatchObject({ origin_task: key });
    expect(
      mockAb.fixtures.filter((f) => f.experiment.origin_task.key === key).length,
    ).toBeGreaterThan(1);
  });

  it('creates a draft from the task, then shows it on the Drafts tab', async () => {
    const user = userEvent.setup();
    const { router } = await open('/ab?new=1');
    const dialog = within(await newDialog());
    await dialog.findByRole('option', { name: /^T-2 / });
    await user.selectOptions(dialog.getByLabelText('Proposed in task'), 'T-2');
    await user.type(dialog.getByLabelText('Name'), 'Onboarding checklist first');
    await user.type(
      dialog.getByLabelText('Hypothesis'),
      'If the checklist comes first then more teams finish setup because it is clearer',
    );
    await user.click(dialog.getByRole('button', { name: 'Create draft' }));

    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/ab/AB-17');
    });
    expect(router.state.location.search).toMatchObject({ tab: 'drafts' });
    const sent = writes('/api/v1/ab')[0]?.body as Record<string, unknown>;
    expect(sent).toMatchObject({
      origin_task: 'T-2',
      title: 'Onboarding checklist first',
      surface: 'web',
    });
    const tabs = within(await screen.findByRole('navigation', { name: 'A/B test tabs' }));
    expect(await tabs.findByRole('button', { name: /^Drafts/ })).toHaveAttribute(
      'aria-current',
      'page',
    );
    const pane = await waitFor(() => {
      const el = document.querySelector<HTMLElement>('[data-ab-detail="AB-17"]');
      if (!el) throw new Error('the new draft is not open yet');
      return el;
    });
    expect(within(pane).getByText('Draft')).toBeVisible();
    expect(
      screen.queryAllByRole('dialog').filter((d) => d.dataset['slot'] !== 'toast'),
    ).toHaveLength(0);
  });

  it('preselects the task it was opened from (?task=)', async () => {
    await open('/ab?new=1&task=T-2');
    const dialog = within(await newDialog());
    await dialog.findByRole('option', { name: /^T-2 / });
    await waitFor(() => {
      expect(dialog.getByLabelText('Proposed in task')).toHaveValue('T-2');
    });
  });

  it('offers only tasks of type A/B, also those that already have a test', async () => {
    await open('/ab?new=1');
    const dialog = within(await newDialog());
    await dialog.findByRole('option', { name: /^T-2 / });
    const options = dialog.getAllByRole('option').map((o) => o.textContent);
    expect(options.some((o) => o.includes('T-218'))).toBe(false);
  });

  it('takes a catalog metric, or free text, which means entering the results by hand', async () => {
    const user = userEvent.setup();
    await open('/ab?new=1');
    const dialog = within(await newDialog());
    await dialog.findByRole('option', { name: /^T-2 / });
    await user.selectOptions(dialog.getByLabelText('Proposed in task'), 'T-2');
    await user.type(dialog.getByLabelText('Name'), 'Manual test');
    await user.selectOptions(dialog.getByLabelText('Primary metric'), '__free');
    await user.type(dialog.getByLabelText('Metric name'), 'Support tickets per account');
    await user.click(dialog.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(writes('/api/v1/ab')).toHaveLength(1);
    });
    expect(writes('/api/v1/ab')[0]?.body).toMatchObject({
      results_mode: 'manual',
      metrics: [{ name: 'Support tickets per account', role: 'primary' }],
    });
  });

  it('plans a mean metric with its mean and variance, not as a conversion', async () => {
    const user = userEvent.setup();
    await open('/ab?new=1');
    const dialog = within(await newDialog());
    await user.selectOptions(dialog.getByLabelText('Metric type'), 'mean');
    expect(dialog.queryByLabelText('Baseline rate (%)')).toBeNull();
    await user.type(dialog.getByLabelText('Baseline mean'), '4');
    await user.type(dialog.getByLabelText('Variance per unit'), '9');
    await user.type(dialog.getByLabelText('Smallest lift to detect (%)'), '10');
    await user.click(dialog.getByRole('button', { name: 'Calculate' }));
    expect(await dialog.findByText(/units per arm/)).toBeVisible();
    const sent = writes('/api/v1/ab:plan')[0]?.body as Record<string, unknown>;
    expect(sent).toMatchObject({ metric_type: 'mean', baseline: 4, variance: 9, mde_rel: 0.1 });
  });

  it('plans from the selected catalog metric: the catalog fills the baseline and variance', async () => {
    const user = userEvent.setup();
    await open('/ab?new=1');
    const dialog = within(await newDialog());
    await dialog.findByRole('option', { name: /Weekly active workspaces/ });
    await user.selectOptions(dialog.getByLabelText('Primary metric'), 'MET-1');
    expect(dialog.queryByLabelText('Baseline rate (%)')).toBeNull();
    await user.type(dialog.getByLabelText('Smallest lift to detect (%)'), '10');
    await user.click(dialog.getByRole('button', { name: 'Calculate' }));
    expect(await dialog.findByText(/units per arm/)).toBeVisible();
    const sent = writes('/api/v1/ab:plan')[0]?.body as Record<string, unknown>;
    expect(sent).toMatchObject({ metric: { key: 'MET-1', version: 1 }, mde_rel: 0.1 });
    expect(sent).not.toHaveProperty('baseline');
    expect(sent).not.toHaveProperty('metric_type');
  });

  it('computes the sample with the power calculator, without writing a plan', async () => {
    const user = userEvent.setup();
    await open('/ab?new=1');
    const dialog = within(await newDialog());
    await user.type(dialog.getByLabelText('Baseline rate (%)'), '5');
    await user.type(dialog.getByLabelText('Smallest lift to detect (%)'), '10');
    await user.type(dialog.getByLabelText('Eligible units per day'), '400');
    await user.click(dialog.getByRole('button', { name: 'Calculate' }));
    expect(await dialog.findByText(/units per arm/)).toBeVisible();
    const sent = writes('/api/v1/ab:plan')[0]?.body as Record<string, unknown>;
    expect(sent).toMatchObject({ baseline: 0.05, mde_rel: 0.1, eligible_units_per_day: 400 });
    expect(sent).not.toHaveProperty('experiment');
  });
});

const paneOf = async (key: string) => {
  const el = await waitFor(() => {
    const found = document.querySelector<HTMLElement>(`[data-ab-detail="${key}"]`);
    if (!found) throw new Error('the detail pane is not there yet');
    return found;
  });
  return within(el);
};

describe('Decide modal (PRD-08 section 6 change 2)', { timeout: 20_000 }, () => {
  it('warns that an interim result is not decision-grade and needs a reason to decide now', async () => {
    const user = userEvent.setup();
    await open('/ab/AB-14');
    const p = await paneOf('AB-14');
    await user.click(await p.findByRole('button', { name: 'Ship variant…' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Ship variant' }));
    expect(await dialog.findByText(/not decision-grade yet/i)).toBeVisible();
    await user.click(dialog.getByRole('button', { name: 'Record decision' }));
    expect(await dialog.findAllByRole('alert')).not.toHaveLength(0);
    expect(writes('/api/v1/ab/AB-14:decide')).toHaveLength(0);

    await user.type(dialog.getByLabelText('Why'), 'The gain is clear and the guardrails hold.');
    await user.type(dialog.getByLabelText('Why decide now'), 'The pricing change ships Monday.');
    await user.click(dialog.getByRole('button', { name: 'Record decision' }));

    await waitFor(() => {
      expect(
        screen.queryAllByRole('dialog').filter((d) => d.dataset['slot'] !== 'toast'),
      ).toHaveLength(0);
    });
    expect(writes('/api/v1/ab/AB-14:decide')[0]).toMatchObject({
      ifMatch: '"3"',
      body: {
        outcome: 'ship',
        variant_key: 'B',
        rationale: 'The gain is clear and the guardrails hold.',
        early_decision_reason: 'The pricing change ships Monday.',
      },
    });
    expect(await p.findByText('Shipped variant B')).toBeVisible();
  });

  it('creates the linked draft when the outcome is Iterate, and opens it', async () => {
    const user = userEvent.setup();
    const { router } = await open('/ab/AB-14');
    const p = await paneOf('AB-14');
    await user.click(await p.findByRole('button', { name: 'Iterate' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Iterate' }));
    await user.type(dialog.getByLabelText('Why'), 'The lift is real, but only on mobile.');
    await user.type(dialog.getByLabelText('Why decide now'), 'The plan is out of date.');
    await user.click(dialog.getByRole('button', { name: 'Record decision' }));
    await waitFor(() => {
      expect(writes('/api/v1/ab/AB-14:iterate')).toHaveLength(1);
    });
    expect(writes('/api/v1/ab/AB-14:decide')).toHaveLength(1);
    const draft = mockAb.fixtures.find((f) =>
      f.experiment.links.some((l) => l.kind === 'iterates' && l.key === 'AB-14'),
    );
    expect(draft?.experiment.status).toBe('draft');
    expect(draft?.experiment.origin_task.key).toBe(
      mockAb.fixtures.find((f) => f.experiment.key === 'AB-14')?.experiment.origin_task.key,
    );
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(`/ab/${draft?.experiment.key ?? ''}`);
    });
    expect(await (await paneOf(draft?.experiment.key ?? '')).findByText('Draft')).toBeVisible();
  });

  it('asks a stopped test without a decision-grade result why it is decided now', async () => {
    const user = userEvent.setup();
    await open('/ab/AB-10');
    const p = await paneOf('AB-10');
    await user.click(await p.findByRole('button', { name: 'Roll back' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Roll back to control' }));
    expect(await dialog.findByText(/not decision-grade yet/i)).toBeVisible();
    await user.type(dialog.getByLabelText('Why'), 'No measurable change.');
    await user.click(dialog.getByRole('button', { name: 'Record decision' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(/say why you decide now/i);
    expect(writes('/api/v1/ab/AB-10:decide')).toHaveLength(0);
    await user.type(dialog.getByLabelText('Why decide now'), 'Stopped for a bug.');
    await user.click(dialog.getByRole('button', { name: 'Record decision' }));
    expect(await p.findByText('Rolled back to control')).toBeVisible();
    expect(writes('/api/v1/ab/AB-10:decide')[0]?.body).toMatchObject({
      outcome: 'rollback',
      early_decision_reason: 'Stopped for a bug.',
    });
  });

  it('rolls back a stopped test that has a decision-grade result with only a rationale', async () => {
    const f = mockAb.fixtures.find((x) => x.experiment.key === 'AB-10');
    const graded = mockAb.fixtures.find((x) => x.experiment.key === 'AB-12');
    if (!f || !graded) throw new Error('fixtures missing');
    f.results = structuredClone(graded.results);
    const user = userEvent.setup();
    await open('/ab/AB-10');
    const p = await paneOf('AB-10');
    await user.click(await p.findByRole('button', { name: 'Roll back' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Roll back to control' }));
    await waitFor(() => {
      expect(dialog.queryByText(/not decision-grade yet/i)).toBeNull();
    });
    await user.type(dialog.getByLabelText('Why'), 'No measurable change.');
    await user.click(dialog.getByRole('button', { name: 'Record decision' }));
    expect(await p.findByText('Rolled back to control')).toBeVisible();
    expect(writes('/api/v1/ab/AB-10:decide')[0]?.body).toMatchObject({ outcome: 'rollback' });
    expect(writes('/api/v1/ab/AB-10:decide')[0]?.body).not.toHaveProperty('early_decision_reason');
  });
});

describe('Extend and re-plan modal', { timeout: 20_000 }, () => {
  it('moves the end date with a reason', async () => {
    const user = userEvent.setup();
    await open('/ab/AB-14');
    const p = await paneOf('AB-14');
    await user.click(await p.findByRole('button', { name: 'Extend / re-plan' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Extend or re-plan' }));
    fireEvent.change(dialog.getByLabelText('New end date'), { target: { value: '2026-11-03' } });
    await user.click(dialog.getByRole('button', { name: 'Extend test' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(/reason/i);
    await user.type(dialog.getByLabelText('Reason'), 'Traffic was low over the weekend.');
    await user.click(dialog.getByRole('button', { name: 'Extend test' }));
    await waitFor(() => {
      expect(
        screen.queryAllByRole('dialog').filter((d) => d.dataset['slot'] !== 'toast'),
      ).toHaveLength(0);
    });
    expect(writes('/api/v1/ab/AB-14:extend')[0]?.body).toMatchObject({
      end_at: '2026-11-03T00:00:00Z',
      reason: 'Traffic was low over the weekend.',
    });
    expect(await p.findByText(/Due Nov 3/)).toBeVisible();
  });

  it('re-plans the sample size and says it is recorded', async () => {
    const user = userEvent.setup();
    await open('/ab/AB-14');
    const p = await paneOf('AB-14');
    await user.click(await p.findByRole('button', { name: 'Extend / re-plan' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Extend or re-plan' }));
    await user.click(dialog.getByRole('button', { name: 'Re-plan sample size' }));
    expect(dialog.getByText(/recorded on the decision/i)).toBeVisible();
    await user.clear(dialog.getByLabelText('Planned units per arm'));
    await user.type(dialog.getByLabelText('Planned units per arm'), '9000');
    await user.type(dialog.getByLabelText('Reason'), 'The lift is smaller than planned for.');
    await user.click(dialog.getByRole('button', { name: 'Re-plan' }));
    await waitFor(() => {
      expect(
        screen.queryAllByRole('dialog').filter((d) => d.dataset['slot'] !== 'toast'),
      ).toHaveLength(0);
    });
    expect(writes('/api/v1/ab/AB-14:replan')[0]?.body).toMatchObject({
      planned_units_per_arm: 9000,
    });
  });
});
