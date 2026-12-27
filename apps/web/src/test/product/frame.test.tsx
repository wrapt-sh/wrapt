import { screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { mockWeb } from '@/mocks/web-analytics';
import { runAxe } from '../axe';
import { open, setupProductWorld } from './harness';

setupProductWorld();

const sub = () => screen.findByText(/replaces Amplitude and PostHog/);
/** The sub-title reads the properties after the first paint, so wait for the text. */
const subIs = (text: string) =>
  waitFor(() => {
    expect(screen.getByText(/replaces Amplitude and PostHog/).textContent).toBe(text);
  });
/** The panel each tab opens with (the tabs' placeholders were named after them). */
const REGION: Record<string, string> = {
  Funnels: 'Steps',
  Retention: 'Weekly retention by signup cohort',
  Workspaces: 'Workspaces',
  Explore: 'Series',
};
const tabs = () => screen.findByRole('navigation', { name: 'Product analytics sections' });

describe('Product analytics frame (DT6a E2)', () => {
  it('titles the view and names the app properties in the sub-title', async () => {
    await open('/product');
    expect(
      await screen.findByRole('heading', { level: 1, name: 'Product analytics' }),
    ).toBeVisible();
    await subIs('acme-app, acme-cli · replaces Amplitude and PostHog');
  });

  it('lists only app properties in the sub-title', async () => {
    mockWeb.admin = mockWeb.admin.filter((p) => p.slug !== 'acme-cli');
    await open('/product');
    await subIs('acme-app · replaces Amplitude and PostHog');
  });

  it('keeps the sub-title without names when the properties cannot be read', async () => {
    await open('/product/changes', { user: 1 });
    await sub();
    await waitFor(() => {
      expect(screen.queryByText(/acme-app/)).toBeNull();
    });
    await subIs('replaces Amplitude and PostHog');
  });

  it('shows the tabs in PRD-07 order as links to path segments, the first current', async () => {
    await open('/product');
    const nav = await tabs();
    const links = within(nav).getAllByRole('link');
    expect(links.map((l) => [l.textContent, l.getAttribute('href')])).toEqual([
      ['Metrics', '/product'],
      ['Funnels', '/product/funnels'],
      ['Retention', '/product/retention'],
      ['Workspaces', '/product/workspaces'],
      ['Explore', '/product/explore'],
      ['Catalog', '/product/catalog'],
      ['Changes', '/product/changes'],
    ]);
    expect(within(nav).getByRole('link', { name: 'Metrics' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    expect(within(nav).getByRole('link', { name: 'Funnels' })).not.toHaveAttribute('aria-current');
  });

  it.each([
    ['/product/funnels', 'Funnels'],
    ['/product/retention', 'Retention'],
    ['/product/workspaces', 'Workspaces'],
    ['/product/explore', 'Explore'],
    ['/product/catalog', 'Catalog'],
    ['/product/changes', 'Changes'],
  ])('marks %s current and keeps the title', async (url, name) => {
    await open(url);
    const nav = await tabs();
    expect(within(nav).getByRole('link', { name })).toHaveAttribute('aria-current', 'page');
    expect(within(nav).getByRole('link', { name: 'Metrics' })).not.toHaveAttribute('aria-current');
    expect(screen.getByRole('heading', { level: 1, name: 'Product analytics' })).toBeVisible();
    expect(await screen.findByRole('region', { name: REGION[name] ?? name })).toBeVisible();
  });

  it('moves between tabs by link and keeps no tab in the search', async () => {
    const user = (await import('@testing-library/user-event')).default.setup();
    const { router } = await open('/product');
    await user.click(await screen.findByRole('link', { name: 'Funnels' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/product/funnels');
    });
    expect(router.state.location.search).toEqual({});
  });

  it('shows the Product menu item with product.enabled on', async () => {
    await open('/tasks');
    expect(await screen.findByRole('link', { name: 'Product' })).toHaveAttribute(
      'href',
      '/product',
    );
  });

  it('hides the Product menu item with product.enabled off', async () => {
    await open('/tasks', { user: 0, features: [] });
    const nav = await screen.findByRole('navigation', { name: 'Modules' });
    expect(within(nav).queryByRole('link', { name: 'Product' })).toBeNull();
  });

  it('has no axe violations on any tab', async () => {
    for (const [url, name] of [
      ['/product', 'Metrics'],
      ['/product/funnels', 'Funnels'],
      ['/product/retention', 'Retention'],
      ['/product/changes', 'Changes'],
    ] as const) {
      const { container, unmount } = await open(url);
      await tabs();
      await screen.findByRole('region', { name: REGION[name] ?? name });
      await sub();
      expect(await runAxe(container)).toEqual([]);
      unmount();
    }
  });
});

describe('Product analytics search params (DT6a E2, ADR-0026)', () => {
  it('keeps the view options a route knows', async () => {
    const { router } = await open(
      '/product?dashboard=product-health&metric=MET-2&range=26&grain=day&segment=country&compare=previous_period&split=AB-13&insight=i1&annotation=a1',
    );
    await tabs();
    expect(router.state.location.search).toEqual({
      dashboard: 'product-health',
      metric: 'MET-2',
      range: 26,
      grain: 'day',
      segment: 'country',
      compare: 'previous_period',
      split: 'AB-13',
      insight: 'i1',
      annotation: 'a1',
    });
  });

  it('strips the default range and drops what it cannot read', async () => {
    const { router } = await open('/product?range=12&grain=hourly&compare=never&metric=');
    await tabs();
    expect(router.state.location.search).toEqual({});
  });
});
