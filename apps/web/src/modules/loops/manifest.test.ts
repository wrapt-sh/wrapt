import { parseRef, type KeyRef } from '@wrapt/api-client/refs';
import { describe, expect, it } from 'vitest';
import manifest from './manifest';

const keyRef = (ref: string): KeyRef => {
  const parsed = parseRef(ref);
  if (!parsed.ok || parsed.value.type !== 'key') throw new Error(`not a key ref: ${ref}`);
  return parsed.value;
};

describe('loops manifest (AG7b B1)', () => {
  it('declares the module', () => {
    expect(manifest.id).toBe('loops');
    expect(manifest.label).toBe('Loops');
    expect(manifest.icon).toBe('loops');
    expect(manifest.basePath).toBe('/loops');
    expect(manifest.gate).toEqual({ feature: 'loops.enabled' });
  });

  it('is a top-menu module with its own view bar and no tabs of its own (D10)', () => {
    expect(manifest.nav.placement).toBe('top');
    expect(manifest).not.toHaveProperty('tabs');
  });

  it('declares the L ref with a hover card, a peek, a loop search row and run children', () => {
    expect(manifest.refs).toHaveLength(1);
    const [ref] = manifest.refs;
    expect(ref).toMatchObject({
      prefix: 'L',
      kind: 'loop',
      collection: 'loops',
      childCollections: { run: 'loop_runs' },
    });
    expect(ref.HoverCard).toBeDefined();
    expect(ref.Peek).toBeDefined();
    expect(ref.ChipIcon).toBeDefined();
    expect(Object.keys(manifest.search)).toEqual(['loop']);
  });

  it('routes L-n to the loop and L-n/run-m to the run page (D3)', () => {
    const [ref] = manifest.refs;
    expect(ref.route('L-3', keyRef('L-3'))).toEqual({
      to: '/loops/$key',
      params: { key: 'L-3' },
    });
    expect(ref.route('L-3/run-42', keyRef('L-3/run-42'))).toEqual({
      to: '/loops/$key/runs/$run',
      params: { key: 'L-3', run: '42' },
    });
  });

  it('keys the entity query by the ref, for a loop and for a run', () => {
    const [ref] = manifest.refs;
    expect(ref.entityQuery('L-3').queryKey).toEqual(['loops', 'entity', 'L-3']);
    expect(ref.entityQuery('L-3/run-42').queryKey).toEqual(['loops', 'entity', 'L-3/run-42']);
  });

  it('registers the three inbox renderers', () => {
    expect(Object.keys(manifest.inbox).sort()).toEqual([
      'loops.auto_paused',
      'loops.permission_revoked',
      'loops.run_failed',
    ]);
  });

  it('declares the admin section for the kill switch, for admins only (F2)', () => {
    expect(manifest.admin).toEqual([
      expect.objectContaining({ id: 'freeze', title: 'Loops', roles: ['admin'] }),
    ]);
  });

  it('offers New loop', () => {
    expect(manifest.commands()).toEqual([
      expect.objectContaining({ id: 'loops.new', title: 'New loop', href: '/loops?new=1' }),
    ]);
  });
});
