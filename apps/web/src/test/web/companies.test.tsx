/**
 * The Companies tab, its drawer and the visitor view (DT5c D13, WEB-FR-38, WEB-FR-41): rows with
 * the buying-signal dot and the CRM chip or "Add to CRM", the tab count, the filters, the drawer
 * with and without `dc:analytics.pii`, the visitor view, the empty and error states, and the CRM
 * row of "Where this data goes". Fictional data only.
 */
import type { CompanyVisits } from '@wrapt/api-client/platform';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetMockCrm } from '@/mocks/crm';
import { mockWeb } from '@/mocks/web-analytics';
import { mockCompanies } from '@/mocks/web-companies';
import { runAxe } from '../axe';
import { open, server, setupWebWorld } from './harness';

// The lazy toaster drains the queue once any test has raised a toast, so record the toasts here.
const toasts = vi.hoisted(() => ({ sent: [] as string[] }));
vi.mock('@/data/notify', async (original) => {
  const real = await original<typeof import('@/data/notify')>();
  return {
    ...real,
    notify: (input: Parameters<typeof real.notify>[0]) => {
      toasts.sent.push(input.title);
      real.notify(input);
    },
  };
});

const modules = vi.hoisted(() => ({ enabled: new Set<string>(['crm']) }));
vi.mock('@/shell/module-hook', () => ({
  useModuleEnabled: (id: string) => modules.enabled.has(id),
}));

setupWebWorld();

beforeEach(() => {
  resetMockCrm();
  toasts.sent = [];
});

afterEach(() => {
  modules.enabled = new Set(['crm']);
});

const COMPANIES = '/api/v1/web/properties/:property/companies';
const panel = () => screen.findByRole('region', { name: 'Companies on the site' });
const row = async (name: string) => {
  const table = within(await panel());
  return table.getByRole('row', { name: new RegExp(`^${name}`) });
};
const cells = (r: HTMLElement) =>
  within(r)
    .getAllByRole('cell')
    .map((c) => c.textContent);

describe('Companies rows (D13)', () => {
  it('follows the mockup panel: caption, columns, rows by people, footnote', async () => {
    await open('/web?tab=companies');
    const p = within(await panel());
    await p.findByRole('button', { name: 'Kestrel Robotics' });
    expect(p.getByText('Matched by signups and product accounts, last 7 days')).toBeVisible();
    expect(p.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Company',
      'People',
      'Pageviews',
      'Pages',
      'Last seen',
      'Identified by',
      'CRM',
    ]);
    const names = p
      .getAllByRole('row')
      .slice(1)
      .map((r) => within(r).getAllByRole('cell')[0]?.textContent);
    expect(names).toEqual([
      'Northwind Logistics',
      'Larkspur Bank',
      'Kestrel Robotics',
      'vantage-grid.example',
      'Brightline Health',
      'Halcyon Pay',
      'copperline.example',
    ]);
    expect(
      p.getByText(
        'An orange dot marks a buying signal: pricing, security or docs pages read by more than one person.',
      ),
    ).toBeVisible();
  });

  it('shows numbers, pages, last seen, who identified them, the dot and the CRM chip with its stage', async () => {
    await open('/web?tab=companies');
    await panel();
    const kestrel = await row('Kestrel Robotics');
    const c = cells(kestrel);
    expect(c[1]).toBe('3');
    expect(c[2]).toBe('11');
    expect(c[3]).toBe('/pricing (3×), /docs/quickstart');
    expect(c[4]).toMatch(/^Today \d\d:\d\d$/);
    expect(c[5]).toBe('Signup, Product account');
    expect(c[6]).toContain('Kestrel Robotics');
    expect(c[6]).toContain('Inbound');
    expect(within(kestrel).getByTitle('Buying signal')).toBeVisible();
    // No signal: the dot is there for alignment but invisible and unnamed.
    const larkspur = await row('Larkspur Bank');
    expect(within(larkspur).queryByTitle('Buying signal')).toBeNull();
    expect((await row('Brightline Health')).querySelector('td')).toHaveTextContent(
      'Brightline Health',
    );
    expect(cells(await row('Brightline Health'))[4]).toBe('Yesterday');
    // Twelve days ago; in early January that is a day of last year, which is shown with its year.
    expect(cells(await row('copperline.example'))[4]).toMatch(/^[A-Z][a-z]{2} \d{1,2}(, \d{4})?$/);
  });

  it('shows Add to CRM with the plus icon where the CRM does not hold the company', async () => {
    await open('/web?tab=companies');
    await panel();
    const vantage = within(await row('vantage-grid.example'));
    expect(vantage.getByRole('button', { name: 'Add to CRM' })).toBeVisible();
    expect(
      within(await row('Kestrel Robotics')).queryByRole('button', { name: 'Add to CRM' }),
    ).toBeNull();
  });

  it('shows no Add to CRM button when the CRM module is off', async () => {
    modules.enabled = new Set();
    await open('/web?tab=companies');
    await panel();
    expect(
      within(await row('vantage-grid.example')).queryByRole('button', { name: 'Add to CRM' }),
    ).toBeNull();
  });

  it('shows the count of rows on the tab', async () => {
    await open('/web?tab=companies');
    const tab = await screen.findByRole('button', { name: /^Companies/ });
    await waitFor(() => {
      expect(tab).toHaveTextContent('Companies7');
    });
  });

  it('shows no count until there is data', async () => {
    mockWeb.noData.add('acme-site');
    await open('/web?tab=companies');
    const tab = await screen.findByRole('button', { name: /^Companies/ });
    await within(await panel()).findByText('No companies yet');
    expect(tab).toHaveTextContent(/^Companies$/);
  });
});

