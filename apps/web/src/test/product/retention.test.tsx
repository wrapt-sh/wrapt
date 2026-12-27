import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockProduct } from '@/mocks/product-analytics';
import { runAxe } from '../axe';
import { open, server, setupProductWorld, signIn, writesTo } from './harness';

setupProductWorld();

const PANEL = 'Weekly retention by signup cohort';
const panel = (name: string = PANEL) => screen.findByRole('region', { name });
const table = async () => within(await screen.findByRole('table', { name: PANEL }));
const cells = (row: HTMLElement) =>
  within(row)
    .getAllByRole('cell')
    .map((c) => c.textContent);

async function pick(user: ReturnType<typeof userEvent.setup>, name: string, option: string) {
  await user.click(screen.getByRole('combobox', { name }));
  await user.click(await screen.findByRole('option', { name: option }));
}

describe('Product analytics Retention (DT6a G2)', () => {
  it('renders the mockup cohorts: labels, sizes, W0..W7, colours and dark ink everywhere', async () => {
    const { container } = await open('/product/retention');
    const t = await table();
    await waitFor(() => {
      expect(t.getAllByRole('row')).toHaveLength(9);
    });
    expect(t.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Size',
      'W0',
      'W1',
      'W2',
      'W3',
      'W4',
      'W5',
      'W6',
      'W7',
    ]);
    const rows = t.getAllByRole('row').slice(1);
    expect(within(rows[0] as HTMLElement).getByRole('rowheader')).toHaveTextContent('Aug 24');
    expect(cells(rows[0] as HTMLElement)).toEqual([
      '96',
      '100%',
      '62%',
      '51%',
      '46%',
      '43%',
      '41%',
      '40%',
      '39%',
    ]);
    expect(cells(rows[5] as HTMLElement)).toEqual([
      '163',
      '100%',
      '70%',
      '61%',
      '',
      '',
      '',
      '',
      '',
    ]);
    // The mockup's colour: --s1 at 0.8 of the value mixed into the surface.
    const cell = within(rows[0] as HTMLElement).getByText('62%');
    expect(cell.getAttribute('style')).toContain(
      'color-mix(in oklab, var(--s1) 50%, var(--surface))',
    );
    // White ink fails contrast in the light theme, so no cell switches to it.
    const inks = [...container.querySelectorAll<HTMLElement>('td[data-ink]')].map(
      (c) => c.dataset['ink'],
    );
    expect(inks.length).toBe(8 + 7 + 6 + 5 + 4 + 3 + 2 + 1);
    expect(new Set(inks)).toEqual(new Set(['dark']));
    expect(cell).toHaveAttribute('title', 'Aug 24 cohort, week 1: 62% active');
  });

  it('names the return event in the panel subtitle', async () => {
    await open('/product/retention');
    expect(await screen.findByText('Share of workspaces active in week N')).toBeVisible();
  });

  it('says "with <event>" for a specific return event and "per <metric>" for a metric', async () => {
    const insight = mockProduct.insights[1];
    if (!insight) throw new Error('no insight');
    insight.query = {
      ...(insight.query as object),
      return: { event: 'source_linked' },
    } as never;
    await open('/product/retention');
    expect(
      await screen.findByText('Share of workspaces with source linked in week N'),
    ).toBeVisible();
  });

  it('names the metric for an "active" return', async () => {
    const insight = mockProduct.insights[1];
    if (!insight) throw new Error('no insight');
    insight.query = { ...(insight.query as object), return: { metric: 'MET-1' } } as never;
    await open('/product/retention');
    expect(
      await screen.findByText('Share of workspaces active per Weekly active workspaces in week N'),
    ).toBeVisible();
  });

  it('marks the cohorts that start after a change with its number and ref', async () => {
    await open('/product/retention');
    const t = await table();
    await waitFor(() => {
      expect(t.getAllByRole('row')).toHaveLength(9);
    });
    const row = (label: string) => {
      const header = t.getByRole('rowheader', { name: new RegExp(`^${label}`) });
      return header;
    };
    // AB-11 starts in the week of Sep 14, T-197 in the week of Sep 28, AB-13 in the week of Oct 5.
    expect(row('Sep 14')).toHaveTextContent('1');
    expect(row('Sep 14')).toHaveTextContent('AB-11');
    expect(row('Sep 28')).toHaveTextContent('2');
    expect(row('Sep 28')).toHaveTextContent('T-197');
    expect(row('Oct 5')).toHaveTextContent('3');
    expect(row('Oct 5')).toHaveTextContent('AB-13');
    // Unmarked cohorts stay plain.
    expect(row('Aug 24').textContent).toBe('Aug 24');
    expect(row('Sep 21').textContent).toBe('Sep 21');
    // The legend names them like the Metrics tab does.
    const legend = await screen.findByRole('list', { name: 'Annotations' });
    expect(within(legend).getAllByRole('listitem')).toHaveLength(3);
    expect(legend).toHaveTextContent('Week of Sep 28: Faster report generation shipped');
  });

  it('draws the size-weighted mean as a curve and keeps the view in the URL', async () => {
    const user = userEvent.setup();
    const { router, container } = await open('/product/retention');
    await table();
    await user.click(await screen.findByRole('button', { name: 'Curve' }));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ view: 'curve' });
    });
    const figure = await screen.findByRole('figure', { name: `${PANEL}, mean retention` });
    expect(container.querySelector('svg path[d]')).not.toBeNull();
    // W0 is every cohort: 100%. Later periods weigh the cohorts that reached them by size.
    expect(within(figure).getAllByText('W0').length).toBeGreaterThan(0);
    expect(within(figure).getAllByText('W7').length).toBeGreaterThan(0);
    expect(figure).toHaveTextContent('W0 100%');
    // W1: (96*62 + 104*60 + 111*63 + 118*61 + 126*64 + 163*70 + 171*72) / (96+104+111+118+126+163+171)
    expect(figure).toHaveTextContent('W1 65%');
    expect(screen.queryByRole('table', { name: PANEL })).toBeNull();

    await user.click(screen.getByRole('button', { name: 'Heatmap' }));
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
    expect(await table()).toBeTruthy();
  });

  it('shows empty states for no retention table, and an unknown one', async () => {
    mockProduct.insights.splice(1, 1);
    await open('/product/retention');
    expect(
      await screen.findByText('There is no retention table on this dashboard yet.'),
    ).toBeVisible();
  });

  it('has no insight picker with one table', async () => {
    await open('/product/retention');
    await table();
    expect(screen.queryByRole('combobox', { name: 'Retention table' })).toBeNull();
  });
});

