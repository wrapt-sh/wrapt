import { beforeEach, describe, expect, it } from 'vitest';
import { endStarted, noteStarted, startedSetup } from './started';

beforeEach(() => {
  localStorage.clear();
});

describe('what a setup made so far', () => {
  it('is kept per project and module until the setup ends', () => {
    expect(startedSetup('default', 'web')).toEqual({});
    noteStarted('default', 'web', { property: 'acme' });
    noteStarted('default', 'web', { rules: 'own' });
    noteStarted('north', 'web', { property: 'north' });
    expect(startedSetup('default', 'web')).toEqual({ property: 'acme', rules: 'own' });
    expect(startedSetup('default', 'product')).toEqual({});
    endStarted('default', 'web');
    expect(startedSetup('default', 'web')).toEqual({});
    expect(startedSetup('north', 'web')).toEqual({ property: 'north' });
  });

  it('is nothing when the browser keeps something else there', () => {
    localStorage.setItem('wrapt.setups-started', '[1');
    expect(startedSetup('default', 'web')).toEqual({});
    localStorage.setItem('wrapt.setups-started', '{"default/web":7}');
    expect(startedSetup('default', 'web')).toEqual({});
  });
});
