import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockBootstrap } from '@/shell/mocks/user';
import {
  initProjects,
  resetProjects,
  setCommittedSlug,
  setResolution,
} from '@/shell/projects/store';
import type { SearchOptions, SearchResponse } from '@/shell/search/types';
import { createModuleRegistry } from '@/shell/registry';
import { createFixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { usePaletteStore } from './store';

const DEFAULT_ID = '019a0000-0000-7000-8000-000000000001';
const HALCYON_ID = '019a0000-0000-7000-8000-000000000002';

function boot(isolation: boolean, slugs: ('default' | 'halcyon')[] = ['default', 'halcyon']) {
  initProjects({
    ...mockBootstrap,
    isolation,
    projects: slugs.map((slug) => ({
      id: slug === 'default' ? DEFAULT_ID : HALCYON_ID,
      slug,
      name: slug === 'default' ? 'Default' : 'Halcyon',
      role: 'member' as const,
      modules: [],
    })),
  });
}

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null, scope: 'this' });
  resetProjects();
});
afterEach(() => {
  resetProjects();
  vi.restoreAllMocks();
});

function setup(hits: SearchResponse = { groups: [] }) {
  const base = createFixtureServices({ role: 'admin' });
  const calls: (SearchOptions | undefined)[] = [];
  const services = {
    ...base,
    search: {
      search: (_query: string, options?: SearchOptions) => {
        calls.push(options);
        return Promise.resolve(hits);
      },
    },
  };
  return { services, calls };
}

async function openPalette(user: ReturnType<typeof userEvent.setup>) {
  await user.keyboard('{Control>}k{/Control}');
  const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
  await waitFor(() => {
    expect(box).toHaveFocus();
  });
  return box;
}

