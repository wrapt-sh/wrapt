import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { open, server, setupCrmWorld, writesTo } from './harness';

setupCrmWorld();

const dialogOf = () => screen.findByRole('dialog', { name: 'New company' });

describe('New company dialog (S6)', { timeout: 20_000 }, () => {
  it('follows the mockup modal', async () => {
    await open('/crm?new=1');
    const dialog = within(await dialogOf());
    expect(
      dialog.getByText(
        'Lands in Inbound. Web and product signals attach automatically once its domain is known.',
      ),
    ).toBeVisible();
    expect(dialog.getByRole('textbox', { name: 'Company name' })).toHaveAttribute(
      'placeholder',
      'Company name',
    );
    expect(dialog.getByLabelText('Website')).toHaveAttribute(
      'placeholder',
      'Website, e.g. example.com',
    );
    expect(dialog.getByRole('button', { name: 'Stage: Inbound' })).toBeVisible();
    expect(dialog.getByRole('button', { name: /^Owner: / })).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Seats: not set' })).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Cancel' })).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Add company' })).toBeVisible();
  });

  it('creates the company in Inbound, closes, and toasts with an Open action', async () => {
    const user = userEvent.setup();
    const { router } = await open('/crm?new=1');
    const dialog = within(await dialogOf());
    await user.type(dialog.getByRole('textbox', { name: 'Company name' }), 'Zephyr Labs');
    await user.type(dialog.getByLabelText('Website'), 'zephyr-labs.example');
    await user.click(dialog.getByRole('button', { name: 'Seats: not set' }));
    await user.type(
      await screen.findByRole('spinbutton', { name: 'Number of seats' }),
      '12{Enter}',
    );
    await user.click(dialog.getByRole('button', { name: 'Add company' }));
    await waitFor(() => {
      expect(writesTo('/companies')).toHaveLength(1);
    });
    expect(writesTo('/companies')[0]?.body).toMatchObject({
      name: 'Zephyr Labs',
      website: 'zephyr-labs.example',
      custom: { seats: 12 },
    });
    const created = mockCrm.companies.find((c) => c.name === 'Zephyr Labs');
    const deal = mockCrm.deals.find((d) => d.company === created?.key);
    expect(deal?.stage).toBe('inbound');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'New company' })).toBeNull();
    });
    expect(router.state.location.search).not.toHaveProperty('new');
    expect(await screen.findByText('Zephyr Labs added to Inbound')).toBeVisible();
    await user.click(await screen.findByRole('button', { name: 'Open' }));
    await waitFor(() => {
      expect(router.state.location.search.peek).toBe(created?.key);
    });
  });

  it('puts the company in the stage of the "+ Add" column', async () => {
    const user = userEvent.setup();
    await open('/crm?new=1&stage=demo');
    const dialog = within(await dialogOf());
    await user.type(dialog.getByRole('textbox', { name: 'Company name' }), 'Plover Systems');
    await user.click(dialog.getByRole('button', { name: 'Add company' }));
    await waitFor(() => {
      expect(writesTo('/companies')).toHaveLength(1);
    });
    expect(writesTo('/companies')[0]?.body).toMatchObject({ deal: { stage: 'demo' } });
    const created = mockCrm.companies.find((c) => c.name === 'Plover Systems');
    expect(mockCrm.deals.find((d) => d.company === created?.key)?.stage).toBe('demo');
    expect(await screen.findByText('Plover Systems added to Demo')).toBeVisible();
  });

  it('puts the company in the stage picked from the Stage pill', async () => {
    const user = userEvent.setup();
    await open('/crm?new=1');
    const dialog = within(await dialogOf());
    await user.type(dialog.getByRole('textbox', { name: 'Company name' }), 'Heron Works');
    const stagePill = await dialog.findByRole('button', { name: 'Stage: Inbound' });
    await waitFor(() => {
      expect(stagePill).toBeEnabled();
    });
    await user.click(stagePill);
    const list = await screen.findByRole('dialog', { name: 'Stage' });
    await user.click(await within(list).findByRole('option', { name: 'Demo' }));
    await user.click(dialog.getByRole('button', { name: 'Add company' }));
    await waitFor(() => {
      expect(writesTo('/companies')).toHaveLength(1);
    });
    expect(writesTo('/companies')[0]?.body).toMatchObject({ deal: { stage: 'demo' } });
    expect(await screen.findByText('Heron Works added to Demo')).toBeVisible();
  });

  it('asks for the name first', async () => {
    const user = userEvent.setup();
    await open('/crm?new=1');
    const dialog = within(await dialogOf());
    await user.click(dialog.getByRole('button', { name: 'Add company' }));
    expect(await dialog.findByText('Add the company name.')).toBeVisible();
    expect(writesTo('/companies')).toHaveLength(0);
  });

  it('shows "Already in the CRM" as soon as the typed domain resolves, and Open goes to the peek', async () => {
    const user = userEvent.setup();
    const { router } = await open('/crm?new=1');
    const dialog = within(await dialogOf());
    await user.type(
      dialog.getByLabelText('Website'),
      'https://www.kestrel-robotics.example/pricing',
    );
    const note = await dialog.findByText(/Already in the CRM as/);
    // The chip's name arrives with its own read (the layout no longer preloads 200 companies).
    expect(
      await within(note.parentElement as HTMLElement).findByText(/Kestrel Robotics/),
    ).toBeVisible();
    await user.click(dialog.getByRole('button', { name: 'Open' }));
    await waitFor(() => {
      expect(router.state.location.search.peek).toBe('C-1');
    });
    expect(router.state.location.search).not.toHaveProperty('new');
  });

  it('does not say it for a new domain', async () => {
    const user = userEvent.setup();
    await open('/crm?new=1');
    const dialog = within(await dialogOf());
    await user.type(dialog.getByLabelText('Website'), 'nobody.example');
    await new Promise((r) => setTimeout(r, 700));
    expect(dialog.queryByText(/Already in the CRM/)).toBeNull();
  });

  it('shows the same answer when the create answers 409 with the existing company', async () => {
    const user = userEvent.setup();
    // The live check misses (a race), so only the create can tell.
    server.use(http.get('/api/v1/crm/resolve', () => HttpResponse.json({ rule: 'none' })));
    await open('/crm?new=1');
    const dialog = within(await dialogOf());
    await user.type(dialog.getByRole('textbox', { name: 'Company name' }), 'Kestrel again');
    await user.type(dialog.getByLabelText('Website'), 'kestrel-robotics.example');
    await user.click(dialog.getByRole('button', { name: 'Add company' }));
    expect(await dialog.findByText(/Already in the CRM as/)).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Open' })).toBeVisible();
    expect(screen.getByRole('dialog', { name: 'New company' })).toBeVisible();
  });

  it('uses a new idempotency key for a corrected body after a rejection', async () => {
    const user = userEvent.setup();
    const keys: string[] = [];
    const watch = ({ request }: { request: Request }) => {
      if (request.method === 'POST' && new URL(request.url).pathname === '/api/v1/companies')
        keys.push(request.headers.get('Idempotency-Key') ?? '');
    };
    server.events.on('request:start', watch);
    server.use(http.get('/api/v1/crm/resolve', () => HttpResponse.json({ rule: 'none' })));
    await open('/crm?new=1');
    const dialog = within(await dialogOf());
    // First attempt: the website is already taken (409), which the backend caches under the key.
    await user.type(dialog.getByRole('textbox', { name: 'Company name' }), 'Kestrel again');
    await user.type(dialog.getByLabelText('Website'), 'kestrel-robotics.example');
    await user.click(dialog.getByRole('button', { name: 'Add company' }));
    expect(await dialog.findByText(/Already in the CRM as/)).toBeVisible();
    // The corrected form: another website, so another body.
    await user.clear(dialog.getByLabelText('Website'));
    await user.type(dialog.getByLabelText('Website'), 'fresh-start.example');
    await user.click(dialog.getByRole('button', { name: 'Add company' }));
    await waitFor(() => {
      expect(mockCrm.companies.some((c) => c.name === 'Kestrel again')).toBe(true);
    });
    expect(dialog.queryByRole('alert')).toBeNull();
    server.events.removeListener('request:start', watch);
    expect(keys).toHaveLength(2);
    expect(keys[0]).not.toBe(keys[1]);
  });

  it('reopening the dialog starts with a fresh key', async () => {
    const user = userEvent.setup();
    const keys: string[] = [];
    const watch = ({ request }: { request: Request }) => {
      if (request.method === 'POST' && new URL(request.url).pathname === '/api/v1/companies')
        keys.push(request.headers.get('Idempotency-Key') ?? '');
    };
    server.events.on('request:start', watch);
    await open('/crm?new=1');
    mockCrm.failNext = { status: 422, code: 'validation_failed' };
    let dialog = within(await dialogOf());
    await user.type(dialog.getByRole('textbox', { name: 'Company name' }), 'Reopened Co');
    await user.click(dialog.getByRole('button', { name: 'Add company' }));
    await dialog.findByRole('alert');
    await user.click(dialog.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'New company' })).toBeNull();
    });
    await user.click(await screen.findByRole('button', { name: /New company/ }));
    dialog = within(await dialogOf());
    await user.type(dialog.getByRole('textbox', { name: 'Company name' }), 'Reopened Co');
    await user.click(dialog.getByRole('button', { name: 'Add company' }));
    await waitFor(() => {
      expect(keys).toHaveLength(2);
    });
    server.events.removeListener('request:start', watch);
    expect(keys[0]).not.toBe(keys[1]);
  });

  it('Cancel closes the dialog without writing', async () => {
    const user = userEvent.setup();
    const { router } = await open('/crm?new=1&stage=demo');
    const dialog = within(await dialogOf());
    await user.click(dialog.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'New company' })).toBeNull();
    });
    expect(router.state.location.search).not.toHaveProperty('new');
    expect(router.state.location.search).not.toHaveProperty('stage');
    expect(writesTo('/companies')).toHaveLength(0);
  });
});
