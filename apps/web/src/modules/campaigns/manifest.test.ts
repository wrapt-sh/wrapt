import { describe, expect, it } from 'vitest';
import type { ModuleManifest } from '@/shell/sdk';
import campaigns from './manifest';

const manifest: ModuleManifest = campaigns;
const lazyType = { $$typeof: Symbol.for('react.lazy') };

describe('Campaigns manifest (CM2 W1)', () => {
  it('is the campaigns module: top menu after CRM, base path, gate and icon', () => {
    expect(manifest).toMatchObject({
      id: 'campaigns',
      label: 'Campaigns',
      icon: 'campaigns',
      basePath: '/campaigns',
      nav: { placement: 'top', order: 120 },
    });
    expect(manifest.gate).toEqual({ feature: 'campaigns.enabled' });
  });

  it('declares no tabs: the list views are search-param tabs of the route (R3)', () => {
    expect(manifest.tabs).toBeUndefined();
  });

  it('registers the MC ref on the campaigns collection with the three slots', () => {
    expect(manifest.refs?.map((r) => [r.prefix, r.kind, r.collection])).toEqual([
      ['MC', 'campaign', 'campaigns'],
    ]);
    const [spec] = manifest.refs ?? [];
    expect(spec?.entityQuery('MC-7').queryKey).toEqual(['campaigns', 'entity', 'MC-7']);
    for (const slot of [spec?.ChipIcon, spec?.HoverCard, spec?.Peek])
      expect(slot).toMatchObject(lazyType);
  });

  it('routes a ref to the campaign page', () => {
    const route = manifest.refs?.[0]?.route('MC-3', {
      type: 'key',
      prefix: 'MC',
      number: 3,
    });
    expect(route).toEqual({ to: '/campaigns/$key', params: { key: 'MC-3' } });
  });

  it('has a lazy search row for the campaign kind', () => {
    expect(Object.keys(manifest.search ?? {})).toEqual(['campaign']);
    expect(manifest.search?.['campaign']).toMatchObject(lazyType);
  });

  it('adds an admin-only Campaigns section with a lazy component', () => {
    expect(manifest.admin).toHaveLength(1);
    const [section] = manifest.admin ?? [];
    expect(section).toMatchObject({ id: 'settings', title: 'Campaigns', roles: ['admin'] });
    expect(section?.Section).toMatchObject(lazyType);
  });

  it('offers the New campaign and Open campaigns palette commands', () => {
    expect(
      manifest.commands?.({
        route: '/',
        refsInView: [],
        selection: [],
        user: { id: 'viewer', role: 'member' },
      }),
    ).toEqual([
      expect.objectContaining({
        id: 'campaigns.new',
        title: 'New campaign',
        href: '/campaigns?new=1',
      }),
      expect.objectContaining({
        id: 'campaigns.open',
        title: 'Open campaigns',
        href: '/campaigns',
      }),
    ]);
  });
});
