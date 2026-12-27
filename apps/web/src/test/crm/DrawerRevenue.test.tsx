import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { open, server, setupCrmWorld, signIn } from './harness';

setupCrmWorld();

const drawerOf = (name: string) => screen.findByRole('dialog', { name });
const company = (key: string) => {
  const found = mockCrm.companies.find((c) => c.key === key);
  if (!found) throw new Error(`no ${key}`);
  return found;
};

describe('Company drawer: Revenue (P-D3)', { timeout: 20_000 }, () => {
  it('shows the MRR line and the movement lines for a holder', async () => {
    await open('/crm?peek=C-11');
    const drawer = within(await drawerOf('Pinecrest Games'));
    const section = within(await drawer.findByRole('region', { name: 'Revenue' }));
    // "$7,500 MRR" bold, then plan, interval from the API value, seats and since.
    await section.findByText('$7,500 MRR');
    expect(section.getByText('$7,500 MRR').tagName).toBe('B');
    expect(section.getByText(/Team, annual · 150 seats · paying since Sep 22/)).toBeVisible();
    // "Thu, Oct 22" while it is within a week of today, else "Oct 22" (the mockup's fmtDay).
    expect(
      section.getByText(/^(\w{3}, )?Oct 22: Expansion \+\$1,500 MRR \(120 → 150 seats\)$/),
    ).toBeVisible();
    // The mockup's Open button waits for the Revenue module (intentional difference).
    expect(section.queryByRole('button', { name: 'Open' })).toBeNull();
  });

  it('reads the monthly interval from the API value', async () => {
    await open('/crm?peek=C-8');
    const drawer = within(await drawerOf('Northwind Logistics'));
    const section = within(await drawer.findByRole('region', { name: 'Revenue' }));
    expect(await section.findByText(/Pilot, monthly · 24 seats/)).toBeVisible();
  });

  it('reads "Revenue hidden" for a viewer without the revenue data class', async () => {
    signIn(1);
    await open('/crm?peek=C-11');
    const drawer = within(await drawerOf('Pinecrest Games'));
    const section = within(await drawer.findByRole('region', { name: 'Revenue' }));
    expect(await section.findByText('Revenue hidden')).toBeVisible();
    expect(section.queryByText(/MRR/)).toBeNull();
  });

  it('says the figures are old while the Revenue plugin is off', async () => {
    server.use(
      http.get('/api/v1/companies/:key/revenue', () =>
        HttpResponse.json({
          state: 'shown',
          customers: [],
          movements: [],
          stale_since: '2026-10-20T09:00:00Z',
          totals: [
            {
              arr_cents: 90_000,
              currency: 'USD',
              intervals: ['month'],
              mrr_cents: 7_500,
              paying_since: null,
              plans: ['Team'],
              seats: 10,
              status: 'paying',
            },
          ],
        }),
      ),
    );
    await open('/crm?peek=C-11');
    const drawer = within(await drawerOf('Pinecrest Games'));
    const section = within(await drawer.findByRole('region', { name: 'Revenue' }));
    expect(
      await section.findByText(/^Revenue is off; figures from (\w{3}, )?Oct 20$/),
    ).toBeVisible();
    expect(section.getByText('$75 MRR')).toBeVisible();
  });

  it('draws no stale line while Revenue is on', async () => {
    await open('/crm?peek=C-11');
    const drawer = within(await drawerOf('Pinecrest Games'));
    const section = within(await drawer.findByRole('region', { name: 'Revenue' }));
    await section.findByText('$7,500 MRR');
    expect(section.queryByText(/Revenue is off/)).toBeNull();
  });

  it('draws nothing for a company with no revenue', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    await drawer.findByRole('heading', { name: 'Profile' });
    expect(drawer.queryByRole('region', { name: 'Revenue' })).toBeNull();
    expect(drawer.queryByText('Revenue hidden')).toBeNull();
  });
});

describe('Company drawer: Signals from analytics (P-D3)', { timeout: 20_000 }, () => {
  it('lists the signals as rows: icon, tag, text and the New pill', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    const section = within(await drawer.findByRole('region', { name: 'Signals from analytics' }));
    const text = await section.findByText(
      'Pricing page 3× and docs quickstart this week, 3 people',
    );
    const row = within(text.closest('[data-signal]') as HTMLElement);
    expect(row.getByText('Web')).toHaveClass('tag');
    expect(row.getByText('New')).toBeVisible();
    expect(row.getByTestId('signal-icon-web')).toBeInTheDocument();
    // An acknowledged one has no pill.
    const older = section.getByText('Trial workspace created Oct 17; reports generated for 1 repo');
    expect(within(older.closest('[data-signal]') as HTMLElement).queryByText('New')).toBeNull();
    expect(section.getAllByText('New')).toHaveLength(1);
  });

  it('says the mockup empty text when there are none', async () => {
    await open('/crm?peek=C-4');
    const drawer = within(await drawerOf('Brightline Health'));
    const section = within(await drawer.findByRole('region', { name: 'Signals from analytics' }));
    expect(
      await section.findByText(
        'No signals yet. Web visits and product usage appear here once someone from this company shows up.',
      ),
    ).toBeVisible();
  });

  it('sits before the Profile, after the title block, and Revenue before it', async () => {
    await open('/crm?peek=C-8');
    const drawer = within(await drawerOf('Northwind Logistics'));
    await drawer.findByRole('region', { name: 'Revenue' });
    const names = drawer
      .getAllByRole('region')
      .map((r) => r.getAttribute('aria-labelledby'))
      .map((id) => document.getElementById(id ?? '')?.textContent);
    const at = (n: string) => names.indexOf(n);
    expect(at('Revenue')).toBeGreaterThanOrEqual(0);
    expect(at('Revenue')).toBeLessThan(at('Signals from analytics'));
    expect(at('Signals from analytics')).toBeLessThan(at('Profile'));
  });
});

