import type { Bootstrap } from '@wrapt/api-client/platform';
import { unwrap } from '@wrapt/api-client/query';
import { cleanup, configure } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach } from 'vitest';
import { createAppApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { setModuleApi } from '@/data/module-api';
import { sessionStore } from '@/data/session';
import { seedCoreWorld } from '@/mocks/core-world';
import { handlers } from '@/mocks/handlers';
import { MOCK_USERS } from '@/mocks/fixtures';
import { resetMockInbox } from '@/mocks/inbox';
import { resetMockLoops } from '@/mocks/loops';
import { resetMockPlugins } from '@/mocks/plugins';
import { resetMockProjects } from '@/mocks/projects';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { resetMockReview } from '@/mocks/review';
import { resetMockThreads } from '@/mocks/threads';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { createShellServices } from '@/shell/services';
import { renderApp, type RenderedApp } from '../render-app';

/** The mock server of a Wrapt without plugins (`src/mocks/core.ts`). */
export const coreServer = setupServer(...handlers);

export function setupCoreTests(): void {
  configure((current) => ({ asyncUtilTimeout: Math.max(current.asyncUtilTimeout, 5000) }));
  beforeAll(() => {
    coreServer.listen({ onUnhandledFrame: 'error' });
  });
  afterAll(() => {
    coreServer.close();
  });
  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
    resetMockState();
    resetMockPlugins();
    resetMockProjects();
    resetMockInbox();
    resetMockThreads();
    resetMockLoops();
    resetMockReview();
    seedCoreWorld();
  });
  afterEach(() => {
    // Before the data layer goes: a screen that is still there reads from it.
    cleanup();
    coreServer.resetHandlers();
    endMockSession();
    resetProjects();
    setDataLayer(undefined);
    setModuleApi(undefined);
    sessionStore.getState().reset();
  });
}

/** Opens the app at `url` as it starts for a person: the services come from the server's answer. */
export async function openCore(
  url: string,
  role: 'admin' | 'member' = 'admin',
): Promise<RenderedApp> {
  const person = MOCK_USERS.find((user) => user.role === role);
  if (!person) throw new Error(`no mock ${role}`);
  const session = startMockSession(person.user.id);
  sessionStore
    .getState()
    .setSession({ csrfToken: session.csrfToken, userId: person.user.id, role });
  const api = createAppApi({ release: 'test' });
  setModuleApi(api);
  const bootstrap = unwrap(await api.request<Bootstrap>('GET', '/api/v1/bootstrap'));
  initProjects(bootstrap);
  return renderApp(url, { services: createShellServices(bootstrap, { api }), routeTree: 'real' });
}
