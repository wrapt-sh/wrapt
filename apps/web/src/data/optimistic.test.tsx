import { ApiError, entityKey, listKey, type FetchResultLike } from '@wrapt/api-client/query';
import { onlineManager, QueryClientProvider, useQuery } from '@tanstack/react-query';
import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  deferred,
  makeLayer,
  ok,
  problem,
  task,
  type Deferred,
  type Task,
} from '@/test/data-layer';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { setDataLayer } from './current';
import { takeNotifications } from './notify';
import { useOptimisticPatch, type PatchContext } from './optimistic';

/** A task with a numeric field the overlapping-write cases count with. */
type Counted = Task & { n: number };
const row = (version: number, fields: Partial<Counted> = {}): Counted => ({
  ...task(1, version),
  n: 0,
  ...fields,
});

interface Sent {
  body: Record<string, unknown>;
  ctx: PatchContext;
  reply: Deferred<FetchResultLike<Counted>>;
}

/** A fake server (one row, T-1), the app's layer over it and a hook rendering both queries and the patch hook. */
function setup(initial: Counted = row(1), options: { longText?: readonly string[] } = {}) {
  const server = { row: initial, failReads: false, entityGets: 0, listGets: 0 };
  const clock = { t: 0 };
  const t = makeLayer({ now: () => clock.t });
  t.coverage.cover('entity:T-1', 'collection:tasks');
  const readEntity = () => {
    server.entityGets++;
    return Promise.resolve(server.failReads ? problem(500, 'server') : ok(server.row));
  };
  const readList = () => {
    server.listGets++;
    return Promise.resolve(server.failReads ? problem(500, 'server') : ok({ items: [server.row] }));
  };
  const entityOpts = () =>
    t.layer.queries.entityQueryOptions({ module: 'tasks', ref: 'T-1', fetch: readEntity });
  const listOpts = () =>
    t.layer.queries.listQueryOptions({ module: 'tasks', collection: 'tasks', fetch: readList });
  const sent: Sent[] = [];
  const patch = (body: Record<string, unknown>, ctx: PatchContext) => {
    const reply = deferred<FetchResultLike<Counted>>();
    sent.push({ body, ctx, reply });
    return reply.promise;
  };
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={t.queryClient}>{children}</QueryClientProvider>
  );
  const hook = renderHook(
    () => ({
      entity: useQuery(entityOpts()),
      list: useQuery(listOpts()),
      write: useOptimisticPatch<Counted>('T-1', {
        module: 'tasks',
        collection: 'tasks',
        patch,
        ...options,
      }),
    }),
    { wrapper },
  );
  const shown = () => ({
    entity: t.queryClient.getQueryData<Counted>(entityKey('tasks', 'T-1')),
    listRow: t.queryClient
      .getQueryData<{ items: Counted[] }>(listKey('tasks', 'tasks'))
      ?.items.find((r) => r.ref === 'T-1'),
  });
  return { server, clock, t, sent, hook, shown, entityOpts, listOpts };
}

type Env = ReturnType<typeof setup>;

async function ready(env: Env) {
  await waitFor(() => {
    expect(env.shown().entity).toBeDefined();
    expect(env.shown().listRow).toBeDefined();
  });
}

const mutate = (env: Env, fields: Partial<Counted>) => {
  act(() => {
    env.hook.result.current.write.mutate(fields);
  });
};

const succeed = async (call: Sent | undefined, snapshot: Counted) => {
  await act(async () => {
    call?.reply.resolve(ok(snapshot));
    await Promise.resolve();
  });
};
const fail = async (call: Sent | undefined, status = 422, code = 'validation', extra = {}) => {
  await act(async () => {
    call?.reply.resolve(problem(status, code, extra));
    await Promise.resolve();
  });
};

beforeEach(() => {
  takeNotifications();
});
afterEach(() => {
  vi.useRealTimers();
  cleanup();
  setDataLayer(undefined);
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  vi.useRealTimers();
});

