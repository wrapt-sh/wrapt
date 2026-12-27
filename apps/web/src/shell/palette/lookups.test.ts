import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createMockRefResolver } from '@/shell/mocks/resolver';
import { createMockSearchProvider } from '@/shell/mocks/search';
import type { RefResolver } from '@/shell/refs/types';
import type { SearchProvider, SearchResponse } from '@/shell/search/types';
import { fixtureUser } from '@/test/fixtures/services';
import { createLookups, type LookupsDeps } from './lookups';
import { ENTITY_DEBOUNCE_MS } from './providers/entities';

const user = fixtureUser('member');

function deps(over: Partial<LookupsDeps> = {}): LookupsDeps {
  return {
    refs: createMockRefResolver({ user }),
    search: createMockSearchProvider({ delayMs: 0, user }),
    recent: () => Promise.resolve([]),
    ...over,
  };
}

beforeEach(() => {
  localStorage.clear();
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe('entity search', () => {
  it('limits the search to the visible kinds', async () => {
    const search = vi.fn(() => Promise.resolve({ groups: [] }));
    const lookups = createLookups(deps({ search: { search }, kinds: () => ['task', 'note'] }));
    lookups.start();
    lookups.setQuery('pricing', false);
    await vi.advanceTimersByTimeAsync(ENTITY_DEBOUNCE_MS);
    expect(search).toHaveBeenCalledWith(
      'pricing',
      expect.objectContaining({ kinds: ['task', 'note'] }),
    );
  });

  it('searches with the kinds and project set by configure', async () => {
    const search = vi.fn<SearchProvider['search']>(() => Promise.resolve({ groups: [] }));
    const lookups = createLookups(deps({ search: { search } }));
    lookups.configure({ kinds: ['task'], project: 'halcyon' });
    lookups.start();
    lookups.setQuery('pricing', false);
    await vi.advanceTimersByTimeAsync(ENTITY_DEBOUNCE_MS);
    expect(search).toHaveBeenCalledWith(
      'pricing',
      expect.objectContaining({ kinds: ['task'], project: 'halcyon' }),
    );
  });

  it('waits for the debounce after the last keystroke, then searches once', async () => {
    const search = vi.fn<SearchProvider['search']>(() => Promise.resolve({ groups: [] }));
    const lookups = createLookups(deps({ search: { search } }));
    for (const q of ['pr', 'pri', 'pric']) {
      lookups.setQuery(q, false);
      await vi.advanceTimersByTimeAsync(40);
    }
    expect(search).not.toHaveBeenCalled();
    expect(lookups.getSnapshot().searching).toBe(true);
    await vi.advanceTimersByTimeAsync(ENTITY_DEBOUNCE_MS);
    expect(search).toHaveBeenCalledTimes(1);
    expect(search.mock.calls[0]?.[0]).toBe('pric');
    expect(search.mock.calls[0]?.[1]).toMatchObject({ limit: 5 });
    expect(lookups.getSnapshot().searching).toBe(false);
  });

  it('sends one search 200 ms after typing stops, not one per keystroke', async () => {
    const search = vi.fn<SearchProvider['search']>(() => Promise.resolve({ groups: [] }));
    const lookups = createLookups(deps({ search: { search } }));
    expect(ENTITY_DEBOUNCE_MS).toBe(200);
    for (const q of ['a', 'ab', 'abc']) {
      lookups.setQuery(q, false);
      await vi.advanceTimersByTimeAsync(50);
    }
    // 50 ms since the last keystroke; 199 ms is still inside the pause.
    await vi.advanceTimersByTimeAsync(149);
    expect(search).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(search).toHaveBeenCalledTimes(1);
    expect(search.mock.calls[0]?.[0]).toBe('abc');
  });

  it('sends no full-text request for one character', async () => {
    const search = vi.fn<SearchProvider['search']>(() => Promise.resolve({ groups: [] }));
    const lookups = createLookups(deps({ search: { search } }));
    lookups.setQuery('a', false);
    await vi.advanceTimersByTimeAsync(1000);
    expect(search).not.toHaveBeenCalled();
  });

  it('resolves an exact key at once, without the debounce', () => {
    const resolve = vi.fn<RefResolver['resolve']>(() => new Promise(() => undefined));
    const refs = { ...createMockRefResolver({ user }), resolve } as RefResolver;
    const search = vi.fn<SearchProvider['search']>(() => Promise.resolve({ groups: [] }));
    const lookups = createLookups(deps({ refs, search: { search } }));
    lookups.start();
    lookups.setQuery('T-12', false);
    expect(lookups.getSnapshot().exactRef).toBe('T-12');
    expect(resolve).toHaveBeenCalled();
    expect(search).not.toHaveBeenCalled();
  });

  it('aborts the previous request on every keystroke', async () => {
    const signals: AbortSignal[] = [];
    const search: SearchProvider = {
      search: (_q, options) => {
        if (options?.signal) signals.push(options.signal);
        return new Promise<SearchResponse>(() => undefined);
      },
    };
    const lookups = createLookups(deps({ search }));
    lookups.setQuery('pr', false);
    await vi.advanceTimersByTimeAsync(ENTITY_DEBOUNCE_MS);
    lookups.setQuery('pri', false);
    expect(signals[0]?.aborted).toBe(true);
    await vi.advanceTimersByTimeAsync(ENTITY_DEBOUNCE_MS);
    expect(signals).toHaveLength(2);
    expect(signals[1]?.aborted).toBe(false);
  });

  it('does not search for one character, after >, or inside a sub-page, and clears what it had', async () => {
    const search = vi.fn<SearchProvider['search']>(() =>
      Promise.resolve({ groups: [{ kind: 'task', total_estimate: 1, items: [] }] }),
    );
    const lookups = createLookups(deps({ search: { search } }));
    lookups.setQuery('p', false);
    lookups.setQuery('>pr', false);
    lookups.setQuery('pr', true);
    await vi.advanceTimersByTimeAsync(200);
    expect(search).not.toHaveBeenCalled();
    lookups.setQuery('pr', false);
    await vi.advanceTimersByTimeAsync(200);
    expect(lookups.getSnapshot().entities).not.toBeNull();
    lookups.setQuery('p', false);
    expect(lookups.getSnapshot().entities).toBeNull();
  });

  it('keeps the previous answer while a newer query is being searched', async () => {
    const answer: SearchResponse = { groups: [{ kind: 'task', total_estimate: 1, items: [] }] };
    const lookups = createLookups(deps({ search: { search: () => Promise.resolve(answer) } }));
    lookups.setQuery('pricing', false);
    await vi.advanceTimersByTimeAsync(ENTITY_DEBOUNCE_MS);
    const first = lookups.getSnapshot().entities;
    expect(first).not.toBeNull();
    lookups.setQuery('pricing page', false);
    expect(lookups.getSnapshot().entities).toBe(first);
    expect(lookups.getSnapshot().searching).toBe(true);
  });

  it('a search failure leaves the palette usable', async () => {
    const lookups = createLookups(
      deps({ search: { search: () => Promise.reject(new Error('503')) } }),
    );
    lookups.setQuery('pricing', false);
    await vi.advanceTimersByTimeAsync(ENTITY_DEBOUNCE_MS);
    expect(lookups.getSnapshot()).toMatchObject({ searching: false, searchFailed: true });
  });
});

describe('entity search failure', () => {
  it('a failed search drops the previous answer and a later success clears the failure', async () => {
    const answer: SearchResponse = { groups: [{ kind: 'task', total_estimate: 1, items: [] }] };
    let mode: 'ok' | 'fail' = 'ok';
    const search: SearchProvider = {
      search: () => (mode === 'ok' ? Promise.resolve(answer) : Promise.reject(new Error('503'))),
    };
    const lookups = createLookups(deps({ search }));
    lookups.setQuery('abc', false);
    await vi.advanceTimersByTimeAsync(ENTITY_DEBOUNCE_MS);
    expect(lookups.getSnapshot()).toMatchObject({ entities: answer, searchFailed: false });

    mode = 'fail';
    lookups.setQuery('abcd', false);
    expect(lookups.getSnapshot().entities).toBe(answer); // kept while the newer search is pending
    await vi.advanceTimersByTimeAsync(ENTITY_DEBOUNCE_MS);
    expect(lookups.getSnapshot()).toMatchObject({
      entities: null,
      searching: false,
      searchFailed: true,
    });

    mode = 'ok';
    lookups.setQuery('abcde', false);
    await vi.advanceTimersByTimeAsync(ENTITY_DEBOUNCE_MS);
    expect(lookups.getSnapshot()).toMatchObject({ entities: answer, searchFailed: false });
  });
});

describe('exact ref', () => {
  it('shows the ref at once (pending) and the resolved row when it answers', async () => {
    const refs: RefResolver = {
      resolve: (ref) =>
        Promise.resolve({
          ref,
          canonical_ref: ref,
          id: null,
          module: 'ab',
          entity_type: 'experiment',
          title: 'Pricing page test',
          chip_state: null,
          state: 'active',
          url: null,
        }),
    };
    const lookups = createLookups(deps({ refs }));
    lookups.setQuery('ab-14', false);
    expect(lookups.getSnapshot()).toMatchObject({ exactRef: 'AB-14', exact: null });
    await vi.advanceTimersByTimeAsync(0);
    expect(lookups.getSnapshot().exact?.ref).toBe('AB-14');
  });

  const taskRow = (ref: string) => ({
    ref,
    canonical_ref: ref,
    id: null,
    module: 'tasks',
    entity_type: 'task',
    title: `Title ${ref}`,
    chip_state: null,
    state: 'active' as const,
    url: null,
  });

  it('looks a cancelled exact ref up again after stop and start (StrictMode remount)', async () => {
    const signals: AbortSignal[] = [];
    const resolve = vi.fn<RefResolver['resolve']>((ref, options) => {
      if (options?.signal) signals.push(options.signal);
      return Promise.resolve(taskRow(ref));
    });
    const lookups = createLookups(deps({ refs: { resolve } }));
    lookups.start();
    lookups.setQuery('T-205', false);
    lookups.stop();
    lookups.start();
    lookups.setQuery('T-205', false);
    await vi.advanceTimersByTimeAsync(0);
    expect(resolve).toHaveBeenCalledTimes(2);
    expect(signals[0]?.aborted).toBe(true);
    expect(signals[1]?.aborted).toBe(false);
    expect(lookups.getSnapshot().exact?.ref).toBe('T-205');
    expect(lookups.getSnapshot().exactFailed).toBe(false);
  });

  it('does not look an answered exact ref up again after stop and start', async () => {
    const resolve = vi.fn<RefResolver['resolve']>((ref) => Promise.resolve(taskRow(ref)));
    const lookups = createLookups(deps({ refs: { resolve } }));
    lookups.start();
    lookups.setQuery('T-205', false);
    await vi.advanceTimersByTimeAsync(0);
    lookups.stop();
    lookups.start();
    lookups.setQuery('T-205', false);
    await vi.advanceTimersByTimeAsync(0);
    expect(resolve).toHaveBeenCalledTimes(1);
    expect(lookups.getSnapshot().exact?.ref).toBe('T-205');
  });

  it('applies only the latest of two lookups that complete in reverse order', async () => {
    const finish = new Map<string, () => void>();
    const refs: RefResolver = {
      resolve: (ref) =>
        new Promise((resolve) => {
          finish.set(ref, () => {
            resolve({
              ref,
              canonical_ref: ref,
              id: null,
              module: 'tasks',
              entity_type: 'task',
              title: `Title ${ref}`,
              chip_state: null,
              state: 'active',
              url: null,
            });
          });
        }),
    };
    const lookups = createLookups(deps({ refs }));
    lookups.setQuery('T-1', false);
    lookups.setQuery('T-2', false);
    finish.get('T-2')?.();
    await vi.advanceTimersByTimeAsync(0);
    finish.get('T-1')?.();
    await vi.advanceTimersByTimeAsync(0);
    expect(lookups.getSnapshot()).toMatchObject({ exactRef: 'T-2' });
    expect(lookups.getSnapshot().exact?.title).toBe('Title T-2');
  });

  it('a rejected resolver settles as a recorded failure, and a repeat of the ref retries', async () => {
    let fail = true;
    const refs: RefResolver = {
      resolve: (ref) =>
        fail
          ? Promise.reject(new Error('503'))
          : Promise.resolve({
              ref,
              canonical_ref: ref,
              id: null,
              module: 'tasks',
              entity_type: 'task',
              title: 'Title',
              chip_state: null,
              state: 'active',
              url: null,
            }),
    };
    const lookups = createLookups(deps({ refs }));
    lookups.setQuery('T-205', false);
    await vi.advanceTimersByTimeAsync(0);
    expect(lookups.getSnapshot()).toMatchObject({
      exactRef: 'T-205',
      exact: null,
      exactFailed: true,
    });
    fail = false;
    lookups.retryExact();
    expect(lookups.getSnapshot().exactFailed).toBe(false);
    await vi.advanceTimersByTimeAsync(0);
    expect(lookups.getSnapshot()).toMatchObject({ exactFailed: false });
    expect(lookups.getSnapshot().exact?.ref).toBe('T-205');
  });

  it('a stale failure does not mark a newer ref as failed', async () => {
    const rejects = new Map<string, () => void>();
    const refs: RefResolver = {
      resolve: (ref) =>
        new Promise((_, reject) => {
          rejects.set(ref, () => {
            reject(new Error('503'));
          });
        }),
    };
    const lookups = createLookups(deps({ refs }));
    lookups.setQuery('T-1', false);
    lookups.setQuery('T-2', false);
    rejects.get('T-1')?.();
    await vi.advanceTimersByTimeAsync(0);
    expect(lookups.getSnapshot()).toMatchObject({ exactRef: 'T-2', exactFailed: false });
  });

  it('is cleared when the query stops being a ref, and not used after > or in a sub-page', async () => {
    const lookups = createLookups(deps());
    lookups.setQuery('T-205', false);
    await vi.advanceTimersByTimeAsync(0);
    lookups.setQuery('T-205 pricing', false);
    expect(lookups.getSnapshot()).toMatchObject({ exactRef: null, exact: null });
    lookups.setQuery('>T-205', false);
    expect(lookups.getSnapshot().exactRef).toBeNull();
    lookups.setQuery('T-205', true);
    expect(lookups.getSnapshot().exactRef).toBeNull();
  });
});

describe('recent', () => {
  it('re-resolves on load and notifies subscribers; stop ends everything', async () => {
    const recent = () => Promise.resolve(['T-205']);
    const refs: RefResolver = {
      resolve: (ref) =>
        Promise.resolve({
          ref,
          canonical_ref: ref,
          id: null,
          module: 'tasks',
          entity_type: 'task',
          title: 'Title',
          chip_state: null,
          state: 'active',
          url: null,
        }),
    };
    const lookups = createLookups(deps({ recent, refs }));
    const listener = vi.fn();
    lookups.subscribe(listener);
    lookups.loadRecent();
    await vi.advanceTimersByTimeAsync(0);
    expect(lookups.getSnapshot().recent.map((r) => r.ref)).toEqual(['T-205']);
    expect(listener).toHaveBeenCalled();
    lookups.stop();
    lookups.setQuery('T-1', false);
    await vi.advanceTimersByTimeAsync(200);
    expect(lookups.getSnapshot().exactRef).toBeNull();
  });

  it('shows a fast recent at once while a slow one is still pending', async () => {
    const recent = () => Promise.resolve(['T-226', 'T-205']);
    const answer = (ref: string) => ({
      ref,
      canonical_ref: ref,
      id: null,
      module: 'tasks',
      entity_type: 'task',
      title: `Title ${ref}`,
      chip_state: null,
      state: 'active' as const,
      url: null,
    });
    let finishSlow: () => void = () => undefined;
    const refs: RefResolver = {
      resolve: (ref) =>
        ref === 'T-226'
          ? Promise.resolve(answer(ref))
          : new Promise((resolve) => {
              finishSlow = () => {
                resolve(answer(ref));
              };
            }),
    };
    const lookups = createLookups(deps({ recent, refs }));
    lookups.loadRecent();
    await vi.advanceTimersByTimeAsync(0);
    expect(lookups.getSnapshot().recent.map((r) => r.ref)).toEqual(['T-226']);
    finishSlow();
    await vi.advanceTimersByTimeAsync(0);
    // Back in recency order once the slow one lands (newest first: T-226, then T-205).
    expect(lookups.getSnapshot().recent.map((r) => r.ref)).toEqual(['T-226', 'T-205']);
  });

  it('ignores progress of an earlier load after a newer one started', async () => {
    const recent = () => Promise.resolve(['T-205']);
    let finishFirst: () => void = () => undefined;
    let calls = 0;
    const refs: RefResolver = {
      resolve: (ref) => {
        calls += 1;
        const row = {
          ref,
          canonical_ref: ref,
          id: null,
          module: 'tasks',
          entity_type: 'task',
          title: calls === 1 ? 'old' : 'new',
          chip_state: null,
          state: 'active' as const,
          url: null,
        };
        return calls === 1
          ? new Promise((resolve) => {
              finishFirst = () => {
                resolve(row);
              };
            })
          : Promise.resolve(row);
      },
    };
    const lookups = createLookups(deps({ recent, refs }));
    lookups.loadRecent();
    lookups.loadRecent();
    await vi.advanceTimersByTimeAsync(0);
    finishFirst();
    await vi.advanceTimersByTimeAsync(0);
    expect(lookups.getSnapshot().recent.map((r) => r.title)).toEqual(['new']);
  });
});
