import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { raiseMockItem } from '@/mocks/inbox';
import { usePaletteStore } from '@/shell/palette/store';
import { NAV, type NavConfig } from '@/shell/nav.config';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { statusStore } from '@/shell/system/status-store';
import { createFixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { inboxUser, openInbox, seedInbox, setupInboxTests } from '@/test/inbox-app';

beforeEach(() => {
  usePaletteStore.setState({ open: false });
});

/** Loops placed as a tab of Threads by an override: the generic tab mechanics (ADR-0026). */
const AS_TAB: NavConfig = {
  ...NAV,
  overrides: { ...NAV.overrides, loops: { placement: 'tab', parent: 'threads', order: 20 } },
};

const moduleNav = () => screen.getByRole('navigation', { name: 'Modules' });
const current = () =>
  within(moduleNav())
    .getAllByRole('link')
    .filter((a) => a.getAttribute('aria-current') === 'page')
    .map((a) => a.textContent);

describe('module rail has no Review button @SHL-FR-01', () => {
  setupInboxTests();

  it('shows the Inbox button and its count but no Review link', async () => {
    seedInbox(0);
    for (let i = 0; i < 3; i++) {
      raiseMockItem(inboxUser.id, {
        type_id: 'review.request',
        class: 'review_request',
        source_ref: `PC-${String(i + 11)}`,
      });
    }
    await openInbox('/inbox/review');
    const bar = within(screen.getByRole('banner'));
    const inbox = await bar.findByRole('link', { name: 'Inbox, 3 unread' });
    expect(within(inbox).getByText('3')).toBeVisible();
    expect(bar.queryByRole('link', { name: /^Review/ })).toBeNull();
    expect(bar.queryByLabelText(/^Review/)).toBeNull();
    // The review queue stays reachable through the Inbox's Review tab.
    const tabs = await screen.findByRole('navigation', { name: 'Inbox sections' });
    expect(within(tabs).getByRole('link', { name: /^Review/ })).toHaveAttribute(
      'href',
      '/inbox/review',
    );
  });
});

describe('the logo shows the environment @SHL-FR-05', () => {
  afterEach(() => {
    statusStore.getState().setEnvironment(undefined);
  });
  const brand = () => within(screen.getByRole('banner')).getByRole('link', { name: /Wrapt/ });

  it.each([
    ['development', 'Dev', 'Dev (Wrapt)'],
    ['staging', 'Staging', 'Staging (Wrapt)'],
    ['production', 'Wrapt', 'Wrapt'],
    ['selfhost', 'Wrapt', 'Wrapt'],
  ])('%s shows "%s"', async (name, text, label) => {
    statusStore.getState().setEnvironment({ name, release: '2026.10.26', data_mode: 'real' });
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    expect(brand()).toHaveAccessibleName(label);
    expect(brand()).toHaveTextContent(text);
  });

  it('shows Wrapt when the environment is unknown', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    expect(brand()).toHaveAccessibleName('Wrapt');
    expect(brand()).toHaveTextContent('Wrapt');
  });

  // The rail shows a named environment as a small visible label under the mark;
  // production and unknown show the mark only, with the name kept for screen readers.
  it.each([
    ['development', 'Dev'],
    ['staging', 'Staging'],
  ])('%s shows its label under the mark', async (name, text) => {
    statusStore.getState().setEnvironment({ name, release: '2026.10.26', data_mode: 'real' });
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const label = within(brand()).getByText(text);
    expect(label.getAttribute('class') ?? '').not.toContain('sr-only');
  });

  it.each(['production', 'selfhost', undefined])('%s shows the mark only', async (name) => {
    if (name !== undefined) {
      statusStore.getState().setEnvironment({ name, release: '2026.10.26', data_mode: 'real' });
    }
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const label = within(brand()).getByText('Wrapt');
    expect(label.getAttribute('class') ?? '').toContain('sr-only');
  });
});