describe('⌘K project scope (PJ2 D8)', () => {
  it('searches this project by default and all projects after the toggle', async () => {
    boot(true);
    const { services, calls } = setup();
    const user = userEvent.setup();
    await renderApp('/halcyon/tasks/T-1', { services });
    setCommittedSlug('halcyon');
    const box = await openPalette(user);
    const scope = screen.getByRole('group', { name: 'Search scope' });
    expect(within(scope).getByRole('button', { name: 'This project' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await user.type(box, 'pricing');
    await waitFor(() => {
      expect(calls.at(-1)?.project).toBe('halcyon');
    });
    await user.click(within(scope).getByRole('button', { name: 'All projects' }));
    await waitFor(() => {
      expect(calls.at(-1)?.project).toBe('all');
    });
    expect(screen.getByText('2 projects you can see')).toBeInTheDocument();
  });

  it('shows the project chip on all-project rows and the empty copy of this project', async () => {
    boot(true);
    const hit = {
      ref: 'T-318',
      kind: 'task',
      title: 'Pricing review for Halcyon plans',
      highlights: { title: [], snippet: [] },
      chip: { status: null },
      project_id: HALCYON_ID,
    };
    const { services } = setup({ groups: [{ kind: 'task', total_estimate: 1, items: [hit] }] });
    const user = userEvent.setup();
    await renderApp('/default/tasks/T-1', { services });
    setCommittedSlug('default');
    const box = await openPalette(user);
    await user.type(box, 'pricing');
    await screen.findByText(/Pricing review/);
    // The scope is "this project": no chip yet.
    expect(screen.queryByTitle('Project Halcyon')).toBeNull();
    await user.click(screen.getByRole('button', { name: 'All projects' }));
    expect(await screen.findByTitle('Project Halcyon')).toBeInTheDocument();
  });

  it('searches all projects for kinds that are off in the current project (M3)', async () => {
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: [
        {
          id: DEFAULT_ID,
          slug: 'default',
          name: 'Default',
          role: 'member' as const,
          modules: [{ id: 'meetings', enabled: true }],
        },
        {
          id: HALCYON_ID,
          slug: 'halcyon',
          name: 'Halcyon',
          role: 'member' as const,
          modules: [{ id: 'meetings', enabled: false }],
        },
      ],
    });
    const hit = {
      ref: 'M-12',
      kind: 'meeting',
      title: 'Pricing sync with the Default team',
      highlights: { title: [], snippet: [] },
      chip: { status: null },
      project_id: DEFAULT_ID,
    };
    const base = createFixtureServices({ role: 'admin', features: ['meetings.enabled'] });
    const calls: (SearchOptions | undefined)[] = [];
    const services = {
      ...base,
      search: {
        search: (_query: string, options?: SearchOptions) => {
          calls.push(options);
          return Promise.resolve({
            groups: [{ kind: 'meeting', total_estimate: 1, items: [hit] }],
          } satisfies SearchResponse);
        },
      },
    };
    const user = userEvent.setup();
    await renderApp('/halcyon/tasks/T-1', { services });
    setCommittedSlug('halcyon');
    const box = await openPalette(user);
    await user.click(screen.getByRole('button', { name: 'All projects' }));
    await user.type(box, 'pricing');
    await waitFor(() => {
      expect(calls.at(-1)?.project).toBe('all');
    });
    expect(calls.at(-1)?.kinds).toContain('meeting');
    expect(await screen.findByText(/Pricing sync/)).toBeInTheDocument();
  });

  it('searches "This project" in an archived project the guard opened (M2)', async () => {
    boot(true, ['default']);
    const { services, calls } = setup();
    const user = userEvent.setup();
    await renderApp('/default/tasks/T-1', { services });
    setCommittedSlug('orchard');
    setResolution('orchard', {
      kind: 'archived',
      project: {} as never,
      access: { id: HALCYON_ID, slug: 'orchard', name: 'Orchard', role: 'admin', modules: [] },
    });
    const box = await openPalette(user);
    await user.type(box, 'pricing');
    await waitFor(() => {
      expect(calls.at(-1)?.project).toBe('orchard');
    });
  });

  it('offers only the Search row when nothing matches in this project', async () => {
    // The empty copy never shows for a typed query: "Search for …" is always offered, so the
    // list is not empty. What the scope changes is that no hit rows come back.
    boot(true);
    const { services, calls } = setup();
    const user = userEvent.setup();
    await renderApp('/default/tasks/T-1', { services });
    setCommittedSlug('default');
    const box = await openPalette(user);
    await user.type(box, 'zzzzqq');
    expect(await screen.findByRole('option', { name: /Search for "zzzzqq"/ })).toBeInTheDocument();
    await waitFor(() => {
      expect(calls.at(-1)?.project).toBe('default');
    });
    expect(screen.getAllByRole('option')).toHaveLength(1);
  });

  it('does not touch a jump to a key: the exact ref row ignores the scope', async () => {
    boot(true);
    const { services } = setup();
    const user = userEvent.setup();
    await renderApp('/default/tasks/T-1', { services });
    setCommittedSlug('default');
    const box = await openPalette(user);
    await user.type(box, 'T-1');
    await user.click(screen.getByRole('button', { name: 'All projects' }));
    expect(await screen.findByRole('option', { name: /T-1/ })).toBeInTheDocument();
  });

  it('has no scope control and sends no project while projects are off', async () => {
    boot(false, ['default']);
    const { services, calls } = setup();
    const user = userEvent.setup();
    await renderApp('/tasks/T-1', { services });
    const box = await openPalette(user);
    expect(screen.queryByRole('group', { name: 'Search scope' })).toBeNull();
    await user.type(box, 'pricing');
    await waitFor(() => {
      expect(calls.length).toBeGreaterThan(0);
    });
    expect(calls.every((c) => c?.project === undefined)).toBe(true);
  });
});

describe('people and companies without the CRM', () => {
  const contact = (ref: string, kind: string, title: string) => ({
    kind,
    total_estimate: 1,
    items: [
      { ref, kind, title, highlights: { title: [], snippet: [] }, chip: { status: null } } as never,
    ],
  });

  it('finds them as plain rows and opens them through /r/', async () => {
    const { services, calls } = setup({
      groups: [
        contact('P-214', 'person', 'Maya Okafor'),
        contact('C-12', 'company', 'Northwind Trading'),
        contact('D-1', 'deal', 'Northwind deal'),
      ],
    });
    const off = {
      ...services,
      registry: createModuleRegistry(createFixtureModules().filter((m) => m.id !== 'crm')),
    };
    const user = userEvent.setup();
    const { router } = await renderApp('/tasks/T-1', { services: off });
    const box = await openPalette(user);
    await user.type(box, 'northwind');
    const people = await screen.findByRole('group', { name: 'People' });
    expect(within(people).getByRole('option', { name: /Maya Okafor/ })).toHaveTextContent('P-214');
    const companies = screen.getByRole('group', { name: 'Companies' });
    expect(within(companies).getByRole('option', { name: /Northwind Trading/ })).toBeVisible();
    // A deal is the CRM's alone.
    expect(screen.queryByRole('option', { name: /Northwind deal/ })).toBeNull();
    expect(calls.at(-1)?.kinds).toEqual(expect.arrayContaining(['person', 'company']));
    expect(calls.at(-1)?.kinds).not.toContain('deal');
    const visited: string[] = [];
    router.subscribe('onBeforeNavigate', ({ toLocation }) => visited.push(toLocation.pathname));
    await user.click(within(people).getByRole('option', { name: /Maya Okafor/ }));
    await waitFor(() => {
      expect(visited).toContain('/r/P-214');
    });
  });
});

describe('Copy link keeps the public URL (PJ2 D1a)', () => {
  it('copies the project, the search and the hash', async () => {
    boot(true);
    const write = vi.fn(() => Promise.resolve());
    vi.spyOn(navigator.clipboard, 'writeText').mockImplementation(write);
    const { services } = setup();
    const user = userEvent.setup();
    await renderApp('/halcyon/tasks/T-1?view=list#row-3', { services });
    const box = await openPalette(user);
    await user.type(box, '>Copy link');
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(write).toHaveBeenCalled();
    });
    expect(write).toHaveBeenCalledWith(
      `${window.location.origin}/halcyon/tasks/T-1?view=list#row-3`,
    );
  });
});
