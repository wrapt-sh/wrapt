import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach } from 'vitest';
import { boardsCollabHandlers, resetMockBoardsCollab } from './boards-collab';
import { collabHandlers, resetMockCollab } from './collab';
import { handlers } from './handlers';
import { MOCK_USERS } from './fixtures';
import { wsHandlers, resetMockRealtime } from './realtime';
import { endMockSession, resetMockState, startMockSession } from './state';

export const BASE = 'http://localhost:3000';
export const maya = required(MOCK_USERS[0]).user.id;
export const tom = required(MOCK_USERS[1]).user.id;
export const gwen = required(MOCK_USERS[2]).user.id;

export function mockServer(reset: () => void): void {
  const server = setupServer(
    ...handlers,
    ...wsHandlers,
    ...collabHandlers,
    ...boardsCollabHandlers,
  );
  beforeAll(() => {
    server.listen({ onUnhandledFrame: 'error' });
  });
  afterAll(() => {
    server.close();
  });
  beforeEach(() => {
    sessionStorage.clear();
    resetMockState();
    resetMockRealtime();
    resetMockCollab();
    resetMockBoardsCollab();
    reset();
    startMockSession(maya);
  });
  afterEach(() => {
    endMockSession();
  });
}

export async function request(
  path: string,
  method = 'GET',
  body?: unknown,
  headers: Record<string, string> = {},
): Promise<Response> {
  const { currentMockSession } = await import('./state');
  return fetch(`${BASE}/api/v1/${path}`, {
    method,
    headers: {
      'Content-Type': method === 'PATCH' ? 'application/merge-patch+json' : 'application/json',
      'X-CSRF-Token': currentMockSession()?.csrfToken ?? '',
      ...headers,
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
}

export function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Expected a value');
  return value;
}
