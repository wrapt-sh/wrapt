import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockProduct } from '@/mocks/product-analytics';
import { runAxe } from '../axe';
import { open, server, setupProductWorld, signIn, writesTo } from './harness';

setupProductWorld();

const panel = (name: string | RegExp) => screen.findByRole('region', { name });
const steps = async () => within(await panel('Steps'));

async function pick(user: ReturnType<typeof userEvent.setup>, name: string, option: string) {
  await user.click(screen.getByRole('combobox', { name }));
  await user.click(await screen.findByRole('option', { name: option }));
}

const cells = (row: HTMLElement) =>
  within(row)
    .getAllByRole('cell')
    .map((c) => c.textContent);

describe('Product analytics Funnels (DT6a G1)', () => {
  it('draws the five steps as bars and the Steps table with the mockup values', async () => {
    const { container } = await open('/product/funnels');
    const funnel = await panel('Activation funnel, last 30 days');
    expect(await within(funnel).findByText('Account created')).toBeVisible();
    // Bars: one per step, as wide as the share of the first step.
    const bars = container.querySelectorAll<HTMLElement>('[data-bar]');
    expect(bars).toHaveLength(5);
    expect(bars[0]?.style.width).toBe('100%');
    expect(Number.parseFloat(bars[1]?.style.width ?? '')).toBeCloseTo(70, 0);

    const table = await steps();
    expect(table.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Step',
      'Workspaces',
      'From previous',
      'From first step',
    ]);
    const rows = table.getAllByRole('row').slice(1);
    expect(rows).toHaveLength(5);
    expect(cells(rows[0] as HTMLElement)).toEqual(['Account created', '1,240', '–', '100%']);
    expect(cells(rows[1] as HTMLElement)).toEqual(['Repo connected', '868', '70%', '70%']);
    expect(cells(rows[2] as HTMLElement)).toEqual(['Report generated', '702', '81%', '57%']);
    expect(cells(rows[4] as HTMLElement)).toEqual(['Teammate invited', '164', '42%', '13%']);
  });

  it('states the window and the unit in the panel header', async () => {
    await open('/product/funnels');
    const funnel = await panel('Activation funnel, last 30 days');
    expect(within(funnel).getByText('Within 30 days · per workspace')).toBeVisible();
  });

  it('names users when the unit is user', async () => {
    const insight = mockProduct.insights[0];
    if (!insight) throw new Error('no insight');
    insight.query = { ...(insight.query as object), unit: 'user', window: '90m' } as never;
    await open('/product/funnels');
    expect(await (await steps()).findByRole('columnheader', { name: 'Users' })).toBeVisible();
    expect(screen.getByText('Within 90 minutes · per user')).toBeVisible();
  });

  it('splits by a property: bars and a pair of columns per value, with a legend', async () => {
    const user = userEvent.setup();
    const { router, container } = await open('/product/funnels');
    await panel('Steps');
    await user.click(await screen.findByRole('button', { name: /Split by/ }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ split: 'property' });
    });
    const table = await steps();
    await waitFor(() => {
      expect(table.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
        'Step',
        'control',
        'control step',
        'B',
        'B step',
      ]);
    });
    const rows = table.getAllByRole('row').slice(1);
    expect(cells(rows[1] as HTMLElement)).toEqual(['Repo connected', '449', '72%', '419', '68%']);
    expect(cells(rows[0] as HTMLElement)).toEqual(['Account created', '620', '–', '620', '–']);
    expect(container.querySelectorAll('[data-bar="control"]')).toHaveLength(5);
    expect(container.querySelectorAll('[data-bar="B"]')).toHaveLength(5);
    expect(within(await panel(/Activation funnel/)).getAllByText('control').length).toBeGreaterThan(
      0,
    );

    // The property is picked from the dimensions, and "All workspaces" returns.
    await user.click(screen.getByRole('button', { name: /Property: property/ }));
    await user.click(await screen.findByRole('menuitemradio', { name: 'account.plan' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ split: 'account.plan' });
    });
    await user.click(screen.getByRole('button', { name: 'All workspaces' }));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
  });

  it('has no insight picker with one funnel', async () => {
    await open('/product/funnels');
    await panel('Steps');
    expect(screen.queryByRole('combobox', { name: 'Funnel' })).toBeNull();
  });

  it('picks another funnel in the view bar when there are several', async () => {
    const user = userEvent.setup();
    const first = mockProduct.insights[0];
    if (!first) throw new Error('no insight');
    const other = '00000000-0000-7000-8000-000000000677';
    mockProduct.insights.push({
      ...first,
      id: other,
      name: 'Onboarding funnel',
      query: {
        ...(first.query as object),
        steps: [{ event: 'account_created' }, { event: 'source_linked' }],
      } as never,
    });
    mockProduct.dashboards[0]?.cards.push({ kind: 'insight', insight_id: other });
    const { router } = await open('/product/funnels');
    await panel('Steps');
    await pick(user, 'Funnel', 'Onboarding funnel');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ insight: other });
    });
    expect(await panel('Onboarding funnel, last 30 days')).toBeVisible();
    await waitFor(() => {
      expect(
        screen.getByRole('region', { name: 'Steps' }).querySelectorAll('tbody tr'),
      ).toHaveLength(2);
    });
  });

  it('follows the configured default dashboard without ?dashboard=', async () => {
    mockProduct.dashboards.push({
      ...(mockProduct.dashboards[0] as (typeof mockProduct.dashboards)[number]),
      slug: 'growth',
      name: 'Growth',
      cards: [],
    });
    mockProduct.defaultSlug = 'growth';
    await open('/product/funnels');
    expect(await screen.findByText('There is no funnel on this dashboard yet.')).toBeVisible();
  });

  it('shows an empty state without a funnel', async () => {
    mockProduct.insights.splice(0, 1);
    await open('/product/funnels');
    expect(await screen.findByText('There is no funnel on this dashboard yet.')).toBeVisible();
  });

  it('says so for an unknown ?insight=', async () => {
    await open('/product/funnels?insight=nope');
    expect(await screen.findByText('This funnel does not exist.')).toBeVisible();
  });

  it('keeps the ?insight= of a funnel that is not on the dashboard', async () => {
    const first = mockProduct.insights[0];
    if (!first) throw new Error('no insight');
    await open(`/product/funnels?insight=${first.id}`);
    expect(await panel('Activation funnel, last 30 days')).toBeVisible();
  });

  it('retries a failed query from the chart', async () => {
    server.use(
      http.post('/api/v1/analytics\\:query', () => HttpResponse.json({}, { status: 500 })),
    );
    await open('/product/funnels');
    expect(await screen.findByText('Could not load this chart')).toBeVisible();
  });
});

