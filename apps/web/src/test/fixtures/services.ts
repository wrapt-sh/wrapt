import { createStubApi, type PlatformApi } from '@/data/api';
import { release } from '@/release';
import { mockBootstrap } from '@/shell/mocks/user';
import { createMockRefResolver } from '@/shell/mocks/resolver';
import { createMockSearchProvider } from '@/shell/mocks/search';
import { NAV, type NavConfig } from '@/shell/nav.config';
import { createLocalPrefs } from '@/shell/prefs';
import { createModuleRegistry } from '@/shell/registry';
import type { Role } from '@/shell/sdk';
import type { ShellServices } from '@/shell/services';
import type { CurrentUser } from '@/shell/user';
import { fixtureModules } from './modules';

export function fixtureUser(role: Role, dataClasses?: readonly string[]): CurrentUser {
  const classes = dataClasses ?? (role === 'admin' ? ['dc:crm.pii'] : []);
  return {
    id: `u-${role}`,
    name: role === 'guest' ? 'Gwen Guest' : 'Maya Lind',
    handle: role === 'guest' ? '@gwen' : '@maya',
    role,
    dataClasses: classes,
  };
}

export interface FixtureServicesOptions {
  role?: Role;
  /** The viewer's id, when a test needs it to match the mock server's user. */
  userId?: string;
  dataClasses?: readonly string[];
  features?: readonly string[];
  modules?: Parameters<typeof createModuleRegistry>[0];
  /** Mock resolver delay in ms. */
  resolveDelayMs?: number;
  /** Mock search delay in ms; fixed so tests do not depend on jitter. */
  searchDelayMs?: number;
  platform?: ShellServices['platform'];
  /** Navigation overrides; default is the app's `NAV` (Loops as a tab under Threads). */
  nav?: NavConfig;
  /** The platform API; default: a stub where only saving preferences works (`createStubApi`). */
  api?: PlatformApi;
  /** Make the resolver reject. */
  failResolve?: () => Error | undefined;
  /** What was left out of plugins that this page loaded. */
  pluginRefusals?: ShellServices['pluginRefusals'];
}

/** Fixture services: the fixture modules, the mocks, and a user of the given role. */
export function createFixtureServices(options: FixtureServicesOptions = {}): ShellServices {
  const base = fixtureUser(options.role ?? 'member', options.dataClasses);
  const user = options.userId === undefined ? base : { ...base, id: options.userId };
  return {
    registry: createModuleRegistry(options.modules ?? fixtureModules),
    nav: options.nav ?? NAV,
    refs: createMockRefResolver({
      user,
      delayMs: options.resolveDelayMs ?? 0,
      ...(options.failResolve ? { fail: options.failResolve } : {}),
    }),
    search: createMockSearchProvider({ user, delayMs: options.searchDelayMs ?? 0 }),
    user,
    features: options.features ?? [],
    prefs: createLocalPrefs({ user }),
    platform: options.platform ?? 'other',
    api: options.api ?? createStubApi(),
    environment: undefined,
    release,
    bootstrap: {
      ...mockBootstrap,
      user: { ...mockBootstrap.user, id: user.id, display_name: user.name, handle: user.handle },
      role: user.role,
    },
    ...(options.pluginRefusals ? { pluginRefusals: options.pluginRefusals } : {}),
  };
}
