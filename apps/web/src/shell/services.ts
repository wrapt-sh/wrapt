import type { Bootstrap } from '@wrapt/api-client/platform';
import { use } from 'react';
import { createStubApi, type PlatformApi } from '@/data/api';
import { release as appRelease } from '@/release';
import { createMockRefResolver } from './mocks/resolver';
import { createMockSearchProvider } from './mocks/search';
import { mockBootstrap, mockUser } from './mocks/user';
import { NAV, type NavConfig } from './nav.config';
import { validateNavConfig } from './nav/model';
import { modules as appModules } from '@/modules';
import { setModuleIcons } from './frame/icons';
import { registry as appRegistry } from './modules';
import type { BootstrapProject } from './projects/store';
import { createOnboardingGate, onboardingStateOf, type OnboardingGate } from './onboarding/state';
import { createLocalPrefs, type LocalPrefs } from './prefs';
import { createSetupGate, setupPendingOf, type SetupGate } from './setup/state';
import type { PluginProblem, PluginScreens } from './plugin-host/installed';
import { pluginAvailabilityQuery, type PluginAvailabilityList } from './plugins/queries';
import { availabilityClient, pluginIsOn, pluginStateIn } from './plugins/use-plugin-enabled';
import { createHttpRefResolver } from './refs/http-resolver';
import type { RefResolver } from './refs/types';
import { createModuleRegistry, type ModuleRegistry } from './registry';
import { ShellServicesContext } from './services-context';
import type { ModuleManifest } from './sdk/manifest';
import type { EnvironmentInfo } from './system/status-store';
import { createHttpSearchProvider } from './search/http-search';
import type { SearchProvider } from './search/types';
import { userFromBootstrap, type CurrentUser } from './user';

/** Everything the shell needs from outside the router tree, passed through the router context. */
export interface ShellServices {
  /** From `src/modules/index.ts`. */
  registry: ModuleRegistry;
  /** `src/shell/nav.config.ts`. */
  nav: NavConfig;
  /** `GET /api/v1/refs/{ref}` over the API (D25); tests and stories get an in-process mock. */
  refs: RefResolver;
  /** `GET /api/v1/search` (ADR-0011 shape); the app's services use the HTTP provider, tests and stories the mock. */
  search: SearchProvider;
  /** Bootstrap later; a mock until KR3/KR10. */
  user: CurrentUser;
  /** Feature flags that are on for the user (module gates read them). */
  features: readonly string[];
  /** Two client-side stores (`wrapt.shortcuts.single-key`, `wrapt.palette.recent`). */
  prefs: LocalPrefs;
  /** For `mod` and key labels. */
  platform: 'mac' | 'other';
  /** The platform endpoints (bootstrap, `/me`, admin); typed methods over the app's transport. */
  api: PlatformApi;
  /** The environment banner's data (`bootstrap.environment` + release); absent in tests. */
  environment: EnvironmentInfo | undefined;
  /** This page's release (`__HARNESS_RELEASE__`). */
  release: string;
  /** What `GET /api/v1/bootstrap` answered when the page booted. */
  bootstrap: Bootstrap;
  /**
   * Whether project isolation is on (`bootstrap.isolation`): the switcher, `/<slug>` URLs and the
   * project nav are used only then (ADR-0112 rollout gate). Absent in fixture services: off.
   */
  isolation?: boolean;
  /** The caller's active projects (`bootstrap.projects`). Absent in fixture services: none. */
  projects?: readonly BootstrapProject[];
  /**
   * Whether the person is held on the first-run checklist (ADR-0109). Absent means never pending
   * (fixture services); the app's services always carry it.
   */
  onboarding?: OnboardingGate;
  /**
   * Whether an admin is held on setup (`bootstrap.setup_pending`, ADR-0120). Absent
   * means never pending (fixture services); the app's services always carry it.
   */
  setup?: SetupGate;
  /** The installed plugins whose screens did not load, by id. Absent means none. */
  pluginProblems?: ReadonlyMap<string, PluginProblem>;
  /** What was left out of plugins whose other screens are here, by id. Absent means nothing. */
  pluginRefusals?: PluginScreens['refused'];
}

export function detectPlatform(): ShellServices['platform'] {
  const nav = globalThis.navigator as Navigator | undefined;
  const hint =
    (nav as (Navigator & { userAgentData?: { platform?: string } }) | undefined)?.userAgentData
      ?.platform ??
    nav?.platform ??
    '';
  return /mac|iphone|ipad/i.test(hint) ? 'mac' : 'other';
}

