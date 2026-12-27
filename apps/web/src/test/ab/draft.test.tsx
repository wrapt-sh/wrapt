import {
  fireEvent,
  screen,
  waitFor,
  within,
  queries,
  type BoundFunctions,
} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockAb } from '@/mocks/ab';
import { computeChecklist } from '@/mocks/ab-writes';
import { mockProduct } from '@/mocks/product-analytics';
import { open, queryClient, setupAbWorld } from './harness';

setupAbWorld();

type Pane = BoundFunctions<typeof queries>;

const fixture = (key: string) => {
  const f = mockAb.fixtures.find((x) => x.experiment.key === key);
  if (!f) throw new Error(`no fixture ${key}`);
  return f;
};

/** The draft as the server would list it: the checklist computed from the facts, not seeded. */
const computed = (key: string) => {
  const f = fixture(key);
  f.checklist = computeChecklist(f, mockAb.fixtures, mockAb.aa);
  return f;
};

/** A draft that satisfies every checklist item. */
const readyDraft = (key = 'AB-15') => {
  const f = fixture(key);
  const e = f.experiment;
  e.hypothesis = 'If the trial runs 30 days then more teams connect a repo because they have time.';
  e.metrics = [
    {
      direction: 'increase',
      free_text: false,
      id: 'm1',
      key: 'MET-1',
      name: 'Second repo',
      role: 'primary',
    },
    {
      direction: 'decrease',
      free_text: false,
      id: 'm2',
      key: 'MET-2',
      name: 'Refunds',
      role: 'guardrail',
    },
  ];
  e.variants = e.variants.map((v) => ({
    ...v,
    description: `Arm ${v.key}`,
    qa_checked_at: '2026-10-20T08:00:00Z',
  }));
  e.planned_units_per_arm = 4000;
  e.end_at = '2026-11-20T08:00:00Z';
  e.flag = 'FF-5';
  e.overlap_ok = true;
  mockAb.aa['app'] = { status: 'waived', waiver_reason: 'No spare traffic' };
  return computed(key);
};

const pane = async (key: string, session?: { user: number }): Promise<Pane> => {
  await open(`/ab/${key}`, session);
  const el = await waitFor(() => {
    const found = document.querySelector<HTMLElement>(`[data-ab-detail="${key}"]`);
    if (!found) throw new Error('the detail pane is not there yet');
    return found;
  });
  return within(el);
};

const itemState = async (p: Pane, key: string) => {
  const list: HTMLElement = await p.findByRole('list', { name: 'Launch checklist' });
  return waitFor(() => {
    const li = list.querySelector<HTMLElement>(`[data-key="${key}"]`);
    if (!li) throw new Error(`no checklist item ${key}`);
    return li.getAttribute('data-state');
  });
};
const stateIs = (p: Pane, key: string, state: string) =>
  waitFor(async () => {
    expect(await itemState(p, key)).toBe(state);
  });

const writesTo = (method: string, path: string) =>
  mockAb.writes.filter((w) => w.method === method && w.path === path);

const openItem = async (p: Pane, label: string | RegExp, editor: string) => {
  const user = userEvent.setup();
  await user.click(await p.findByRole('button', { name: label }));
  return { user, ed: within(await p.findByRole('group', { name: `${editor} editor` })) };
};

const NEW_FLAG_KEY = 'new-banner-test';

