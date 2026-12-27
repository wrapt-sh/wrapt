import { describe, expect, it } from 'vitest';
import { CORE_TOP, NAV } from './nav.config';

describe('nav.config order (ADR-0026, UR1 module rail)', () => {
  it('starts with the core modules: Home, Threads, Loops', () => {
    expect(NAV.order.slice(0, 3)).toEqual(['home', 'threads', 'loops']);
    expect([...CORE_TOP]).toEqual(NAV.order.slice(0, 3));
  });

  it('keeps the other modules in their previous relative order after the core ones', () => {
    expect(NAV.order.slice(3)).toEqual([
      'tasks',
      'meetings',
      'notes',
      'boards',
      'web',
      'product',
      'revenue',
      'ab',
      'crm',
      'campaigns',
    ]);
  });

  it('lists no id twice', () => {
    expect(new Set(NAV.order).size).toBe(NAV.order.length);
  });

  it('still keeps Loops a top-level item: no override', () => {
    expect(NAV.overrides).toEqual({});
  });
});
