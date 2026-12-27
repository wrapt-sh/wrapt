import { screen, waitFor, within } from '@testing-library/react';
import { lazy } from 'react';
import { describe, expect, it, vi } from 'vitest';
import type { ModuleId, ModuleManifest, SlotComponent } from '@/shell/sdk';
import { createFixtureServices } from '@/test/fixtures/services';
import { createFixtureModules } from '@/test/fixtures/modules';
import { renderApp } from '@/test/render-app';

/*
 * Module slots of the frame (AG6b D13): status items in the module rail (SHL-FR-04), tab counts in
 * the view bar (SHL-FR-03) and the nav indicator of a top module.
 */

const text =
  (label: string): SlotComponent =>
  () => <span>{label}</span>;

const lazyText = (label: string): SlotComponent =>
  lazy(() => Promise.resolve({ default: () => <span>{label}</span> }));

function boom(): never {
  throw new Error('slot failed');
}

type Patch = Partial<Record<ModuleId, Partial<ModuleManifest>>>;

function withPatches(patch: Patch, options: { crmFeature?: boolean } = {}): ModuleManifest[] {
  return createFixtureModules(options).map((m) => ({ ...m, ...patch[m.id] }));
}

const render = (patch: Patch, url = '/', role: 'admin' | 'guest' = 'admin') =>
  renderApp(url, { services: createFixtureServices({ role, modules: withPatches(patch) }) });

const statusBar = () => document.querySelector('[data-rail="status"]');
const moduleNav = () => screen.getByRole('navigation', { name: 'Modules' });

describe('status items in the module rail @SHL-FR-04', () => {
  it('renders items between the module nav and the Inbox button, ordered by order then module', async () => {
    await render({
      tasks: { statusItems: [{ id: 'b', order: 20, Item: text('Tasks B') }] },
      meetings: {
        statusItems: [
          { id: 'a', order: 10, Item: text('Meetings A') },
          { id: 'c', order: 20, Item: text('Meetings C') },
        ],
      },
    });
    const bar = statusBar();
    expect(bar).not.toBeNull();
    // The rail has no width rule that hides the items (SHL-FR-04, UR1).
    expect(bar?.className ?? '').not.toMatch(/(^|\s)(\S*:)?hidden(\s|$)/);
    expect([...(bar?.children ?? [])].map((el) => el.textContent)).toEqual([
      'Meetings A',
      'Tasks B',
      'Meetings C',
    ]);
    const header = screen.getByRole('banner');
    const nodes = [
      ...header.querySelectorAll(
        'nav[aria-label="Modules"], [data-rail="status"], a[href="/inbox"]',
      ),
    ];
    expect(
      nodes.map((n) => n.getAttribute('data-rail') ?? n.getAttribute('href') ?? 'nav'),
    ).toEqual(['nav', 'status', '/inbox']);
  });

  it('shows at most three items', async () => {
    await render({
      tasks: {
        statusItems: [1, 2, 3, 4, 5].map((n) => ({
          id: `i${String(n)}`,
          order: n,
          Item: text(`Item ${String(n)}`),
        })),
      },
    });
    expect([...(statusBar()?.children ?? [])].map((el) => el.textContent)).toEqual([
      'Item 1',
      'Item 2',
      'Item 3',
    ]);
  });

  it('is not hidden below 1320 px: the rail shows the items at every width (UR1)', async () => {
    await render({ tasks: { statusItems: [{ id: 'a', order: 1, Item: text('Visible') }] } });
    expect(statusBar()?.className).not.toContain('@max-[1319px]:hidden');
  });

  it('renders nothing extra when no module has items', async () => {
    await render({});
    expect(statusBar()).toBeNull();
  });

  it('loads a lazy item without blocking the bar', async () => {
    await render({ tasks: { statusItems: [{ id: 'a', order: 1, Item: lazyText('Lazy item') }] } });
    expect(await screen.findByText('Lazy item')).toBeVisible();
    expect(within(moduleNav()).getByRole('link', { name: 'Home' })).toBeVisible();
  });

  it('isolates a failing item: the others and the bar keep working', async () => {
    const error = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await render({
      tasks: {
        statusItems: [
          { id: 'bad', order: 1, Item: boom },
          { id: 'ok', order: 2, Item: text('Healthy') },
        ],
      },
    });
    expect(await screen.findByText('Healthy')).toBeVisible();
    expect(within(moduleNav()).getByRole('link', { name: 'Tasks' })).toBeVisible();
    expect(screen.queryByRole('alert')).toBeNull();
    error.mockRestore();
  });

  it('takes no item from a module the viewer cannot see', async () => {
    await render(
      {
        crm: { statusItems: [{ id: 'a', order: 1, Item: text('CRM item') }] },
        tasks: { statusItems: [{ id: 'a', order: 2, Item: text('Tasks item') }] },
      },
      '/',
      'guest',
    );
    expect(await screen.findByText('Tasks item')).toBeVisible();
    expect(screen.queryByText('CRM item')).toBeNull();
  });
});