describe(
  'Draft editing: every checklist item opens its editor (DT10b B4a)',
  { timeout: 20_000 },
  () => {
    it('edits the hypothesis, saves with If-Match and flips the item', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      await stateIs(p, 'hypothesis', 'missing');
      const { user, ed } = await openItem(p, 'Hypothesis written', 'Hypothesis');
      const box = ed.getByLabelText('Hypothesis');
      await user.clear(box);
      await user.type(
        box,
        'If we run 30 days then more teams connect a repo because they have time',
      );
      await user.click(ed.getByRole('button', { name: 'Save' }));
      await stateIs(p, 'hypothesis', 'done');
      expect(writesTo('PATCH', '/api/v1/ab/AB-15')[0]).toMatchObject({
        ifMatch: '"3"',
        body: {
          hypothesis: 'If we run 30 days then more teams connect a repo because they have time',
        },
      });
      expect(p.queryByRole('group', { name: 'Hypothesis editor' })).toBeNull();
    });

    it('edits 2 to 4 variants with names, descriptions and weights, and checks the weights', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      const { user, ed } = await openItem(p, 'Variants described', 'Variants');
      await user.type(ed.getByLabelText('Variant A description'), 'The 14 day trial');
      await user.type(ed.getByLabelText('Variant B description'), 'The 30 day trial');
      const weight = ed.getByLabelText('Variant B weight (%)');
      await user.clear(weight);
      await user.type(weight, '60');
      await user.click(ed.getByRole('button', { name: 'Save' }));
      expect(await ed.findByRole('alert')).toHaveTextContent('The weights must add up to 100%.');
      expect(writesTo('PATCH', '/api/v1/ab/AB-15')).toHaveLength(0);

      await user.clear(weight);
      await user.type(weight, '50');
      await user.click(ed.getByRole('button', { name: 'Save' }));
      await stateIs(p, 'variants', 'done');
      expect(writesTo('PATCH', '/api/v1/ab/AB-15')[0]?.body).toMatchObject({
        variants: [
          { key: 'A', description: 'The 14 day trial', weight: 0.5 },
          { key: 'B', description: 'The 30 day trial', weight: 0.5 },
        ],
      });
    });

    it('adds a third variant and stops at four', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      const { user, ed } = await openItem(p, 'Variants described', 'Variants');
      await user.click(ed.getByRole('button', { name: 'Add variant' }));
      await user.click(ed.getByRole('button', { name: 'Add variant' }));
      expect(ed.getByLabelText('Variant D name')).toBeVisible();
      expect(ed.queryByRole('button', { name: 'Add variant' })).toBeNull();
      await user.click(ed.getByRole('button', { name: 'Remove variant D' }));
      expect(ed.queryByLabelText('Variant D name')).toBeNull();
      expect(ed.queryByRole('button', { name: 'Remove variant A' })).toBeNull();
    });

    it('picks the primary metric, a guardrail with its margin, and secondaries', async () => {
      computed('AB-15');
      const [m1, m2, m3] = mockProduct.metrics;
      if (!m1 || !m2 || !m3) throw new Error('the catalog mock has fewer than three metrics');
      const p = await pane('AB-15');
      const { user, ed } = await openItem(p, 'Primary metric and guardrail chosen', 'Metrics');
      await user.selectOptions(await ed.findByLabelText('Primary metric'), m1.key);
      await user.click(ed.getByRole('button', { name: 'Add guardrail' }));
      await user.selectOptions(ed.getByLabelText('Guardrail 1'), m2.key);
      await user.type(ed.getByLabelText('Guardrail 1 margin (%)'), '3');
      await user.click(ed.getByLabelText(m3.name));
      await user.click(ed.getByRole('button', { name: 'Save' }));
      await stateIs(p, 'metrics', 'done');
      expect(writesTo('PATCH', '/api/v1/ab/AB-15')[0]?.body).toMatchObject({
        metrics: [
          { key: m1.key, version: m1.current_version, role: 'primary' },
          { key: m2.key, version: m2.current_version, role: 'guardrail', ni_margin: 0.03 },
          { key: m3.key, version: m3.current_version, role: 'secondary' },
        ],
      });
    });

    it('refuses a second primary: only one select, and at most two guardrails', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      const { user, ed } = await openItem(p, 'Primary metric and guardrail chosen', 'Metrics');
      await user.click(await ed.findByRole('button', { name: 'Add guardrail' }));
      await user.click(ed.getByRole('button', { name: 'Add guardrail' }));
      expect(ed.queryByRole('button', { name: 'Add guardrail' })).toBeNull();
      expect(ed.getAllByLabelText('Primary metric')).toHaveLength(1);
    });

    it('writes the plan with the power calculator: planned units and the end date', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      await stateIs(p, 'plan', 'missing');
      const { user, ed } = await openItem(p, 'Sample size and end date planned', 'Plan');
      await user.type(ed.getByLabelText('Baseline rate (%)'), '5');
      await user.type(ed.getByLabelText('Smallest lift to detect (%)'), '10');
      await user.type(ed.getByLabelText('Eligible units per day'), '400');
      await user.click(ed.getByRole('button', { name: 'Calculate and save plan' }));
      expect(await ed.findByText(/units per arm/)).toBeVisible();
      expect(await ed.findByText('Saved to the plan of this test.')).toBeVisible();
      expect(writesTo('POST', '/api/v1/ab:plan')[0]?.body).toMatchObject({
        experiment: 'AB-15',
        baseline: 0.05,
        mde_rel: 0.1,
        arms: 2,
      });
      await stateIs(p, 'plan', 'done');
    });

    it("plans from the draft's primary catalog metric, not as a conversion by hand", async () => {
      const f = computed('AB-15');
      f.experiment.metrics = [
        {
          direction: 'increase',
          free_text: false,
          id: 'm1',
          key: 'MET-1',
          name: 'Weekly active workspaces',
          role: 'primary',
          version: 1,
        },
      ];
      const p = await pane('AB-15');
      const { user, ed } = await openItem(p, 'Sample size and end date planned', 'Plan');
      expect(ed.queryByLabelText('Baseline rate (%)')).toBeNull();
      await user.type(ed.getByLabelText('Smallest lift to detect (%)'), '10');
      await user.click(ed.getByRole('button', { name: 'Calculate and save plan' }));
      expect(await ed.findByText('Saved to the plan of this test.')).toBeVisible();
      const sent = writesTo('POST', '/api/v1/ab:plan')[0]?.body as Record<string, unknown>;
      expect(sent).toMatchObject({ experiment: 'AB-15', metric: { key: 'MET-1', version: 1 } });
      expect(sent).not.toHaveProperty('metric_type');
    });

    it('binds a flag from the list, or creates one', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      const { user, ed } = await openItem(p, 'Feature flag bound', 'Feature flag');
      await user.selectOptions(await ed.findByLabelText('Flag'), 'FF-5');
      await user.click(ed.getByRole('button', { name: 'Save' }));
      await stateIs(p, 'flag', 'done');
      expect(writesTo('PATCH', '/api/v1/ab/AB-15')[0]?.body).toEqual({ flag: 'FF-5' });
    });

    it('creates and binds a new flag in one step', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      const { user, ed } = await openItem(p, 'Feature flag bound', 'Feature flag');
      await user.selectOptions(await ed.findByLabelText('Flag'), '__new');
      await user.type(ed.getByLabelText('New flag key'), 'new-banner-test');
      await user.click(ed.getByRole('button', { name: 'Save' }));
      await stateIs(p, 'flag', 'done');
      expect(writesTo('PATCH', '/api/v1/ab/AB-15')[0]?.body).toMatchObject({
        new_flag: { key: NEW_FLAG_KEY, flag_type: 'boolean', default_value: false },
      });
    });

    it('marks each variant QA-checked with its preview link', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      const { user, ed } = await openItem(p, 'Every variant QA-checked', 'QA');
      await user.click(ed.getByLabelText('Variant A checked'));
      await waitFor(() => {
        expect(ed.getByLabelText('Variant A checked')).toBeChecked();
      });
      await user.click(ed.getByLabelText('Variant B checked'));
      await waitFor(() => {
        expect(ed.getByLabelText('Variant B checked')).toBeChecked();
      });
      await stateIs(p, 'qa', 'done');
      const sent = writesTo('POST', '/api/v1/ab/AB-15:qa');
      expect(sent.map((w) => w.body)).toEqual([
        { variant_key: 'A', checked: true },
        { variant_key: 'B', checked: true },
      ]);
      expect(sent.map((w) => w.ifMatch)).toEqual(['"3"', '"4"']);
      expect(ed.getByRole('link', { name: 'Preview B' })).toHaveAttribute(
        'href',
        expect.stringContaining('preview.example'),
      );
    });

    it('retries a QA mark once with the fresh version when the first send is stale (412)', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      const { user, ed } = await openItem(p, 'Every variant QA-checked', 'QA');
      // A plan save bumped the version after the pane loaded it: the page still holds the old one.
      fixture('AB-15').experiment.version += 1;
      await user.click(ed.getByLabelText('Variant A checked'));
      await waitFor(() => {
        expect(ed.getByLabelText('Variant A checked')).toBeChecked();
      });
      expect(ed.queryByRole('alert')).toBeNull();
      const sent = writesTo('POST', '/api/v1/ab/AB-15:qa');
      expect(sent.map((w) => w.ifMatch)).toEqual(['"3"', '"4"']);
    });

    it('sets what the test starts after, and the scheduled start', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      const { user, ed } = await openItem(p, 'Dependencies satisfied', 'Dependencies');
      await user.click(await ed.findByLabelText(/AB-13/));
      fireEvent.change(ed.getByLabelText('Scheduled start'), { target: { value: '2026-11-02' } });
      await user.click(ed.getByRole('button', { name: 'Save' }));
      await waitFor(() => {
        expect(writesTo('PATCH', '/api/v1/ab/AB-15')[0]?.body).toMatchObject({
          starts_after: ['AB-13'],
          start_at: '2026-11-02T00:00:00Z',
        });
      });
      await stateIs(p, 'dependencies', 'warning');
    });

    it('accepts an overlap with another running test', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      await stateIs(p, 'overlap', 'missing');
      const { user, ed } = await openItem(p, 'No overlapping test', 'Overlap');
      await user.click(ed.getByLabelText(/Overlap is OK/));
      await user.click(ed.getByRole('button', { name: 'Save' }));
      await stateIs(p, 'overlap', 'done');
      expect(writesTo('PATCH', '/api/v1/ab/AB-15')[0]?.body).toEqual({ overlap_ok: true });
    });

    it('waives the A/A test only with a reason', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      await stateIs(p, 'aa', 'missing');
      const { user, ed } = await openItem(p, 'A/A test passed or waived', 'A/A test');
      await user.click(ed.getByRole('button', { name: 'Waive A/A test' }));
      expect(await ed.findByRole('alert')).toHaveTextContent(/reason/i);
      expect(writesTo('PATCH', '/api/v1/ab/properties/app/aa')).toHaveLength(0);
      await user.type(ed.getByLabelText('Reason'), 'No spare traffic on app this month');
      await user.click(ed.getByRole('button', { name: 'Waive A/A test' }));
      await stateIs(p, 'aa', 'done');
      expect(writesTo('PATCH', '/api/v1/ab/properties/app/aa')[0]?.body).toEqual({
        status: 'waived',
        reason: 'No spare traffic on app this month',
      });
    });

    it('sets coverage, and asks for a price sign-off once the test changes prices', async () => {
      computed('AB-15');
      const p = await pane('AB-15');
      const cov = await openItem(p, 'Audience and coverage', 'Audience and coverage');
      const coverage = cov.ed.getByLabelText('Coverage (%)');
      await cov.user.clear(coverage);
      await cov.user.type(coverage, '50');
      await cov.user.click(cov.ed.getByRole('button', { name: 'Save' }));
      await waitFor(() => {
        expect(writesTo('PATCH', '/api/v1/ab/AB-15')[0]?.body).toMatchObject({ coverage: 0.5 });
      });

      const price = await openItem(p, 'Price change', 'Price change');
      await price.user.click(price.ed.getByLabelText('This test changes prices'));
      await price.user.click(price.ed.getByRole('button', { name: 'Save' }));
      await stateIs(p, 'price_signoff', 'missing');

      const sign = await openItem(p, 'Price change signed off', 'Price sign-off');
      await sign.user.click(sign.ed.getByRole('button', { name: 'Sign off the price change' }));
      await stateIs(p, 'price_signoff', 'done');
      expect(
        writesTo('PATCH', '/api/v1/ab/AB-15').some(
          (w) => (w.body as { price_signoff?: boolean }).price_signoff,
        ),
      ).toBe(true);
    });
  },
);