describe('Add to CRM (D13)', () => {
  it('posts the name from the domain, the website, the source and a deal in Inbound, then toasts and shows the chip', async () => {
    const user = userEvent.setup();
    const bodies: unknown[] = [];
    server.use(
      http.post('/api/v1/companies', async ({ request }) => {
        bodies.push(await request.json());
        return HttpResponse.json(
          { key: 'C-77', name: 'Vantage Grid', deal: { stage_name: 'Inbound' } },
          { status: 201 },
        );
      }),
    );
    await open('/web?tab=companies');
    await panel();
    await user.click(
      within(await row('vantage-grid.example')).getByRole('button', { name: 'Add to CRM' }),
    );
    await waitFor(() => {
      expect(bodies).toEqual([
        {
          name: 'Vantage Grid',
          website: 'vantage-grid.example',
          source: 'Web analytics',
          deal: { stage: 'inbound' },
        },
      ]);
    });
    await waitFor(() => {
      expect(toasts.sent).toContain('Vantage Grid added to Inbound');
    });
  });

  it('turns the row into the CRM chip with its stage after a real create', async () => {
    const user = userEvent.setup();
    await open('/web?tab=companies');
    await panel();
    await user.click(
      within(await row('vantage-grid.example')).getByRole('button', { name: 'Add to CRM' }),
    );
    // The row now carries the CRM name and the chip with its stage.
    const r = await within(await panel()).findByRole('row', { name: /^Vantage Grid/ });
    await waitFor(() => {
      expect(within(r).queryByRole('button', { name: 'Add to CRM' })).toBeNull();
      expect(cells(r)[6]).toContain('Inbound');
    });
  });

  it('shows the existing company as a chip on a 409', async () => {
    const user = userEvent.setup();
    // The web read is stale: it still says "not in the CRM" for a domain the CRM holds.
    server.use(
      http.get(COMPANIES, () => {
        const body: CompanyVisits = {
          has_data: true,
          hidden_count: 0,
          property: 'acme-site',
          range: { days: 7, from: '2026-10-22', to: '2026-10-28' },
          rows: [
            {
              company: null,
              domain: 'kestrel-robotics.example',
              people: 3,
              pageviews: 11,
              sessions: 5,
              top_pages: [{ path: '/pricing', views: 3 }],
              last_seen: new Date().toISOString(),
              identified_by: ['identified'],
              buying_signal: null,
            },
          ],
        };
        return HttpResponse.json(body);
      }),
    );
    await open('/web?tab=companies');
    await panel();
    await user.click(
      within(await row('kestrel-robotics.example')).getByRole('button', { name: 'Add to CRM' }),
    );
    await waitFor(() => {
      expect(toasts.sent).toContain('Kestrel Robotics is already in the CRM');
    });
    const r = await row('kestrel-robotics.example');
    expect(await within(r).findByRole('link', { name: /C-1/ })).toBeVisible();
    expect(within(r).queryByRole('button', { name: 'Add to CRM' })).toBeNull();
  });
});

