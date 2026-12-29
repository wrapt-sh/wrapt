import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects } from '@/shell/projects/store';
import type { RefResolver, ResolvedRef } from '@/shell/refs/types';
import { fixtureModules, fixtureModulesCrmFlagged } from '@/test/fixtures/modules';
import { createFixtureServices, type FixtureServicesOptions } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

/** The rendered fixture destination: route id, params, search, hash. */
function destination() {
  return {
    route: screen.getByTestId('fixture-route').textContent,
    params: JSON.parse(screen.getByTestId('fixture-params').textContent) as Record<string, string>,
    search: JSON.parse(screen.getByTestId('fixture-search').textContent) as Record<string, unknown>,
    hash: screen.getByTestId('fixture-hash').textContent,
  };
}

async function visit(url: string, options: FixtureServicesOptions = {}) {
  const services = createFixtureServices({ role: 'admin', ...options });
  const app = await renderApp(url, { services });
  return { ...app, services };
}

const PREFIXES: [ref: string, route: string, params: Record<string, string>][] = [
  ['T-205', '/tasks/$ref', { ref: 'T-205' }],
  ['N-4', '/notes/$ref', { ref: 'N-4' }],
  ['M-41', '/meetings/$ref', { ref: 'M-41' }],
  ['TH-1', '/threads/$ref', { ref: 'TH-1' }],
  ['L-3', '/loops/$ref', { ref: 'L-3' }],
  ['L-3/run-42', '/loops/$ref/runs/$run', { ref: 'L-3', run: '42' }],
  ['AB-14', '/ab/$ref', { ref: 'AB-14' }],
  ['FF-2', '/ab/flags/$ref', { ref: 'FF-2' }],
  ['C-41', '/crm/companies/$ref', { ref: 'C-41' }],
  ['P-3', '/crm/people/$ref', { ref: 'P-3' }],
  ['D-9', '/crm/deals/$ref', { ref: 'D-9' }],
  ['MET-5', '/product/metrics/$ref', { ref: 'MET-5' }],
];

