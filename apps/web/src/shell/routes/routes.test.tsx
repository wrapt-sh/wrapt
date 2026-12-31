import { screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { renderApp } from '@/test/render-app';
import { inboxSearchSchema } from './inbox';

describe('shell routes render their placeholder inside the frame', () => {
  it.each([
    ['/', 'Home'],
    ['/inbox', 'Inbox'],
    ['/inbox/review', 'Inbox'],
    ['/search', 'Search'],
    ['/settings', 'Settings'],
    ['/admin', 'Admin'],
  ])('%s shows the "%s" heading with the banner around it', async (url, heading) => {
    await renderApp(url);
    expect(await screen.findByRole('heading', { level: 1, name: heading })).toBeInTheDocument();
    expect(within(screen.getByRole('banner')).getByText('Wrapt')).toBeInTheDocument();
    expect(screen.getByRole('main')).toBeInTheDocument();
  });

  it('shows the six inbox tabs in the view bar, not in the page body', async () => {
    await renderApp('/inbox');
    const bar = screen.getByRole('navigation', { name: 'Inbox sections' });
    const links = within(bar).getAllByRole('link');
    expect(links.map((a) => a.textContent)).toEqual([
      'All',
      'Needs action',
      'Mentions',
      'Review',
      'Done',
      'Snoozed',
    ]);
    expect(links.map((a) => a.getAttribute('href'))).toEqual(
      ['all', 'needs_action', 'mentions', 'review', 'done', 'snoozed'].map((t) => `/inbox/${t}`),
    );
    // The page body carries no second set of tab links.
    // One Review link in the page (the view bar's tab); the module rail has no Review button (removed 2026-10-24).
    expect(within(screen.getByRole('main')).getAllByRole('link', { name: 'Review' })).toHaveLength(
      1,
    );
    expect(screen.queryByRole('navigation', { name: 'Inbox tabs' })).not.toBeInTheDocument();
  });

  it.each([
    ['/inbox', 'All'],
    ['/inbox/all', 'All'],
    ['/inbox/review', 'Review'],
    ['/inbox/needs_action?item=PC-88', 'Needs action'],
  ])('marks exactly the current inbox tab with aria-current on %s', async (url, current) => {
    await renderApp(url);
    const bar = screen.getByRole('navigation', { name: 'Inbox sections' });
    const marked = within(bar)
      .getAllByRole('link')
      .filter((a) => a.getAttribute('aria-current') === 'page');
    expect(marked.map((a) => a.textContent)).toEqual([current]);
  });
});

describe('/search search params (Zod, defaults stripped)', () => {
  it('strips params equal to their defaults', async () => {
    const { router } = await renderApp('/search?q=&kind=all');
    expect(router.state.location.href).toBe('/search');
    expect(router.state.location.search).toEqual({});
  });

  it('drops an invalid kind and keeps a valid q', async () => {
    const { router } = await renderApp('/search?q=pricing&kind=bogus');
    expect(router.state.location.href).toBe('/search?q=pricing');
  });

  it('keeps a valid kind', async () => {
    const { router } = await renderApp('/search?q=a&kind=task');
    expect(router.state.location.search).toEqual({ q: 'a', kind: 'task' });
  });

  it('accepts a number from an external URL: /search?q=2026 shows the query 2026', async () => {
    const { router } = await renderApp('/search?q=2026');
    expect(await screen.findByText(/Results for “2026”/)).toBeInTheDocument();
    expect(router.state.location.search).toEqual({ q: '2026' });
  });

  it('accepts a boolean from an external URL as text', async () => {
    await renderApp('/search?q=true');
    expect(await screen.findByText(/Results for “true”/)).toBeInTheDocument();
  });

  it('strips an empty q', async () => {
    const { router } = await renderApp('/search?q=');
    expect(router.state.location.href).toBe('/search');
  });

  it('echoes the query in the placeholder', async () => {
    await renderApp('/search?q=annual%20billing');
    expect(await screen.findByText(/annual billing/)).toBeInTheDocument();
  });
});

describe('/inbox tabs and search params', () => {
  it('keeps valid review filters, canonicalises refs and ignores test @SHL-FR-60 @SHL-FR-57', async () => {
    const { router } = await renderApp(
      '/inbox/review?scope=all&state=auto_applied&kind=tasks.edit&target=t-1&source=l-3/RUN-42&item=pc-1&loop=th-7',
    );
    expect(router.state.location.search).toEqual({
      scope: 'all',
      state: 'auto_applied',
      kind: 'tasks.edit',
      target: 'T-1',
      source: 'L-3/run-42',
      item: 'PC-1',
      loop: 'TH-7',
    });
    expect(inboxSearchSchema.parse({ source: 'user', state: 'any', test: 1 })).toEqual({
      source: 'user',
      state: 'any',
    });
  });
  it('drops invalid review filters and strips defaults @SHL-FR-60', async () => {
    expect(
      inboxSearchSchema.parse({
        scope: 'other',
        state: 'bad',
        kind: 'Bad kind',
        target: 'bad',
        source: 'bad',
      }),
    ).toEqual({});
    const { router } = await renderApp('/inbox/review?scope=mine&state=pending');
    expect(router.state.location.href).toBe('/inbox/review');
    const invalid = await renderApp(
      '/inbox/review?scope=other&state=bad&kind=bad&target=nope&source=nope',
    );
    expect(invalid.router.state.location.search).toEqual({});
  });
  it('accepts UUID items and views, boolean unread and safe comma lists @SHL-FR-50', () => {
    const id = '0198f0c0-1000-7000-8000-000000000001';
    expect(
      inboxSearchSchema.parse({
        item: id,
        group: 'comments:thread',
        unread: true,
        class: 'mention,nope',
        severity: 'bad,nope',
        module: 'comments,Nope!',
        view: id,
      }),
    ).toMatchObject({
      item: id,
      group: 'comments:thread',
      unread: true,
      class: 'mention',
      severity: 'bad',
      module: 'comments',
      view: id,
    });
    expect(
      inboxSearchSchema.parse({
        item: {},
        group: [],
        unread: {},
        class: 5,
        severity: null,
        module: [],
        view: 'bad',
      }),
    ).toEqual({});
  });
  it('treats an unknown tab as not found, inside the frame', async () => {
    await renderApp('/inbox/bogus');
    expect(await screen.findByRole('heading', { name: 'Page not found' })).toBeInTheDocument();
    expect(screen.getByRole('banner')).toBeInTheDocument();
  });

  it('canonicalises ref-typed item and loop params and drops bad ones', async () => {
    const { router } = await renderApp('/inbox/review?item=pc-88&loop=l-1');
    expect(router.state.location.search).toEqual({ item: 'PC-88', loop: 'L-1' });
    const second = await renderApp('/inbox/review?item=nope');
    expect(second.router.state.location.search).toEqual({});
  });
});

describe('root search param peek', () => {
  it.each(['/', '/tasks', '/inbox', '/search', '/settings'])(
    'canonicalises ?peek=t-205 on %s',
    async (path) => {
      const { router } = await renderApp(`${path}?peek=t-205`);
      expect(router.state.location.search).toMatchObject({ peek: 'T-205' });
    },
  );

  it('drops an invalid peek', async () => {
    const { router } = await renderApp('/tasks?peek=nope');
    expect(router.state.location.search).toEqual({});
    expect(await screen.findByRole('heading', { name: 'Tasks', level: 1 })).toBeInTheDocument();
  });

  it('keeps a child ref and an anchor in the canonical form', async () => {
    const { router } = await renderApp('/?peek=l-3/RUN-42');
    expect(router.state.location.search).toEqual({ peek: 'L-3/run-42' });
  });
});
