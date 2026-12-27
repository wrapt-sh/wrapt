import { cleanup, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { renderPage } from '../components/page-test-kit';
import { installServer, respondWith } from '../components/test-kit';
import manifest from '../manifest';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('../components/page-test-kit');
  return {
    ...kit.pageSdkMock(await importOriginal<Record<string, unknown>>()),
    EntityLink: ({ children }: { children: ReactNode }) => <a href="/r/x">{children}</a>,
    useStepUp: () => ({ required: false, handle: () => false, dismiss: vi.fn(), prompt: null }),
  };
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('../components/test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { CampaignsAdminSection } = await import('./CampaignsAdminSection');

installServer();
afterEach(cleanup);

describe('the Campaigns admin section', () => {
  it('is declared for admins only, in the manifest', () => {
    expect(manifest.admin).toHaveLength(1);
    expect(manifest.admin[0]).toMatchObject({ title: 'Campaigns', roles: ['admin'] });
  });

  it('starts on the Currency tab and has a Templates tab', async () => {
    respondWith(() => ({ body: { currency: 'USD', other_currency_rows: null } }));
    const user = userEvent.setup();
    renderPage(() => <CampaignsAdminSection />);
    expect(screen.getByRole('heading', { level: 2, name: 'Campaigns' })).toBeInTheDocument();
    expect(await screen.findByRole('combobox', { name: 'Company currency' })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Currency' })).toHaveAttribute('aria-selected', 'true');
    await user.click(screen.getByRole('tab', { name: 'Templates' }));
    expect(
      await screen.findByRole('heading', { level: 3, name: 'Campaign templates' }),
    ).toBeInTheDocument();
    expect(screen.queryByRole('combobox', { name: 'Company currency' })).toBeNull();
  });
});
