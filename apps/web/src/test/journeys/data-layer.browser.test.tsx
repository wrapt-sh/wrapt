import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { commitChange, emitFrame, hellos, subIdsFor } from '@/mocks/realtime';
import { mockWidgets, updateWidget } from '@/mocks/widgets';
import { WidgetCounters, WidgetList, WidgetView } from '@/test/fixtures/widgets/WidgetView';
import {
  COUNTERS_KEY,
  ENTITY_KEY,
  GWEN,
  LIST_KEY,
  readPersisted,
  resetWorld,
  startApp,
  stopAllApps,
  connected,
  idb,
} from './widget-app';
import { PERSIST_KEY } from '@/data/persistence';

/**
 * Journeys 4 to 8 of plan 4.9 (the data layer), against the real MSW service worker and socket in
 * Chromium, with real IndexedDB. The app is booted in `mock` mode with the persistence and
 * realtime steps; the widget fixture views mount inside its query client.
 */

beforeEach(async () => {
  await resetWorld();
});
afterEach(() => {
  stopAllApps();
});
afterAll(() => {
  vi.unstubAllEnvs();
});

const title = (ref = 'WG-1') => screen.getByTestId(`title-${ref}`);
const OLD = 'Calibrate the sprocket';

async function openWidget(): Promise<Awaited<ReturnType<typeof startApp>>> {
  const app = await startApp();
  app.mount(
    <>
      <WidgetView wgRef="WG-1" />
      <WidgetList />
      <WidgetCounters />
    </>,
  );
  await waitFor(() => {
    expect(title()).toHaveTextContent(OLD);
    expect(screen.getByTestId('row-WG-1')).toBeVisible();
    expect(screen.getByTestId('counters')).toHaveTextContent('3');
  });
  await connected();
  return app;
}

describe('optimistic patch (plan journey 4)', () => {
  it('@ADR-0021 shows the new title at once, rolls back when the PATCH fails, and the toast Retry succeeds', async () => {
    const user = userEvent.setup();
    await openWidget();
    mockWidgets.failPatch = { status: 422, times: 1 };
    mockWidgets.delayMs = 150;

    await user.type(screen.getByLabelText('New title for WG-1'), 'Calibrated twice');
    await user.click(screen.getByRole('button', { name: 'Rename WG-1' }));
    // Optimistic: before the server has answered.
    expect(title()).toHaveTextContent('Calibrated twice');
    expect(screen.getByTestId('row-WG-1')).toHaveTextContent('Calibrated twice');

    // The PATCH fails: the old title returns, in the view and in the list.
    await waitFor(() => {
      expect(title()).toHaveTextContent(OLD);
    });
    expect(screen.getByTestId('row-WG-1')).toHaveTextContent(OLD);
    expect(mockWidgets.patches).toHaveLength(1);
    const retry = await screen.findByRole('button', { name: 'Retry' });

    await user.click(retry);
    await waitFor(() => {
      expect(title()).toHaveTextContent('Calibrated twice');
      expect(screen.getByTestId('version-WG-1')).toHaveTextContent('2');
    });
    expect(mockWidgets.patches).toHaveLength(2);
    expect(mockWidgets.items.get('WG-1')?.title).toBe('Calibrated twice');
  });
});

