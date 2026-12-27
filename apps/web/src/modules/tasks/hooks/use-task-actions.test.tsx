import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { renderHook } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as api from '../api';
import type { Task, TaskSummary } from '../types';
import { LinkFailed, useTaskActions } from './use-task-actions';

const notify = vi.hoisted(() => vi.fn());
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  notify,
}));
vi.mock('../api', () => ({
  addRelation: vi.fn(),
  createTask: vi.fn(),
  deleteTask: vi.fn(),
  favouriteTask: vi.fn(),
  favouritesQuery: () => ({ queryKey: ['tasks', 'aux', 'favourites'] }),
  invalidateTasks: vi.fn(),
  patchTask: vi.fn(),
  subscribe: vi.fn(),
  taskQuery: (ref: string) => ({ queryKey: ['tasks', 'entity', ref] }),
  unfavouriteTask: vi.fn(),
  unsubscribe: vi.fn(),
}));

const task = {
  key: 'T-1',
  title: 'Fix login',
  parent: 'T-0',
  type: 'dev',
  priority: 'high',
  description_md: 'Body',
  labels: [{ id: 'l', name: 'auth', color: '#fff' }],
  visibility: 'workspace',
  idempotency_key: 'producer-key',
  source: { kind: 'agent' },
} as unknown as TaskSummary;
const created = { ...task, key: 'T-9' } as unknown as Task;

const mocked = vi.mocked(api);
function setup(client = new QueryClient()) {
  return renderHook(() => useTaskActions(task), {
    wrapper: ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    ),
  });
}