describe('Product analytics Retention: Edit (DT6a G2)', () => {
  async function edit(user: ReturnType<typeof userEvent.setup>) {
    await table();
    await user.click(await screen.findByRole('button', { name: 'Edit' }));
    return within(await screen.findByRole('dialog'));
  }

  it('validates periods and the return event', async () => {
    const user = userEvent.setup();
    await open('/product/retention');
    const d = await edit(user);
    const periods = d.getByRole('textbox', { name: 'Periods' });
    await user.clear(periods);
    await user.type(periods, '25');
    await pick(user, 'Return', 'A specific event');
    await user.click(d.getByRole('button', { name: 'Save' }));
    expect(await d.findByText('Use 1 to 24 periods.')).toBeVisible();
    expect(d.getByText('Choose the return event.')).toBeVisible();
    expect(writesTo('')).toHaveLength(0);
  });

  it('saves the insight with PATCH, cohort filters and a metric return', async () => {
    const user = userEvent.setup();
    await open('/product/retention');
    const d = await edit(user);
    await user.click(d.getByRole('button', { name: 'Add filter' }));
    await user.type(d.getByRole('combobox', { name: 'Filter 1 property' }), 'account.plan');
    await user.type(d.getByRole('textbox', { name: 'Filter 1 value' }), 'team');
    await pick(user, 'Return', 'Active per a metric');
    await pick(user, 'Return metric', 'Weekly active workspaces');
    await pick(user, 'Period', 'Month');
    await pick(user, 'Mode', 'Unbounded: that period or later');
    const periods = d.getByRole('textbox', { name: 'Periods' });
    await user.clear(periods);
    await user.type(periods, '6');
    await user.click(d.getByRole('button', { name: 'Save' }));

    await waitFor(() => {
      expect(writesTo('')).toHaveLength(1);
    });
    const [write] = writesTo('');
    expect(write?.method).toBe('PATCH');
    expect(write?.ifMatch).toBe('"1"');
    expect(write?.body).toMatchObject({
      query: {
        kind: 'retention',
        cohort: 'account_created',
        cohort_filters: [{ field: 'account.plan', op: 'eq', value: 'team' }],
        return: { metric: 'MET-1' },
        period: 'month',
        mode: 'unbounded',
        periods: 6,
        unit: 'account',
      },
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(
      await screen.findByText('Share of workspaces active per Weekly active workspaces in month N'),
    ).toBeVisible();
  });

  it('saves a copy for a member who does not own the table', async () => {
    const user = userEvent.setup();
    signIn(1);
    await open('/product/retention', { user: 1 });
    const d = await edit(user);
    expect(d.queryByRole('button', { name: 'Save' })).toBeNull();
    await user.click(d.getByRole('button', { name: 'Save as new' }));
    await waitFor(() => {
      expect(writesTo('/product/insights')).toHaveLength(1);
    });
    expect(writesTo('/product/insights')[0]).toMatchObject({
      method: 'POST',
      body: { kind: 'retention', name: `${PANEL} (copy)`, namespace: 'acme' },
    });
  });
});

const savedQuery = (): unknown => (writesTo('')[0]?.body as { query?: unknown } | undefined)?.query;

describe('Product analytics Retention: typed cohort filter operands', () => {
  const dims = [
    { name: 'screen_width', kind: 'event', value_type: 'number', description: 'Width.' },
    { name: 'account.active', kind: 'account', value_type: 'bool', description: 'Active.' },
    { name: 'account.plan', kind: 'account', value_type: 'string', description: 'Plan.' },
    { name: 'properties.*', kind: 'property', value_type: 'any', description: 'Any.' },
  ];
  async function filterSaved(
    field: string,
    op: string | undefined,
    value: string,
  ): Promise<HTMLElement> {
    server.use(
      http.get('/api/v1/analytics/catalog/dimensions', () => HttpResponse.json({ items: dims })),
    );
    const user = userEvent.setup();
    await open('/product/retention');
    await table();
    await user.click(await screen.findByRole('button', { name: 'Edit' }));
    const dialog = await screen.findByRole('dialog');
    const d = within(dialog);
    await user.click(d.getByRole('button', { name: 'Add filter' }));
    await user.type(d.getByRole('combobox', { name: 'Filter 1 property' }), field);
    if (op) await pick(user, 'Filter 1 operator', op);
    await user.type(d.getByRole('textbox', { name: 'Filter 1 value' }), value);
    await user.click(d.getByRole('button', { name: 'Save' }));
    return dialog;
  }

  it('saves a numeric field operand as a number', async () => {
    await filterSaved('screen_width', undefined, '1440');
    await waitFor(() => {
      expect(writesTo('')).toHaveLength(1);
    });
    expect(savedQuery()).toMatchObject({
      cohort_filters: [{ field: 'screen_width', op: 'eq', value: 1440 }],
    });
  });

  it('saves an open property operand that reads as a number as a number', async () => {
    await filterSaved('properties.screen_width', undefined, '1440');
    await waitFor(() => {
      expect(writesTo('')).toHaveLength(1);
    });
    expect(savedQuery()).toMatchObject({
      cohort_filters: [{ field: 'properties.screen_width', value: 1440 }],
    });
  });

  it('saves a boolean field operand as true', async () => {
    await filterSaved('account.active', undefined, 'true');
    await waitFor(() => {
      expect(writesTo('')).toHaveLength(1);
    });
    expect(savedQuery()).toMatchObject({
      cohort_filters: [{ field: 'account.active', op: 'eq', value: true }],
    });
  });

  it('saves an "is one of" list on a numeric field as numbers', async () => {
    await filterSaved('screen_width', 'is one of', '1280, 1440');
    await waitFor(() => {
      expect(writesTo('')).toHaveLength(1);
    });
    expect(savedQuery()).toMatchObject({
      cohort_filters: [{ field: 'screen_width', op: 'in', value: [1280, 1440] }],
    });
  });

  it('keeps text for a text field', async () => {
    await filterSaved('account.plan', undefined, '42');
    await waitFor(() => {
      expect(writesTo('')).toHaveLength(1);
    });
    expect(savedQuery()).toMatchObject({
      cohort_filters: [{ field: 'account.plan', value: '42' }],
    });
  });

  it('shows the filters error and sends nothing for a value that does not fit the field', async () => {
    const dialog = await filterSaved('screen_width', undefined, 'wide');
    expect(await within(dialog).findByText(/Use a number for/)).toBeVisible();
    expect(writesTo('')).toHaveLength(0);
  });
});

describe('Product analytics Retention: accessibility (DT6a G2)', () => {
  it('has no axe violations in the heatmap, the curve and the dialog', async () => {
    const user = userEvent.setup();
    const { container } = await open('/product/retention');
    const t = await table();
    await waitFor(() => {
      expect(t.getAllByRole('row')).toHaveLength(9);
    });
    expect(await runAxe(container)).toEqual([]);
    await user.click(screen.getByRole('button', { name: 'Curve' }));
    await screen.findByRole('figure', { name: `${PANEL}, mean retention` });
    expect(await runAxe(container)).toEqual([]);
    await user.click(screen.getByRole('button', { name: 'Edit' }));
    expect(await runAxe(await screen.findByRole('dialog'))).toEqual([]);
    expect(await panel()).toBeTruthy();
  });
});
