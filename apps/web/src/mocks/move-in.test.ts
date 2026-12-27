import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { MOCK_MOVE_IN_CODE, MOCK_MOVE_IN_KEY, resetMockMoveIn } from './move-in';
import { BASE, mockServer } from './test-helpers';

mockServer(() => undefined);

const call = (path: string, method = 'GET', body?: unknown) =>
  fetch(`${BASE}${path}`, {
    method,
    headers: { 'Content-Type': 'application/json' },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
const read = async () =>
  ((await (await call('/auth/setup/move-in')).json()) as { state: string }).state;
const scenario = (name: string) => {
  globalThis.localStorage.setItem(MOCK_MOVE_IN_KEY, name);
};

beforeEach(resetMockMoveIn);
afterEach(() => {
  globalThis.localStorage.removeItem(MOCK_MOVE_IN_KEY);
  resetMockMoveIn();
});

describe('mock move-in (the way back on a new local Wrapt)', () => {
  it('has no dialer until an address is sent, then walks through the states', async () => {
    expect(await read()).toBe('none');
    const started = await call('/auth/setup/move-in', 'POST', {
      source: 'https://wrapt.northwind.example',
    });
    expect(await started.json()).toEqual({ code: MOCK_MOVE_IN_CODE });
    expect([await read(), await read(), await read(), await read(), await read()]).toEqual([
      'dialing',
      'connected',
      'receiving',
      'ready',
      'ready',
    ]);
    expect(await (await call('/auth/setup/move-in:stop', 'POST')).json()).toMatchObject({
      state: 'stopped',
    });
    expect(await read()).toBe('none');
  });

  it('answers a fixed state, a resumed one, and the refusals', async () => {
    scenario('receiving');
    await call('/auth/setup/move-in', 'POST', { source: 'https://wrapt.northwind.example' });
    expect(await read()).toBe('receiving');
    scenario('resume-ready');
    expect(await read()).toBe('ready');
    scenario('refuse-admin');
    expect((await call('/auth/setup/move-in', 'POST', { source: 'x' })).status).toBe(409);
    scenario('refuse-local');
    expect((await call('/auth/setup/move-in')).status).toBe(403);
  });
});
