import { describe, expect, it } from 'vitest';
import manifest from './manifest';

describe('threads manifest (AG6b D14)', () => {
  it('declares the module, its top-menu place and the kill switch', () => {
    expect(manifest.id).toBe('threads');
    expect(manifest.label).toBe('Threads');
    expect(manifest.icon).toBe('threads');
    expect(manifest.basePath).toBe('/threads');
    expect(manifest.nav).toEqual({ placement: 'top', order: 40 });
    expect(manifest.gate).toEqual({ feature: 'threads.enabled' });
  });

  it('has no home slot (Home is the launchpad)', () => {
    expect(Object.hasOwn(manifest, 'home')).toBe(false);
  });

  it('has no view-bar tabs and no status items (D10)', () => {
    expect(manifest).not.toHaveProperty('tabs');
    expect(manifest).not.toHaveProperty('statusItems');
  });

  it('keeps the nav indicator', () => {
    expect(manifest.navIndicator).toBeDefined();
  });

  it('declares the TH ref with a chip icon, a hover card, a peek and a thread search row', () => {
    expect(manifest.refs).toHaveLength(1);
    const [ref] = manifest.refs;
    expect(ref).toMatchObject({ prefix: 'TH', kind: 'thread', collection: 'threads' });
    expect(ref.ChipIcon).toBeDefined();
    expect(ref.HoverCard).toBeDefined();
    expect(ref.Peek).toBeDefined();
    expect(Object.keys(manifest.search)).toEqual(['thread']);
  });

  it('routes a ref to /threads/$key', () => {
    const [ref] = manifest.refs;
    expect(ref.route('TH-4')).toEqual({
      to: '/threads/$key',
      params: { key: 'TH-4' },
    });
  });

  it('keys the entity query as the convention says', () => {
    expect(manifest.refs[0].entityQuery('TH-4').queryKey).toEqual(['threads', 'entity', 'TH-4']);
  });

  it('offers New thread to everyone and Open account pool to admins only', () => {
    const ctx = (role: 'admin' | 'member' | 'guest') => ({
      route: '/',
      refsInView: [],
      selection: [],
      user: { id: 'u1', role },
    });
    const [created, pool] = manifest.commands();
    expect(created).toMatchObject({
      id: 'threads.new',
      title: 'New thread',
      href: '/threads?new=1',
    });
    expect(created?.when).toBeUndefined();
    expect(pool).toMatchObject({
      id: 'threads.pool',
      title: 'Open account pool',
      href: '/admin/threads.pool',
    });
    expect(pool?.when?.(ctx('admin'))).toBe(true);
    expect(pool?.when?.(ctx('member'))).toBe(false);
    expect(pool?.when?.(ctx('guest'))).toBe(false);
  });

  it('contributes the Threads, Skills, Account pool and Runners admin sections to the Agents group, and no legacy projects section (PJ5)', () => {
    expect(manifest.admin.map((s) => [s.id, s.title, s.order, s.roles, s.group])).toEqual([
      ['settings', 'Threads', 10, ['admin'], 'agents'],
      ['skills', 'Skills', 25, ['admin'], 'agents'],
      ['pool', 'Account pool', 30, ['admin'], 'agents'],
      ['runners', 'Runners', 31, ['admin'], 'agents'],
    ]);
  });
});