describe('realtime invalidation (plan journey 5)', () => {
  const settle = () => new Promise((r) => setTimeout(r, 600));

  it('@ADR-0005 a change with a newer version refetches and the view updates within 1 s', async () => {
    await openWidget();
    const before = mockWidgets.gets.filter((g) => g.endsWith('/WG-1')).length;
    updateWidget('WG-1', { title: 'Changed by Tom' });
    await waitFor(
      () => {
        expect(title()).toHaveTextContent('Changed by Tom');
      },
      { timeout: 1000 },
    );
    expect(mockWidgets.gets.filter((g) => g.endsWith('/WG-1')).length).toBe(before + 1);
    // The list row follows (its refetch is debounced by 250 ms).
    await waitFor(() => {
      expect(screen.getByTestId('row-WG-1')).toHaveTextContent('Changed by Tom');
    });
  });

  it("@ADR-0021 a frame echoing the mutation's client_key causes no refetch; a foreign key does", async () => {
    const user = userEvent.setup();
    await openWidget();
    await user.type(screen.getByLabelText('New title for WG-1'), 'Mine');
    await user.click(screen.getByRole('button', { name: 'Rename WG-1' }));
    await waitFor(() => {
      expect(screen.getByTestId('version-WG-1')).toHaveTextContent('2');
    });
    await settle(); // the settle's own refetch and the debounced list refetch are done
    const ownKey = mockWidgets.patches[0]?.idempotencyKey;
    expect(ownKey).toBeTruthy();

    const getsBefore = mockWidgets.gets.length;
    commitChange(['entity:WG-1', 'collection:widgets'], {
      ref: 'WG-1',
      version: 3,
      client_key: ownKey ?? '',
    });
    await settle();
    expect(mockWidgets.gets.length).toBe(getsBefore);

    commitChange(['entity:WG-1', 'collection:widgets'], {
      ref: 'WG-1',
      version: 3,
      client_key: 'someone-elses-key',
    });
    await waitFor(() => {
      expect(mockWidgets.gets.length).toBeGreaterThan(getsBefore);
    });
  });

  it('@ADR-0021 a frame with an older version refetches no entity; the lists still refresh', async () => {
    await openWidget();
    const entityGets = () => mockWidgets.gets.filter((g) => g === '/api/v1/widgets/WG-1').length;
    const listGets = () => mockWidgets.gets.filter((g) => g === '/api/v1/widgets').length;
    const entityBefore = entityGets();
    const listBefore = listGets();
    commitChange(['entity:WG-1', 'collection:widgets'], { ref: 'WG-1', version: 1 });
    await settle();
    // The cached entity is newer, so only its update is skipped: a filtered
    // list may still lack the change, so the collection's lists refresh after the debounce.
    expect(entityGets()).toBe(entityBefore);
    expect(listGets()).toBe(listBefore + 1);
    expect(title()).toHaveTextContent(OLD);
  });
});