describe('/r/ resolver journeys', () => {
  it.each(PREFIXES)(
    '@SHL-FR-24 /r/%s renders its destination and replaces the history entry',
    async (ref, route, params) => {
      // From inside the app: Home, then a link-style navigation to /r/<ref>.
      const { router } = await visit('/');
      expect(router.history.length).toBe(1);
      await router.navigate({ to: '/r/$', params: { _splat: ref } });
      await screen.findByTestId('fixture-destination');
      expect(destination()).toMatchObject({ route, params, hash: '' });
      expect(router.state.location.pathname).not.toMatch(/^\/r\//);
      // One entry for Home and one for the destination: the /r/ entry was replaced, not kept.
      expect(router.history.length).toBe(2);
    },
  );

  it('@SHL-FR-24 a deep link to /r/<ref> redirects without growing the history', async () => {
    const { router } = await visit('/r/T-205');
    await screen.findByTestId('fixture-destination');
    expect(destination().route).toBe('/tasks/$ref');
    expect(router.history.length).toBe(1);
  });

  it('@SHL-FR-110 /r/L-3%2Frun-42 equals /r/L-3/run-42', async () => {
    await visit('/r/L-3/run-42');
    await screen.findByTestId('fixture-destination');
    const plain = destination();
    document.body.replaceChildren();
    expect(plain).toMatchObject({
      route: '/loops/$ref/runs/$run',
      params: { ref: 'L-3', run: '42' },
    });
    const encoded = await visit('/r/L-3%2Frun-42');
    await waitFor(() => {
      expect(encoded.router.state.matches.at(-1)?.routeId).toBe('/loops/$ref/runs/$run');
    });
    expect(encoded.router.state.matches.at(-1)?.params).toEqual(plain.params);
  });

  it('@SHL-FR-24 carries a time anchor and ?t= to the module route', async () => {
    await visit('/r/M-41@12:34');
    await screen.findByTestId('fixture-destination');
    expect(destination().search).toEqual({ t: 754 });
  });

  it('@SHL-FR-24 /r/M-41?t=90 passes t through', async () => {
    await visit('/r/M-41?t=90');
    await screen.findByTestId('fixture-destination');
    expect(destination()).toMatchObject({ route: '/meetings/$ref', search: { t: 90 } });
  });

  it('@SHL-FR-24 /r/M-41#u-311 keeps the hash', async () => {
    const { router } = await visit('/r/M-41#u-311');
    await screen.findByTestId('fixture-destination');
    expect(destination().hash).toMatch(/^#?u-311$/);
    expect(router.state.location.hash).toMatch(/^#?u-311$/);
  });

  it('@SHL-FR-24 /r/M-41%23u-311 (encoded) puts the fragment in the hash too', async () => {
    await visit('/r/M-41%23u-311');
    await screen.findByTestId('fixture-destination');
    expect(destination().hash).toMatch(/^#?u-311$/);
  });

  it('@SHL-FR-24 /r/PC-88 goes to the review inbox with the item', async () => {
    const { router } = await visit('/r/PC-88');
    await screen.findByRole('heading', { level: 1, name: 'Inbox' });
    expect(router.state.location.pathname).toBe('/inbox/review');
    expect(router.state.location.search).toEqual({ item: 'PC-88' });
  });

  it('@SHL-FR-24 an alias lands on the survivor with its anchor (OLD-41@12:34 -> M-41, t=754)', async () => {
    const { router } = await visit('/r/OLD-41@12:34');
    await screen.findByTestId('fixture-destination');
    expect(destination()).toMatchObject({
      route: '/meetings/$ref',
      params: { ref: 'M-41' },
      search: { t: 754 },
    });
    expect(router.history.length).toBe(1);
  });

  it('@SHL-FR-24 a merged ref lands on the survivor', async () => {
    const base = createFixtureServices({ role: 'admin' });
    const refs: RefResolver = {
      resolve: (ref, options) =>
        ref === 'ZZ-12'
          ? Promise.resolve({
              ...unavailable(ref),
              state: 'merged' as const,
              canonical_ref: 'M-7',
            })
          : base.refs.resolve(ref, options),
    };
    await renderApp('/r/zz-12', { services: { ...base, refs } });
    await screen.findByTestId('fixture-destination');
    expect(destination()).toMatchObject({ route: '/meetings/$ref', params: { ref: 'M-7' } });
  });

  it('@SHL-FR-24 the mock merge C-912 -> C-7 is followed to its url', async () => {
    const { router } = await visit('/r/C-912');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/crm/companies/C-7');
    });
  });

  it('@SHL-FR-24 /r/stripe:acme:cus_123 goes through the resolver', async () => {
    const base = createFixtureServices({ role: 'admin' });
    const resolve = vi.fn(base.refs.resolve);
    const router = (
      await renderApp('/r/stripe:acme:cus_123', { services: { ...base, refs: { resolve } } })
    ).router;
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/revenue/customers/cus_123');
    });
    expect(resolve).toHaveBeenCalledWith('stripe:acme:cus_123', expect.anything());
    expect(router.history.length).toBe(1);
  });

  it.each(['/r/ZZ-1', '/r/%%%', '/r/', '/r', '/r/nope', '/r/T-1%2525', '/r/ZZ-1%', '/r/%E0%A4%A'])(
    '@SHL-FR-21 %s shows "Not found"',
    async (url) => {
      const { container } = await visit(url);
      expect(
        await screen.findByRole('heading', { level: 2, name: 'Not found' }),
      ).toBeInTheDocument();
      expect(container.querySelector('[data-testid="fixture-destination"]')).toBeNull();
    },
  );

  it('@SHL-FR-21 @SHL-FR-24 a guest sees "Not found" for /r/C-41, the same as for a nonexistent C-99999', async () => {
    await visit('/r/C-41', { role: 'guest' });
    const real = await screen.findByRole('heading', { name: 'Not found' });
    const realText = real.closest('section')?.textContent;
    document.body.replaceChildren();
    await visit('/r/C-99999', { role: 'guest' });
    const missing = await screen.findByRole('heading', { name: 'Not found' });
    expect(missing.closest('section')?.textContent).toBe(realText);
    expect(screen.queryByText(/no access/)).toBeNull();
  });

  it('@SHL-FR-21 a member, with CRM behind a feature flag that is off, sees "C-41 · no access" and no title', async () => {
    await visit('/r/C-41', { role: 'member', modules: fixtureModulesCrmFlagged });
    expect(await screen.findByRole('heading', { name: 'C-41 · no access' })).toBeInTheDocument();
    expect(screen.getByText('CRM · company')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Request access' })).toBeDisabled();
    expect(screen.queryByText('Kestrel Robotics')).toBeNull();
  });

  it('@SHL-FR-21 a deleted ref shows "T-12 · deleted" with a disabled Restore', async () => {
    const noTasks = fixtureModules.filter((m) => m.id !== 'tasks');
    await visit('/r/T-12', { role: 'admin', modules: noTasks });
    expect(await screen.findByRole('heading', { name: 'T-12 · deleted' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Restore' })).toBeDisabled();
  });

  it.each(['T-300', 'T-301', 'T-302', 'T-303', 'T-304'])(
    '@SHL-FR-24 never leaves the origin: %s shows its state and stays on /r/',
    async (ref) => {
      const noTasks = fixtureModules.filter((m) => m.id !== 'tasks');
      const before = window.location.href;
      const { router } = await visit(`/r/${ref}`, { modules: noTasks });
      expect(await screen.findByRole('heading', { name: /unsafe url/ })).toBeInTheDocument();
      expect(router.state.location.pathname).toBe(`/r/${ref}`);
      expect(window.location.href).toBe(before);
    },
  );

  it('@SHL-FR-24 the fragment of a resolver url survives an empty location hash', async () => {
    const noTasks = fixtureModules.filter((m) => m.id !== 'tasks');
    const { router } = await visit('/r/T-305', { modules: noTasks });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-305');
    });
    expect(router.state.location.hash).toBe('comments');
  });

  it('@SHL-FR-24 a fragment asked for on the url wins over the resolver url fragment', async () => {
    const noTasks = fixtureModules.filter((m) => m.id !== 'tasks');
    const { router } = await visit('/r/T-305#u-311', { modules: noTasks });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-305');
    });
    expect(router.state.location.hash).toBe('u-311');
  });

  it('@SHL-FR-24 a merge cycle (C-90 <-> C-91) ends in "Not found"', async () => {
    await visit('/r/C-90', { modules: fixtureModulesCrmFlagged });
    expect(await screen.findByRole('heading', { name: 'Not found' })).toBeInTheDocument();
  });

  it('@SHL-FR-21 a resolver failure shows Retry, and Retry asks again', async () => {
    // The router logs the thrown error; the failure is intended, so keep it out of the run's output.
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    try {
      let fail = true;
      const { router } = await visit('/r/stripe:acme:cus_123', {
        failResolve: () => (fail ? new Error('The service is down.') : undefined),
      });
      expect(await screen.findByText('The service is down.')).toBeInTheDocument();
      expect(warned).toHaveBeenCalledWith(expect.stringContaining('Error in route match'));
      fail = false;
      await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/revenue/customers/cus_123');
      });
    } finally {
      warned.mockRestore();
    }
  });
});