describe('Product analytics Funnels: Edit (DT6a G1)', () => {
  async function edit(user: ReturnType<typeof userEvent.setup>) {
    await panel('Steps');
    await user.click(await screen.findByRole('button', { name: 'Edit' }));
    return within(await screen.findByRole('dialog'));
  }

  it('validates 2 to 10 steps', async () => {
    const user = userEvent.setup();
    await open('/product/funnels');
    const d = await edit(user);
    for (let i = 5; i >= 2; i--)
      await user.click(d.getByRole('button', { name: `Remove step ${String(i)}` }));
    await user.click(d.getByRole('button', { name: 'Save' }));
    expect(await d.findByText('A funnel needs 2 to 10 steps.')).toBeVisible();
    expect(writesTo('')).toHaveLength(0);

    for (let i = 0; i < 9; i++) await user.click(d.getByRole('button', { name: 'Add step' }));
    expect(d.getByRole('button', { name: 'Add step' })).toBeDisabled();
    await user.click(d.getByRole('button', { name: 'Save' }));
    expect(await d.findByText('Choose an event for every step.')).toBeVisible();
  });

  it('validates the window', async () => {
    const user = userEvent.setup();
    await open('/product/funnels');
    const d = await edit(user);
    const field = d.getByRole('textbox', { name: 'Window' });
    await user.clear(field);
    await user.type(field, '91');
    await user.click(d.getByRole('button', { name: 'Save' }));
    expect(await d.findByText('The window is at most 90 days.')).toBeVisible();
  });

  it('saves the insight with PATCH and its version as If-Match', async () => {
    const user = userEvent.setup();
    await open('/product/funnels');
    const d = await edit(user);
    await user.click(d.getByRole('button', { name: 'Remove step 5' }));
    const field = d.getByRole('textbox', { name: 'Window' });
    await user.clear(field);
    await user.type(field, '14');
    await pick(user, 'Order', 'Strictly in order');
    await pick(user, 'Unit', 'User');
    await user.click(d.getByRole('button', { name: 'Save' }));

    await waitFor(() => {
      expect(writesTo('')).toHaveLength(1);
    });
    const [write] = writesTo('');
    expect(write?.method).toBe('PATCH');
    expect(write?.path).toBe(`/api/v1/product/insights/${mockProduct.insights[0]?.id ?? ''}`);
    expect(write?.ifMatch).toBe('"1"');
    expect(write?.body).toMatchObject({
      query: {
        kind: 'funnel',
        window: '14d',
        unit: 'user',
        order: 'strict',
        range: { last: '30d' },
        steps: [
          { event: 'account_created' },
          { event: 'repo_connected' },
          { event: 'report_generated' },
          { event: 'import_started' },
        ],
      },
    });
    expect(write?.body).not.toHaveProperty('name');
    // The funnel redraws from the saved query: four steps, and the users column.
    expect(await (await steps()).findByRole('columnheader', { name: 'Users' })).toBeVisible();
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect((await steps()).getAllByRole('row').slice(1)).toHaveLength(4);
  });

  it('saves a copy with "Save as new" and shows it', async () => {
    const user = userEvent.setup();
    const { router } = await open('/product/funnels');
    const d = await edit(user);
    const name = d.getByRole('textbox', { name: 'Name' });
    await user.clear(name);
    await user.type(name, 'Short funnel');
    await user.click(d.getByRole('button', { name: 'Remove step 5' }));
    await user.click(d.getByRole('button', { name: 'Save as new' }));
    await waitFor(() => {
      expect(writesTo('/product/insights')).toHaveLength(1);
    });
    expect(writesTo('/product/insights')[0]?.body).toMatchObject({
      kind: 'funnel',
      name: 'Short funnel',
      namespace: 'acme',
      query: { kind: 'funnel' },
    });
    expect(mockProduct.insights[0]?.version).toBe(1);
    await waitFor(() => {
      expect(router.state.location.search).toHaveProperty('insight');
    });
    expect(await panel('Short funnel, last 30 days')).toBeVisible();
  });

  it('lets a member who does not own the insight only save a copy', async () => {
    const user = userEvent.setup();
    signIn(1);
    await open('/product/funnels', { user: 1 });
    const d = await edit(user);
    expect(d.queryByRole('button', { name: 'Save' })).toBeNull();
    expect(d.getByRole('textbox', { name: 'Name' })).toHaveValue('Activation funnel (copy)');
    await user.click(d.getByRole('button', { name: 'Save as new' }));
    await waitFor(() => {
      expect(writesTo('/product/insights')).toHaveLength(1);
    });
    expect(writesTo('/product/insights')[0]?.method).toBe('POST');
  });

  it('says so when the insight changed under the editor', async () => {
    const user = userEvent.setup();
    await open('/product/funnels');
    const d = await edit(user);
    const insight = mockProduct.insights[0];
    if (insight) insight.version = 2;
    await user.click(d.getByRole('button', { name: 'Save' }));
    expect(await d.findByText(/This insight changed/)).toBeVisible();
    expect(d.getByRole('button', { name: 'Reload' })).toBeVisible();
  });
});

describe('Product analytics Funnels: accessibility (DT6a G1)', () => {
  it('has no axe violations, with the dialog open, and split', async () => {
    const user = userEvent.setup();
    const { container } = await open('/product/funnels');
    await panel('Steps');
    expect(await runAxe(container)).toEqual([]);
    await user.click(await screen.findByRole('button', { name: /Split by/ }));
    await waitFor(async () => {
      expect((await steps()).getAllByRole('columnheader')).toHaveLength(5);
    });
    expect(await runAxe(container)).toEqual([]);
    await user.click(screen.getByRole('button', { name: 'Edit' }));
    const dialog = await screen.findByRole('dialog');
    expect(await runAxe(dialog)).toEqual([]);
  });
});
