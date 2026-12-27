import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { describe, expect, it } from 'vitest';
import { problem } from '@/mocks/http';
import { mockProduct } from '@/mocks/product-analytics';
import { runAxe } from '../axe';
import { open, server, setupProductWorld } from './harness';

setupProductWorld();

const NOW = '2026-10-19T08:00:00Z';

/** A registry definition of the fictional namespace; `draft` until approved. */
function define(name: string, over: Record<string, unknown> = {}): void {
  mockProduct.registry.defs.push({
    id: `00000000-0000-7000-8000-0000000000${String(mockProduct.registry.defs.length + 10)}`,
    namespace: 'acme',
    name,
    description: 'A member invited a colleague.',
    status: 'draft',
    source: 'app',
    properties: [
      { name: 'channel', value_type: 'string', required: true, pii_class: 'none' },
      { name: 'email', value_type: 'string', required: false, pii_class: 'pii', pii_rule: 'hash' },
    ],
    plan_version: 1,
    version: 1,
    created_at: NOW,
    updated_at: NOW,
    dependent_metrics: [{ key: 'MET-5', name: 'Invites per workspace' }],
    ...over,
  } as never);
}

const events = async () => within(await screen.findByRole('region', { name: 'Events' }));
const rowOf = async (name: string): Promise<HTMLElement> => {
  const button = await (await events()).findByRole('button', { name });
  const row = button.closest('tr');
  if (!row) throw new Error(`no row for ${name}`);
  return row;
};
const cells = (row: HTMLElement) =>
  within(row)
    .getAllByRole('cell')
    .map((c) => c.textContent);