describe('/r/ of a person or an organization: the server says who draws it', () => {
  afterEach(() => {
    resetProjects();
  });

  /** A contact the CRM does not open for this reader: the server names the panel's address. */
  const contact = (ref: string, over: Partial<ResolvedRef> = {}): ResolvedRef => ({
    ref,
    canonical_ref: ref,
    id: ref,
    module: 'directory',
    entity_type: 'person',
    title: 'Maya Okafor',
    chip_state: null,
    state: 'active',
    url: `/?peek=${ref}`,
    ...over,
  });

  async function visitContact(url: string, resolve: RefResolver['resolve']) {
    const services = { ...createFixtureServices({ role: 'admin' }), refs: { resolve } };
    return renderApp(url, { services });
  }

  function boot(slugs: string[]) {
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: slugs.map((slug, i) => ({
        id: `019a0000-0000-7000-8000-00000000000${String(i + 1)}`,
        slug,
        name: slug,
        role: 'member' as const,
        modules: [],
      })),
    });
  }
  const HALCYON = { id: '019a0000-0000-7000-8000-000000000002', slug: 'halcyon', name: 'Halcyon' };

  it('asks the server also while projects are off, and opens the panel over Home', async () => {
    const resolve = vi.fn((ref: string) => Promise.resolve(contact(ref)));
    const { router } = await visitContact('/r/P-214', resolve);
    expect(resolve).toHaveBeenCalledWith('P-214', expect.anything());
    expect(router.state.location.pathname).toBe('/');
    expect(router.state.location.search).toEqual({ peek: 'P-214' });
    expect(router.history.length).toBe(1);
  });

  it('opens the page of the CRM where the CRM opens the contact', async () => {
    const { router } = await visitContact('/r/P-3', (ref) =>
      Promise.resolve(contact(ref, { url: `/crm/people/${ref}` })),
    );
    expect(router.state.location.pathname).toBe('/crm/people/P-3');
    expect(router.state.location.search).toEqual({});
  });

  it('opens the panel when a setting hides the CRM, whatever the address says', async () => {
    const { router } = await visit('/r/C-912', { modules: fixtureModulesCrmFlagged });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/');
    });
    expect(router.state.location.search).toEqual({ peek: 'C-7' });
  });

  it('goes to the project of the contact', async () => {
    boot(['default', 'halcyon']);
    const { router } = await visitContact('/r/P-214', (ref) =>
      Promise.resolve(contact(ref, { project: HALCYON })),
    );
    expect(router.state.location.publicHref).toBe('/halcyon?peek=P-214');
  });

  it('without a project in the answer the panel still opens, not the page of the CRM', async () => {
    boot(['default']);
    const { router } = await visitContact('/r/P-214', (ref) => Promise.resolve(contact(ref)));
    expect(router.state.location.pathname).toBe('/');
    expect(router.state.location.search).toEqual({ peek: 'P-214' });
  });

  it('is no access, with no name, in a project the person cannot see', async () => {
    boot(['default']);
    const { router, container } = await visitContact('/r/P-214', (ref) =>
      Promise.resolve(
        contact(ref, { state: 'restricted', title: null, url: null, project: HALCYON }),
      ),
    );
    expect(await screen.findByText('You don’t have access to this project')).toBeInTheDocument();
    expect(router.state.location.pathname).toBe('/r/P-214');
    expect(container).not.toHaveTextContent('Maya Okafor');
  });

  it('a merged contact leads to the one that survived', async () => {
    const { router } = await visitContact('/r/P-219', (ref) =>
      Promise.resolve(
        ref === 'P-219'
          ? contact(ref, { state: 'merged', canonical_ref: 'P-214', title: null, url: null })
          : contact(ref),
      ),
    );
    expect(router.state.location.search).toEqual({ peek: 'P-214' });
  });

  it('keeps the time and the fragment that were asked for', async () => {
    const { router } = await visitContact('/r/P-214?t=90#emails', (ref) =>
      Promise.resolve(contact(ref)),
    );
    expect(router.state.location.search).toEqual({ peek: 'P-214', t: 90 });
    expect(router.state.location.hash).toBe('emails');
  });
});

