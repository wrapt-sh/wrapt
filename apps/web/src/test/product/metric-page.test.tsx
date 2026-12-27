import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { afterEach, describe, expect, it } from 'vitest';
import { problem } from '@/mocks/http';
import { mockProduct } from '@/mocks/product-analytics';
import { runAxe } from '../axe';
import { open, server, setupProductWorld, writesTo } from './harness';

setupProductWorld();

afterEach(() => {
  server.events.removeAllListeners();
});

const region = async (name: string) => within(await screen.findByRole('region', { name }));

async function view(key = 'MET-2', session?: { user: number }) {
  const opened = await open(`/product/metrics/${key}`, session);
  await screen.findByRole('heading', { level: 2 });
  return opened;
}

describe('Product analytics metric page (DT6b I5a, PA-FR-24)', () => {
  it('names the metric, its key and status, and states what it computes', async () => {
    await view();
    expect(screen.getByRole('heading', { level: 2, name: 'Activation rate' })).toBeVisible();
    const definition = await region('Definition');
    expect(
      definition.getByText('Workspaces that started an import within 7 days of signing up.'),
    ).toBeVisible();
    expect(definition.getByText('MET-2')).toBeVisible();
    expect(definition.getByText('Certified')).toBeVisible();
    await waitFor(() => {
      expect(definition.getByText(/Owner/)).toHaveTextContent('Maya Lind');
    });
  });

  it('shows the YAML of the definition', async () => {
    await view();
    const yaml = (await region('Definition')).getByRole('region', { name: 'YAML' });
    expect(yaml).toHaveTextContent('name: Activation rate');
    expect(yaml).toHaveTextContent('slug: activation_rate');
  });

  it('draws the metric through the chart kit', async () => {
    await view();
    expect(await screen.findByRole('figure', { name: 'Activation rate' })).toBeVisible();
  });

  it('lists the versions with the certified one marked', async () => {
    await view();
    const versions = await region('Versions');
    const rows = await versions.findAllByRole('row');
    expect(rows).toHaveLength(2);
    expect(within(rows[1] as HTMLElement).getAllByRole('cell')[0]).toHaveTextContent('v1');
    expect(within(rows[1] as HTMLElement).getByText('Certified')).toBeVisible();
  });

  it('lists what uses the metric, by title, with the keys of tracked entities', async () => {
    await view();
    const used = await region('Used by');
    expect(await used.findByText('Shorter onboarding')).toBeVisible();
    expect(used.getByText('AB-13')).toBeVisible();
    expect(used.getByText('Product health')).toBeVisible();
    expect(used.getByText(/running/)).toBeVisible();
  });

  it('says so when nothing uses the metric', async () => {
    await view('MET-3');
    expect(
      await (await region('Used by')).findByText('Nothing uses this metric yet.'),
    ).toBeVisible();
  });

  it('certifies a draft with its version as If-Match and shows it certified', async () => {
    const user = userEvent.setup();
    await view('MET-5');
    expect(screen.queryByRole('button', { name: 'Deprecate' })).not.toBeNull();
    await user.click(screen.getByRole('button', { name: 'Certify' }));
    await waitFor(() => {
      expect(writesTo(':certify')).toHaveLength(1);
    });
    const write = writesTo(':certify')[0];
    expect(write?.path).toBe('/api/v1/analytics/catalog/metrics/MET-5:certify');
    expect(write?.ifMatch).toBe('"1"');
    expect(write?.idempotencyKey).toBeTruthy();
    await waitFor(async () => {
      expect((await region('Definition')).getByText('Certified')).toBeVisible();
    });
    expect(screen.queryByRole('button', { name: 'Certify' })).toBeNull();
  });

  it('deprecates a certified metric after asking', async () => {
    const user = userEvent.setup();
    await view('MET-1');
    expect(screen.queryByRole('button', { name: 'Certify' })).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Deprecate' }));
    const dialog = await screen.findByRole('dialog');
    expect(writesTo(':deprecate')).toHaveLength(0);
    await user.click(within(dialog).getByRole('button', { name: 'Deprecate' }));
    await waitFor(() => {
      expect(writesTo(':deprecate')).toHaveLength(1);
    });
    expect(writesTo(':deprecate')[0]?.ifMatch).toBe('"1"');
    await waitFor(async () => {
      expect((await region('Definition')).getByText('Deprecated')).toBeVisible();
    });
    expect(screen.queryByRole('button', { name: 'Deprecate' })).toBeNull();
  });

  it('offers neither action on a deprecated metric', async () => {
    await view('MET-6');
    expect(screen.queryByRole('button', { name: 'Deprecate' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Certify' })).toBeVisible();
  });

  it('shows the server problem when certifying is refused', async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/analytics/catalog/metrics/:key\\:certify', () =>
        problem(403, 'forbidden', 'Only a certifier of the namespace can approve'),
      ),
    );
    await view('MET-5');
    await user.click(screen.getByRole('button', { name: 'Certify' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'You cannot certify this metric. The owner and a certifier of its namespace both approve it.',
    );
    expect(mockProduct.metrics.find((m) => m.key === 'MET-5')?.status).toBe('draft');
  });

  it('says the metric does not exist', async () => {
    await open('/product/metrics/MET-999');
    expect(await screen.findByText('This metric does not exist.')).toBeVisible();
  });

  it('keeps the Catalog tab as the way back', async () => {
    await view();
    const nav = await screen.findByRole('navigation', { name: 'Product analytics sections' });
    expect(within(nav).getByRole('link', { name: 'Catalog' })).toHaveAttribute(
      'href',
      '/product/catalog',
    );
  });

  it('has no serious accessibility violations', async () => {
    const { container } = await view();
    await screen.findByRole('figure', { name: 'Activation rate' });
    await (await region('Used by')).findByText('Shorter onboarding');
    expect(await runAxe(container)).toEqual([]);
  });
});
