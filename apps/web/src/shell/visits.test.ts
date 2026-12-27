/**
 * Recording visits (plan home-launchpad E8, HL1): the shell records an entity open in two places,
 * the router (a page whose location is a registered `RefSpec.route`) and the peek host, so no
 * module has to remember to. A repeat of the same ref within five minutes is not sent again, and
 * a guest records nothing.
 */
import { parseRef } from '@wrapt/api-client/refs';
import { act, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createStubApi } from '@/data/api';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { createDefaultShellServices, type ShellServices } from './services';
import type { AnyRefSpec, RefRoute } from './sdk/manifest';
import { createVisitMatcher, VISIT_REPEAT_MS } from './visits';

type RecordVisit = ShellServices['api']['recordVisit'];

function spyApi() {
  const recordVisit = vi.fn<RecordVisit>(() => Promise.resolve());
  return { recordVisit, api: createStubApi({ recordVisit }) };
}

/** The refs `recordVisit` was called with, in order. */
const recorded = (spy: ReturnType<typeof spyApi>['recordVisit']) => spy.mock.calls.map((c) => c[0]);

/** A sample ref of a spec: a plain key, and one per child kind the spec names. */
function samples(spec: AnyRefSpec): string[] {
  return [
    `${spec.prefix}-7`,
    ...Object.keys(spec.childCollections ?? {}).map((kind) => `${spec.prefix}-7/${kind}-3`),
  ];
}

