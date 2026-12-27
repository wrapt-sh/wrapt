import { render, screen } from '@testing-library/react';
import { createElement } from 'react';
import { describe, expect, it } from 'vitest';
import type { ModuleManifest } from '@/shell/sdk';
import crm from './manifest';

const manifest: ModuleManifest = crm;
const lazyType = { $$typeof: Symbol.for('react.lazy') };

describe('CRM manifest (CC4b S1)', () => {
  it('is the crm module: top menu, base path, gate and icon', () => {
    expect(manifest).toMatchObject({
      id: 'crm',
      label: 'CRM',
      icon: 'crm',
      basePath: '/crm',
      nav: { placement: 'top' },
    });
    expect(manifest.gate).toEqual({ feature: 'crm.enabled' });
  });

  it('has the tabs Pipeline, Companies, Contacts and Signals', () => {
    const tabs = [...(manifest.tabs ?? [])].sort((a, b) => a.order - b.order);
    expect(tabs.map((t) => [t.label, t.to])).toEqual([
      ['Pipeline', '/crm'],
      ['Companies', '/crm/companies'],
      ['Contacts', '/crm/people'],
      ['Signals', '/crm/signals'],
    ]);
    expect(tabs[0]?.Count).toBeUndefined();
    expect(tabs[1]?.Count).toMatchObject(lazyType);
    expect(tabs[2]?.Count).toMatchObject(lazyType);
    expect(tabs[3]?.Count).toMatchObject(lazyType);
  });

  it('registers the C, P and D refs on their collections', () => {
    expect(manifest.refs?.map((r) => [r.prefix, r.kind, r.collection])).toEqual([
      ['C', 'company', 'companies'],
      ['P', 'person', 'people'],
      ['D', 'deal', 'deals'],
    ]);
    for (const spec of manifest.refs ?? []) {
      expect(spec.entityQuery(`${spec.prefix}-7`).queryKey).toEqual([
        'crm',
        'entity',
        `${spec.prefix}-7`,
      ]);
      for (const slot of [spec.HoverCard, spec.Peek]) expect(slot).toMatchObject(lazyType);
    }
  });

  it('routes each ref to its page and opens a deal on its own route', () => {
    const route = (prefix: string, ref: string) =>
      manifest.refs
        ?.find((r) => r.prefix === prefix)
        ?.route(ref, {
          type: 'key',
          prefix,
          number: Number(ref.slice(2)),
        });
    expect(route('C', 'C-1')).toEqual({ to: '/crm/companies/$key', params: { key: 'C-1' } });
    expect(route('P', 'P-1')).toEqual({ to: '/crm/people/$key', params: { key: 'P-1' } });
    expect(route('D', 'D-3')).toEqual({ to: '/crm/deals/$key', params: { key: 'D-3' } });
  });

  it('opens a company and a deal peek in the same company drawer', () => {
    const [company, , deal] = manifest.refs ?? [];
    expect(company?.Peek).toBeDefined();
    expect(deal?.Peek).toBeDefined();
  });

  it.each([
    ['inbound', 'Inbound'],
    ['contacted', 'Contacted'],
    ['demo', 'Demo'],
    ['pilot', 'Pilot'],
    ['won', 'Won'],
    ['lost', 'Lost'],
    [null, 'Inbound'],
  ])('shows the %s stage glyph on the C and D chips as %s', (status, label) => {
    for (const prefix of ['C', 'D']) {
      const ChipIcon = manifest.refs?.find((r) => r.prefix === prefix)?.ChipIcon;
      if (!ChipIcon) throw new Error('Missing chip glyph');
      const { unmount } = render(createElement(ChipIcon, { status }));
      expect(screen.getByRole('img', { name: label })).toHaveAttribute('data-slot', 'status-glyph');
      unmount();
    }
  });

  it('has search rows for the company, person and deal kinds', () => {
    expect(Object.keys(manifest.search ?? {}).sort()).toEqual(['company', 'deal', 'person']);
    for (const row of Object.values(manifest.search ?? {})) expect(row).toMatchObject(lazyType);
  });

  it('renders the five CRM Inbox types and the four proposal kinds', () => {
    expect(Object.keys(manifest.inbox ?? {}).sort()).toEqual([
      'crm.company_suggested',
      'crm.deal_assigned',
      'crm.no_next_action',
      'crm.signal',
      'crm.signal_folded',
    ]);
    expect(Object.keys(manifest.proposals ?? {}).sort()).toEqual([
      'crm.create',
      'crm.deal_close',
      'crm.field',
      'crm.merge',
    ]);
    for (const slot of [
      ...Object.values(manifest.inbox ?? {}),
      ...Object.values(manifest.proposals ?? {}),
    ])
      expect(slot).toMatchObject(lazyType);
  });

  it('has no home slot (Home is the launchpad)', () => {
    expect(Object.hasOwn(manifest, 'home')).toBe(false);
  });

  it('adds an admin-only CRM pricing section with a lazy component (/admin/crm.pricing, plan D1)', () => {
    expect(manifest.admin).toHaveLength(1);
    const [section] = manifest.admin ?? [];
    expect(section).toMatchObject({ id: 'pricing', title: 'CRM', roles: ['admin'] });
    expect(section?.Section).toMatchObject(lazyType);
  });

  it('offers the four palette commands', () => {
    expect(
      manifest.commands?.({
        route: '/',
        refsInView: [],
        selection: [],
        user: { id: 'viewer', role: 'member' },
      }),
    ).toEqual([
      expect.objectContaining({ title: 'New company', href: '/crm?new=1' }),
      expect.objectContaining({ title: 'Open pipeline', href: '/crm' }),
      expect.objectContaining({ title: 'Companies', href: '/crm/companies' }),
      expect.objectContaining({ title: 'Contacts', href: '/crm/people' }),
    ]);
  });
});