describe('default-deny persistence in real IndexedDB (plan journey 6)', () => {
  it('@ADR-0021 holds the allow-listed entity and list, never the no-store query', async () => {
    await openWidget();
    await waitFor(async () => {
      const stored = await readPersisted();
      expect(stored.keys).toEqual(expect.arrayContaining([ENTITY_KEY, LIST_KEY]));
    });
    const stored = await readPersisted();
    expect(stored.keys).not.toContain(COUNTERS_KEY);
    expect(stored.feedSeq).toBe(184_200);
  });

  it('@ADR-0021 an entity answered with no-store is not written afterwards', async () => {
    const user = userEvent.setup();
    await openWidget();
    await waitFor(async () => {
      expect((await readPersisted()).keys).toContain(ENTITY_KEY);
    });
    mockWidgets.noStore = true;
    await user.type(screen.getByLabelText('New title for WG-1'), 'Secret rename');
    await user.click(screen.getByRole('button', { name: 'Rename WG-1' }));
    await waitFor(() => {
      expect(screen.getByTestId('version-WG-1')).toHaveTextContent('2');
    });
    await waitFor(async () => {
      expect((await readPersisted()).keys).not.toContain(ENTITY_KEY);
    });
    await new Promise((r) => setTimeout(r, 400));
    expect((await readPersisted()).raw).not.toContain('Secret rename');
  });

  it('@ADR-0021 a guest writes nothing', async () => {
    await resetWorld(GWEN);
    await openWidget();
    await new Promise((r) => setTimeout(r, 400));
    const stored = await readPersisted();
    expect(stored.keys).toEqual([]);
  });

  it('@ADR-0021 sign-out empties it', async () => {
    const user = userEvent.setup();
    const app = await openWidget();
    await waitFor(async () => {
      expect((await readPersisted()).keys).toContain(ENTITY_KEY);
    });
    await user.click(await screen.findByRole('button', { name: 'Account menu ML' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Sign out' }));
    await waitFor(() => {
      expect(app.location.navigations.at(-1)).toEqual({ kind: 'assign', url: '/auth/login' });
    });
    await waitFor(async () => {
      expect(await idb.get(PERSIST_KEY)).toBeUndefined();
    });
    // Nothing writes it back afterwards.
    await new Promise((r) => setTimeout(r, 300));
    expect(await idb.get(PERSIST_KEY)).toBeUndefined();
  });
});

describe('reload with a persisted cache (plan journey 7)', () => {
  it('@ADR-0005 the hello resumes from the saved feed_seq with the restored topics, replays a change committed while closed, and the view shows it', async () => {
    const first = await openWidget();
    await waitFor(async () => {
      // Both, because the second page is to restore both: a save writes only what is loaded by then.
      const stored = await readPersisted();
      expect(stored.keys).toEqual(expect.arrayContaining([ENTITY_KEY, LIST_KEY]));
      expect(stored.feedSeq).toBe(184_200);
    });
    first.unmount();
    await waitFor(() => {
      expect(subIdsFor('entity:WG-1')).toEqual([]);
    });

    // Committed while the page was closed.
    updateWidget('WG-1', { title: 'Committed while closed' });
    hellos.length = 0;

    const second = await startApp();
    await vi.waitFor(() => {
      if (hellos.length === 0) throw new Error('no hello yet');
    });
    // Nothing observes the widget yet, but its topic is in the hello, with the resume point.
    expect(hellos[0]?.resume).toEqual({ feed_seq: 184_200 });
    expect(hellos[0]?.topics).toEqual(
      expect.arrayContaining(['user:me', 'entity:WG-1', 'collection:widgets']),
    );
    expect(hellos[0]?.client).toMatch(/^web\//);
    // The replayed change marks the restored copy stale; the old title is still what is cached.
    await waitFor(() => {
      expect(second.queryClient.getQueryState(['product', 'entity', 'WG-1'])?.isInvalidated).toBe(
        true,
      );
    });
    expect(second.queryClient.getQueryData(['product', 'entity', 'WG-1'])).toMatchObject({
      title: OLD,
    });

    // Opening the widget shows the new data.
    second.mount(<WidgetView wgRef="WG-1" />);
    await waitFor(() => {
      expect(title()).toHaveTextContent('Committed while closed');
    });
  });
});

describe('revocation (plan journey 8)', () => {
  async function revokedOpen() {
    const app = await openWidget();
    await waitFor(async () => {
      expect((await readPersisted()).keys).toEqual(expect.arrayContaining([ENTITY_KEY, LIST_KEY]));
    });
    return app;
  }

  /** An unrelated cache update makes persistence save again. */
  async function unrelatedUpdate(app: Awaited<ReturnType<typeof startApp>>) {
    app.queryClient.setQueryData(['product', 'aux', 'counters'], { total: 99, version: 1 });
    await new Promise((r) => setTimeout(r, 300));
  }

  it('@ADR-0005 resync acl_changed with the refetch failing: the widget leaves the view, the list and IndexedDB', async () => {
    const app = await revokedOpen();
    mockWidgets.failGet = 403;
    emitFrame({
      t: 'resync',
      reason: 'acl_changed',
      subs: [...subIdsFor('entity:WG-1'), ...subIdsFor('collection:widgets')],
    });
    await waitFor(() => {
      expect(title()).toHaveTextContent('No widget');
      expect(screen.queryByTestId('row-WG-1')).toBeNull();
    });
    await unrelatedUpdate(app);
    const stored = await readPersisted();
    expect(stored.keys).not.toContain(ENTITY_KEY);
    expect(stored.raw).not.toContain(OLD);
  });

  it('@ADR-0005 error forbidden on the entity subscription with the refetch failing: same', async () => {
    const app = await revokedOpen();
    mockWidgets.failGet = 403;
    const [sub] = subIdsFor('entity:WG-1');
    emitFrame({ t: 'error', code: 'forbidden', sub });
    await waitFor(() => {
      expect(title()).toHaveTextContent('No widget');
      expect(screen.queryByTestId('row-WG-1')).toBeNull();
    });
    await unrelatedUpdate(app);
    const stored = await readPersisted();
    expect(stored.keys).not.toContain(ENTITY_KEY);
    expect(stored.raw).not.toContain(OLD);
  });
});
