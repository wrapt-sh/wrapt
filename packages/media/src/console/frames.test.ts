import { describe, expect, it } from 'vitest';
import { isWindowName, parseGatewayFrame } from './frames';

/* The browser's side of the console's control frames (ADR-0053, ADR-0024; OS5c-3 D3). */

const status = {
  t: 'status',
  driver: 'console',
  viewers: [{ user: '@mo', mode: 'interactive' }],
  windows: ['agent', 'shell'],
};
const parse = (frame: unknown) => parseGatewayFrame(JSON.stringify(frame));

describe('status', () => {
  it('reads the old shape unchanged, without tabs or setup', () => {
    expect(parse({ ...status, sizedBy: '@mo' })).toEqual({ ...status, sizedBy: '@mo' });
    expect(parse(status)).toEqual(status);
  });

  it('reads tabs and the setup state when the machine sends them', () => {
    expect(parse({ ...status, tabs: true, setup: 'running' })).toEqual({
      ...status,
      tabs: true,
      setup: 'running',
    });
    expect(parse({ ...status, tabs: false, setup: 'failed' })).toEqual({
      ...status,
      tabs: false,
      setup: 'failed',
    });
  });

  it.each([
    ['tabs that is not a boolean', { tabs: 'yes' }],
    ['a setup state it does not know', { setup: 'done' }],
    ['an empty setup state', { setup: '' }],
    ['a setup state that is not a string', { setup: 1 }],
  ])('refuses %s', (_, extra) => {
    expect(parse({ ...status, ...extra })).toBeUndefined();
  });
});

describe('selected', () => {
  it('reads the window this viewer now shows', () => {
    expect(parse({ t: 'selected', window: 'shell-2' })).toEqual({
      t: 'selected',
      window: 'shell-2',
    });
  });

  it.each([
    ['no window', {}],
    ['an empty name', { window: '' }],
    ['a name with a colon', { window: 'a:b' }],
    ['a name with a control character', { window: 'a\u0007' }],
    ['a name that is not a string', { window: 2 }],
  ])('refuses %s', (_, extra) => {
    expect(parse({ t: 'selected', ...extra })).toBeUndefined();
  });
});

describe('window names', () => {
  it('follows the gateway rule: 1 to 64 characters, no control characters, colon or dot', () => {
    expect(isWindowName('shell-8')).toBe(true);
    expect(isWindowName('x'.repeat(64))).toBe(true);
    expect(isWindowName('x'.repeat(65))).toBe(false);
    expect(isWindowName('')).toBe(false);
    expect(isWindowName('a.b')).toBe(false);
    expect(isWindowName('a\u0085')).toBe(false);
  });
});
