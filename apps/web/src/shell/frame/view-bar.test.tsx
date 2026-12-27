import { screen, waitFor, within } from '@testing-library/react';
import { lazy } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { fixtureModules } from '@/test/fixtures/modules';
import { defineModule } from '@/shell/sdk';
import { NAV, type NavConfig } from '@/shell/nav.config';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { runAxe } from '@/test/axe';
import { answer, createStoryApi } from '@/shell/states/story-support';

/** Loops placed as a tab of Threads by an override: the generic tab mechanics (ADR-0026). */
const AS_TAB: NavConfig = {
  ...NAV,
  overrides: { ...NAV.overrides, loops: { placement: 'tab', parent: 'threads', order: 20 } },
};

const admin = () => createFixtureServices({ role: 'admin' });
const adminTab = () => createFixtureServices({ role: 'admin', nav: AS_TAB });

describe('view bar', () => {
  it('uses unfilled mono counts with ordinary and actionable ink and visible accessible names (D41)', async () => {
    await renderApp('/inbox/needs_action', {
      services: createFixtureServices({
        api: createStoryApi({
          'GET /api/v1/inbox/counts': () =>
            answer({
              all: 9,
              needs_action: 4,
              mentions: 2,
              review: 3,
              done: 0,
              snoozed: 0,
              unread: 6,
            }),
          'GET /api/v1/inbox/items': () => answer({ items: [], next_cursor: null }),
        }),
      }),
    });
    const tabs = screen.getByRole('navigation', { name: 'Inbox sections' });
    for (const [name, count, color] of [
      ['All 9', '9', 'text-fg-2'],
      ['Needs action 4', '4', 'text-accent-ink'],
      ['Review 3', '3', 'text-accent-ink'],
      ['Done 0', '0', 'text-fg-2'],
    ] as const) {
      const link = await within(tabs).findByRole('link', { name });
      expect(link).toHaveAccessibleName(link.textContent);
      const number = within(link).getByText(count);
      expect(number).toHaveClass('ml-1.5', 'font-mono', 'text-[11px]', 'tabular-nums', color);
      expect(number.className).not.toMatch(/(?:^|\s)(?:bg-|px-|py-|p-|rounded)/);
    }
  });

  it('has the view h1 focusable by script, marked as the view heading', async () => {
    await renderApp('/tasks');
    const h1 = screen.getByRole('heading', { level: 1, name: 'Tasks' });
    expect(h1).toHaveAttribute('tabindex', '-1');
    expect(h1).toHaveAttribute('data-view-heading');
  });

  it.each([
    ['/', 'Home'],
    ['/tasks', 'Tasks'],
    ['/inbox', 'Inbox'],
    ['/inbox/review', 'Inbox'],
    ['/search', 'Search'],
    ['/settings', 'Settings'],
    ['/admin', 'Admin'],
    ['/r/ZZ-1', 'Reference'],
    ['/does-not-exist', 'Not found'],
  ])('%s has exactly one h1, "%s"', async (url, title) => {
    await renderApp(url);
    const h1s = screen.getAllByRole('heading', { level: 1 });
    expect(h1s).toHaveLength(1);
    expect(h1s[0]).toHaveTextContent(title);
  });

  it('takes a module route title from the model: Threads on /loops while Loops is a tab', async () => {
    await renderApp('/loops/L-3', { services: adminTab() });
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Threads');
  });

  it('shows the Threads tabs with Loops current on /loops/L-3', async () => {
    await renderApp('/loops/L-3', { services: adminTab() });
    const tabs = screen.getByRole('navigation', { name: 'Threads sections' });
    const links = within(tabs).getAllByRole('link');
    expect(links.map((a) => a.textContent)).toEqual(['Loops']);
    expect(links.filter((a) => a.getAttribute('aria-current') === 'page')).toHaveLength(1);
    expect(within(tabs).getByRole('link', { name: 'Loops' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    expect(within(tabs).getByRole('link', { name: 'Loops' })).toHaveAttribute('href', '/loops');
  });

  it('has no tabs nav where the view has no tabs', async () => {
    await renderApp('/tasks', { services: admin() });
    expect(screen.queryByRole('navigation', { name: /sections/ })).toBeNull();
  });

  it('gives a promoted Loops its own title and no tabs', async () => {
    const { NAV } = await import('@/shell/nav.config');
    const overrides = { ...NAV.overrides };
    delete overrides.loops;
    await renderApp('/loops', {
      services: createFixtureServices({ role: 'admin', nav: { ...NAV, overrides } }),
    });
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Loops');
    expect(screen.queryByRole('navigation', { name: /sections/ })).toBeNull();
  });
});

describe('a module tab count (AG7b D10)', () => {
  const withCount = (Count: () => React.ReactNode) =>
    createFixtureServices({
      role: 'admin',
      nav: AS_TAB,
      modules: fixtureModules.map((m) =>
        m.id === 'loops' ? defineModule({ ...m, navCount: Count }) : m,
      ),
    });
  const tabs = () => screen.getByRole('navigation', { name: 'Threads sections' });

  it('renders the count after the label of a module placed as a tab', async () => {
    await renderApp('/loops/L-3', {
      services: withCount(() => <span data-testid="count">5 to review</span>),
    });
    const link = within(tabs()).getByRole('link', { name: /^Loops/ });
    expect(within(link).getByTestId('count')).toHaveTextContent('5 to review');
    expect(link).toHaveTextContent('Loops 5 to review');
  });

  it('shows no count where the module has none', async () => {
    await renderApp('/loops/L-3', { services: adminTab() });
    expect(within(tabs()).getByRole('link', { name: 'Loops' })).toHaveTextContent(/^Loops$/);
  });

  it('keeps the bar when the count throws', async () => {
    const error = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await renderApp('/loops/L-3', {
      services: withCount(() => {
        throw new Error('count failed');
      }),
    });
    const links = within(tabs()).getAllByRole('link');
    // The count span stays empty (hidden); the names are the labels alone.
    expect(links.map((a) => a.textContent.trim())).toEqual(['Loops']);
    expect(within(tabs()).getByRole('link', { name: 'Loops' })).toBeVisible();
    error.mockRestore();
  });

  it('keeps the bar when the count chunk does not load', async () => {
    const error = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const Broken = lazy(() => Promise.reject(new Error('chunk failed')));
    await renderApp('/loops/L-3', { services: withCount(Broken as never) });
    await waitFor(() => {
      expect(within(tabs()).getByRole('link', { name: 'Loops' })).toBeVisible();
    });
    expect(within(tabs()).getAllByRole('link')).toHaveLength(1);
    error.mockRestore();
  });

  it('does not show the count of a promoted module (no tabs)', async () => {
    const { NAV } = await import('@/shell/nav.config');
    const overrides = { ...NAV.overrides };
    delete overrides.loops;
    await renderApp('/loops', {
      services: createFixtureServices({
        role: 'admin',
        nav: { ...NAV, overrides },
        modules: fixtureModules.map((m) =>
          m.id === 'loops' ? defineModule({ ...m, navCount: () => <span>5 to review</span> }) : m,
        ),
      }),
    });
    expect(screen.queryByText('5 to review')).toBeNull();
  });
});

describe('the frame has no accessibility violations', () => {
  it.each(['/', '/tasks', '/inbox', '/r/ZZ-1'])('axe on %s', async (url) => {
    const { container } = await renderApp(url);
    await screen.findByRole('heading', { level: 1 });
    expect(await runAxe(container)).toEqual([]);
  });

  it('axe on a module route with tabs', async () => {
    const { container } = await renderApp('/threads/pool', { services: admin() });
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('view bar dimensions (UR1 review M4, PRD-00 44 px)', () => {
  it('uses the compact bar: 44 px high, 16 px padding, 10 px gaps and a 13.5 px heading', async () => {
    await renderApp('/', { services: admin() });
    const heading = document.querySelector<HTMLElement>('[data-view-heading]');
    const bar = heading?.parentElement;
    if (!heading || !bar) throw new Error('the view bar did not render');
    expect(bar.className).toContain('gap-2.5');
    expect(bar.className).toContain('px-4');
    expect(bar.className).not.toContain('md:px-6');
    expect(heading.className).toContain('text-[13.5px]');
  });
});