describe('Catalog event registry (DT6b I5, PA-FR-07 to PA-FR-13)', { timeout: 20_000 }, () => {
  it('lists the events with status, owner, properties, volume and last seen', async () => {
    define('invite_sent', { owner_id: undefined });
    await open('/product/catalog');
    expect(cells(await rowOf('import_started'))).toEqual([
      'import_started',
      'Not in the registry',
      '–',
      '–',
      '3,390',
      'Oct 19, 2026',
    ]);
    // A definition nothing has sent yet is listed with a volume of 0.
    expect(cells(await rowOf('invite_sent'))).toEqual(['invite_sent', 'Draft', '–', '2', '0', '–']);
  });

  it('filters by status', async () => {
    const user = userEvent.setup();
    define('invite_sent');
    await open('/product/catalog');
    await rowOf('invite_sent');
    await user.click(screen.getByRole('combobox', { name: 'Event status' }));
    await user.click(await screen.findByRole('option', { name: 'Draft' }));
    const list = await events();
    expect(list.getAllByRole('row')).toHaveLength(2);
    expect(list.getByRole('button', { name: 'invite_sent' })).toBeVisible();
  });

  it('opens the definition drawer with properties, dependent metrics and the schema check', async () => {
    const user = userEvent.setup();
    define('invite_sent');
    const { router } = await open('/product/catalog');
    await user.click(await (await events()).findByRole('button', { name: 'invite_sent' }));
    const drawer = within(await screen.findByRole('dialog', { name: 'invite_sent' }));
    expect(router.state.location.search).toMatchObject({ event: 'acme/invite_sent' });
    expect(await drawer.findByText('A member invited a colleague.')).toBeVisible();
    const props = within(drawer.getByRole('region', { name: 'Properties' }));
    expect(props.getByRole('row', { name: /channel/ })).toHaveTextContent('Yes');
    expect(props.getByRole('row', { name: /email/ })).toHaveTextContent('pii, hash');
    expect(
      within(drawer.getByRole('region', { name: 'Used by metrics' })).getByRole('link', {
        name: 'Invites per workspace',
      }),
    ).toHaveAttribute('href', '/product/metrics/MET-5');
    const check = within(await drawer.findByRole('region', { name: 'Schema check' }));
    await waitFor(() => {
      expect(check.getByText('Violations').nextElementSibling).toHaveTextContent('22');
    });
    expect(check.getByText('Planned').nextElementSibling).toHaveTextContent('2,055');
  });

  it('approves a draft event with a guarded PATCH', async () => {
    const user = userEvent.setup();
    define('invite_sent');
    await open('/product/catalog?event=acme/invite_sent');
    const drawer = within(await screen.findByRole('dialog', { name: 'invite_sent' }));
    await user.click(await drawer.findByRole('button', { name: 'Approve' }));
    await waitFor(() => {
      expect(mockProduct.registry.defs.find((d) => d.name === 'invite_sent')?.status).toBe(
        'active',
      );
    });
    await waitFor(() => {
      expect(drawer.queryByRole('button', { name: 'Approve' })).toBeNull();
    });
    expect(drawer.getByText('Active')).toBeVisible();
  });

  it('deprecates an active event after a confirmation', async () => {
    const user = userEvent.setup();
    define('invite_sent', { status: 'active' });
    await open('/product/catalog?event=acme/invite_sent');
    const drawer = within(await screen.findByRole('dialog', { name: 'invite_sent' }));
    await user.click(await drawer.findByRole('button', { name: 'Deprecate' }));
    expect(mockProduct.registry.defs.find((d) => d.name === 'invite_sent')?.status).toBe('active');
    await user.click(drawer.getByRole('button', { name: 'Confirm deprecate' }));
    await waitFor(() => {
      expect(mockProduct.registry.defs.find((d) => d.name === 'invite_sent')?.status).toBe(
        'deprecated',
      );
    });
  });

  it('says who may deprecate when the server refuses', async () => {
    const user = userEvent.setup();
    define('invite_sent', { status: 'active' });
    server.use(
      http.post('/api/v1/analytics/catalog/events/:namespace/:name\\:deprecate', () =>
        problem(403, 'forbidden', 'Forbidden'),
      ),
    );
    await open('/product/catalog?event=acme/invite_sent');
    const drawer = within(await screen.findByRole('dialog', { name: 'invite_sent' }));
    await user.click(await drawer.findByRole('button', { name: 'Deprecate' }));
    await user.click(drawer.getByRole('button', { name: 'Confirm deprecate' }));
    expect(await drawer.findByRole('alert')).toHaveTextContent(
      'Only the owner or an administrator can deprecate this event.',
    );
  });

  it('says so when the event is not in the registry', async () => {
    server.use(
      http.get('/api/v1/analytics/catalog/events/:namespace/:name', () =>
        problem(404, 'not_found', 'Not found'),
      ),
    );
    await open('/product/catalog?event=acme/ghost_event');
    const drawer = within(await screen.findByRole('dialog', { name: 'ghost_event' }));
    expect(await drawer.findByText('This event is not in the registry yet.')).toBeVisible();
  });

  it('closes the drawer by clearing the event from the URL', async () => {
    const user = userEvent.setup();
    define('invite_sent');
    const { router } = await open('/product/catalog?event=acme/invite_sent');
    await screen.findByRole('dialog', { name: 'invite_sent' });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('event');
    });
  });

  it('opens the definition of the graph route /product/events?definition={id}', async () => {
    define('invite_sent');
    const id = mockProduct.registry.defs.find((d) => d.name === 'invite_sent')?.id ?? '';
    const { router } = await open(`/product/events?definition=${id}`);
    await screen.findByRole('dialog', { name: 'invite_sent' });
    expect(router.state.location.pathname).toBe('/product/catalog');
    expect(router.state.location.search).toMatchObject({ event: 'acme/invite_sent' });
  });

  it('says so when no definition has that id', async () => {
    define('invite_sent');
    await open('/product/events?definition=00000000-0000-7000-8000-00000000ffff');
    expect(
      await screen.findByText('This event definition does not exist or you cannot see it.'),
    ).toBeVisible();
  });

  it('has no serious accessibility violations', async () => {
    define('invite_sent');
    const { container } = await open('/product/catalog?event=acme/invite_sent');
    const drawer = within(await screen.findByRole('dialog', { name: 'invite_sent' }));
    await drawer.findByRole('region', { name: 'Properties' });
    expect(await runAxe(container)).toEqual([]);
  });
});