describe('module rail landmarks and names @SHL-FR-01', () => {
  it('has one banner with the brand link, search, Modules nav, Inbox and the account control', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const banner = screen.getByRole('banner');
    expect(screen.getAllByRole('banner')).toHaveLength(1);
    expect(within(banner).getByRole('link', { name: 'Wrapt' })).toHaveAttribute('href', '/');
    expect(within(banner).getByRole('button', { name: /^Search/ })).toBeInTheDocument();
    expect(within(banner).getByRole('navigation', { name: 'Modules' })).toBeInTheDocument();
    expect(within(banner).getByRole('link', { name: 'Inbox' })).toHaveAttribute('href', '/inbox');
    expect(within(banner).getByRole('button', { name: /^Account menu/ })).toBeInTheDocument();
  });

  it('lists the core modules first, then the other visible modules in the owner order', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    expect(
      within(moduleNav())
        .getAllByRole('link')
        .map((a) => a.textContent),
    ).toEqual([
      'Home',
      'Threads',
      'Loops',
      'Tasks',
      'Meetings',
      'Notes',
      'Web analytics',
      'Product analytics',
      'Revenue',
      'A/B tests',
      'CRM',
    ]);
  });

  it('names every module link by its label and points it at the module', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const nav = moduleNav();
    for (const [name, href] of [
      ['Home', '/'],
      ['Threads', '/threads'],
      ['Loops', '/loops'],
      ['Tasks', '/tasks'],
      ['CRM', '/crm'],
    ] as const) {
      const link = within(nav).getByRole('link', { name });
      expect(link).toHaveAttribute('href', href);
      expect(link).toHaveAttribute('aria-label', name);
    }
  });

  it('draws one separator between the core modules and the others', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const nav = moduleNav();
    const separators = within(nav).getAllByRole('separator');
    expect(separators).toHaveLength(1);
    const separator = separators[0] as HTMLElement;
    const loops = within(nav).getByRole('link', { name: 'Loops' });
    const tasks = within(nav).getByRole('link', { name: 'Tasks' });
    expect(
      loops.compareDocumentPosition(separator) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(
      tasks.compareDocumentPosition(separator) & Node.DOCUMENT_POSITION_PRECEDING,
    ).toBeTruthy();
  });

  it('has no separator when only core modules are visible', async () => {
    const only = createFixtureModules().filter((m) => ['threads', 'loops'].includes(m.id));
    await renderApp('/', { services: createFixtureServices({ role: 'admin', modules: only }) });
    expect(
      within(moduleNav())
        .getAllByRole('link')
        .map((a) => a.textContent),
    ).toEqual(['Home', 'Threads', 'Loops']);
    expect(within(moduleNav()).queryByRole('separator')).toBeNull();
  });

  it('hides a module the guest cannot see', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'guest' }) });
    expect(within(moduleNav()).queryByRole('link', { name: 'CRM' })).toBeNull();
  });
});

describe('aria-current comes from the navigation model', () => {
  it('marks Threads, and only Threads, on /loops/L-3 while Loops is a tab', async () => {
    await renderApp('/loops/L-3', {
      services: createFixtureServices({ role: 'admin', nav: AS_TAB }),
    });
    expect(current()).toEqual(['Threads']);
    const threads = within(moduleNav()).getByRole('link', { name: 'Threads' });
    expect(threads).toHaveAttribute('data-status', 'active');
    expect(within(moduleNav()).queryByRole('link', { name: 'Loops' })).toBeNull();
  });

  it('marks Loops, and only Loops, once it is promoted', async () => {
    await renderApp('/loops/L-3', {
      services: createFixtureServices({ role: 'admin', nav: NAV }),
    });
    expect(current()).toEqual(['Loops']);
    expect(within(moduleNav()).getByRole('link', { name: 'Threads' })).not.toHaveAttribute(
      'data-status',
    );
  });

  it('does not let a longer sibling prefix leak: /webinars marks nothing', async () => {
    await renderApp('/webinars', { services: createFixtureServices({ role: 'admin' }) });
    expect(current()).toEqual([]);
  });

  it('marks Home on / only', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    expect(current()).toEqual(['Home']);
  });

  it('marks exactly Tasks in the app as shipped, and follows navigation', async () => {
    const { router } = await renderApp('/tasks');
    expect(current()).toEqual(['Tasks']);
    expect(within(moduleNav()).getByRole('link', { name: 'Home' })).not.toHaveAttribute(
      'aria-current',
    );
    await userEvent.click(within(moduleNav()).getByRole('link', { name: 'Home' }));
    await screen.findByRole('heading', { level: 1, name: 'Home' });
    expect(router.state.location.pathname).toBe('/');
    expect(current()).toEqual(['Home']);
  });

  it('styles the active link by its status, with no conflicting text colour', async () => {
    await renderApp('/tasks');
    const active = screen.getByRole('link', { name: 'Tasks' });
    expect(active).toHaveAttribute('data-status', 'active');
    const classes = (active.getAttribute('class') ?? '').split(/\s+/);
    expect(classes).toContain('data-[status=active]:text-fg');
    expect(classes).toContain('data-[status=active]:bg-rail-on');
    expect(classes.filter((c) => c === 'text-fg' || c === 'text-fg-2')).toEqual(['text-fg-2']);
  });
});

describe('search button', () => {
  const search = () => screen.getByRole('button', { name: /^Search/ });

  it('announces Control+K off macOS and shows Ctrl K in its tooltip', async () => {
    await renderApp('/', { services: createFixtureServices({ platform: 'other' }) });
    expect(search()).toHaveAttribute('aria-keyshortcuts', 'Control+K');
    await userEvent.hover(search());
    expect(within(await screen.findByRole('tooltip')).getByText('Ctrl K')).toBeVisible();
  });

  it('announces Meta+K on macOS and shows ⌘K in its tooltip', async () => {
    await renderApp('/', { services: createFixtureServices({ platform: 'mac' }) });
    expect(search()).toHaveAttribute('aria-keyshortcuts', 'Meta+K');
    await userEvent.hover(search());
    expect(within(await screen.findByRole('tooltip')).getByText('⌘K')).toBeVisible();
  });

  it('records an open request in the palette store', async () => {
    await renderApp('/', { services: createFixtureServices() });
    expect(usePaletteStore.getState().open).toBe(false);
    await userEvent.click(search());
    expect(usePaletteStore.getState().open).toBe(true);
  });
});

