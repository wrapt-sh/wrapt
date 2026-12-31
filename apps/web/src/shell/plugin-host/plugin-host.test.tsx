import type { Bootstrap } from '@wrapt/api-client/platform';
import { createMemoryHistory } from '@tanstack/react-router';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { boot, type BootHandle } from '@/boot/boot';
import { createFakeLocation } from '@/boot/location';
import { getDataLayer } from '@/data/current';
import { sessionStore } from '@/data/session';
import { mockBootstrap } from '@/shell/mocks/user';
import {
  contribute,
  defineExtensionPoint,
  taskExtrasPoint,
  useContributions,
  useTaskExtras,
} from '@/shell/sdk';
import type { PluginState } from '@/shell/plugins/queries';
import { createStatusStore } from '@/shell/system/status-store';
import { createVersionStore } from '@/shell/system/version-store';
import { ok, pluginAvailabilityApi, type Answer } from '@/test/plugin-availability';
import { entryOf, installed, memoryLoader } from '@/test/fixtures/run-time-plugins';
import { pluginRoute } from './plugin-route';

/** Boots the app at `url` with the installed `plugins`, whose entry files are `entries`. */
let handle: BootHandle | undefined;
let container: HTMLElement;

async function start(
  url: string,
  plugins: readonly object[],
  entries: Record<string, unknown>,
  {
    role = 'admin',
    answer = { current: ok({}) },
  }: { role?: Bootstrap['role']; answer?: { current: Answer } } = {},
) {
  const { loader } = memoryLoader(entries);
  const location = createFakeLocation(url);
  const { api } = pluginAvailabilityApi(answer);
  const bootstrap: Bootstrap = {
    ...mockBootstrap,
    role,
    modules: [],
    // Some tests send a damaged description, which the type of the API does not allow.
    plugins: plugins as NonNullable<Bootstrap['plugins']>,
  };
  api.getBootstrap = () => Promise.resolve(bootstrap);
  await act(async () => {
    handle = await boot({
      container,
      location,
      api,
      history: createMemoryHistory({ initialEntries: [url] }),
      version: createVersionStore('dev'),
      status: createStatusStore(),
      modules: [],
      pluginLoader: loader,
    });
  });
  return { loader, location };
}

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  vi.spyOn(console, 'error').mockImplementation(() => undefined);
});
afterEach(() => {
  handle?.unmount();
  handle = undefined;
  container.remove();
  sessionStore.getState().reset();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const AVAILABILITY = ['shell', 'aux', 'plugin_availability'];
/** The first page of a file also waits for the app's own code. */
const rail = () => screen.findByRole('navigation', { name: 'Modules' }, { timeout: 5000 });

describe('the app with plugins that are loaded while it runs', () => {
  it('loads nothing when no plugin is installed', async () => {
    const { loader } = await start('/', [], {});
    await rail();
    expect(loader.provideShared).not.toHaveBeenCalled();
    expect(loader.preload).not.toHaveBeenCalled();
  });

  it('shows the module in the menu and its pages under its address', async () => {
    const user = userEvent.setup();
    await start('/counters/CT-7', [installed('counters')], { counters: entryOf('counters') });
    expect(await screen.findByRole('heading', { name: 'Item CT-7' })).toBeVisible();
    await user.click(within(await rail()).getByRole('link', { name: 'Counters' }));
    expect(await screen.findByRole('heading', { name: 'All counters' })).toBeVisible();
  });

  it('hides it as soon as an admin switches the plugin off', async () => {
    const answer = { current: ok({ counters: 'enabled' }) };
    await start(
      '/counters',
      [installed('counters')],
      { counters: entryOf('counters') },
      { answer },
    );
    expect(await screen.findByRole('heading', { name: 'All counters' })).toBeVisible();
    answer.current = ok({ counters: 'disabled' });
    await act(async () => {
      await getDataLayer().queryClient.refetchQueries({ queryKey: AVAILABILITY });
    });
    expect(await screen.findByRole('heading', { name: 'Counters is not available' })).toBeVisible();
    expect(within(await rail()).queryByRole('link', { name: 'Counters' })).toBeNull();
  });
});

describe('a page that was opened before a plugin was there', () => {
  const again = async (answer: { current: Answer }, next: Record<string, PluginState>) => {
    answer.current = ok(next);
    await act(async () => {
      await getDataLayer().queryClient.refetchQueries({ queryKey: AVAILABILITY });
    });
  };

  it('says what the server says about one of our plugins', async () => {
    const user = userEvent.setup();
    const answer: { current: Answer } = { current: ok({}) };
    const { location } = await start('/tasks', [], {}, { answer });
    expect(await screen.findByRole('heading', { name: 'Tasks is not installed' })).toBeVisible();
    await again(answer, { tasks: 'disabled' });
    expect(await screen.findByRole('heading', { name: 'Tasks is not available' })).toBeVisible();
    await again(answer, { tasks: 'enabled' });
    const heading = { name: 'Tasks is not on this page yet' };
    expect(await screen.findByRole('heading', heading)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    expect(location.navigations).toMatchObject([{ kind: 'reload' }]);
  });

  it('offers to load again when a plugin is added, and not for one that it has', async () => {
    const answer: { current: Answer } = {
      current: ok({ threads: 'enabled', counters: 'enabled' }),
    };
    const plugins: object[] = [installed('counters')];
    await start('/', plugins, { counters: entryOf('counters') }, { answer });
    await rail();
    await again(answer, { threads: 'enabled', counters: 'disabled' });
    await again(answer, { threads: 'enabled', counters: 'enabled' });
    expect(screen.queryByText('New version available')).toBeNull();
    // This one has no screens, so there is nothing to load.
    const more = { threads: 'enabled', counters: 'enabled', 'acme-hooks': 'enabled' } as const;
    await again(answer, more);
    expect(screen.queryByText('New version available')).toBeNull();
    plugins.push(installed('acme-notes'));
    await again(answer, { ...more, 'acme-notes': 'enabled' });
    expect(await screen.findByText('New version available')).toBeVisible();
  });
});

describe('a plugin that does not load', () => {
  it('keeps its place, says so, and tries again on demand', async () => {
    const user = userEvent.setup();
    const { location } = await start('/counters', [installed('counters'), installed('other')], {
      other: entryOf('other'),
    });
    expect(await screen.findByRole('heading', { name: 'Counters did not load' })).toBeVisible();
    const links = within(await rail());
    expect(links.getByRole('link', { name: 'Counters' })).toBeVisible();
    expect(links.getByRole('link', { name: 'Other' })).toBeVisible();

    const ask = vi.fn(() => Promise.resolve(new Response(null, { status: 404 })));
    vi.stubGlobal('fetch', ask);
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('Counters still cannot be reached.')).toBeVisible();
    expect(location.navigations).toEqual([]);

    ask.mockResolvedValue(new Response('', { status: 200 }));
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    await waitFor(() => {
      expect(location.navigations).toMatchObject([{ kind: 'reload' }]);
    });
    expect(ask).toHaveBeenLastCalledWith('/plugins/counters/1.0.0/entry.js', { cache: 'no-store' });
  });

  it.each([
    ['0.0.4', 'Counters needs an update', /was made for an older Wrapt/],
    ['2.0.0', 'Counters needs a newer Wrapt', /was made for a newer Wrapt/],
  ])('of SDK %s is refused with words, and nothing to try', async (sdk, heading, line) => {
    const plugin = installed('counters', { sdk });
    const { loader } = await start('/counters/CT-1', [plugin], { counters: entryOf('counters') });
    expect(await screen.findByRole('heading', { name: heading })).toBeVisible();
    expect(screen.getByText(line)).toHaveTextContent('Admin → Plugins says more.');
    expect(screen.queryByRole('button', { name: 'Try again' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Open Plugins' })).toBeVisible();
    expect(loader.importEntry).not.toHaveBeenCalled();
  });

  it('has two pages at one address: the app starts, and the place of the plugin says so', async () => {
    const entry = entryOf('counters');
    await start('/counters', [installed('counters'), installed('other')], {
      counters: { ...entry, routes: [...entry.routes, ...entryOf('counters').routes] },
      other: entryOf('other'),
    });
    expect(await screen.findByRole('heading', { name: 'Counters did not load' })).toBeVisible();
    expect(within(await rail()).getByRole('link', { name: 'Other' })).toBeVisible();
  });

  it('sends a member to an admin', async () => {
    const plugin = installed('counters', { sdk: '2.0.0' });
    await start('/counters', [plugin], {}, { role: 'member' });
    expect(await screen.findByText(/Ask a workspace admin\./)).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Open Plugins' })).toBeNull();
  });
});

describe('two plugins that add to each other', () => {
  const badge = defineExtensionPoint<{ text: string }>('host.badge', '1');
  const badgeV2 = defineExtensionPoint<{ label: string }>('host.badge', '2');

  const CountersOfTask = ({ taskKey }: { taskKey: string }) => <p>{`Counters of ${taskKey}`}</p>;

  function HostPage() {
    const extras = useTaskExtras();
    const badges = useContributions(badge);
    return (
      <>
        <h2>Host page</h2>
        {badges.map(({ module, impl }) => (
          <p key={module}>{`${module}: ${impl.text}`}</p>
        ))}
        {extras.map(({ module, Section }) =>
          Section ? <Section key={module} taskKey="T-9" taskType="dev" taskTitle="Ship" /> : null,
        )}
      </>
    );
  }
  const host = () => ({
    ...entryOf('host'),
    routes: [pluginRoute('/host/')({ component: HostPage })],
  });

  it('match by point and version, whichever loads first', async () => {
    const answer = { current: ok({ guest: 'enabled', newer: 'enabled' }) };
    await start(
      '/host',
      [installed('guest'), installed('newer'), installed('host')],
      {
        host: host(),
        guest: entryOf('guest', {
          contributes: [
            contribute(badge, { text: 'hello' }),
            contribute(taskExtrasPoint, {
              Section: CountersOfTask,
            }),
          ],
        }),
        newer: entryOf('newer', { contributes: [contribute(badgeV2, { label: 'x' })] }),
      },
      { answer },
    );
    expect(await screen.findByText('guest: hello')).toBeVisible();
    expect(screen.getByText('Counters of T-9')).toBeVisible();
    expect(screen.queryByText(/^newer/)).toBeNull();

    // The guest is switched off: what it added goes, the host stays.
    answer.current = ok({ guest: 'disabled' });
    await act(async () => {
      await getDataLayer().queryClient.refetchQueries({ queryKey: AVAILABILITY });
    });
    await waitFor(() => {
      expect(screen.queryByText('guest: hello')).toBeNull();
    });
    expect(screen.queryByText('Counters of T-9')).toBeNull();
    expect(screen.getByRole('heading', { name: 'Host page' })).toBeVisible();
  });
});
