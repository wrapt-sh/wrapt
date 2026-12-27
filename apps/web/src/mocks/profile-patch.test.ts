import { afterEach, describe, expect, it } from 'vitest';
import { MOCK_AUTH_KEY } from './auth';
import { BASE, mockServer } from './test-helpers';
import { currentMockSession } from './state';

/** `PATCH /api/v1/me` of the mock (local profile edit): the body is checked like the server's. */

mockServer(() => {
  globalThis.localStorage.setItem(MOCK_AUTH_KEY, 'local-owner');
});
afterEach(() => {
  globalThis.localStorage.removeItem(MOCK_AUTH_KEY);
});

const patchRaw = (raw: string) =>
  fetch(`${BASE}/api/v1/me`, {
    method: 'PATCH',
    headers: {
      'Content-Type': 'application/json',
      'X-CSRF-Token': currentMockSession()?.csrfToken ?? '',
    },
    body: raw,
  });
const me = async () =>
  (
    (await (await fetch(`${BASE}/api/v1/me`)).json()) as {
      user: { display_name: string; timezone: string };
    }
  ).user;

describe('mock PATCH /me', () => {
  it.each([['{not json'], ['null'], ['[]'], ['"text"']])(
    'answers 400 malformed_request for the body %s',
    async (raw) => {
      const response = await patchRaw(raw);
      expect(response.status).toBe(400);
      expect(((await response.json()) as { code: string }).code).toBe('malformed_request');
    },
  );

  it('answers 400 unknown_field for a member other than display_name and timezone, and changes nothing', async () => {
    const before = await me();
    const response = await patchRaw(JSON.stringify({ display_name: 'Changed', id: 'x' }));
    expect(response.status).toBe(400);
    expect(((await response.json()) as { code: string }).code).toBe('unknown_field');
    expect(await me()).toEqual(before);
  });

  it('matches the zone case-insensitively and stores the canonical spelling', async () => {
    const response = await patchRaw(JSON.stringify({ timezone: 'europe/paris' }));
    expect(response.status).toBe(200);
    expect((await me()).timezone).toBe('Europe/Paris');
    expect((await patchRaw(JSON.stringify({ timezone: 'utc' }))).status).toBe(200);
    expect((await me()).timezone).toBe('UTC');
  });
});