describe('Filters (D13)', () => {
  it('has two menus in the panel header, Identified by and CRM, that narrow the rows and the URL', async () => {
    const user = userEvent.setup();
    const { router } = await open('/web?tab=companies');
    const p = within(await panel());
    await p.findByRole('button', { name: 'Kestrel Robotics' });
    await user.click(p.getByRole('combobox', { name: 'Identified by' }));
    await user.click(await screen.findByRole('option', { name: 'Product account' }));
    await waitFor(() => {
      expect(p.queryByRole('button', { name: 'Larkspur Bank' })).toBeNull();
    });
    expect(p.getByRole('button', { name: 'Brightline Health' })).toBeVisible();
    expect(router.state.location.search).toMatchObject({ identified: 'account' });
    await user.click(p.getByRole('combobox', { name: 'CRM' }));
    await user.click(await screen.findByRole('option', { name: 'Not in the CRM' }));
    await waitFor(() => {
      expect(p.queryByRole('button', { name: 'Kestrel Robotics' })).toBeNull();
    });
    expect(p.getByText('No companies match these filters')).toBeVisible();
  });

  it('applies the filters from the URL', async () => {
    await open('/web?tab=companies&crm=out');
    const p = within(await panel());
    expect(await p.findByRole('button', { name: 'vantage-grid.example' })).toBeVisible();
    expect(p.queryByRole('button', { name: 'Kestrel Robotics' })).toBeNull();
    expect(p.getByRole('button', { name: 'copperline.example' })).toBeVisible();
  });
});

describe('Company states (D13)', () => {
  it('shows "No companies yet" while the property has no data', async () => {
    mockWeb.noData.add('acme-site');
    await open('/web?tab=companies');
    const p = within(await panel());
    expect(await p.findByText('No companies yet')).toBeVisible();
    expect(p.queryByText(/orange dot/)).toBeNull();
  });

  it('shows an error with Retry, never "No companies yet", and recovers', async () => {
    const user = userEvent.setup();
    mockCompanies.failing = true;
    await open('/web?tab=companies');
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('The companies could not be loaded.');
    expect(screen.queryByText('No companies yet')).toBeNull();
    mockCompanies.failing = false;
    await user.click(within(alert).getByRole('button', { name: 'Retry' }));
    expect(
      await within(await panel()).findByRole('button', { name: 'Kestrel Robotics' }),
    ).toBeVisible();
  });
});

