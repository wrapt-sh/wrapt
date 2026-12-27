import { screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockCrm, seedMockPricingDemo } from '@/mocks/crm';
import { open, server, setupCrmWorld } from './harness';

/*
 * CRM with the Revenue plugin off (PL7): the pricing screens read the catalog and the sources
 * from Revenue, so while Revenue is not enabled they send no request to /api/v1/revenue, draw no
 * link to a /revenue screen and say so in a short sentence. CRM's own routes keep working.
 */

const mocks = vi.hoisted(() => ({ revenue: true }));

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: (plugin: string) => (plugin === 'revenue' ? mocks.revenue : true),
}));

setupCrmWorld();

const sent: string[] = [];
const onStart = ({ request }: { request: Request }) => {
  sent.push(new URL(request.url).pathname);
};

beforeEach(() => {
  seedMockPricingDemo();
  mocks.revenue = false;
  sent.length = 0;
  server.events.on('request:start', onStart);
});

afterEach(() => {
  server.events.removeListener('request:start', onStart);
  mocks.revenue = true;
});

const revenueRequests = () => sent.filter((path) => path.startsWith('/api/v1/revenue'));

describe('Admin pricing with Revenue off (PL7)', { timeout: 30_000 }, () => {
  it('asks Revenue for nothing, links to no Revenue screen and still shows the rest', async () => {
    await open('/admin/crm.pricing');
    const settings = within(await screen.findByRole('region', { name: 'Pipeline pricing' }));
    expect(await settings.findByText('Revenue is not enabled')).toBeVisible();
    expect(
      await screen.findByText('Revenue is not enabled, so the offered prices are unavailable.'),
    ).toBeVisible();
    // The module rail (a <nav>) lists the modules the shell knows; the screen itself links to none.
    expect(within(screen.getByRole('main')).queryByRole('link', { name: /Revenue/ })).toBeNull();
    expect(screen.queryByRole('region', { name: 'Offered prices' })).toBeNull();
    expect(await screen.findByRole('region', { name: 'Win probability by stage' })).toBeVisible();
    expect(revenueRequests()).toEqual([]);
  });
});

describe('Deal value with Revenue off (PL7)', { timeout: 30_000 }, () => {
  it('disables the price picker, says why and sends no catalog request', async () => {
    const company = mockCrm.companies.find((c) => c.name === 'Larkspur Bank');
    if (!company) throw new Error('no Larkspur Bank');
    await open(`/crm?peek=${company.key}`);
    const section = within(await screen.findByRole('region', { name: 'Deal value' }));
    await waitFor(() => {
      expect(section.getByText('Revenue is not enabled, so prices are unavailable')).toBeVisible();
    });
    expect(revenueRequests()).toEqual([]);
  });
});
