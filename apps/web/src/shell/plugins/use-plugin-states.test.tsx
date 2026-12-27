import { act, renderHook, waitFor } from '@testing-library/react';
import { useEffect, type ReactNode } from 'react';
import { describe, expect, it } from 'vitest';
import { getDataLayer } from '@/data/current';
import { ShellServicesContext } from '@/shell/services-context';
import { createFixtureServices } from '@/test/fixtures/services';
import { ok, pluginAvailabilityApi, type Answer } from '@/test/plugin-availability';
import { PLUGIN_AVAILABILITY_POLL_MS, pluginAvailabilityQuery, type PluginState } from './queries';
import {
  isPluginEnabled,
  pluginDisabledModules,
  pluginOf,
  usePluginDisabledModules,
  usePluginEnabled,
  usePluginStates,
} from './use-plugin-states';

function setup(answer: { current: Answer }, role: 'member' | 'guest' = 'member') {
  const { request, api } = pluginAvailabilityApi(answer);
  const services = createFixtureServices({ role, api });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <ShellServicesContext value={services}>{children}</ShellServicesContext>
  );
  return { request, services, wrapper };
}

const KEY = ['shell', 'aux', 'plugin_availability'];

const refetch = () =>
  act(async () => {
    await getDataLayer().queryClient.refetchQueries({ queryKey: KEY });
  });

describe('plugin states helpers', () => {
  it('owns a module by its plugin, or by its id', () => {
    expect(pluginOf({ id: 'web' })).toBe('web');
    expect(pluginOf({ id: 'web', plugin: 'web-analytics' })).toBe('web-analytics');
  });

  it('counts everything not known to be off as enabled', () => {
    const states = new Map<string, PluginState>([
      ['crm', 'disabled'],
      ['loops', 'enabled'],
    ]);
    expect(isPluginEnabled(states, 'crm')).toBe(false);
    expect(isPluginEnabled(states, 'loops')).toBe(true);
    expect(isPluginEnabled(states, 'unlisted')).toBe(true);
    expect(isPluginEnabled(new Map(), 'crm')).toBe(true);
  });

  it('lists the modules of plugins that are not enabled, in registry order', () => {
    const modules = [{ id: 'tasks' }, { id: 'web', plugin: 'web-analytics' }, { id: 'crm' }];
    const states = new Map<string, PluginState>([
      ['web-analytics', 'maintenance'],
      ['crm', 'purged'],
      ['tasks', 'enabled'],
    ]);
    expect(pluginDisabledModules(modules, states)).toEqual(['web', 'crm']);
    expect(pluginDisabledModules(modules, new Map())).toEqual([]);
  });

  it('polls every 30 seconds and on window focus', () => {
    const { api } = pluginAvailabilityApi({ current: ok({}) });
    const options = pluginAvailabilityQuery(api);
    expect(options.refetchInterval).toBe(PLUGIN_AVAILABILITY_POLL_MS);
    expect(PLUGIN_AVAILABILITY_POLL_MS).toBe(30_000);
    expect(options.refetchOnWindowFocus).toBe(true);
    expect(options.queryKey).toEqual(KEY);
  });
});

describe('usePluginStates', () => {
  it('counts every plugin as enabled while the first read is pending', () => {
    const answer = { current: ok({ crm: 'disabled' }) };
    const { wrapper } = setup(answer);
    const { result } = renderHook(() => usePluginStates(), { wrapper });
    expect(result.current.size).toBe(0);
    expect(isPluginEnabled(result.current, 'crm')).toBe(true);
  });

  it('reads the states of the server', async () => {
    const answer = { current: ok({ crm: 'disabled', tasks: 'enabled' }) };
    const { wrapper, request } = setup(answer);
    const { result } = renderHook(() => usePluginStates(), { wrapper });
    await waitFor(() => {
      expect(result.current.get('crm')).toBe('disabled');
    });
    expect(result.current.get('tasks')).toBe('enabled');
    expect(request).toHaveBeenCalledWith(
      'GET',
      '/api/v1/plugins/availability',
      expect.objectContaining({}),
    );
  });

  it('treats a refused read (403) as all enabled', async () => {
    const { wrapper, request } = setup({ current: { kind: 'status', status: 403 } });
    const { result } = renderHook(() => usePluginStates(), { wrapper });
    await waitFor(() => {
      expect(request).toHaveBeenCalled();
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(result.current.size).toBe(0);
    expect(isPluginEnabled(result.current, 'crm')).toBe(true);
  });

  it('treats a failed read as all enabled', async () => {
    const { wrapper, request } = setup({ current: { kind: 'network' } });
    const { result } = renderHook(() => usePluginStates(), { wrapper });
    await waitFor(() => {
      expect(request).toHaveBeenCalled();
    });
    expect(result.current.size).toBe(0);
  });

  it('shows a guest every module while the server refuses the read', async () => {
    const { wrapper, request } = setup({ current: { kind: 'status', status: 403 } }, 'guest');
    const { result } = renderHook(() => usePluginDisabledModules(), { wrapper });
    await waitFor(() => {
      expect(request).toHaveBeenCalled();
    });
    expect(result.current).toEqual([]);
  });

  it('moves a module out and back without a remount, and keeps the last answer when a refresh fails', async () => {
    const answer = { current: ok({ meetings: 'enabled' }) };
    const { wrapper } = setup(answer);
    let mounts = 0;
    const { result } = renderHook(
      () => {
        useEffect(() => {
          mounts += 1;
        }, []);
        return usePluginDisabledModules();
      },
      { wrapper },
    );
    await waitFor(() => {
      expect(getDataLayer().queryClient.getQueryData(KEY)).toBeDefined();
    });
    expect(result.current).toEqual([]);

    answer.current = ok({ meetings: 'disabled' });
    await refetch();
    await waitFor(() => {
      expect(result.current).toEqual(['meetings']);
    });

    // A failed refresh keeps the last successful answer.
    answer.current = { kind: 'network' };
    await refetch();
    expect(result.current).toEqual(['meetings']);

    answer.current = ok({ meetings: 'enabled' });
    await refetch();
    await waitFor(() => {
      expect(result.current).toEqual([]);
    });
    expect(mounts).toBe(1);
  });
});

describe('usePluginEnabled (PL5)', () => {
  it('is true while the first read is pending and after a failed read', async () => {
    const { wrapper, request } = setup({ current: { kind: 'network' } });
    const { result } = renderHook(() => usePluginEnabled('meetings'), { wrapper });
    expect(result.current).toBe(true);
    await waitFor(() => {
      expect(request).toHaveBeenCalled();
    });
    expect(result.current).toBe(true);
  });

  it('is false once the server says the plugin is not enabled, and only for that plugin', async () => {
    const { wrapper } = setup({ current: ok({ meetings: 'maintenance', crm: 'enabled' }) });
    const { result } = renderHook(
      () => ({ meetings: usePluginEnabled('meetings'), crm: usePluginEnabled('crm') }),
      { wrapper },
    );
    await waitFor(() => {
      expect(result.current.meetings).toBe(false);
    });
    expect(result.current.crm).toBe(true);
  });

  it('is true and asks for nothing where no shell services are installed', () => {
    const { result } = renderHook(() => usePluginEnabled('meetings'));
    expect(result.current).toBe(true);
  });
});
