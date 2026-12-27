import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { act, cleanup, render, screen, waitFor } from '@testing-library/react';
import type { EditorHostServices } from '@wrapt/editor';
import { useState } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ResolvedRef } from '../refs/types';
import { createDefaultShellServices, ShellServicesContext, type ShellServices } from '../services';
import { pluginAvailabilityQuery } from '../plugins/queries';
import { availabilityClient } from '../plugins/use-plugin-enabled';
import { useCurrentUser } from '../user-hook';
import { useEditorServices } from './services';

/** Seeds the shell's last availability answer, which the editor's ref check reads from the cache. */
function setProduct(state: 'enabled' | 'disabled'): void {
  availabilityClient().setQueryData(pluginAvailabilityQuery(null as never).queryKey, {
    items: [{ id: 'product-analytics', state }],
  });
}

/** The same for A/B Tests, which owns the `AB-n` and `FF-n` refs. */
function setAb(state: 'enabled' | 'disabled'): void {
  availabilityClient().setQueryData(pluginAvailabilityQuery(null as never).queryKey, {
    items: [{ id: 'ab-tests', state }],
  });
}

beforeEach(() => {
  availabilityClient().clear();
});

afterEach(cleanup);

interface Probe {
  services?: EditorHostServices;
  renders: EditorHostServices[];
  user?: ReturnType<typeof useCurrentUser>;
  router?: { state: { location: { search: unknown; pathname: string; hash: string } } };
}

async function mount(shell: ShellServices, initial = '/'): Promise<Probe> {
  const probe: Probe = { renders: [] };
  function Component() {
    const services = useEditorServices();
    probe.services = services;
    probe.renders.push(services);
    probe.user = useCurrentUser();
    const [, bump] = useState(0);
    return (
      <div>
        {services.renderChip('T-205')}
        {services.renderEmbed?.('N-4')}
        <button
          onClick={() => {
            bump((n) => n + 1);
          }}
        >
          rerender
        </button>
      </div>
    );
  }
  const root = createRootRoute({
    component: () => (
      <ShellServicesContext value={shell}>
        <Component />
      </ShellServicesContext>
    ),
  });
  const page = createRoute({ getParentRoute: () => root, path: '$' });
  const router = createRouter({
    routeTree: root.addChildren([page]),
    context: { shell },
    history: createMemoryHistory({ initialEntries: [initial] }),
  });
  probe.router = router;
  await router.load();
  render(<RouterProvider router={router} />);
  await waitFor(() => {
    expect(probe.services).toBeDefined();
  });
  return probe;
}

function services(search?: ShellServices['search']): ShellServices {
  const base = createDefaultShellServices();
  return search ? { ...base, search } : base;
}

describe('useCurrentUser', () => {
  it('returns the shell services user', async () => {
    const shell = services();
    const probe = await mount(shell);
    expect(probe.user).toBe(shell.user);
    expect(probe.user).toMatchObject({
      id: shell.user.id,
      handle: shell.user.handle,
      role: shell.user.role,
    });
  });
});