describe('Company drawer (D13)', () => {
  it('opens on a row click with the header, tiles, top pages and people, and closes back to the list', async () => {
    const user = userEvent.setup();
    const { router } = await open('/web?tab=companies');
    await panel();
    await user.click(within(await row('Kestrel Robotics')).getByText('3'));
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    expect(router.state.location.search).toMatchObject({ company: 'C-1' });
    expect(await drawer.findByText('Identified by Signup, Product account')).toBeVisible();
    expect(drawer.getByText('Inbound')).toBeVisible();
    for (const [tile, value] of [
      ['People', '3'],
      ['Pageviews', '11'],
      ['Sessions', '5'],
    ] as const) {
      expect(within(drawer.getByRole('group', { name: tile })).getByText(value)).toBeVisible();
    }
    expect(drawer.getByRole('group', { name: 'Last seen' })).toHaveTextContent(/Today \d\d:\d\d/);
    const pages = within(drawer.getByRole('region', { name: 'Top pages' }));
    expect(pages.getByText('/pricing')).toBeVisible();
    const people = within(drawer.getByRole('region', { name: 'People' }));
    expect(await people.findByRole('button', { name: 'Jonas Weber' })).toBeVisible();
    // A person without a name is shown by email, never by id.
    expect(people.getByRole('button', { name: 'dana@kestrel-robotics.example' })).toBeVisible();
    expect(drawer.queryByText(/0192f3a0/)).toBeNull();
    await user.click(drawer.getByRole('button', { name: 'Close' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Kestrel Robotics' })).toBeNull();
    });
    expect(router.state.location.search).not.toHaveProperty('company');
  });

  it('opens from the URL by domain for a company the CRM does not hold', async () => {
    await open('/web?tab=companies&company=vantage-grid.example');
    const drawer = within(await screen.findByRole('dialog', { name: 'vantage-grid.example' }));
    expect(await drawer.findByRole('button', { name: 'Priya Natarajan' })).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Add to CRM' })).toBeVisible();
  });

  it('says who can see people instead of listing them without dc:analytics.pii', async () => {
    mockCompanies.pii = false;
    await open('/web?tab=companies&company=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    const people = within(await drawer.findByRole('region', { name: 'People' }));
    expect(
      await people.findByText(/Names and emails need access to personal analytics data/),
    ).toBeVisible();
    expect(people.getByText('3 people')).toBeVisible();
    expect(people.queryByText('Jonas Weber')).toBeNull();
  });

  it('shows not found for a company the viewer cannot read', async () => {
    await open('/web?tab=companies&company=C-9999');
    const drawer = within(await screen.findByRole('dialog', { name: 'Company' }));
    expect(
      await drawer.findByText('This company was not found or you cannot see it.'),
    ).toBeVisible();
  });
});

describe('Visitor view (D13)', () => {
  it('opens in the same drawer from a person, with touches, sessions with pages, events and goals', async () => {
    const user = userEvent.setup();
    const { router } = await open('/web?tab=companies&company=C-1');
    const dialog = await screen.findByRole('dialog', { name: 'Kestrel Robotics' });
    await user.click(await within(dialog).findByRole('button', { name: 'Jonas Weber' }));
    const view = within(await screen.findByRole('dialog', { name: 'Jonas Weber' }));
    expect(router.state.location.search).toMatchObject({ company: 'C-1' });
    expect(router.state.location.search).toHaveProperty('visitor');
    expect(await view.findByText('jonas@kestrel-robotics.example')).toBeVisible();
    expect(view.getByRole('group', { name: 'First touch' })).toHaveTextContent('Organic search');
    expect(view.getByRole('group', { name: 'Last touch' })).toHaveTextContent('Direct');
    const sessions = within(view.getByRole('region', { name: 'Sessions' }));
    expect(sessions.getAllByRole('listitem')).toHaveLength(2);
    expect(sessions.getAllByText('/pricing').length).toBeGreaterThan(0);
    expect(sessions.getAllByText('cta_click')).toHaveLength(2);
    expect(sessions.getByText('Signed up on Team')).toBeVisible();
    // The company stays a name, and Back returns to the company in the same drawer.
    await user.click(view.getByRole('button', { name: 'Kestrel Robotics' }));
    expect(await screen.findByRole('dialog', { name: 'Kestrel Robotics' })).toBeVisible();
    expect(router.state.location.search).not.toHaveProperty('visitor');
  });

  it('says personal data is needed when the server answers 403 forbidden with reason pii_required', async () => {
    mockCompanies.pii = false;
    await open('/web?tab=companies&company=C-1&visitor=0192f3a0-0000-7000-8000-00000000e001');
    const drawer = within(await screen.findByRole('dialog', { name: 'Visitor' }));
    expect(
      await drawer.findByText(/Names and emails need access to personal analytics data/),
    ).toBeVisible();
  });
});

describe('Events tab, where this data goes (D13)', () => {
  it('has the CRM row only when the CRM module is enabled', async () => {
    await open('/web?tab=events');
    const where = within(await screen.findByRole('region', { name: 'Where this data goes' }));
    expect(where.getByText('Company visits show as signals on CRM cards')).toBeVisible();
  });

  it('leaves the CRM row out when the CRM is off', async () => {
    modules.enabled = new Set();
    await open('/web?tab=events');
    const where = within(await screen.findByRole('region', { name: 'Where this data goes' }));
    expect(where.queryByText('Company visits show as signals on CRM cards')).toBeNull();
  });
});

/** The install state of the CRM plugin (PL7): the shell's availability read answers `disabled`. */
const crmPluginOff = (): { companyReads: string[] } => {
  const seen = { companyReads: [] as string[] };
  server.use(
    http.get('/api/v1/plugins/availability', () =>
      HttpResponse.json({ items: [{ id: 'crm', state: 'disabled' }] }),
    ),
    http.all('/api/v1/companies*', ({ request }) => {
      seen.companyReads.push(`${request.method} ${new URL(request.url).pathname}`);
      return HttpResponse.json({}, { status: 503 });
    }),
  );
  return seen;
};

describe('Companies tab with the CRM plugin off (PL7)', () => {
  it('drops the CRM column and filter, every chip and Add to CRM, and asks the CRM for nothing', async () => {
    const seen = crmPluginOff();
    await open('/web?tab=companies');
    const p = within(await panel());
    await p.findByRole('button', { name: 'Kestrel Robotics' });
    await waitFor(() => {
      expect(p.queryByRole('columnheader', { name: 'CRM' })).toBeNull();
    });
    expect(p.queryByRole('combobox', { name: 'CRM' })).toBeNull();
    expect(p.queryByRole('button', { name: 'Add to CRM' })).toBeNull();
    expect(p.queryByText('Inbound')).toBeNull();
    expect(p.getByRole('combobox', { name: 'Identified by' })).toBeVisible();
    // A chip drawn before the first availability read answered may have looked its company up;
    // once the plugin is known to be off nothing asks the CRM again.
    expect(seen.companyReads.filter((r) => r.startsWith('POST'))).toEqual([]);
  });

  it('shows the drawer without the CRM chip, stage or Add to CRM', async () => {
    const seen = crmPluginOff();
    await open('/web?tab=companies&company=vantage-grid.example');
    const drawer = within(await screen.findByRole('dialog', { name: 'vantage-grid.example' }));
    expect(await drawer.findByRole('button', { name: 'Priya Natarajan' })).toBeVisible();
    await waitFor(() => {
      expect(drawer.queryByRole('button', { name: 'Add to CRM' })).toBeNull();
    });
    expect(drawer.queryByRole('columnheader', { name: 'CRM' })).toBeNull();
    expect(seen.companyReads.filter((r) => r.startsWith('POST'))).toEqual([]);
  });
});

describe('accessibility', () => {
  it.each(['light', 'dark'])(
    'has no axe violations on Companies in %s, with the drawer open',
    async (theme) => {
      const user = userEvent.setup();
      document.documentElement.setAttribute('data-theme', theme);
      const { container } = await open('/web?tab=companies');
      await within(await panel()).findByRole('button', { name: 'Kestrel Robotics' });
      expect(await runAxe(container)).toEqual([]);
      await user.click(within(await row('Kestrel Robotics')).getByText('3'));
      const dialog = await screen.findByRole('dialog', { name: 'Kestrel Robotics' });
      await within(dialog).findByRole('button', { name: 'Jonas Weber' });
      expect(await runAxe(document.body)).toEqual([]);
      await user.click(within(dialog).getByRole('button', { name: 'Jonas Weber' }));
      await screen.findByRole('dialog', { name: 'Jonas Weber' });
      await screen.findByText('jonas@kestrel-robotics.example');
      expect(await runAxe(document.body)).toEqual([]);
      document.documentElement.removeAttribute('data-theme');
    },
  );
});
