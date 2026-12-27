import { describe, expect, it } from 'vitest';
import { modules } from '@/modules';
import { NAV } from '@/shell/nav.config';
import { createModuleRegistry } from '@/shell/registry';

const manifest = modules.find((m) => m.id === 'boards');
if (!manifest) throw new Error('the boards module is not registered');

describe('boards manifest (BD3 T1)', () => {
  it('declares the module', () => {
    expect(manifest.id).toBe('boards');
    expect(manifest.label).toBe('Boards');
    expect(manifest.icon).toBe('boards');
    expect(manifest.basePath).toBe('/boards');
    expect(manifest.nav).toEqual({ placement: 'top', order: 55 });
    expect(manifest.gate).toEqual({ feature: 'boards.enabled' });
  });

  it('puts Boards in the top menu right after Notes', () => {
    expect(NAV.order.indexOf('boards')).toBe(NAV.order.indexOf('notes') + 1);
  });

  it('declares the B ref with a hover card, a peek and a board search row', () => {
    expect(manifest.refs).toHaveLength(1);
    const [ref] = manifest.refs;
    expect(ref).toMatchObject({ prefix: 'B', kind: 'board', collection: 'boards' });
    expect(ref.HoverCard).toBeDefined();
    expect(ref.Peek).toBeDefined();
    expect(ref.ChipIcon).toBeDefined();
    expect(Object.keys(manifest.search)).toEqual(['board']);
  });

  it('routes a ref to /boards/$key', () => {
    const [ref] = manifest.refs;
    expect(ref.route('B-4')).toEqual({ to: '/boards/$key', params: { key: 'B-4' } });
  });

  it('keys the entity query as the convention says', () => {
    expect(manifest.refs[0].entityQuery('B-4').queryKey).toEqual(['boards', 'entity', 'B-4']);
  });

  it('offers New board', () => {
    expect(manifest.commands()).toEqual([
      expect.objectContaining({ id: 'boards.new', title: 'New board', href: '/boards?new=1' }),
    ]);
  });

  it('passes the shell registry rules on its own', () => {
    const registry = createModuleRegistry([manifest]);
    expect(registry.get('boards')).toBe(manifest);
    expect(registry.navEntries().map((m) => m.id)).toEqual(['boards']);
  });
});
