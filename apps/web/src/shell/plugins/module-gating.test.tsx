import { act, renderHook, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { getDataLayer, setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { createQueryClient } from '@/query-client';
import { NAV } from '@/shell/nav.config';
import { buildNav } from '@/shell/nav/model';
import { createGlobalBindings } from '@/shell/keyboard/global-shortcuts';
import { useProjectModules } from '@/shell/projects/current';
import { ShellServicesContext } from '@/shell/services-context';
import { createFixtureServices } from '@/test/fixtures/services';
import { mockPhone } from '@/test/phone';
import { ok, pluginAvailabilityApi } from '@/test/plugin-availability';
import { renderApp } from '@/test/render-app';

const moduleNav = () => screen.getByRole('navigation', { name: 'Modules' });
const KEY = ['shell', 'aux', 'plugin_availability'];

describe('a module of a plugin that is not enabled (desktop)', () => {
  it('leaves the module rail and shows "not available" by name on its route', async () => {
    const { api } = pluginAvailabilityApi({ current: ok({ meetings: 'disabled' }) });
    await renderApp('/meetings', { services: createFixtureServices({ role: 'admin', api }) });
    expect(
      await screen.findByRole('heading', { name: 'Meetings is not available' }),
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(within(moduleNav()).queryByRole('link', { name: 'Meetings' })).toBeNull();
    });
    expect(within(moduleNav()).getByRole('link', { name: 'Tasks' })).toBeInTheDocument();
    // No raw id on the page.
    expect(screen.queryByText(/plugin_unavailable|meetings\b.*disabled/)).toBeNull();
  });

  it('keeps every module while the install state is unknown (the server refused the read)', async () => {
    const { api, request } = pluginAvailabilityApi({ current: { kind: 'status', status: 403 } });
    await renderApp('/', { services: createFixtureServices({ role: 'guest', api }) });
    await waitFor(() => {
      expect(request).toHaveBeenCalled();
    });
    expect(within(moduleNav()).getByRole('link', { name: 'Home' })).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: /is not available/ })).toBeNull();
  });

  it('brings the module back when the plugin is enabled again, without a reload', async () => {
    const answer = { current: ok({ meetings: 'disabled' }) };
    const { api } = pluginAvailabilityApi(answer);
    await renderApp('/', { services: createFixtureServices({ role: 'admin', api }) });
    await waitFor(() => {
      expect(within(moduleNav()).queryByRole('link', { name: 'Meetings' })).toBeNull();
    });
    answer.current = ok({ meetings: 'enabled' });
    await act(async () => {
      await getDataLayer().queryClient.refetchQueries({ queryKey: KEY });
    });
    await waitFor(() => {
      expect(within(moduleNav()).getByRole('link', { name: 'Meetings' })).toBeInTheDocument();
    });
  });
});

describe('a module of a plugin that is not enabled (phone)', () => {
  let restore: () => void;
  beforeEach(() => {
    localStorage.clear();
    restore = mockPhone();
  });
  afterEach(() => {
    restore();
  });

  it('leaves the More sheet', async () => {
    const { api } = pluginAvailabilityApi({ current: ok({ meetings: 'disabled' }) });
    await renderApp('/', { services: createFixtureServices({ role: 'admin', api }) });
    const tabs = screen.getByRole('navigation', { name: 'Primary' });
    await userEvent.click(within(tabs).getByRole('button', { name: 'More' }));
    const sheet = await screen.findByRole('dialog', { name: 'More' });
    await waitFor(() => {
      expect(within(sheet).queryByRole('link', { name: 'Meetings' })).toBeNull();
    });
    expect(within(sheet).getByRole('link', { name: 'Notes' })).toBeInTheDocument();
  });

  it('leaves the tab bar', async () => {
    const { api } = pluginAvailabilityApi({ current: ok({ tasks: 'disabled' }) });
    await renderApp('/', { services: createFixtureServices({ role: 'admin', api }) });
    const tabs = screen.getByRole('navigation', { name: 'Primary' });
    await waitFor(() => {
      expect(within(tabs).queryByRole('link', { name: 'Tasks' })).toBeNull();
    });
    expect(within(tabs).getByRole('link', { name: 'Home' })).toBeInTheDocument();
  });
});

describe('palette and shortcuts', () => {
  const wrapperFor = (services: ReturnType<typeof createFixtureServices>) =>
    function Wrapper({ children }: { children: ReactNode }) {
      return <ShellServicesContext value={services}>{children}</ShellServicesContext>;
    };

  it('drops the commands of a disabled plugin from the palette sources', async () => {
    // Queries read the data layer when they run; a bare hook render brings none of its own.
    const { api } = pluginAvailabilityApi({ current: ok({ meetings: 'disabled' }) });
    const services = createFixtureServices({ role: 'admin', api });
    // Built as `renderApp` builds it: the layer reads the services' registry and viewer.
    const layer = createDataLayer(createQueryClient(), {
      registry: services.registry,
      viewer: () => ({ role: services.user.role, features: services.features }),
    });
    setDataLayer(layer);
    const { result } = renderHook(() => useProjectModules().map((m) => m.id), {
      wrapper: wrapperFor(services),
    });
    // Until the first answer every module counts as enabled.
    expect(result.current).toContain('meetings');
    await waitFor(() => {
      expect(result.current).not.toContain('meetings');
    });
    expect(result.current).toContain('tasks');
    setDataLayer(undefined);
    layer.dispose();
  });

  it('binds no "g" shortcut for a module that is not in the navigation model', () => {
    const services = createFixtureServices({ role: 'admin' });
    const viewer = { role: 'admin' as const };
    const withMeetings = buildNav(services.registry, NAV, viewer);
    const without = buildNav(services.registry, NAV, viewer, ['meetings']);
    const keys = (nav: typeof withMeetings) =>
      createGlobalBindings({
        nav,
        isVisible: () => true,
        go: () => undefined,
        togglePalette: () => undefined,
        openHelp: () => undefined,
      }).map((b) => b.keys);
    expect(keys(withMeetings)).toContain('g m');
    expect(keys(without)).not.toContain('g m');
    expect(keys(without)).toContain('g t');
  });

  it('binds no "Go to My tasks" shortcut or Tasks tab when Tasks is not in the navigation model (PL7-0)', () => {
    const services = createFixtureServices({ role: 'admin' });
    const viewer = { role: 'admin' as const };
    const keys = (hidden: string[]) =>
      createGlobalBindings({
        nav: buildNav(services.registry, NAV, viewer, hidden),
        isVisible: () => true,
        go: () => undefined,
        togglePalette: () => undefined,
        openHelp: () => undefined,
      }).map((b) => b.keys);
    expect(keys([])).toContain('g y');
    expect(keys(['tasks'])).not.toContain('g y');
  });
});
