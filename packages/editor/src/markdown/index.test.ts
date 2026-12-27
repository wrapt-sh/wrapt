import { describe, expect, it } from 'vitest';
import * as api from './index.ts';
import { registry } from '../schema/index.ts';
import { ALERT_OF_VARIANT, CALLOUT_VARIANTS, MARK_ORDER, VARIANT_OF_ALERT } from './types.ts';

describe('@wrapt/editor/markdown', () => {
  it('exports the four headless functions', () => {
    expect(Object.keys(api).sort()).toEqual([
      'canonicalizeDoc',
      'normalizeMarkdown',
      'parseMarkdown',
      'serializeMarkdown',
    ]);
  });

  it('mark order and callout variants equal the schema registry', () => {
    expect([...MARK_ORDER]).toEqual(registry.marks.map((m) => m.name));
    const callout = registry.nodes.find((n) => n.name === 'callout');
    expect(callout?.attrs['variant']?.values).toEqual([...CALLOUT_VARIANTS]);
    for (const variant of CALLOUT_VARIANTS) {
      expect(VARIANT_OF_ALERT[ALERT_OF_VARIANT[variant] as string]).toBe(variant);
    }
  });

  it('runs without a DOM: nothing in the module graph reads window or document', () => {
    expect(typeof window).toBe('undefined');
    expect(api.normalizeMarkdown('<p>hi</p> _x_')).toBe('\\<p>hi\\</p> *x*\n');
  });
});