describe('Company drawer: Profile rows (P-D3)', { timeout: 20_000 }, () => {
  const rows = async (name: string) => {
    const drawer = within(await drawerOf(name));
    const profile = within(await drawer.findByRole('region', { name: 'Profile' }));
    return (label: string) => profile.getByText(label).nextElementSibling as HTMLElement;
  };

  it('the Workspace row reads "<account name> · N weekly active users", last in the profile', async () => {
    await open('/crm?peek=C-8');
    const row = await rows('Northwind Logistics');
    await waitFor(() => {
      expect(row('Workspace')).toHaveTextContent(/^northwind · 31 weekly active users$/);
    });
    expect(row('Workspace').querySelector('.font-mono')).toHaveTextContent('northwind');
    expect(screen.queryByText(/workspace:northwind/)).toBeNull();
    const labels = within(await screen.findByRole('region', { name: 'Profile' }))
      .getAllByText(/^(Existing customer|Pilot started|Workspace)$/)
      .map((n) => n.textContent);
    expect(labels.at(-1)).toBe('Workspace');
  });

  it('names an account without a name neutrally, never by its ref', async () => {
    const link = mockCrm.accounts.find((a) => a.company === 'C-8')?.link;
    if (!link) throw new Error('fixture');
    link.name = null;
    await open('/crm?peek=C-8');
    const row = await rows('Northwind Logistics');
    await waitFor(() => {
      expect(row('Workspace')).toHaveTextContent(/^Unnamed workspace · 31 weekly active users$/);
    });
    expect(screen.queryByText(/northwind$/)).toBeNull();
  });

  it('has no Workspace row without a linked account', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    const profile = within(await drawer.findByRole('region', { name: 'Profile' }));
    await profile.findByText('Existing customer');
    expect(profile.queryByText('Workspace')).toBeNull();
  });

  it('"Existing customer" reads Yes when the company pays, otherwise the stored value', async () => {
    await open('/crm?peek=C-8');
    const paying = await rows('Northwind Logistics');
    await waitFor(() => {
      expect(paying('Existing customer')).toHaveTextContent(/^Yes/);
    });
  });

  it('"Existing customer" shows the stored value when nothing pays', async () => {
    await open('/crm?peek=C-1');
    const row = await rows('Kestrel Robotics');
    expect(row('Existing customer')).toHaveTextContent(/^No/);
  });

  it('"Existing customer" derives Yes even when the stored value says No', async () => {
    // Northwind pays (the summary's customer_of); the stored answer is wrong.
    company('C-8').custom['existing_customer'] = false;
    await open('/crm?peek=C-8');
    const row = await rows('Northwind Logistics');
    await waitFor(() => {
      expect(row('Existing customer')).toHaveTextContent(/^Yes/);
    });
  });

  it('says the Revenue request failed and retries it, instead of drawing nothing', async () => {
    const user = userEvent.setup();
    let failing = true;
    server.use(
      http.get('/api/v1/companies/:key/revenue', () =>
        failing ? HttpResponse.json({ title: 'Boom', status: 500 }, { status: 500 }) : undefined,
      ),
    );
    await open('/crm?peek=C-11');
    const drawer = within(await drawerOf('Pinecrest Games'));
    const section = within(await drawer.findByRole('region', { name: 'Revenue' }));
    const alert = await section.findByRole('alert');
    expect(alert).toHaveTextContent(/could not be loaded/i);
    failing = false;
    await user.click(within(alert).getByRole('button', { name: 'Retry' }));
    expect(await section.findByText('$7,500 MRR')).toBeVisible();
  });

  it('says the company signals request failed and retries it', async () => {
    const user = userEvent.setup();
    let failing = true;
    server.use(
      http.get('/api/v1/crm/signals', ({ request }) =>
        failing && new URL(request.url).searchParams.has('company')
          ? HttpResponse.json({ title: 'Boom', status: 500 }, { status: 500 })
          : undefined,
      ),
    );
    await open('/crm?peek=C-1');
    const drawer = within(await drawerOf('Kestrel Robotics'));
    const section = within(await drawer.findByRole('region', { name: 'Signals from analytics' }));
    const alert = await section.findByRole('alert');
    expect(alert).toHaveTextContent(/could not be loaded/i);
    expect(section.queryByText(/No signals yet/)).toBeNull();
    failing = false;
    await user.click(within(alert).getByRole('button', { name: 'Retry' }));
    expect(await section.findByText(/Pricing page 3×/)).toBeVisible();
  });
});
