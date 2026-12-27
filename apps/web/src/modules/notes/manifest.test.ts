import { describe, expect, it } from 'vitest';
import manifest from './manifest';

describe('notes manifest (WK2b D7)', () => {
  it('declares the module', () => {
    expect(manifest.id).toBe('notes');
    expect(manifest.label).toBe('Notes');
    expect(manifest.icon).toBe('notes');
    expect(manifest.basePath).toBe('/notes');
    expect(manifest.nav).toEqual({ placement: 'top', order: 50 });
    expect(manifest.gate).toEqual({ feature: 'notes.enabled' });
  });

  it('declares the N ref with a hover card, a peek and a note search row', () => {
    expect(manifest.refs).toHaveLength(1);
    const [ref] = manifest.refs;
    expect(ref).toMatchObject({ prefix: 'N', kind: 'note', collection: 'notes' });
    expect(ref.HoverCard).toBeDefined();
    expect(ref.Peek).toBeDefined();
    expect(ref.ChipIcon).toBeDefined();
    expect(Object.keys(manifest.search)).toEqual(['note']);
  });

  it('routes a ref to /notes/$key', () => {
    const [ref] = manifest.refs;
    expect(ref.route('N-4')).toEqual({ to: '/notes/$key', params: { key: 'N-4' } });
  });

  it('keys the entity query as the convention says', () => {
    expect(manifest.refs[0].entityQuery('N-4').queryKey).toEqual(['notes', 'entity', 'N-4']);
  });

  it('offers New page, Open library and Open trash', () => {
    expect(manifest.commands()).toEqual([
      expect.objectContaining({ id: 'notes.new', title: 'New page', href: '/notes?new=1' }),
      expect.objectContaining({
        id: 'notes.library',
        title: 'Open library',
        href: '/notes/library',
      }),
      expect.objectContaining({ id: 'notes.trash', title: 'Open trash', href: '/notes/trash' }),
    ]);
  });
});
