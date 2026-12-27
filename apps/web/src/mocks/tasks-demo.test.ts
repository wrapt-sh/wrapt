import { setupServer } from 'msw/node';
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { MOCK_USERS } from './fixtures';
import { mockTasks, readMockTask, resetMockTasks, resolveMockTaskRef, taskHandlers } from './tasks';
import { seedDemoTasks } from './tasks-demo';
import { mockReview, resetMockReview } from './review';
import { mockComments, resetMockComments } from './comments';
import { mockInbox, resetMockInbox } from './inbox';
import { currentMockSession, endMockSession, resetMockState, startMockSession } from './state';
import { createStubApi } from '@/data/api';
import { createFakeLocation } from '@/boot/location';
import { boot } from '@/boot/boot';

const startWorker = vi.hoisted(() => vi.fn(() => Promise.resolve()));
vi.mock('./browser', () => ({ startMockWorker: startWorker, seedLoopsDevMock: vi.fn() }));

const required = <T>(value: T | null | undefined): T => {
  if (value == null) throw new Error('Missing demo fixture');
  return value;
};

const server = setupServer(...taskHandlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  resetMockState();
  resetMockTasks();
});

describe('Tasks demo board (D39)', () => {
  it.each([
    [false, 13],
    [true, 35],
  ] as const)(
    'mock boot with devSeed=%s keeps the right seed (%i tasks)',
    async (devSeed, count) => {
      vi.stubEnv('MODE', 'mock');
      const container = document.createElement('div');
      document.body.append(container);
      let handle: Awaited<ReturnType<typeof boot>> | undefined;
      try {
        handle = await boot({
          container,
          location: createFakeLocation('/tasks'),
          devSeed,
          api: createStubApi({
            getBootstrap: () => Promise.reject(new Error('Fictional bootstrap failure')),
          }),
        });
        expect(startWorker).toHaveBeenCalled();
        expect(mockTasks.items.size).toBe(count);
        expect(mockTasks.items.has('T-1')).toBe(true);
        expect(mockTasks.items.has('T-301')).toBe(devSeed);
      } finally {
        handle?.unmount();
        container.remove();
        vi.unstubAllEnvs();
      }
    },
  );
  it('keeps the tasks the Meetings fixtures link to, so their status shows (CC2b G10b.4)', () => {
    seedDemoTasks();
    expect(mockTasks.items.get('T-21')?.status).toBe('in_progress');
    expect(mockTasks.items.get('T-22')?.status).toBe('in_review');
    expect(mockTasks.items.get('T-23')?.archived_at).not.toBeNull();
  });
  it('leaves the small seed unchanged until explicitly applied by mock boot', () => {
    expect(mockTasks.items.size).toBe(13);
    expect(mockTasks.items.get('T-1')?.title).toBe('Prepare the product demo');
    expect(mockTasks.items.has('T-301')).toBe(false);
  });

  it('keeps every task the review, comments and Inbox fixtures point at (dev:mock)', () => {
    resetMockReview();
    resetMockComments();
    resetMockInbox();
    seedDemoTasks();
    const refs = new Set<string>();
    for (const p of mockReview.items.values()) if (p.target_ref) refs.add(p.target_ref);
    for (const subject of mockComments.items.keys()) refs.add(subject);
    for (const items of mockInbox.items.values())
      for (const item of items.values()) if (item.subject_ref) refs.add(item.subject_ref);
    const taskRefs = [...refs].filter((ref) => ref.startsWith('T-'));
    expect(taskRefs.length).toBeGreaterThanOrEqual(3);
    for (const ref of taskRefs) expect(mockTasks.items.has(ref), ref).toBe(true);
    expect(mockTasks.items.has('T-301')).toBe(true);
  });

  it('keeps T-1..T-4, T-8, T-9 resolvable but off the demo board and out of the open count', async () => {
    seedDemoTasks();
    startMockSession(required(MOCK_USERS[0]).user.id);
    try {
      const response = await fetch('/api/v1/tasks:query', {
        method: 'POST',
        headers: {
          'content-type': 'application/json',
          'X-CSRF-Token': currentMockSession()?.csrfToken ?? '',
        },
        body: JSON.stringify({ limit: 200 }),
      });
      const page = (await response.json()) as { items?: { key: string; status: string }[] };
      const items = page.items ?? [];
      expect(items).toHaveLength(26);
      expect(items.every((t) => Number(t.key.slice(2)) >= 301)).toBe(true);
      expect(items.filter((t) => !['done', 'canceled'].includes(t.status))).toHaveLength(21);
      for (const key of ['T-1', 'T-2', 'T-3', 'T-4', 'T-8', 'T-9']) {
        expect(readMockTask(key)?.key, key).toBe(key);
        expect(resolveMockTaskRef(key).state, key).toBe('active');
        expect(resolveMockTaskRef(key).title, key).toBeTruthy();
      }
    } finally {
      endMockSession();
    }
  });

  it('has 26 demo tasks with every board status, type and priority beside the small seed, without key collisions', () => {
    const smallKeys = new Set([...mockTasks.items.keys(), 'T-21', 'T-22', 'T-23']);
    seedDemoTasks();
    const tasks = [...mockTasks.items.values()].filter((t) => !smallKeys.has(t.key));
    expect(tasks).toHaveLength(26);
    expect(mockTasks.items.size).toBe(6 + 26 + 3);
    expect(new Set(tasks.map((t) => t.status))).toEqual(
      new Set(['backlog', 'todo', 'in_progress', 'in_review', 'done']),
    );
    expect(new Set(tasks.map((t) => t.type))).toEqual(
      new Set(['dev', 'mkt', 'sales', 'ab', 'infra', 'harness']),
    );
    expect(new Set(tasks.map((t) => t.priority))).toEqual(
      new Set(['none', 'low', 'medium', 'high', 'urgent']),
    );
    expect(tasks.every((t) => !smallKeys.has(t.key))).toBe(true);
    expect(new Set(tasks.map((t) => t.id)).size).toBe(tasks.length);
    expect(mockTasks.nextNumber).toBeGreaterThan(Math.max(...tasks.map((t) => t.number)));
    const text = JSON.stringify(tasks);
    const urls = text.match(/https?:\/\/[^\s"\\)]+/g) ?? [];
    const emails = text.match(/[\w.+-]+@[\w.-]+/g) ?? [];
    expect(
      [...urls, ...emails].every(
        (value) => value.split('/')[2]?.endsWith('.example') ?? value.endsWith('.example'),
      ),
    ).toBe(true);
    expect(tasks.every((t) => !t.deleted_at && !t.archived_at && !t.suggestion)).toBe(true);
    expect(
      ['T-1', 'T-2', 'T-3', 'T-4', 'T-8', 'T-9'].every(
        (key) => mockTasks.items.get(key)?.archived_at,
      ),
    ).toBe(true);
  });

  it.each(['2026-10-24T12:00:00Z', '2027-02-05T12:00:00Z'])(
    'dates follow the mock clock at %s, with overdue and upcoming work',
    (at) => {
      vi.useFakeTimers();
      try {
        vi.setSystemTime(new Date(at));
        seedDemoTasks();
        const tasks = [...mockTasks.items.values()];
        const today = at.slice(0, 10);
        expect(tasks.some((t) => t.status !== 'done' && t.due_date && t.due_date < today)).toBe(
          true,
        );
        expect(tasks.some((t) => t.due_date && t.due_date > today)).toBe(true);
        expect(tasks.some((t) => t.due_date === today)).toBe(true);
        expect(
          tasks
            .filter((t) => t.status === 'done')
            .every((t) => t.completed_at?.slice(0, 10) === today),
        ).toBe(true);
      } finally {
        vi.useRealTimers();
      }
    },
  );

  it('projects assigned/unassigned work, parents, blocking relations and sub-task progress through the mock API', () => {
    seedDemoTasks();
    expect([...mockTasks.relations].every(([id, relation]) => id === relation.id)).toBe(true);
    startMockSession(required(MOCK_USERS[0]).user.id);
    try {
      const tasks = [...mockTasks.items.keys()].map((key) => required(readMockTask(key)));
      // ID2 grew the mock directory; the board assigns its first three people and leaves some unassigned.
      expect(new Set(tasks.map((t) => t.assignee_id))).toEqual(
        new Set([null, ...MOCK_USERS.slice(0, 3).map((u) => u.user.id)]),
      );
      const children = tasks.filter((t) => t.parent);
      expect(children.length).toBeGreaterThanOrEqual(3);
      expect(children.every((child) => tasks.some((parent) => parent.key === child.parent))).toBe(
        true,
      );
      expect(tasks.some((t) => t.blocked && t.status !== 'done')).toBe(true);
      expect(
        tasks.some(
          (t) => t.children.total > 1 && t.children.done > 0 && t.children.done < t.children.total,
        ),
      ).toBe(true);
      expect(tasks.every((t) => mockTasks.descriptions.get(t.key)?.has(t.description_rev))).toBe(
        true,
      );
    } finally {
      endMockSession();
    }
  });

  it('keeps all MSW type seed colours aligned with the server', () => {
    expect(Object.fromEntries(mockTasks.types.map((t) => [t.key, t.color]))).toEqual({
      dev: '#5E6AD2',
      mkt: '#D59748',
      sales: '#45A887',
      ab: '#A86BC2',
      infra: '#5A94C5',
      harness: '#C66A80',
    });
  });
});