describe('separate request body (WK1 A2, D5)', () => {
  it('shows overlay fields, sends the body and replaces the overlay with the response', async () => {
    const env = setup();
    await ready(env);
    act(() => {
      env.hook.result.current.write.mutate({ title: 'Overlay', n: 7 }, { body: { after: 'T-2' } });
    });
    expect(env.shown().entity).toMatchObject({ title: 'Overlay', n: 7 });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    expect(env.sent[0]?.body).toEqual({ after: 'T-2' });
    env.server.row = row(2, { title: 'Authoritative', n: 8 });
    await succeed(env.sent[0], env.server.row);
    await waitFor(() => {
      expect(env.shown().entity).toMatchObject({ title: 'Authoritative', n: 8 });
    });
  });

  it('removes the overlay on failure and retains the distinct body on a retry', async () => {
    const env = setup();
    await ready(env);
    act(() => {
      env.hook.result.current.write.mutate({ n: 7 }, { body: { before: 'T-2' } });
    });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    await fail(env.sent[0]);
    await waitFor(() => {
      expect(env.shown().entity?.n).toBe(0);
    });
    const retry = takeNotifications().find((n) => n.action?.label === 'Retry')?.action;
    expect(retry).toBeDefined();
    act(() => {
      retry?.onClick();
    });
    await waitFor(() => {
      expect(env.sent).toHaveLength(2);
    });
    expect(env.sent[1]?.body).toEqual({ before: 'T-2' });
    await fail(env.sent[1]);
  });
});

describe('server snapshots (D19, D25)', () => {
  it('update the base only when the generation is newer or the version is not older', async () => {
    const env = setup(row(2));
    await ready(env);
    const { ledger, generation } = env.t.layer;
    expect(ledger.applyServer('T-1', row(1, { n: 9 }), 0)).toBe(false);
    expect(ledger.derive('T-1')?.version).toBe(2);
    expect(ledger.applyServer('T-1', row(2, { n: 5 }), 0)).toBe(true);
    expect(ledger.applyServer('T-1', row(3, { n: 6 }), 0)).toBe(true);
    generation.advance();
    // A snapshot of an older generation is discarded, a newer one outranks the version.
    expect(ledger.applyServer('T-1', row(9, { n: 7 }), 0)).toBe(false);
    expect(ledger.applyServer('T-1', row(1, { n: 8 }), 1)).toBe(true);
    expect(ledger.derive('T-1')).toMatchObject({ version: 1, n: 8 });
    await waitFor(() => {
      expect(env.shown().entity).toMatchObject({ version: 1, n: 8 });
      expect(env.shown().listRow).toMatchObject({ version: 1, n: 8 });
    });
  });

  it('inline data over a v1 base, then a failed edit with a failing refetch, keeps the inline fields', async () => {
    const env = setup(row(1, { title: 'Old', status: 'todo' }));
    await ready(env);
    env.t.layer.ledger.applyServer('T-1', row(2, { title: 'Old', status: 'done' }), 0);
    await waitFor(() => {
      expect(env.shown().entity).toMatchObject({ status: 'done' });
    });
    expect(env.shown().listRow).toMatchObject({ status: 'done' });
    mutate(env, { title: 'New' });
    expect(env.shown().entity).toMatchObject({ title: 'New', status: 'done' });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    env.server.failReads = true;
    await fail(env.sent[0]);
    await waitFor(() => {
      expect(env.server.entityGets).toBe(2);
    });
    for (const copy of [env.shown().entity, env.shown().listRow]) {
      expect(copy).toMatchObject({ title: 'Old', status: 'done', version: 2 });
    }
  });
});

