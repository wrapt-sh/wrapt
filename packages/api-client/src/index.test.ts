import { describe, expect, it } from 'vitest';
import * as api from './index.ts';

describe('@wrapt/api-client entry', () => {
  it('loads and exports a module namespace object', () => {
    expect(typeof api).toBe('object');
  });

  it('exports the refs API', () => {
    expect(typeof api.parseRef).toBe('function');
    expect(typeof api.formatRef).toBe('function');
    expect(typeof api.refIdentity).toBe('function');
    expect(typeof api.parseTextRef).toBe('function');
    expect(typeof api.formatTextRef).toBe('function');
    expect(typeof api.refUrl).toBe('function');
  });
});
