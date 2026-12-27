import { describe, expect, it } from 'vitest';
import manifest from './manifest';

describe('ab manifest (DT10b B1)', () => {
  it('declares the module, gated by ab.enabled, in the top menu', () => {
    expect(manifest.id).toBe('ab');
    expect(manifest.label).toBe('A/B tests');
    expect(manifest.icon).toBe('ab');
    expect(manifest.basePath).toBe('/ab');
    expect(manifest.gate).toEqual({ feature: 'ab.enabled' });
    expect(manifest.nav.placement).toBe('top');
  });

  it('declares the AB and FF refs with chip glyphs, hover cards and peeks', () => {
    const refs = manifest.refs;
    expect(refs.map((r) => [r.prefix, r.kind, r.collection])).toEqual([
      ['AB', 'experiment', 'experiments'],
      ['FF', 'flag', 'flags'],
    ]);
    for (const r of refs) {
      expect(r.ChipIcon).toBeDefined();
      expect(r.HoverCard).toBeDefined();
      expect(r.Peek).toBeDefined();
    }
  });

  it('routes AB-n to /ab/$ref and FF-n to /ab/flags/$ref', () => {
    const [ab, ff] = manifest.refs;
    expect(ab.route('AB-14')).toEqual({
      to: '/ab/$ref',
      params: { ref: 'AB-14' },
    });
    expect(ff.route('FF-2')).toEqual({
      to: '/ab/flags/$ref',
      params: { ref: 'FF-2' },
    });
  });

  it('keys the entity queries by the ref under the module id', () => {
    const [ab, ff] = manifest.refs;
    expect(ab.entityQuery('AB-14').queryKey).toEqual(['ab', 'entity', 'AB-14']);
    expect(ff.entityQuery('FF-2').queryKey).toEqual(['ab', 'entity', 'FF-2']);
  });

  it('has search rows for experiments and flags', () => {
    expect(Object.keys(manifest.search).sort()).toEqual(['experiment', 'flag']);
  });

  it('registers the six inbox renderers the backend emits', () => {
    expect(Object.keys(manifest.inbox).sort()).toEqual([
      'ab.decision_due',
      'ab.exposure_gap',
      'ab.flag_stale',
      'ab.guardrail_alert',
      'ab.review_requested',
      'ab.srm_alert',
    ]);
  });

  it('offers New A/B test in the palette', () => {
    expect(manifest.commands()).toEqual([
      expect.objectContaining({ id: 'ab.new', title: 'New A/B test', href: '/ab?new=1' }),
    ]);
  });

  it('adds a section and a chip to the task through the taskExtras slot (B5)', () => {
    expect(manifest.taskExtras.Section).toBeDefined();
    expect(manifest.taskExtras.Chip).toBeDefined();
  });
});