describe('rail tooltips (UR1)', () => {
  it('shows the label in a tooltip on hover and keeps the link name the label', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const link = within(moduleNav()).getByRole('link', { name: 'Tasks' });
    await userEvent.hover(link);
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Tasks');
    // The tooltip adds no second name: the link is still named by its label alone.
    expect(link).toHaveAccessibleName('Tasks');
  });

  it('shows a tooltip on the Inbox link too', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    await userEvent.hover(within(screen.getByRole('banner')).getByRole('link', { name: 'Inbox' }));
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Inbox');
  });
});

const project = (slug: string, off: readonly string[]) => ({
  id: `019a0000-0000-7000-8000-0000000000${slug.length.toString().padStart(2, '0')}`,
  slug,
  name: slug,
  role: 'member' as const,
  modules: ['tasks', 'meetings'].map((id) => ({ id, enabled: !off.includes(id) })),
});

describe('rail keyboard and focus (UR1)', () => {
  afterEach(() => {
    resetProjects();
  });

  it('tabs through brand, project switcher, search, modules in order, Inbox and account', async () => {
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: [project('default', []), project('halcyon', [])],
    });
    await renderApp('/halcyon/tasks', { services: createFixtureServices({ role: 'admin' }) });
    const user = userEvent.setup();
    const names = within(moduleNav())
      .getAllByRole('link')
      .map((a) => a.getAttribute('aria-label') ?? '');
    await user.tab();
    expect(document.activeElement).toHaveAccessibleName('Skip to content');
    for (const expected of ['Wrapt', /^Project: /, /^Search/, ...names, 'Inbox', /^Account menu/]) {
      await user.tab();
      expect(document.activeElement).toHaveAccessibleName(expected);
    }
  });

  it('opens a module with Enter', async () => {
    const { router } = await renderApp('/', {
      services: createFixtureServices({ role: 'admin' }),
    });
    const user = userEvent.setup();
    within(moduleNav()).getByRole('link', { name: 'Tasks' }).focus();
    await user.keyboard('{Enter}');
    await screen.findByRole('heading', { level: 1, name: 'Tasks' });
    expect(router.state.location.pathname).toBe('/tasks');
  });

  it('gives every control a visible focus style', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    for (const control of [
      ...within(moduleNav()).getAllByRole('link'),
      within(screen.getByRole('banner')).getByRole('link', { name: 'Inbox' }),
      screen.getByRole('button', { name: /^Search/ }),
      screen.getByRole('link', { name: 'Wrapt' }),
    ]) {
      expect(control.getAttribute('class')).toMatch(/focus-visible:/);
    }
  });
});

describe('rail layout (UR1)', () => {
  it('makes only the modules list scroll, so the other controls never shrink or scroll away', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const nav = moduleNav().getAttribute('class') ?? '';
    expect(nav).toContain('min-h-0');
    expect(nav).toContain('overflow-y-auto');
    for (const fixed of [
      screen.getByRole('link', { name: 'Wrapt' }),
      screen.getByRole('button', { name: /^Search/ }),
      within(screen.getByRole('banner')).getByRole('link', { name: 'Inbox' }),
      screen.getByRole('button', { name: /^Account menu/ }),
    ]) {
      expect(fixed.getAttribute('class')).toContain('flex-none');
      expect(fixed.getAttribute('class')).not.toContain('overflow-y-auto');
    }
  });

  it('renders the Threads live dot inside the Threads link without changing its name', async () => {
    const modules = createFixtureModules().map((m) =>
      m.id === 'threads'
        ? {
            ...m,
            navIndicator: () => (
              <span role="img" aria-label="Agent threads running" className="size-1.5" />
            ),
          }
        : m,
    );
    await renderApp('/', { services: createFixtureServices({ role: 'admin', modules }) });
    const threads = within(moduleNav()).getByRole('link', { name: 'Threads' });
    expect(within(threads).getByRole('img', { name: 'Agent threads running' })).toBeInTheDocument();
    expect(threads).toHaveAccessibleName('Threads');
    expect(threads).toHaveAttribute('aria-label', 'Threads');
  });
});

describe('module rail in a project (PJ2)', () => {
  afterEach(() => {
    resetProjects();
  });

  it('lists only the modules that are on in the current project', async () => {
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: [project('default', []), project('halcyon', ['meetings'])],
    });
    await renderApp('/halcyon/tasks', { services: createFixtureServices() });
    const links = within(moduleNav()).getAllByRole('link');
    expect(links.map((a) => a.textContent)).toContain('Tasks');
    expect(links.map((a) => a.textContent)).not.toContain('Meetings');
  });

  it('shows every module and no switcher while isolation is off', async () => {
    initProjects({
      ...mockBootstrap,
      isolation: false,
      projects: [project('default', ['meetings'])],
    });
    await renderApp('/tasks', { services: createFixtureServices() });
    expect(
      within(moduleNav())
        .getAllByRole('link')
        .map((a) => a.textContent),
    ).toContain('Meetings');
    expect(screen.queryByRole('button', { name: /^Project: / })).toBeNull();
  });
});