describe('factory reads and read epochs (D26)', () => {
  const key = entityKey('tasks', 'T-1');
  const gets: Deferred<FetchResultLike<Counted>>[] = [];
  const spanning = () => {
    const t = makeLayer();
    gets.length = 0;
    const opts = t.layer.queries.entityQueryOptions({
      module: 'tasks',
      ref: 'T-1',
      fetch: () => {
        const d = deferred<FetchResultLike<Counted>>();
        gets.push(d);
        return d.promise;
      },
    });
    return { t, opts };
  };
  const settle = async (n: number, version: number) => {
    await act(async () => {
      gets[n]?.resolve(ok(row(version)));
      await new Promise((r) => setTimeout(r, 0));
    });
  };

  it('re-sends a read that spans a coverage confirmation or an invalidation', async () => {
    const { t, opts } = spanning();
    const done = t.queryClient.query(opts);
    await waitFor(() => {
      expect(gets).toHaveLength(1);
    });
    void t.layer.readEpochs.invalidate({ queryKey: key });
    await settle(0, 1);
    await waitFor(() => {
      expect(gets).toHaveLength(2);
    });
    await settle(1, 2);
    await expect(done).resolves.toMatchObject({ version: 2 });
    expect(t.queryClient.getQueryData(key)).toMatchObject({ version: 2 });
  });

  it('re-sends again when a second change arrives during the replacement read', async () => {
    const { t, opts } = spanning();
    const done = t.queryClient.query(opts);
    await waitFor(() => {
      expect(gets).toHaveLength(1);
    });
    void t.layer.readEpochs.invalidate({ queryKey: key });
    await settle(0, 1);
    await waitFor(() => {
      expect(gets).toHaveLength(2);
    });
    void t.layer.readEpochs.invalidate({ queryKey: key });
    await settle(1, 2);
    await waitFor(() => {
      expect(gets).toHaveLength(3);
    });
    await settle(2, 3);
    await expect(done).resolves.toMatchObject({ version: 3 });
    expect(t.queryClient.getQueryData(key)).toMatchObject({ version: 3 });
    expect(t.scheduled).toHaveLength(0);
  });

  it('stops after two re-sends, returns the last answer and invalidates once more', async () => {
    const { t, opts } = spanning();
    const done = t.queryClient.query(opts);
    for (let i = 0; i < 3; i++) {
      await waitFor(() => {
        expect(gets).toHaveLength(i + 1);
      });
      void t.layer.readEpochs.invalidate({ queryKey: key });
      await settle(i, i + 1);
    }
    await expect(done).resolves.toMatchObject({ version: 3 });
    expect(gets).toHaveLength(3);
    expect(t.scheduled).toHaveLength(1);
    expect(t.layer.persistence).toBeUndefined();
  });

  it('fails the query when the generation advanced on the last allowed send', async () => {
    const { t, opts } = spanning();
    const done = t.queryClient.query(opts);
    const caught = done.catch((e: unknown) => e);
    for (let i = 0; i < 3; i++) {
      await waitFor(() => {
        expect(gets).toHaveLength(i + 1);
      });
      t.layer.generation.advance();
      await settle(i, 1);
    }
    expect(await caught).toBeInstanceOf(ApiError);
    expect(t.queryClient.getQueryData(key)).toBeUndefined();
    expect(t.layer.ledger.derive('T-1')).toBeUndefined();
  });

  it('never caches a revoked answer sent before a quarantine, and re-sends it', async () => {
    const { t, opts } = spanning();
    const done = t.queryClient.query(opts);
    const caught = done.catch((e: unknown) => e);
    await waitFor(() => {
      expect(gets).toHaveLength(1);
    });
    t.layer.generation.advance();
    await settle(0, 1);
    await waitFor(() => {
      expect(gets).toHaveLength(2);
    });
    // The re-sent request fails: nothing of the revoked row reaches the cache.
    await act(async () => {
      gets[1]?.resolve(problem(404, 'not_found'));
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(await caught).toMatchObject({ kind: 'not_found' });
    expect(t.queryClient.getQueryData(key)).toBeUndefined();
    expect(t.layer.ledger.derive('T-1')).toBeUndefined();
  });
});

describe('useOptimisticPatch', () => {
  it('updates the entity and the list row at once', async () => {
    const env = setup();
    await ready(env);
    mutate(env, { title: 'Renamed' });
    expect(env.shown().entity?.title).toBe('Renamed');
    expect(env.shown().listRow?.title).toBe('Renamed');
    await waitFor(() => {
      expect(env.hook.result.current.entity.data?.title).toBe('Renamed');
    });
  });

  it('removes the patch on failure and the toast Retry sends the write again', async () => {
    const env = setup();
    await ready(env);
    mutate(env, { title: 'Renamed' });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    await fail(env.sent[0]);
    await waitFor(() => {
      expect(env.shown().entity?.title).toBe('Task 1');
    });
    expect(env.shown().listRow?.title).toBe('Task 1');
    const [toast] = takeNotifications();
    expect(toast?.title).toBe("Couldn't save T-1");
    expect(toast?.action?.label).toBe('Retry');
    act(() => {
      toast?.action?.onClick();
    });
    await waitFor(() => {
      expect(env.sent).toHaveLength(2);
    });
    expect(env.sent[1]?.body).toEqual({ title: 'Renamed' });
    expect(env.shown().entity?.title).toBe('Renamed');
    await succeed(env.sent[1], row(2, { title: 'Renamed' }));
    await waitFor(() => {
      expect(env.shown().entity).toMatchObject({ title: 'Renamed', version: 2 });
    });
  });

  it('sends writes to one ref one at a time, in order', async () => {
    const env = setup();
    await ready(env);
    mutate(env, { n: 1 });
    mutate(env, { n: 2 });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    expect(env.sent[0]?.body).toEqual({ n: 1 });
    await succeed(env.sent[0], row(2, { n: 1 }));
    await waitFor(() => {
      expect(env.sent).toHaveLength(2);
    });
    expect(env.sent[1]?.body).toEqual({ n: 2 });
  });

  describe.each([false, true])(
    'overlapping writes (settle refetch failing: %s)',
    (refetchFails) => {
      // n is 0 at version 1. A writes 1, then B writes 2; B is sent only after A settles.
      const cases: [string, 'ok' | 'fail', 'ok' | 'fail', number, number][] = [
        ['A succeeds, B fails', 'ok', 'fail', 1, 2],
        ['A fails, B succeeds', 'fail', 'ok', 2, 2],
        ['both succeed', 'ok', 'ok', 2, 3],
        ['both fail', 'fail', 'fail', 0, 1],
      ];
      it.each(cases)('%s', async (_name, a, b, n, version) => {
        const env = setup();
        await ready(env);
        mutate(env, { n: 1 });
        mutate(env, { n: 2 });
        expect(env.shown().entity?.n).toBe(2);
        let v = 1;
        let value = 0;
        const answer = async (call: Sent | undefined, outcome: 'ok' | 'fail', to: number) => {
          if (outcome === 'ok') {
            value = to;
            v++;
            env.server.row = row(v, { n: value });
            await succeed(call, env.server.row);
          } else {
            await fail(call);
          }
        };
        await waitFor(() => {
          expect(env.sent).toHaveLength(1);
        });
        env.server.failReads = refetchFails;
        await answer(env.sent[0], a, 1);
        await waitFor(() => {
          expect(env.sent).toHaveLength(2);
        });
        await answer(env.sent[1], b, 2);
        await waitFor(() => {
          expect(env.shown().entity).toMatchObject({ n, version });
        });
        expect(env.shown().listRow).toMatchObject({ n, version });
        // Let the settle refetch run; the value is unchanged either way.
        await waitFor(() => {
          expect(env.server.entityGets).toBe(2);
        });
        expect(env.shown().entity).toMatchObject({ n, version });
        expect(env.shown().listRow).toMatchObject({ n, version });
      });
    },
  );

  it('keeps the successful field only when A and B write different fields', async () => {
    const env = setup();
    await ready(env);
    mutate(env, { n: 1 });
    mutate(env, { status: 'done' });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    env.server.failReads = true;
    await fail(env.sent[0]);
    await waitFor(() => {
      expect(env.sent).toHaveLength(2);
    });
    expect(env.shown().entity).toMatchObject({ n: 0, status: 'done' });
    await succeed(env.sent[1], row(2, { status: 'done' }));
    await waitFor(() => {
      expect(env.shown().entity).toMatchObject({ n: 0, status: 'done', version: 2 });
    });
    expect(env.shown().listRow).toMatchObject({ n: 0, status: 'done', version: 2 });
  });

  it('shows the pending patch on a list refetched while it is pending', async () => {
    const env = setup();
    await ready(env);
    mutate(env, { title: 'Renamed' });
    await act(async () => {
      await env.t.queryClient.refetchQueries({ queryKey: listKey('tasks', 'tasks') });
    });
    expect(env.server.listGets).toBe(2);
    expect(env.shown().listRow).toMatchObject({ title: 'Renamed', version: 1 });
    expect(env.shown().entity?.title).toBe('Renamed');
  });

  it('exposes pending and settled keys to the echo check, for 60 s after the settle', async () => {
    const env = setup();
    await ready(env);
    mutate(env, { n: 1 });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    const key = env.sent[0]?.ctx.idempotencyKey ?? '';
    const { ledger } = env.t.layer;
    expect(ledger.isPendingOrRecent(key)).toBe(true);
    expect(ledger.hasPending('T-1')).toBe(true);
    env.server.row = row(2, { n: 1 });
    await succeed(env.sent[0], env.server.row);
    await waitFor(() => {
      expect(ledger.hasPending('T-1')).toBe(false);
    });
    env.clock.t = 59_000;
    expect(ledger.isPendingOrRecent(key)).toBe(true);
    env.clock.t = 61_000;
    expect(ledger.isPendingOrRecent(key)).toBe(false);
    expect(ledger.isPendingOrRecent('unknown')).toBe(false);
  });

  it('invalidates the entity and lists once, when the last pending write settles, then calls settled', async () => {
    const env = setup();
    await ready(env);
    const settled = vi.fn();
    env.t.layer.ledger.onSettled(settled);
    env.t.layer.ledger.markDeferred('T-1');
    mutate(env, { n: 1 });
    mutate(env, { n: 2 });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    env.server.row = row(2, { n: 1 });
    await succeed(env.sent[0], env.server.row);
    await waitFor(() => {
      expect(env.sent).toHaveLength(2);
    });
    expect(env.server.entityGets).toBe(1);
    expect(env.server.listGets).toBe(1);
    expect(settled).not.toHaveBeenCalled();
    env.server.row = row(3, { n: 2 });
    await succeed(env.sent[1], env.server.row);
    await waitFor(() => {
      expect(env.server.entityGets).toBe(2);
    });
    expect(env.server.listGets).toBe(2);
    expect(settled).toHaveBeenCalledExactlyOnceWith('T-1');
    expect(env.t.layer.ledger.isDeferred('T-1')).toBe(false);
  });

  it('sends If-Match only for long-text fields', async () => {
    const env = setup(row(4), { longText: ['body'] });
    await ready(env);
    mutate(env, { title: 'Short' });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    expect(env.sent[0]?.ctx.ifMatch).toBeUndefined();
    await succeed(env.sent[0], row(5, { title: 'Short' }));
    mutate(env, { body: 'Long text' });
    await waitFor(() => {
      expect(env.sent).toHaveLength(2);
    });
    expect(env.sent[1]?.ctx.ifMatch).toBe('"5"');
  });

  it('applies the current entity of a 412 and offers Reload', async () => {
    const env = setup(row(1), { longText: ['body'] });
    await ready(env);
    mutate(env, { body: 'Mine' });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    env.server.failReads = true;
    await fail(env.sent[0], 412, 'version_conflict', {
      current_version: 5,
      current: row(5, { title: 'Theirs' }),
    });
    await waitFor(() => {
      expect(env.shown().entity).toMatchObject({ title: 'Theirs', version: 5 });
    });
    expect(env.shown().listRow).toMatchObject({ title: 'Theirs', version: 5 });
    const [toast] = takeNotifications();
    expect(toast?.title).toBe('T-1 changed');
    expect(toast?.action?.label).toBe('Reload');
  });

  it('keeps one Idempotency-Key across the retries of a mutate', async () => {
    const env = setup();
    await ready(env);
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    mutate(env, { n: 1 });
    await vi.advanceTimersByTimeAsync(0);
    await fail(env.sent[0], 503, 'unavailable');
    await vi.advanceTimersByTimeAsync(1000);
    expect(env.sent).toHaveLength(2);
    expect(env.sent[1]?.ctx.idempotencyKey).toBe(env.sent[0]?.ctx.idempotencyKey);
    // Another mutate gets another key.
    await succeed(env.sent[1], row(2, { n: 1 }));
    mutate(env, { n: 2 });
    await vi.advanceTimersByTimeAsync(0);
    expect(env.sent[2]?.ctx.idempotencyKey).not.toBe(env.sent[0]?.ctx.idempotencyKey);
  });

  describe('offline and maintenance', () => {
    it('disable the hook, send nothing and add no patch', async () => {
      const env = setup();
      await ready(env);
      onlineManager.setOnline(false);
      await waitFor(() => {
        expect(env.hook.result.current.write.writeState).toMatchObject({
          disabled: true,
          label: 'Offline',
        });
      });
      mutate(env, { n: 1 });
      expect(env.sent).toHaveLength(0);
      expect(env.t.layer.ledger.hasPending('T-1')).toBe(false);
      expect(env.shown().entity?.n).toBe(0);
      expect(takeNotifications()[0]?.description).toBe('Offline');
      onlineManager.setOnline(true);
      await waitFor(() => {
        expect(env.hook.result.current.write.writeState.disabled).toBe(false);
      });
      expect(env.sent).toHaveLength(0);
      act(() => {
        maintenanceStore.getState().setMaintenance({ read_only: true, message: 'Upgrade' });
      });
      await waitFor(() => {
        expect(env.hook.result.current.write.writeState.label).toBe('Read-only maintenance');
      });
      mutate(env, { n: 1 });
      expect(env.sent).toHaveLength(0);
    });
  });
});

describe('quarantine (D25)', () => {
  /** What the bridge's quarantine hook does for T-1 (4.5), plus the cache clean-up it performs. */
  const quarantine = (env: Env) => {
    const { generation, ledger } = env.t.layer;
    generation.advance();
    ledger.purge(['T-1']);
    env.t.queryClient.removeQueries({ queryKey: entityKey('tasks', 'T-1') });
    env.t.queryClient.setQueryData(listKey('tasks', 'tasks'), { items: [] });
  };

  it('a response arriving after a quarantine writes nothing', async () => {
    const env = setup(row(1, { title: 'Secret' }));
    await ready(env);
    mutate(env, { n: 1 });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    env.server.failReads = true;
    quarantine(env);
    await succeed(env.sent[0], row(2, { title: 'Secret', n: 1 }));
    await waitFor(() => {
      expect(env.hook.result.current.write.isPending).toBe(false);
    });
    expect(env.t.layer.ledger.derive('T-1')).toBeUndefined();
    expect(env.t.queryClient.getQueryData(entityKey('tasks', 'T-1'))).toBeUndefined();
    expect(env.shown().listRow).toBeUndefined();
  });

  it('leaves no copy of revoked data when the write fails and the refetch fails', async () => {
    const env = setup(row(1, { title: 'Secret' }));
    await ready(env);
    mutate(env, { n: 1 });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    quarantine(env);
    env.server.failReads = true;
    await fail(env.sent[0]);
    await waitFor(() => {
      expect(env.hook.result.current.write.isPending).toBe(false);
    });
    expect(env.t.layer.ledger.derive('T-1')).toBeUndefined();
    expect(env.t.layer.ledger.size()).toBe(0);
    expect(env.t.queryClient.getQueryData(entityKey('tasks', 'T-1'))).toBeUndefined();
    expect(env.shown().listRow).toBeUndefined();
  });

  it('rejects a queued unsent write of a purged ref without a request', async () => {
    const env = setup();
    await ready(env);
    mutate(env, { n: 1 });
    mutate(env, { n: 2 });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    quarantine(env);
    await succeed(env.sent[0], row(2, { n: 1 }));
    await waitFor(() => {
      expect(takeNotifications().some((n) => n.title === 'No access to T-1')).toBe(true);
    });
    expect(env.sent).toHaveLength(1);
  });

  it('a same-version redacted answer after a purge replaces nothing stale', async () => {
    const env = setup(row(1, { title: 'Secret' }));
    await ready(env);
    quarantine(env);
    env.server.row = row(1, { title: 'Redacted' });
    await act(async () => {
      await env.t.queryClient.refetchQueries({ queryKey: listKey('tasks', 'tasks') });
      await env.t.queryClient.query(env.entityOpts());
    });
    expect(env.shown().entity).toMatchObject({ title: 'Redacted', version: 1 });
    expect(env.shown().listRow).toMatchObject({ title: 'Redacted', version: 1 });
  });

  it('a generation advance outranks a version without a purge (redacted, same version)', async () => {
    const env = setup(row(3, { title: 'Secret' }));
    await ready(env);
    env.t.layer.generation.advance();
    expect(env.t.layer.ledger.applyServer('T-1', row(3, { title: 'Redacted' }), 1)).toBe(true);
    await waitFor(() => {
      expect(env.shown().entity?.title).toBe('Redacted');
    });
    expect(env.shown().listRow?.title).toBe('Redacted');
  });

  it('a 412 current answered after a quarantine writes nothing', async () => {
    const env = setup(row(1), { longText: ['body'] });
    await ready(env);
    mutate(env, { body: 'Mine' });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    env.t.layer.generation.advance();
    await fail(env.sent[0], 412, 'version_conflict', {
      current: row(5, { title: 'REVOKED' }),
    });
    await waitFor(() => {
      expect(env.server.entityGets).toBe(2);
    });
    expect(env.shown().entity?.title).not.toBe('REVOKED');
    expect(env.t.layer.ledger.derive('T-1')?.title).not.toBe('REVOKED');
  });

  it('a response to a request sent before an unrelated quarantine is not applied, and the ref is read again', async () => {
    const env = setup();
    await ready(env);
    mutate(env, { n: 1 });
    await waitFor(() => {
      expect(env.sent).toHaveLength(1);
    });
    env.t.layer.generation.advance();
    env.server.row = row(2, { n: 1 });
    await succeed(env.sent[0], row(2, { n: 1, title: 'Response' }));
    await waitFor(() => {
      expect(env.server.entityGets).toBe(2);
    });
    expect(env.shown().entity?.title).not.toBe('Response');
    expect(env.shown().entity).toMatchObject({ version: 2, n: 1 });
  });
});

describe('write ledger', () => {
  it('drops entries nothing holds, but never ones with pending patches', async () => {
    const env = setup();
    await ready(env);
    const { ledger } = env.t.layer;
    ledger.applyServer('T-9', task(9, 1), 0);
    expect(ledger.size()).toBe(2);
    ledger.gc();
    expect(ledger.derive('T-9')).toBeUndefined();
    expect(ledger.derive('T-1')).toBeDefined();
    ledger.addPending('T-9', { title: 'x' }, 'k');
    ledger.gc();
    expect(ledger.hasPending('T-9')).toBe(true);
  });

  it('evicts a ref and forgets its pending keys', async () => {
    const env = setup();
    await ready(env);
    const { ledger } = env.t.layer;
    ledger.addPending('T-1', { n: 1 }, 'key-x');
    expect(ledger.isPendingOrRecent('key-x')).toBe(true);
    ledger.evict('T-1');
    expect(ledger.derive('T-1')).toBeUndefined();
    expect(ledger.isPendingOrRecent('key-x')).toBe(false);
  });

  it('takes the base of a ref without an entry from the cached entity at its first patch', () => {
    const t = makeLayer();
    t.queryClient.setQueryData(entityKey('tasks', 'T-1'), row(3, { n: 4 }));
    t.layer.ledger.addPending('T-1', { n: 5 }, 'k');
    expect(t.layer.ledger.derive('T-1')).toMatchObject({ version: 3, n: 5 });
    expect(t.layer.ledger.baseVersion('T-1')).toBe(3);
  });
});