describe('tab counts in the view bar @SHL-FR-03', () => {
  const tabs = (Count?: SlotComponent) =>
    [
      { id: 'all', label: 'Meetings', to: '/meetings', order: 10, ...(Count ? { Count } : {}) },
      { id: 'actions', label: 'Action items', to: '/meetings/actions', order: 20 },
    ] as const;

  it('renders a Count after the label, inside the tab link, lazily', async () => {
    await render({ meetings: { tabs: tabs(lazyText('7')) } }, '/meetings');
    const nav = await screen.findByRole('navigation', { name: 'Meetings sections' });
    const link = await within(nav).findByRole('link', { name: 'Meetings 7' });
    expect(link).toHaveAttribute('href', '/meetings');
    expect(within(link).getByText('7').parentElement?.className).toContain('tabular-nums');
    expect(within(nav).getByRole('link', { name: 'Action items' })).toBeVisible();
  });

  it('renders tabs without a Count exactly as before', async () => {
    await render({ meetings: { tabs: tabs() } }, '/meetings');
    const nav = await screen.findByRole('navigation', { name: 'Meetings sections' });
    for (const link of within(nav).getAllByRole('link')) {
      expect(link.querySelector('span')).toBeNull();
    }
    expect(within(nav).getByRole('link', { name: 'Meetings' })).toBeVisible();
  });

  it('keeps the bar when a Count fails', async () => {
    const error = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await render({ meetings: { tabs: tabs(boom) } }, '/meetings');
    const nav = await screen.findByRole('navigation', { name: 'Meetings sections' });
    expect(within(nav).getByRole('link', { name: 'Meetings' })).toBeVisible();
    error.mockRestore();
  });
});

describe('nav indicator', () => {
  it('renders inside the module item, lazily, for a visible top module', async () => {
    const Dot = lazy(() =>
      Promise.resolve({ default: () => <span data-testid="dot" title="Running" /> }),
    );
    await render({ meetings: { navIndicator: Dot } });
    const link = within(moduleNav()).getByRole('link', { name: 'Meetings' });
    await waitFor(() => {
      expect(within(link).getByTestId('dot')).toBeInTheDocument();
    });
    expect(
      within(moduleNav()).getByRole('link', { name: 'Tasks' }).querySelector('span:not(.sr-only)'),
    ).toBeNull();
  });

  it('is not rendered for a module the viewer cannot see, and a failure does not break the nav', async () => {
    const error = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await render(
      { crm: { navIndicator: text('hidden dot') }, tasks: { navIndicator: boom } },
      '/',
      'guest',
    );
    expect(within(moduleNav()).getByRole('link', { name: 'Tasks' })).toBeVisible();
    expect(screen.queryByText('hidden dot')).toBeNull();
    error.mockRestore();
  });
});