describe('Price sign-off by a member (DT10b)', { timeout: 20_000 }, () => {
  it('offers the sign-off to a member and shows the server refusal', async () => {
    const f = fixture('AB-15');
    f.experiment.price_change = true;
    f.checklist = computeChecklist(f, mockAb.fixtures, mockAb.aa);
    const p = await pane('AB-15', { user: 1 });
    const user = userEvent.setup();
    await user.click(await p.findByRole('button', { name: 'Price change signed off' }));
    await user.click(await p.findByRole('button', { name: 'Sign off the price change' }));
    expect(await p.findByRole('alert')).toHaveTextContent(
      'Only a reviewer signs off a price change.',
    );
  });
});

describe('Review and launch controls (DT10b B4a)', { timeout: 20_000 }, () => {
  it('keeps Submit for review disabled until the checklist is complete', async () => {
    computed('AB-15');
    const p = await pane('AB-15');
    expect(await p.findByRole('button', { name: 'Submit for review' })).toBeDisabled();
    expect(p.getByRole('button', { name: 'Launch test' })).toBeDisabled();
  });

  it('submits a complete draft, then a reviewer approves it and launches it', async () => {
    readyDraft();
    const p = await pane('AB-15');
    const user = userEvent.setup();
    await user.click(await p.findByRole('button', { name: 'Submit for review' }));
    expect(await p.findByText('Waiting for review.')).toBeVisible();
    expect(p.getByText('In review')).toBeVisible();
    expect(p.getByRole('button', { name: 'Launch test' })).toBeDisabled();
    expect(writesTo('POST', '/api/v1/ab/AB-15:submit')[0]?.ifMatch).toBe('"3"');

    await user.click(await p.findByRole('button', { name: 'Approve' }));
    expect(await p.findByText('Approved.')).toBeVisible();
    const launch = p.getByRole('button', { name: 'Launch test' });
    await waitFor(() => {
      expect(launch).toBeEnabled();
    });
    await user.click(launch);
    expect(await p.findByText('Running')).toBeVisible();
    expect(writesTo('POST', '/api/v1/ab/AB-15:start')).toHaveLength(1);
  });

  it('keeps Launch test disabled on an approved test whose checklist is no longer complete', async () => {
    const f = fixture('AB-16');
    f.experiment.review_state = 'approved';
    f.checklist = {
      ready: false,
      items: [{ key: 'qa', label: 'Every variant QA-checked', state: 'missing', detail: '' }],
    };
    const p = await pane('AB-16');
    expect(await p.findByRole('button', { name: 'Launch test' })).toBeDisabled();
  });

  it('needs a reason to reject, and sends the test back to draft with it', async () => {
    const p = await pane('AB-16');
    const user = userEvent.setup();
    await user.click(await p.findByRole('button', { name: 'Reject…' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Send back to draft' }));
    await user.click(dialog.getByRole('button', { name: 'Reject' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(/needs a reason/);
    expect(writesTo('POST', '/api/v1/ab/AB-16:reject')).toHaveLength(0);
    await user.type(dialog.getByLabelText('Reason'), 'Add a guardrail on refunds first.');
    await user.click(dialog.getByRole('button', { name: 'Reject' }));
    await waitFor(() => {
      expect(
        screen.queryAllByRole('dialog').filter((d) => d.dataset['slot'] !== 'toast'),
      ).toHaveLength(0);
    });
    expect(writesTo('POST', '/api/v1/ab/AB-16:reject')[0]?.body).toEqual({
      reason: 'Add a guardrail on refunds first.',
    });
    expect(await p.findByText('Draft')).toBeVisible();
    expect(await p.findByText(/Sent back: Add a guardrail on refunds first\./)).toBeVisible();
  });

  it('offers Approve and Reject to a member and shows the server refusal when they are not a reviewer', async () => {
    const p = await pane('AB-16', { user: 1 });
    expect(await p.findByText('Waiting for review.')).toBeVisible();
    expect(p.getByRole('button', { name: 'Reject…' })).toBeVisible();
    await userEvent.setup().click(p.getByRole('button', { name: 'Approve' }));
    expect(await p.findByRole('alert')).toHaveTextContent('Only a reviewer approves a launch.');
    expect(fixture('AB-16').experiment.review_state).toBe('pending');
  });

  it('lets a member named in ab.reviewers approve', async () => {
    mockAb.reviewers = ['0192f3a0-0000-7000-8000-000000000002'];
    const p = await pane('AB-16', { user: 1 });
    await userEvent.setup().click(await p.findByRole('button', { name: 'Approve' }));
    expect(await p.findByText('Approved.')).toBeVisible();
  });

  it('refuses self-approval by the owner once two reviewers are configured', async () => {
    mockAb.reviewers = [
      '0192f3a0-0000-7000-8000-000000000001',
      '0192f3a0-0000-7000-8000-000000000002',
    ];
    const p = await pane('AB-16');
    await userEvent.setup().click(await p.findByRole('button', { name: 'Approve' }));
    expect(await p.findByRole('alert')).toHaveTextContent(/another reviewer/i);
  });

  it('stops a running test with a reason from the PRD list', async () => {
    const p = await pane('AB-14');
    const user = userEvent.setup();
    await user.click(await p.findByRole('button', { name: 'Stop…' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Stop test' }));
    await user.click(dialog.getByRole('button', { name: 'Stop test' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(/Choose why/);
    expect(writesTo('POST', '/api/v1/ab/AB-14:stop')).toHaveLength(0);
    await user.selectOptions(dialog.getByLabelText('Reason'), 'business');
    await user.click(dialog.getByRole('button', { name: 'Stop test' }));
    await waitFor(() => {
      expect(
        screen.queryAllByRole('dialog').filter((d) => d.dataset['slot'] !== 'toast'),
      ).toHaveLength(0);
    });
    expect(writesTo('POST', '/api/v1/ab/AB-14:stop')[0]?.body).toEqual({ reason: 'business' });
    expect(await p.findByText('Stopped')).toBeVisible();
  });

  it('says what went wrong when the test changed under you (412)', async () => {
    readyDraft();
    const p = await pane('AB-15');
    fixture('AB-15').experiment.version = 9;
    const user = userEvent.setup();
    await user.click(await p.findByRole('button', { name: 'Submit for review' }));
    expect(await p.findByRole('alert')).toHaveTextContent(/changed since you opened it/);
  });

  it('keeps the version the editor was opened at, shows the conflict and reloads on request', async () => {
    computed('AB-15');
    const p = await pane('AB-15');
    const { user, ed } = await openItem(p, 'Hypothesis written', 'Hypothesis');
    await user.type(ed.getByLabelText('Hypothesis'), 'My stale words');
    // Another person saves, and this screen reads the newer experiment in the background.
    const e = fixture('AB-15').experiment;
    e.version = 9;
    e.hypothesis = 'If they wrote it first then it stays because it was saved.';
    await queryClient.invalidateQueries();
    await user.click(ed.getByRole('button', { name: 'Save' }));
    expect(await ed.findByRole('alert')).toHaveTextContent(/changed since you opened it/);
    expect(writesTo('PATCH', '/api/v1/ab/AB-15')[0]?.ifMatch).toBe('"3"');
    expect(e.hypothesis).toBe('If they wrote it first then it stays because it was saved.');

    await user.click(ed.getByRole('button', { name: 'Reload latest' }));
    const box = await within(
      await p.findByRole('group', { name: 'Hypothesis editor' }),
    ).findByLabelText('Hypothesis');
    expect(box).toHaveValue('If they wrote it first then it stays because it was saved.');
    await user.type(box, ' And more.');
    await user.click(
      within(await p.findByRole('group', { name: 'Hypothesis editor' })).getByRole('button', {
        name: 'Save',
      }),
    );
    await waitFor(() => {
      expect(writesTo('PATCH', '/api/v1/ab/AB-15')).toHaveLength(2);
    });
    expect(writesTo('PATCH', '/api/v1/ab/AB-15')[1]?.ifMatch).toBe('"9"');
  });
});