export interface ShellServicesDeps {
  api: PlatformApi;
  /** Defaults to this page's release. */
  release?: string;
  /** Defaults to `src/modules/index.ts`; tests pass fixture manifests. */
  modules?: readonly ModuleManifest[];
  /** The screens of the plugins that this page loaded (`plugin-host/load.ts`). */
  plugins?: PluginScreens | undefined;
  platform?: ShellServices['platform'];
}

/**
 * The manifests of the enabled modules (plan D9): those whose ids are in `enabled`, or all when
 * `enabled` is absent. A tab whose parent is a known module that is disabled goes too; a tab whose
 * parent is not built yet (Loops before Threads merges) stays, and shows under its own title.
 */
export function enabledManifests(
  manifests: readonly ModuleManifest[],
  enabled: readonly string[] | undefined,
): ModuleManifest[] {
  if (enabled === undefined) return [...manifests];
  const ids = new Set<string>(enabled);
  const known = new Set<string>(manifests.map((m) => m.id));
  let kept = manifests.filter((m) => ids.has(m.id));
  for (;;) {
    const present = new Set<string>(kept.map((m) => m.id));
    const next = kept.filter((m) => {
      const nav = { ...m.nav, ...NAV.overrides[m.id] } as { placement: string; parent?: string };
      if (nav.placement !== 'tab') return true;
      return nav.parent !== undefined && (present.has(nav.parent) || !known.has(nav.parent));
    });
    if (next.length === kept.length) return kept;
    kept = next;
  }
}

/**
 * The manifests of a page: the enabled modules of the build and those of the loaded plugins. A
 * plugin that the start data names is on, whatever the module list says.
 */
export function pageManifests(
  bootstrap: Pick<Bootstrap, 'modules'>,
  plugins: Pick<PluginScreens, 'modules'> | undefined,
  modules: readonly ModuleManifest[] = appModules,
): ModuleManifest[] {
  if (!plugins) return enabledManifests(modules, bootstrap.modules);
  const enabled = [...bootstrap.modules, ...plugins.modules.map((m) => m.id)];
  return enabledManifests([...modules, ...plugins.modules], enabled);
}

/** The services of the running app: everything about the user comes from bootstrap. */
export function createShellServices(
  bootstrap: Bootstrap,
  { api, release = appRelease, modules = appModules, plugins, platform }: ShellServicesDeps,
): ShellServices {
  const user = userFromBootstrap(bootstrap);
  const registry = createModuleRegistry(pageManifests(bootstrap, plugins, modules));
  setModuleIcons(registry.modules);
  validateNavConfig(registry, NAV);
  return {
    registry,
    nav: NAV,
    refs: createHttpRefResolver(api, (plugin) => {
      // Known from the last availability read; before the first read nothing is off.
      const state = pluginStateIn(
        availabilityClient().getQueryData<PluginAvailabilityList>(
          pluginAvailabilityQuery(api).queryKey,
        ),
        plugin,
      );
      return !pluginIsOn(state, plugin, registry.modules);
    }),
    search: createHttpSearchProvider(api),
    user,
    features: bootstrap.features,
    prefs: createLocalPrefs({ user }),
    platform: platform ?? detectPlatform(),
    api,
    environment: {
      name: bootstrap.environment.name,
      release: bootstrap.release.version,
      data_mode: bootstrap.environment.data_mode,
    },
    release,
    bootstrap,
    isolation: bootstrap.isolation,
    projects: bootstrap.projects,
    onboarding: createOnboardingGate(onboardingStateOf(bootstrap)),
    setup: createSetupGate(setupPendingOf(bootstrap)),
    ...(plugins ? { pluginProblems: plugins.problems, pluginRefusals: plugins.refused } : {}),
  };
}

/** The services of tests and stories: the app's registry, the mocks and an API stub (`createStubApi`). */
export function createDefaultShellServices(): ShellServices {
  const user = mockUser;
  validateNavConfig(appRegistry, NAV);
  return {
    registry: appRegistry,
    nav: NAV,
    refs: createMockRefResolver({ user, delayMs: 120 }),
    search: createMockSearchProvider({ user }),
    user,
    features: mockBootstrap.features,
    prefs: createLocalPrefs({ user }),
    platform: detectPlatform(),
    api: createStubApi(),
    environment: undefined,
    release: appRelease,
    bootstrap: mockBootstrap,
    isolation: mockBootstrap.isolation,
    projects: mockBootstrap.projects,
    onboarding: createOnboardingGate(onboardingStateOf(mockBootstrap)),
  };
}

export { ShellServicesContext };

/** The shell services for components. Loaders and `beforeLoad` read `context.shell` instead. */
export function useShellServices(): ShellServices {
  const services = use(ShellServicesContext);
  if (!services) throw new Error('useShellServices needs a ShellServicesContext provider');
  return services;
}