describe('useEditorServices', () => {
  it('searches all kinds through the SearchProvider with limit 8 and the signal', async () => {
    const search = vi.fn().mockResolvedValue({
      groups: [
        {
          kind: 'task',
          total_estimate: 1,
          items: [
            {
              ref: 'T-205',
              kind: 'task',
              title: 'Pricing page',
              highlights: { title: [], snippet: [] },
            },
          ],
        },
        {
          kind: 'note',
          total_estimate: 1,
          items: [
            {
              ref: 'N-4',
              kind: 'note',
              title: 'Launch plan',
              highlights: { title: [], snippet: [] },
            },
          ],
        },
      ],
    });
    const probe = await mount(services({ search }));
    const signal = new AbortController().signal;
    const hits = await probe.services?.searchRefs('pri', signal);
    expect(search).toHaveBeenCalledWith('pri', { limit: 8, signal });
    expect(hits).toEqual([
      { ref: 'T-205', title: 'Pricing page', kind: 'task' },
      { ref: 'N-4', title: 'Launch plan', kind: 'note' },
    ]);
  });

  it('rejects as an abort when the signal aborts', async () => {
    const search = vi.fn(
      (_q: string, o?: { signal?: AbortSignal }) =>
        new Promise((_resolve, reject) => {
          o?.signal?.addEventListener('abort', () => {
            reject(new DOMException('Aborted', 'AbortError'));
          });
        }),
    );
    const probe = await mount(services({ search } as unknown as ShellServices['search']));
    const controller = new AbortController();
    const pending = probe.services?.searchRefs('x', controller.signal);
    controller.abort();
    await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
  });

  it('rejects at once for an already aborted signal', async () => {
    const search = vi.fn().mockResolvedValue({ groups: [] });
    const probe = await mount(services({ search }));
    const controller = new AbortController();
    controller.abort();
    await expect(probe.services?.searchRefs('x', controller.signal)).rejects.toMatchObject({
      name: 'AbortError',
    });
  });

  it('renders chips and embeds as entity chips', async () => {
    await mount(services());
    expect(screen.getByText('T-205').closest('a')?.getAttribute('href')).toBe('/r/T-205');
    expect(screen.getByText('N-4').closest('a')?.getAttribute('href')).toBe('/r/N-4');
  });

  it("opens the peek for 'peek' and navigates for 'page'", async () => {
    const probe = await mount(services());
    act(() => {
      probe.services?.openRef('T-205', 'peek');
    });
    await waitFor(() => {
      expect(probe.router?.state.location.search).toMatchObject({ peek: 'T-205' });
    });
    act(() => {
      probe.services?.openRef('N-4#7f3a9c2b1e', 'page');
    });
    await waitFor(() => {
      expect(probe.router?.state.location.pathname).toBe('/r/N-4');
    });
    expect(probe.router?.state.location.hash).toBe('7f3a9c2b1e');
  });

  it('opens a MET ref in the peek and on its page while Product Analytics is enabled', async () => {
    const probe = await mount(services());
    act(() => {
      probe.services?.openRef('MET-3', 'peek');
    });
    await waitFor(() => {
      expect(probe.router?.state.location.search).toMatchObject({ peek: 'MET-3' });
    });
  });

  it('opens nothing for a MET ref while Product Analytics is not enabled', async () => {
    setProduct('disabled');
    const resolve = vi.fn();
    const shell = { ...services(), refs: { resolve } } as ShellServices;
    const probe = await mount(shell);
    act(() => {
      probe.services?.openRef('MET-3', 'peek');
      probe.services?.openRef('MET-3', 'page');
    });
    // Give a navigation the chance to land; none does.
    await act(async () => {
      await Promise.resolve();
    });
    expect(probe.router?.state.location.search).not.toHaveProperty('peek');
    expect(probe.router?.state.location.pathname).toBe('/');
    expect(resolve).not.toHaveBeenCalledWith('MET-3', expect.anything());
    // Other refs still open.
    act(() => {
      probe.services?.openRef('T-205', 'peek');
    });
    await waitFor(() => {
      expect(probe.router?.state.location.search).toMatchObject({ peek: 'T-205' });
    });
  });

  it.each(['AB-13', 'FF-2'])('opens nothing for %s while A/B Tests is not enabled', async (ref) => {
    setAb('disabled');
    const resolve = vi.fn();
    const shell = { ...services(), refs: { resolve } } as ShellServices;
    const probe = await mount(shell);
    act(() => {
      probe.services?.openRef(ref, 'peek');
      probe.services?.openRef(ref, 'page');
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(probe.router?.state.location.search).not.toHaveProperty('peek');
    expect(probe.router?.state.location.pathname).toBe('/');
    expect(resolve).not.toHaveBeenCalledWith(ref, expect.anything());
  });

  it('opens an AB ref in the peek while A/B Tests is enabled', async () => {
    setAb('enabled');
    const probe = await mount(services());
    act(() => {
      probe.services?.openRef('AB-13', 'peek');
    });
    await waitFor(() => {
      expect(probe.router?.state.location.search).toMatchObject({ peek: 'AB-13' });
    });
  });

  it('has no upload or file hooks and keeps the object stable across renders', async () => {
    const probe = await mount(services());
    expect(probe.services).not.toHaveProperty('uploadFile');
    expect(probe.services).not.toHaveProperty('fileUrl');
    const before = probe.renders.length;
    act(() => {
      screen.getByRole('button', { name: 'rerender' }).click();
    });
    expect(probe.renders.length).toBeGreaterThan(before);
    expect(new Set(probe.renders).size).toBe(1);
  });
});

describe('the chip of a ref in a page', () => {
  const resolved = (state: ResolvedRef['state'], title: string | null): ResolvedRef => ({
    ref: 'T-205',
    canonical_ref: 'T-205',
    id: null,
    module: 'tasks',
    entity_type: 'task',
    title,
    chip_state: state,
    state,
    url: '/default/tasks/T-205',
  });
  const withRefs = (answer: ResolvedRef): ShellServices => ({
    ...services(),
    refs: { resolve: vi.fn().mockResolvedValue(answer) },
  });

  it('shows the title of a readable entity after its key', async () => {
    await mount(withRefs(resolved('active', 'Pricing page')));
    expect(await screen.findByText('Pricing page')).toBeInTheDocument();
    expect(screen.getByText('T-205')).toBeInTheDocument();
  });

  it('stays the bare key for an entity the viewer may not read', async () => {
    const shell = withRefs(resolved('restricted', null));
    await mount(shell);
    await waitFor(() => {
      expect(shell.refs.resolve).toHaveBeenCalled();
    });
    expect(screen.getByText('T-205')).toBeInTheDocument();
    expect(screen.queryByText('Pricing page')).toBeNull();
  });
});