function routeOf(spec: AnyRefSpec, ref: string): RefRoute {
  const parsed = parseRef(ref);
  if (!parsed.ok || parsed.value.type !== 'key') throw new Error(`not a key ref: ${ref}`);
  return spec.route(ref, parsed.value);
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe('the router records a visit', () => {
  it('for every registered RefSpec, navigating to route(sampleRef) records exactly that ref once', async () => {
    const { recordVisit, api } = spyApi();
    const services = { ...createDefaultShellServices(), api };
    const specs = services.registry.refSpecs();
    // Every module of the app and the shell's own `PC`: a new module is covered by construction.
    expect(specs.map((s) => s.prefix)).toEqual(
      expect.arrayContaining(['PC', 'T', 'N', 'M', 'TH', 'L', 'C', 'P', 'D', 'AB', 'B', 'MC']),
    );
    const { router } = await renderApp('/', { services, routeTree: 'test' });
    expect(recordVisit).not.toHaveBeenCalled();
    for (const spec of specs) {
      for (const ref of samples(spec)) {
        recordVisit.mockClear();
        const target = routeOf(spec, ref);
        await act(() =>
          router.navigate({
            to: target.to,
            params: target.params ?? {},
            search: target.search ?? {},
          } as never),
        );
        await waitFor(() => {
          expect(recorded(recordVisit), `${spec.prefix}: ${ref} at ${target.to}`).toEqual([ref]);
        });
        // A page that is no entity in between, so the next sample is a new location.
        await act(() => router.navigate({ to: '/' }));
      }
    }
  });

  it('a page that is no entity records nothing', async () => {
    const { recordVisit, api } = spyApi();
    const { router } = await renderApp('/tasks', {
      services: createFixtureServices({ role: 'member', api }),
    });
    await act(() => router.navigate({ to: '/inbox' }));
    await act(() => router.navigate({ to: '/search' }));
    await new Promise((r) => setTimeout(r, 20));
    expect(recordVisit).not.toHaveBeenCalled();
  });

  it('a repeat of the same ref within 5 minutes records none; after that it records again', async () => {
    let now = Date.parse('2026-12-10T09:00:00Z');
    vi.spyOn(Date, 'now').mockImplementation(() => now);
    const { recordVisit, api } = spyApi();
    const { router } = await renderApp('/tasks/T-205', {
      services: createFixtureServices({ role: 'member', api }),
    });
    await waitFor(() => {
      expect(recorded(recordVisit)).toEqual(['T-205']);
    });
    await act(() => router.navigate({ to: '/tasks' }));
    now += VISIT_REPEAT_MS - 1000;
    await act(() => router.navigate({ to: '/tasks/$ref', params: { ref: 'T-205' } } as never));
    await act(() => router.navigate({ to: '/tasks/$ref', params: { ref: 'T-226' } } as never));
    await waitFor(() => {
      expect(recorded(recordVisit)).toEqual(['T-205', 'T-226']);
    });
    now += 2000;
    await act(() => router.navigate({ to: '/tasks/$ref', params: { ref: 'T-205' } } as never));
    await waitFor(() => {
      expect(recorded(recordVisit)).toEqual(['T-205', 'T-226', 'T-205']);
    });
  });

  it('a guest records none', async () => {
    const { recordVisit, api } = spyApi();
    const { router } = await renderApp('/tasks/T-205', {
      services: createFixtureServices({ role: 'guest', api }),
    });
    await act(() => router.navigate({ to: '/tasks', search: { peek: 'T-226' } } as never));
    await new Promise((r) => setTimeout(r, 50));
    expect(recordVisit).not.toHaveBeenCalled();
  });
});

describe('the peek host records a visit', () => {
  it('opening a peek records one', async () => {
    const { recordVisit, api } = spyApi();
    await renderApp('/tasks?peek=T-205', {
      services: createFixtureServices({ role: 'admin', api }),
    });
    await waitFor(() => {
      expect(recorded(recordVisit)).toEqual(['T-205']);
    });
    await new Promise((r) => setTimeout(r, 20));
    expect(recordVisit).toHaveBeenCalledTimes(1);
  });

  it('a ref whose kind has no Peek records nothing from the peek host', async () => {
    const { recordVisit, api } = spyApi();
    // The fixture modules give a Peek to Tasks only.
    await renderApp('/tasks?peek=N-1', {
      services: createFixtureServices({ role: 'admin', api }),
    });
    await new Promise((r) => setTimeout(r, 50));
    expect(recordVisit).not.toHaveBeenCalled();
  });
});

describe('createVisitMatcher', () => {
  const services = createDefaultShellServices();
  const match = createVisitMatcher(services.registry);

  it('maps a location back to the canonical ref of its spec', () => {
    expect(match([{ fullPath: '/tasks/$key', params: { key: 'T-205' }, search: {} }])).toBe(
      'T-205',
    );
    expect(
      match([{ fullPath: '/loops/$key/runs/$run', params: { key: 'L-3', run: '42' }, search: {} }]),
    ).toBe('L-3/run-42');
    expect(
      match([{ fullPath: '/inbox/$tab', params: { tab: 'review' }, search: { item: 'PC-88' } }]),
    ).toBe('PC-88');
  });

  it('takes the deepest match that is an entity', () => {
    expect(
      match([
        { fullPath: '/', params: {}, search: {} },
        { fullPath: '/loops/$key', params: { key: 'L-3', run: '42' }, search: {} },
        { fullPath: '/loops/$key/runs/$run', params: { key: 'L-3', run: '42' }, search: {} },
      ]),
    ).toBe('L-3/run-42');
  });

  it('finds no ref for other pages, other tabs, a wrong prefix or a malformed key', () => {
    expect(match([{ fullPath: '/tasks', params: {}, search: {} }])).toBeUndefined();
    expect(
      match([{ fullPath: '/inbox/$tab', params: { tab: 'mentions' }, search: { item: 'PC-88' } }]),
    ).toBeUndefined();
    expect(match([{ fullPath: '/inbox/$tab', params: { tab: 'review' }, search: {} }])).toBe(
      undefined,
    );
    expect(match([{ fullPath: '/tasks/$key', params: { key: 'N-4' }, search: {} }])).toBe(
      undefined,
    );
    expect(match([{ fullPath: '/tasks/$key', params: { key: 'new' }, search: {} }])).toBe(
      undefined,
    );
  });
});
