import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { delay, http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { MOCK_USERS } from '@/mocks/fixtures';
import { defineModule } from '@/shell/sdk';
import { open, server, setupCrmWorld, writesTo } from './harness';

setupCrmWorld();

/** The modules that would carry the evidence links (Web analytics and A/B tests). */
const WEB = defineModule({
  id: 'web',
  label: 'Web',
  icon: 'web',
  basePath: '/web',
  nav: { placement: 'top', order: 90 },
});
const AB = defineModule({
  id: 'ab',
  label: 'A/B Tests',
  icon: 'ab',
  basePath: '/ab',
  nav: { placement: 'top', order: 100 },
});

const inDays = (offset: number): string => {
  const d = new Date();
  d.setDate(d.getDate() + offset);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${String(d.getFullYear())}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
};

const KESTREL_WEB = 'Pricing page 3× and docs quickstart this week, 3 people';
const TESSELLATE = 'Workspace active 3 of the last 4 days; 9 imports';
const PINECREST = 'Expansion +$1,500 MRR (120 → 150 seats)';

/** The row of the signal with this text. */
const rowOf = async (text: string): Promise<HTMLElement> => {
  const node = await screen.findByText(text);
  const row = node.closest('li');
  if (!row) throw new Error(`no row for ${text}`);
  return row;
};

describe('Signals tab (P-D1, CRM-FR-30)', { timeout: 20_000 }, () => {
  it('is the fourth tab and counts the new signals', async () => {
    await open('/crm/signals');
    const tab = await screen.findByRole('link', { name: /^Signals\s+3 new$/ });
    expect(tab).toHaveAttribute('aria-current', 'page');
    const tabs = within(screen.getByRole('navigation', { name: 'CRM sections' })).getAllByRole(
      'link',
    );
    expect(tabs.map((t) => t.textContent.trim().split(/\s+/)[0])).toEqual([
      'Pipeline',
      'Companies',
      'Contacts',
      'Signals',
    ]);
  });

  it('draws the mockup panel: heading, faint line and rows with icon, tag, chip, text, stage and New', async () => {
    await open('/crm/signals');
    expect(await screen.findByRole('heading', { name: 'Signals' })).toBeVisible();
    expect(
      screen.getByText(
        'From web analytics, product analytics and A/B tests, matched by email domain and network',
      ),
    ).toBeVisible();
    const row = within(await rowOf(KESTREL_WEB));
    expect(row.getByText('Web')).toHaveClass('tag');
    // The chip shows the company's name, and opens the company.
    const chip = row.getByRole('link', { name: /Kestrel Robotics/ });
    expect(chip).toHaveAttribute('href', '/r/C-1');
    expect(row.getByText('Inbound')).toBeVisible();
    expect(row.getByText('New')).toBeVisible();
    expect(row.getByTestId('signal-icon-web')).toBeInTheDocument();
    // The sources have their own tags; a revenue signal, the revenue tag and icon.
    const revenue = within(await rowOf(PINECREST));
    expect(revenue.getByText('Revenue')).toHaveClass('tag');
    expect(revenue.getByTestId('signal-icon-revenue')).toBeInTheDocument();
    expect(revenue.queryByText('New')).toBeNull();
    const product = within(await rowOf(TESSELLATE));
    expect(product.getByText('Product')).toHaveClass('tag');
    const ab = within(await rowOf('Saw AB-14 variant B (annual default)'));
    expect(ab.getByText('A/B')).toHaveClass('tag');
    expect(ab.getByTestId('signal-icon-ab')).toBeInTheDocument();
  });

  it('lists the new signals first', async () => {
    await open('/crm/signals');
    await screen.findByText(KESTREL_WEB);
    const rows = within(screen.getByRole('list', { name: 'Signals' })).getAllByRole('listitem');
    const fresh = rows.map((r) => within(r).queryByText('New') !== null);
    expect(fresh.slice(0, 3)).toEqual([true, true, true]);
    expect(fresh.slice(3).every((f) => !f)).toBe(true);
  });

  it('acknowledges: New goes and the tab count drops', async () => {
    const user = userEvent.setup();
    await open('/crm/signals');
    const row = within(await rowOf(KESTREL_WEB));
    await user.click(row.getByRole('button', { name: 'Acknowledge' }));
    await waitFor(() => {
      expect(writesTo(':acknowledge')).toHaveLength(1);
    });
    await waitFor(() => {
      expect(
        within(screen.getByRole('link', { name: /^Signals/ })).queryByText('3 new'),
      ).toBeNull();
    });
    expect(await screen.findByRole('link', { name: /^Signals\s+2 new$/ })).toBeVisible();
    await waitFor(() => {
      expect(
        within(screen.getByText(KESTREL_WEB).closest('li') as HTMLElement).queryByText('New'),
      ).toBeNull();
    });
    // Nothing to acknowledge any more on that row.
    expect(
      within(screen.getByText(KESTREL_WEB).closest('li') as HTMLElement).queryByRole('button', {
        name: 'Acknowledge',
      }),
    ).toBeNull();
  });

  it('lists an acknowledged signal once while the new page is still stale (CI e2e)', async () => {
    const user = userEvent.setup();
    await open('/crm/signals');
    const row = within(await rowOf(KESTREL_WEB));
    // After the acknowledge the `all` page answers before the `new` page: the stale `new` page
    // still holds the row unacknowledged while the `all` page holds it acknowledged.
    server.use(
      http.get('/api/v1/crm/signals', async ({ request }) => {
        if (new URL(request.url).searchParams.get('state') === 'new') await delay(600);
        return undefined;
      }),
    );
    await user.click(row.getByRole('button', { name: 'Acknowledge' }));
    await waitFor(() => {
      expect(writesTo(':acknowledge')).toHaveLength(1);
    });
    await waitFor(() => {
      expect(screen.getAllByText(KESTREL_WEB).length).toBeGreaterThan(0);
      const rows = within(screen.getByRole('list', { name: 'Signals' })).getAllByRole('listitem');
      const copies = rows.filter((r) => within(r).queryByText(KESTREL_WEB) !== null);
      expect(copies).toHaveLength(1);
    });
    await waitFor(() => {
      const list = within(screen.getByRole('list', { name: 'Signals' }));
      const copies = list
        .getAllByRole('listitem')
        .filter((r) => within(r).queryByText(KESTREL_WEB) !== null);
      expect(copies).toHaveLength(1);
      expect(within(copies[0] as HTMLElement).queryByText('New')).toBeNull();
    });
  });

  it('drops the count when nothing is new', async () => {
    for (const s of mockCrm.signals) s.acknowledged_at ??= '2026-10-27T09:00:00.000Z';
    await open('/crm/signals');
    await screen.findByText(KESTREL_WEB);
    expect(await screen.findByRole('link', { name: /^Signals$/ })).toBeVisible();
  });

  it('opens the evidence from the text when the target module is enabled and the route exists, apart from the company chip', async () => {
    // `/web` is a route of the app; the seeded `/web/companies/...` is not one yet (next test).
    const seeded = mockCrm.signals.find((s) => s.evidence?.module === 'web');
    if (seeded?.evidence) {
      seeded.evidence = { ...seeded.evidence, target: '/web?date=2026-10-27' };
    }
    await open('/crm/signals', { user: 0 }, [WEB, AB]);
    const web = within(await rowOf(KESTREL_WEB));
    const evidence = web.getByRole('link', { name: KESTREL_WEB });
    expect(evidence).toHaveAttribute('href', '/web?date=2026-10-27');
    const chip = web.getByRole('link', { name: /Kestrel Robotics/ });
    expect(chip).not.toBe(evidence);
    expect(chip).toHaveAttribute('href', '/r/C-1');
    // An entity ref goes through /r/.
    const ab = within(await rowOf('Saw AB-14 variant B (annual default)'));
    expect(ab.getByRole('link', { name: /Saw AB-14/ })).toHaveAttribute('href', '/r/AB-14');
    // No evidence: plain text, whatever is enabled.
    const plain = within(await rowOf(TESSELLATE));
    expect(plain.queryByRole('link', { name: TESSELLATE })).toBeNull();
  });

  it('keeps the text plain when the module is enabled but the target is not a route of the app', async () => {
    await open('/crm/signals', { user: 0 }, [WEB, AB]);
    const web = within(await rowOf(KESTREL_WEB));
    expect(web.getByText(KESTREL_WEB).closest('a')).toBeNull();
    // An entity ref is still a link.
    const ab = within(await rowOf('Saw AB-14 variant B (annual default)'));
    expect(ab.getByRole('link', { name: /Saw AB-14/ })).toHaveAttribute('href', '/r/AB-14');
  });

  it('keeps the text plain when the target module is not enabled', async () => {
    await open('/crm/signals');
    const web = within(await rowOf(KESTREL_WEB));
    expect(web.queryByRole('link', { name: KESTREL_WEB })).toBeNull();
    expect(web.getByText(KESTREL_WEB).closest('a')).toBeNull();
    const ab = within(await rowOf('Saw AB-14 variant B (annual default)'));
    expect(ab.queryByRole('link', { name: /Saw AB-14/ })).toBeNull();
    // The company chip still opens the company.
    expect(web.getByRole('link', { name: /Kestrel Robotics/ })).toHaveAttribute('href', '/r/C-1');
  });

  it('follows up through a due-date popover and creates the next action', async () => {
    const user = userEvent.setup();
    await open('/crm/signals');
    const row = within(await rowOf(TESSELLATE));
    await user.click(row.getByRole('button', { name: 'Follow-up' }));
    const popover = within(await screen.findByRole('dialog', { name: 'Follow-up due' }));
    await user.click(popover.getByRole('button', { name: 'In 3 days' }));
    await waitFor(() => {
      expect(writesTo(':followUp')).toHaveLength(1);
    });
    const sent = writesTo(':followUp')[0]?.body as Record<string, unknown>;
    expect(sent).toMatchObject({ kind: 'follow_up', due: inDays(3) });
    expect(typeof sent['request_id']).toBe('string');
    const deal = mockCrm.deals.find((d) => d.company === 'C-2');
    expect(deal?.next_action).toMatchObject({ kind: 'follow_up', due: inDays(3) });
    // The signal is acknowledged by it.
    expect(await screen.findByRole('link', { name: /^Signals\s+2 new$/ })).toBeVisible();
    await waitFor(() => {
      expect(
        within(screen.getByText(TESSELLATE).closest('li') as HTMLElement).queryByText('New'),
      ).toBeNull();
    });
  });

  it('takes a picked date too', async () => {
    const user = userEvent.setup();
    await open('/crm/signals');
    const row = within(await rowOf(TESSELLATE));
    await user.click(row.getByRole('button', { name: 'Follow-up' }));
    const popover = within(await screen.findByRole('dialog', { name: 'Follow-up due' }));
    const set = popover.getByRole('button', { name: 'Set date' });
    expect(set).toBeDisabled();
    await user.type(popover.getByLabelText('Pick a date'), inDays(10));
    await user.click(set);
    await waitFor(() => {
      expect(writesTo(':followUp')).toHaveLength(1);
    });
    expect(writesTo(':followUp')[0]?.body).toMatchObject({ due: inDays(10) });
  });

  it('disables Follow-up with a tooltip when the company has no open deal', async () => {
    const user = userEvent.setup();
    await open('/crm/signals');
    const row = within(await rowOf(PINECREST));
    const button = row.getByRole('button', { name: 'Follow-up' });
    expect(button).toHaveAttribute('aria-disabled', 'true');
    await user.hover(button);
    expect(await screen.findByRole('tooltip')).toHaveTextContent('No open deal to follow up on.');
    await user.click(button);
    expect(screen.queryByRole('dialog', { name: 'Follow-up due' })).toBeNull();
    expect(writesTo(':followUp')).toHaveLength(0);
  });

  it('shows the empty state', async () => {
    mockCrm.signals = [];
    await open('/crm/signals');
    expect(await screen.findByText('No signals yet.')).toBeVisible();
    expect(screen.getByRole('link', { name: /^Signals$/ })).toBeVisible();
  });

  it('reaches the row actions by Tab, in order', async () => {
    const user = userEvent.setup();
    await open('/crm/signals');
    const row = await rowOf(KESTREL_WEB);
    const chip = within(row).getByRole('link', { name: /Kestrel Robotics/ });
    chip.focus();
    await user.tab();
    expect(within(row).getByRole('button', { name: 'Acknowledge' })).toHaveFocus();
    await user.tab();
    expect(within(row).getByRole('button', { name: 'Follow-up' })).toHaveFocus();
    // The actions show while focus is inside the row (and on hover).
    const actions = within(row).getByRole('button', { name: 'Acknowledge' }).parentElement;
    expect(actions?.className).toContain('group-focus-within/row:opacity-100');
    expect(actions?.className).toContain('group-hover/row:opacity-100');
  });

  it('hides revenue signals from a viewer without the revenue class', async () => {
    await open('/crm/signals', { user: 1 });
    await screen.findByText(KESTREL_WEB);
    expect(screen.queryByText(PINECREST)).toBeNull();
  });

  it('narrows the rows and the tab count to the chosen owner, and @me to the caller', async () => {
    const me = MOCK_USERS[0]?.user.id ?? '';
    const ownerOfCompany = (key: string) => mockCrm.companies.find((c) => c.key === key)?.owner_id;
    const ownersWithSignals = [...new Set(mockCrm.signals.map((s) => ownerOfCompany(s.company)))];
    const other = ownersWithSignals.find((o) => o != null && o !== me);
    expect(other).toBeTruthy();
    const mine = (id: string) => mockCrm.signals.filter((s) => ownerOfCompany(s.company) === id);
    const wanted = mine(other as string);
    expect(wanted.length).toBeGreaterThan(0);
    expect(wanted.length).toBeLessThan(mockCrm.signals.length);
    const fresh = wanted.filter((s) => s.acknowledged_at === null).length;
    const { unmount } = await open(`/crm/signals?owner=${other as string}`);
    await screen.findByText(wanted[0]?.text ?? '');
    const list = screen.getByRole('list', { name: 'Signals' });
    await waitFor(() => {
      expect(within(list).getAllByRole('listitem')).toHaveLength(wanted.length);
    });
    for (const s of mockCrm.signals.filter((x) => !wanted.includes(x)))
      expect(screen.queryByText(s.text)).toBeNull();
    const tab = await screen.findByRole('link', { name: /^Signals/ });
    await waitFor(() => {
      expect(tab.textContent.trim()).toBe(fresh === 0 ? 'Signals' : `Signals ${String(fresh)} new`);
    });
    unmount();
    const mineRows = mine(me);
    await open('/crm/signals?owner=@me');
    if (mineRows.length > 0) await screen.findByText(mineRows[0]?.text ?? '');
    else await screen.findByText('No signals yet.');
    await waitFor(() => {
      const mineList = screen.queryByRole('list', { name: 'Signals' });
      expect(mineList ? within(mineList).getAllByRole('listitem').length : 0).toBe(mineRows.length);
    });
  });

  /** `count` acknowledged signals, all newer than anything in the fixtures. */
  const recentAcknowledged = (count: number): void => {
    for (let n = 0; n < count; n += 1) {
      mockCrm.signals.push({
        id: `0192f3c0-0000-7000-8899-${String(n).padStart(12, '0')}`,
        company: 'C-1',
        source: 'web',
        rule: 'web_buying_signal',
        severity: 'info',
        text: `Read signal ${String(n).padStart(2, '0')}`,
        occurred_at: new Date(Date.UTC(2026, 9, 28, 0, n)).toISOString(),
        acknowledged_at: '2026-10-28T12:00:00.000Z',
        acknowledged_by: null,
        evidence: null,
      });
    }
  };

  it('shows an old new signal on the first screen even when 50 recent ones are read', async () => {
    for (const s of mockCrm.signals) s.acknowledged_at ??= '2026-10-27T09:00:00.000Z';
    const old = mockCrm.signals.find((s) => s.text === KESTREL_WEB);
    if (!old) throw new Error('fixture');
    old.acknowledged_at = null;
    old.occurred_at = '2026-01-01T00:00:00.000Z';
    recentAcknowledged(60);
    await open('/crm/signals');
    const row = await rowOf(KESTREL_WEB);
    expect(within(row).getByText('New')).toBeVisible();
    const rows = within(screen.getByRole('list', { name: 'Signals' })).getAllByRole('listitem');
    expect(rows[0]).toBe(row);
    expect(await screen.findByText('Read signal 59')).toBeVisible();
    expect(screen.getAllByRole('button', { name: 'Load more' })).toHaveLength(1);
  });

  it('shows the error of a failed later page with a Retry for that page', async () => {
    const user = userEvent.setup();
    for (const s of mockCrm.signals) s.acknowledged_at ??= '2026-10-27T09:00:00.000Z';
    recentAcknowledged(60);
    let failing = true;
    server.use(
      http.get('/api/v1/crm/signals', ({ request }) => {
        const url = new URL(request.url);
        if (failing && url.searchParams.has('cursor'))
          return HttpResponse.json({ title: 'Boom', status: 500 }, { status: 500 });
        return undefined;
      }),
    );
    await open('/crm/signals');
    await screen.findByText('Read signal 59');
    await user.click(await screen.findByRole('button', { name: 'Load more' }));
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(/could not be loaded/i);
    failing = false;
    await user.click(within(alert).getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('Read signal 00')).toBeVisible();
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('shows why an Acknowledge was rejected', async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/crm/signals/:id\\:acknowledge', () =>
        HttpResponse.json({ title: 'Nope', status: 500 }, { status: 500 }),
      ),
    );
    await open('/crm/signals');
    const row = within(await rowOf(KESTREL_WEB));
    await user.click(row.getByRole('button', { name: 'Acknowledge' }));
    expect(await row.findByRole('alert')).toHaveTextContent(/could not be acknowledged/i);
    expect(row.getByText('New')).toBeVisible();
  });
});
