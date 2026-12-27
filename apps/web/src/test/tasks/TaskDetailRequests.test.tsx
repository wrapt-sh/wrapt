import { screen } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { handlers, openTasks, stopTasksWorld, tasksWorld } from '@/test/tasks-app';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  server.resetHandlers();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

describe('Task detail mount requests (PF-30)', () => {
  it('reads the task once, not once for the entity and once for the aggregate watch', async () => {
    const seen: string[] = [];
    const listener = ({ request }: { request: Request }) => {
      const url = new URL(request.url);
      seen.push(`${request.method} ${url.pathname}${url.search}`);
    };
    server.events.on('request:start', listener);
    try {
      await openTasks('/tasks/T-1', client);
      await screen.findByRole('button', { name: 'Edit description' });
      await new Promise((r) => setTimeout(r, 300));
    } finally {
      server.events.removeListener('request:start', listener);
    }
    expect(seen.filter((r) => r === 'GET /api/v1/tasks/T-1')).toHaveLength(1);
  });
});
