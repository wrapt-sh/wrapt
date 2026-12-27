import { screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects } from '@/shell/projects/store';
import type { RefResolver, ResolvedRef } from '@/shell/refs/types';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

const HALCYON = { id: '019a0000-0000-7000-8000-000000000002', slug: 'halcyon', name: 'Halcyon' };

function boot(slugs: string[], isolation = true) {
  initProjects({
    ...mockBootstrap,
    isolation,
    projects: slugs.map((slug, i) => ({
      id: `019a0000-0000-7000-8000-00000000000${String(i + 1)}`,
      slug,
      name: slug,
      role: 'member' as const,
      modules: [],
    })),
  });
}

const answer = (ref: string, over: Partial<ResolvedRef>): ResolvedRef => ({
  ref,
  canonical_ref: ref,
  id: ref,
  module: 'tasks',
  entity_type: 'task',
  title: 'Pricing review for Halcyon plans',
  chip_state: null,
  state: 'active',
  url: '/tasks/T-205',
  ...over,
});

function servicesWith(resolve: RefResolver['resolve']) {
  return { ...createFixtureServices({ role: 'admin' }), refs: { resolve } };
}

beforeEach(() => {
  resetProjects();
});
afterEach(() => {
  resetProjects();
});

describe('/r/<ref> with projects (PJ2 D2)', () => {
  it('goes to the project of the ref through its public URL', async () => {
    boot(['default', 'halcyon']);
    const resolve = vi.fn((ref: string) => Promise.resolve(answer(ref, { project: HALCYON })));
    const { router } = await renderApp('/r/T-205', { services: servicesWith(resolve) });
    expect(resolve).toHaveBeenCalledTimes(1);
    expect(router.state.location.publicHref).toBe('/halcyon/tasks/T-205');
    expect(router.state.location.pathname).toBe('/tasks/T-205');
  });

  it('shows no access, and no title, for a project the person cannot see', async () => {
    boot(['default']);
    const resolve = vi.fn((ref: string) =>
      Promise.resolve(
        answer(ref, { state: 'restricted', title: null, url: null, project: HALCYON }),
      ),
    );
    const { router, container } = await renderApp('/r/T-205', {
      services: servicesWith(resolve),
    });
    expect(await screen.findByText('You don’t have access to this project')).toBeInTheDocument();
    expect(router.state.location.pathname).toBe('/r/T-205');
    expect(container).not.toHaveTextContent('Pricing review');
  });

  it('is unchanged while projects are off: a known prefix redirects without a call', async () => {
    boot(['default'], false);
    const resolve = vi.fn((ref: string) => Promise.resolve(answer(ref, { project: HALCYON })));
    const { router } = await renderApp('/r/T-205', { services: servicesWith(resolve) });
    expect(resolve).not.toHaveBeenCalled();
    expect(router.state.location.publicHref).toBe('/tasks/T-205');
  });
});