describe('/r/ on the real route tree (the app as shipped)', { timeout: 30_000 }, () => {
  it('@SHL-FR-24 an unregistered prefix reaches the resolver on /r/ZZ-205', async () => {
    const { createDefaultShellServices } = await import('@/shell/services');
    const shell = createDefaultShellServices();
    expect(shell.registry.refSpecFor('ZZ')).toBeUndefined();
    const resolve = vi.fn(shell.refs.resolve);
    const { router } = await renderApp('/r/ZZ-205', {
      routeTree: 'real',
      services: { ...shell, refs: { resolve } },
    });
    expect(
      await screen.findByRole('heading', { name: 'Not found' }, { timeout: 15_000 }),
    ).toBeInTheDocument();
    expect(router.state.location.pathname).toBe('/r/ZZ-205');
    expect(resolve).toHaveBeenCalledWith('ZZ-205', expect.anything());
  });

  it('@SHL-FR-24 /r/T-205 reaches /tasks/T-205 through the registered T ref spec', async () => {
    const { createDefaultShellServices } = await import('@/shell/services');
    const shell = createDefaultShellServices();
    expect(shell.registry.refSpecFor('T')).toBeDefined();
    expect(shell.registry.routeForRef('T-205')).toEqual({
      to: '/tasks/$key',
      params: { key: 'T-205' },
    });
    const resolve = vi.fn(shell.refs.resolve);
    const { router } = await renderApp('/r/T-205', {
      routeTree: 'real',
      services: { ...shell, refs: { resolve } },
    });
    await waitFor(
      () => {
        expect(router.state.location.pathname).toBe('/tasks/T-205');
      },
      { timeout: 15_000 },
    );
    expect(router.state.matches.at(-1)?.routeId).toBe('/tasks/$key');
    expect(router.state.matches.at(-1)?.params).toMatchObject({ key: 'T-205' });
    expect(router.history.length).toBe(1);
    expect(resolve).not.toHaveBeenCalled();
  });
});

function unavailable(ref: string) {
  return {
    ref,
    canonical_ref: ref,
    id: null,
    module: null,
    entity_type: null,
    title: null,
    chip_state: null,
    state: 'unavailable' as const,
    url: null,
  };
}