beforeEach(() => {
  mocked.addRelation.mockResolvedValue({} as never);
  mocked.createTask.mockResolvedValue(created);
  mocked.patchTask.mockResolvedValue({ data: created, response: new Response() });
  mocked.deleteTask.mockResolvedValue(undefined);
  mocked.subscribe.mockResolvedValue(undefined);
  mocked.unsubscribe.mockResolvedValue(undefined);
  mocked.favouriteTask.mockResolvedValue(undefined);
  mocked.unfavouriteTask.mockResolvedValue(undefined);
  mocked.invalidateTasks.mockResolvedValue(undefined);
});
afterEach(() => {
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

describe('useTaskActions', () => {
  it('returns the same functions across renders', () => {
    const { result, rerender } = setup();
    const first = result.current;
    rerender();
    expect(result.current).toBe(first);
  });

  it('copies plain text and falls back with an announcement when the clipboard fails', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal('navigator', { clipboard: { writeText } });
    const { result } = setup();
    await expect(result.current.copyText('T-1')).resolves.toBe('Copied');
    expect(writeText).toHaveBeenCalledWith('T-1');
    writeText.mockRejectedValue(new Error('denied'));
    await expect(result.current.copyText('T-1')).resolves.toBe('Could not copy to the clipboard.');
  });

  it('copies text and html together when the browser supports it', async () => {
    const write = vi.fn().mockResolvedValue(undefined);
    class Item {
      constructor(readonly items: Record<string, Blob>) {}
    }
    vi.stubGlobal('ClipboardItem', Item);
    vi.stubGlobal('navigator', { clipboard: { write, writeText: vi.fn() } });
    const { result } = setup();
    await result.current.copyText('[T-1](u)', '<a href="u">T-1</a>');
    const [[items]] = write.mock.calls as [[Item[]]];
    expect(Object.keys(items[0]?.items ?? {}).sort()).toEqual(['text/html', 'text/plain']);
  });

  it('relates from this task or from the other task to this one', async () => {
    const { result } = setup();
    await result.current.relate('blocks', 'T-2', 'from');
    expect(mocked.addRelation).toHaveBeenLastCalledWith('T-1', { kind: 'blocks', target: 'T-2' });
    await result.current.relate('blocks', 'T-2', 'to');
    expect(mocked.addRelation).toHaveBeenLastCalledWith('T-2', { kind: 'blocks', target: 'T-1' });
    expect(mocked.invalidateTasks).toHaveBeenLastCalledWith(['T-1', 'T-2']);
  });

  it('reports a failed relation through a toast and resolves undefined', async () => {
    mocked.addRelation.mockRejectedValue(new Error('conflict'));
    const { result } = setup();
    await expect(result.current.relate('relates_to', 'T-2', 'from')).resolves.toBeUndefined();
    expect(notify).toHaveBeenCalledWith(
      expect.objectContaining({ title: expect.any(String) as string }),
    );
  });

  it('sets and clears a parent, refreshing the old and new parents', async () => {
    const { result } = setup();
    await result.current.setParent('T-1', 'T-5');
    expect(mocked.patchTask).toHaveBeenLastCalledWith('T-1', { parent: 'T-5' }, expect.any(String));
    expect(mocked.invalidateTasks).toHaveBeenLastCalledWith(
      expect.arrayContaining(['T-1', 'T-5', 'T-0']),
    );
    await result.current.setParent('T-1', null);
    expect(mocked.patchTask).toHaveBeenLastCalledWith('T-1', { parent: null }, expect.any(String));
  });

  it('removes the task', async () => {
    const { result } = setup();
    await expect(result.current.remove()).resolves.toBe(true);
    expect(mocked.deleteTask).toHaveBeenCalledWith('T-1');
  });

  it('toggles subscription from the current state', async () => {
    const { result } = setup();
    await result.current.toggleSubscribed(false);
    expect(mocked.subscribe).toHaveBeenCalledWith('T-1');
    await result.current.toggleSubscribed(true);
    expect(mocked.unsubscribe).toHaveBeenCalledWith('T-1');
  });

  it('toggles the favourite from the cached favourites', async () => {
    const client = new QueryClient();
    client.setQueryData(['tasks', 'aux', 'favourites'], { keys: ['T-1'] });
    const { result } = setup(client);
    await result.current.toggleFavourite();
    expect(mocked.unfavouriteTask).toHaveBeenCalledWith('T-1');
    client.setQueryData(['tasks', 'aux', 'favourites'], { keys: [] });
    await result.current.toggleFavourite();
    expect(mocked.favouriteTask).toHaveBeenCalledWith('T-1');
  });

  it('toggles the favourite back on a second call without an observer', async () => {
    const client = new QueryClient();
    client.setQueryData(['tasks', 'aux', 'favourites'], { keys: [] });
    const { result } = setup(client);
    await result.current.toggleFavourite();
    await result.current.toggleFavourite();
    expect(mocked.favouriteTask).toHaveBeenCalledOnce();
    expect(mocked.unfavouriteTask).toHaveBeenCalledOnce();
  });

  it('creates a copy with a fresh idempotency key and without the producer key', async () => {
    const client = new QueryClient();
    client.setQueryData(['tasks', 'entity', 'T-1'], task);
    const { result } = setup(client);
    await expect(result.current.createCopy()).resolves.toBe(created);
    const [body, key] = mocked.createTask.mock.calls[0] ?? [];
    expect(body).not.toHaveProperty('idempotency_key');
    expect(body).not.toHaveProperty('source');
    expect(body).toMatchObject({ title: 'Copy of Fix login', labels: ['auth'] });
    expect(key).toEqual(expect.any(String));
    expect(key).not.toBe('producer-key');
  });

  describe('linkAfterCreate', () => {
    it('links a parent, a blocked task and a blocking task in the right direction', async () => {
      const { result } = setup();
      await result.current.linkAfterCreate(created, { kind: 'parent' });
      expect(mocked.patchTask).toHaveBeenLastCalledWith(
        'T-1',
        { parent: 'T-9' },
        expect.any(String),
      );
      await result.current.linkAfterCreate(created, { kind: 'blocked' });
      expect(mocked.addRelation).toHaveBeenLastCalledWith('T-1', { kind: 'blocks', target: 'T-9' });
      await result.current.linkAfterCreate(created, { kind: 'blocking' });
      expect(mocked.addRelation).toHaveBeenLastCalledWith('T-9', { kind: 'blocks', target: 'T-1' });
    });

    it('never creates a task; a failed link throws LinkFailed whose retry repeats only the link', async () => {
      mocked.addRelation.mockRejectedValueOnce(new Error('offline'));
      const { result } = setup();
      const error = await result.current
        .linkAfterCreate(created, { kind: 'blocked' })
        .catch((e: unknown) => e);
      expect(error).toBeInstanceOf(LinkFailed);
      const failed = error as LinkFailed;
      expect(failed.createdKey).toBe('T-9');
      expect(mocked.createTask).not.toHaveBeenCalled();
      expect(mocked.addRelation).toHaveBeenCalledTimes(1);
      await failed.retry();
      expect(mocked.addRelation).toHaveBeenCalledTimes(2);
      expect(mocked.addRelation).toHaveBeenLastCalledWith('T-1', { kind: 'blocks', target: 'T-9' });
      expect(mocked.createTask).not.toHaveBeenCalled();
      expect(mocked.patchTask).not.toHaveBeenCalled();
    });
  });
});
