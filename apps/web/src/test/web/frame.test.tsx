import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { mockWeb } from '@/mocks/web-analytics';
import { runAxe } from '../axe';
import { open, setupWebWorld } from './harness';

setupWebWorld();

// These tests are about the frame and the empty state; the Overview with data is overview.test.tsx.
beforeEach(() => {
  mockWeb.noData.add('acme-site');
});

const first = () => {
  const property = mockWeb.properties[0];
  if (!property) throw new Error('fixture');
  return property;
};
const sub = () => screen.findByText(/replaces GA4 and GTM/);

describe('Web frame (DT5a A9)', () => {
  it('titles the view Web analytics and shows the host in the sub-title', async () => {
    await open('/web');
    expect(await screen.findByRole('heading', { level: 1, name: 'Web analytics' })).toBeVisible();
    expect((await sub()).textContent).toBe('acme.example · replaces GA4 and GTM');
  });

  it('lists Overview, Companies and Events with the event count only on Events', async () => {
    await open('/web');
    const nav = await screen.findByRole('navigation', { name: 'Web analytics sections' });
    await waitFor(() => {
      expect(
        within(nav)
          .getAllByRole('button')
          .map((b) => b.textContent),
      ).toEqual(['Overview', 'Companies', 'Events7']);
    });
    expect(within(nav).getByRole('button', { name: 'Overview' })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });

  it('switches tabs through ?tab=', async () => {
    const user = userEvent.setup();
    const { router } = await open('/web');
    await user.click(await screen.findByRole('button', { name: 'Companies' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: 'companies' });
    });
    await user.click(screen.getByRole('button', { name: 'Overview' }));
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('tab');
    });
  });

  it('shows the range control on Overview only and writes ?range=', async () => {
    const user = userEvent.setup();
    const { router } = await open('/web');
    const group = await screen.findByRole('group', { name: 'Date range' });
    expect(within(group).getByRole('button', { name: '30 days' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await user.click(within(group).getByRole('button', { name: '7 days' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ range: 7 });
    });
    expect(screen.getByRole('button', { name: '7 days' })).toHaveAttribute('aria-pressed', 'true');
    await user.click(screen.getByRole('button', { name: /^Events/ }));
    await waitFor(() => {
      expect(screen.queryByRole('group', { name: 'Date range' })).toBeNull();
    });
  });

  it('keeps range 90 from the URL', async () => {
    await open('/web?range=90');
    const group = await screen.findByRole('group', { name: 'Date range' });
    expect(within(group).getByRole('button', { name: '90 days' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  });

  it('switches the property from the host menu and writes ?property=', async () => {
    mockWeb.properties.push({
      ...structuredClone(first()),
      slug: 'docs-site',
      name: 'Zed docs',
      browser_key: 'bk_docs_site_0002',
      hosts: [{ host: 'docs.acme.example', environment: 'production' }],
    });
    mockWeb.noData.add('docs-site');
    const user = userEvent.setup();
    const { router } = await open('/web');
    await sub();
    const picker = await screen.findByRole('button', { name: /^Property: Acme site/ });
    // WCAG 2.5.3 (axe label-content-name-mismatch): the visible host is part of the name.
    expect(picker).toHaveAccessibleName(`Property: Acme site, ${picker.textContent}`);
    await user.click(picker);
    await user.click(await screen.findByRole('menuitemradio', { name: 'Zed docs' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ property: 'docs-site' });
    });
    expect((await sub()).textContent).toBe('docs.acme.example · replaces GA4 and GTM');
    expect(await screen.findByText(/bk_docs_site_0002/)).toBeVisible();
  });

  it('lists only web properties (a server property is not a choice)', async () => {
    await open('/web');
    await sub();
    expect(screen.queryByRole('button', { name: /Property:/ })).toBeNull();
  });

  it('falls back to the first property by name for an unknown ?property=', async () => {
    await open('/web?property=gone');
    expect((await sub()).textContent).toContain('acme.example');
  });

  it('says that no website property exists, with a link to the setup for admins', async () => {
    mockWeb.properties = mockWeb.properties.filter((p) => p.kind !== 'web');
    await open('/web');
    expect(await screen.findByText('No website property exists yet.')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Set up Web analytics' })).toHaveAttribute(
      'href',
      '/web?setup=1',
    );
  });

  it('tells a member who can set it up, without the link', async () => {
    mockWeb.properties = [];
    await open('/web', { user: 1 });
    expect(await screen.findByText('An administrator can set up Web analytics.')).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Set up Web analytics' })).toBeNull();
  });

  it('hides the Web menu item with web.enabled off', async () => {
    await open('/tasks', { user: 0, features: [] });
    const nav = await screen.findByRole('navigation', { name: 'Modules' });
    expect(within(nav).queryByRole('link', { name: 'Web' })).toBeNull();
  });

  it('shows the Web menu item with web.enabled on', async () => {
    await open('/tasks');
    const link = await screen.findByRole('link', { name: 'Web' });
    expect(link).toHaveAttribute('href', '/web');
  });
});

describe('Overview (DT5a A9)', () => {
  it('shows the tracker snippet with the browser key and copies it', async () => {
    const user = userEvent.setup();
    await open('/web');
    const code = await screen.findByLabelText('Tracker snippet');
    expect(code.textContent).toBe(
      '<script async src="/_hx/s.js" data-key="bk_acme_site_0001"></script>',
    );
    takeNotifications();
    await user.click(screen.getByRole('button', { name: 'Copy' }));
    await waitFor(() => {
      expect(takeNotifications().map((n) => n.title)).toContain('Copied');
    });
    expect(await navigator.clipboard.readText()).toBe(code.textContent);
  });

  it('lists the default mode and the region entries', async () => {
    await open('/web');
    const consent = await screen.findByRole('region', { name: 'Consent' });
    const rows = within(consent)
      .getAllByRole('listitem')
      .map((li) => li.textContent);
    expect(rows).toEqual(['EEA · Consent required', 'FR · Exempt measurement', 'Elsewhere · Full']);
  });

  it('gives an admin the Edit in admin link and a member not', async () => {
    await open('/web');
    expect(await screen.findByRole('link', { name: 'Edit in admin' })).toHaveAttribute(
      'href',
      '/admin/web.web',
    );
  });

  it('gives a member no admin link', async () => {
    await open('/web', { user: 1 });
    await screen.findByRole('region', { name: 'Consent' });
    expect(screen.queryByRole('link', { name: 'Edit in admin' })).toBeNull();
  });

  it('disables Copy while the property has no browser key', async () => {
    first().browser_key = null;
    await open('/web');
    expect(await screen.findByRole('button', { name: 'Copy' })).toBeDisabled();
  });
});

describe('accessibility', () => {
  it.each(['overview', 'companies', 'events'])('has no axe violations on %s', async (tab) => {
    const { container } = await open(`/web?tab=${tab}`);
    await screen.findByRole('navigation', { name: 'Web analytics sections' });
    await screen.findByRole('region', {
      name:
        tab === 'overview' ? 'Tracker' : tab === 'companies' ? 'Companies on the site' : 'Events',
    });
    expect(await runAxe(container)).toEqual([]);
  });

  it('tabs in order: sections, then the range control, then the page', async () => {
    const user = userEvent.setup();
    await open('/web');
    await screen.findByRole('region', { name: 'Tracker' });
    const order: string[] = [];
    for (let i = 0; i < 60 && !order.includes('Copy'); i++) {
      await user.tab();
      const el = document.activeElement;
      order.push(el?.getAttribute('aria-label') ?? el?.textContent ?? '');
    }
    const at = (name: string) => order.findIndex((t) => t.startsWith(name));
    expect(at('Overview')).toBeGreaterThanOrEqual(0);
    expect(at('Overview')).toBeLessThan(at('Companies'));
    expect(at('Companies')).toBeLessThan(at('Events'));
    expect(at('Events')).toBeLessThan(at('7 days'));
    expect(at('7 days')).toBeLessThan(at('Copy'));
  });
});
