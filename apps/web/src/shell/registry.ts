import { entityKey } from '@wrapt/api-client/query';
import { parseRef, refIdentity } from '@wrapt/api-client/refs';
import { ADMIN_GROUPS } from './admin/sections';
import { isModuleVisible, type Viewer } from './gating';
import type {
  AnyRefSpec,
  ExternalRefSpec,
  ModuleId,
  ModuleManifest,
  RefRoute,
  RefSpec,
  SectionSpec,
} from './sdk/manifest';

/** Paths the shell owns (ADR-0026 route table) and server paths (ADR-0020 hosting). */
const RESERVED_PATHS: readonly string[] = [
  '/',
  '/inbox',
  '/search',
  '/r',
  '/settings',
  '/welcome',
  '/invite',
  '/login',
  '/admin',
  '/api',
  '/auth',
  '/setup',
  '/mcp',
];

/**
 * Refs the shell owns (ADR-0008, ADR-0090). `PC-88` is a proposed change, shown in the review
 * tab of the Inbox; no module can claim the prefix.
 */
const SHELL_REF_SPECS: readonly RefSpec<'shell'>[] = [
  {
    prefix: 'PC',
    kind: 'proposal',
    route: (ref) => ({ to: '/inbox/$tab', params: { tab: 'review' }, search: { item: ref } }),
    collection: 'proposals',
    entityQuery: (ref) => ({
      queryKey: entityKey('shell', ref) as readonly ['shell', 'entity', string],
    }),
    ChipIcon: () => null,
  },
];

/** Launch mode ids the shell registers itself (Ask, HL6); no module can claim them. */
const SHELL_LAUNCH_IDS: readonly string[] = ['ask'];

const BASE_PATH_FORMAT = /^\/[a-z][a-z0-9-]*$/;
const PREFIX_FORMAT = /^[A-Z]{1,4}$/;
const COLLECTION_FORMAT = /^[a-z][a-z0-9_]*$/;
const NAMESPACE_FORMAT = /^[a-z][a-z0-9_]*$/;
const SLOT_ID_FORMAT = /^[a-z][a-z0-9-]*$/;

/** A section of Admin or Settings in the shell's navigation. */
export interface SectionEntry {
  module: ModuleManifest;
  section: SectionSpec;
  /** `/<surface>/<module>.<section>`. */
  path: string;
}

/** Thrown when a manifest violates a registry rule. The message names the module and the rule. */
export class ModuleRegistryError extends Error {
  constructor(moduleId: string, message: string) {
    super(`Module "${moduleId}": ${message}`);
    this.name = 'ModuleRegistryError';
  }
}

export interface ModuleRegistry {
  /** Manifests in input order. */
  readonly modules: readonly ModuleManifest[];
  get: (id: ModuleId) => ModuleManifest | undefined;
  /** Top-placement modules, sorted by `nav.order`, then label. */
  navEntries: () => readonly ModuleManifest[];
  /** Modules the viewer may see (role and feature gates), in input order. */
  visibleModules: (viewer: Viewer) => readonly ModuleManifest[];
  /** The spec of a prefix: a module's, or the shell's (`PC`). */
  refSpecFor: (prefix: string) => AnyRefSpec | undefined;
  /** Every ref spec: the shell's (`PC`) first, then the modules' in input order. */
  refSpecs: () => readonly AnyRefSpec[];
  /** The external-ref spec of a namespace (`stripe`) and the module that contributed it. */
  externalRefSpecFor: (
    namespace: string,
  ) => { spec: ExternalRefSpec; owner: ModuleManifest } | undefined;
  /**
   * Resolves a ref such as `T-205` to a route with the full ADR-0008 grammar (`parseRef`). The
   * module's `route` receives the canonical ref without its anchor and the parsed `KeyRef`.
   * External and unparsable refs, unknown prefixes, and (when `viewer` is given) the prefixes of
   * modules the viewer cannot see have no route.
   */
  routeForRef: (ref: string, viewer?: Viewer) => RefRoute | undefined;
  /**
   * The sections of a surface for the viewer: visible modules only, filtered by each section's
   * `roles`, sorted by `order`, then title.
   */
  sectionsFor: (surface: 'settings' | 'admin', viewer: Viewer) => readonly SectionEntry[];
}

/** Rules for section ids, status item ids and `persist` (C16). */
function validateSlots(m: ModuleManifest): void {
  for (const surface of ['settings', 'admin'] as const) {
    const seen = new Set<string>();
    for (const section of m[surface] ?? []) {
      if (!SLOT_ID_FORMAT.test(section.id)) {
        throw new ModuleRegistryError(
          m.id,
          `${surface} section id "${section.id}" must match ${SLOT_ID_FORMAT.source}`,
        );
      }
      if (seen.has(section.id)) {
        throw new ModuleRegistryError(m.id, `duplicate ${surface} section id "${section.id}"`);
      }
      seen.add(section.id);
      // `after` is gone (admin-menu-groups plan D2): a manifest that still has it is refused, since
      // `defineModule` accepts unknown keys and a type error would not catch it.
      if (Object.hasOwn(section, 'after')) {
        throw new ModuleRegistryError(
          m.id,
          `${surface} section "${section.id}" sets after, which was removed: use group`,
        );
      }
      if (section.group !== undefined) {
        if (surface !== 'admin') {
          throw new ModuleRegistryError(
            m.id,
            `${surface} section "${section.id}" sets group: only admin sections are grouped`,
          );
        }
        if (!ADMIN_GROUPS.some((g) => g.id === section.group)) {
          throw new ModuleRegistryError(
            m.id,
            `admin section "${section.id}" has group "${section.group}", which is no admin group`,
          );
        }
      }
    }
  }
  const items = new Set<string>();
  for (const item of m.statusItems ?? []) {
    if (!SLOT_ID_FORMAT.test(item.id)) {
      throw new ModuleRegistryError(
        m.id,
        `status item id "${item.id}" must match ${SLOT_ID_FORMAT.source}`,
      );
    }
    if (items.has(item.id)) {
      throw new ModuleRegistryError(m.id, `duplicate status item id "${item.id}"`);
    }
    items.add(item.id);
  }
  for (const key of m.persist ?? []) {
    const own = key === `${m.id}.entity` || key === `${m.id}.list`;
    const aux = key.startsWith(`${m.id}.aux.`) && key.length > `${m.id}.aux.`.length;
    if (!own && !aux) {
      throw new ModuleRegistryError(
        m.id,
        `persist entry "${key}" must be "${m.id}.entity", "${m.id}.list" or "${m.id}.aux.<name>"`,
      );
    }
  }
}

/**
 * Home's slots (plan E1, ADR-0020 "Home slots"). The `home` panel slot is gone, and so is `homeCount`
 * (Home Focus, 2026-12-19): a manifest that still has either key is refused, since `defineModule`
 * accepts unknown keys and a type error would not catch it. A launch mode's id is unique across modules (the shell's own are reserved) and it has its hook
 * and its controls; a module has at most one suggestion source and one live source.
 */
function validateHomeSlots(m: ModuleManifest, launchIds: Map<string, string>): void {
  if (Object.hasOwn(m, 'home')) {
    throw new ModuleRegistryError(
      m.id,
      'the "home" slot was removed (2026-12-10): contribute to Home through launch, homeSuggestions or homeLive',
    );
  }
  if (Object.hasOwn(m, 'homeCount')) {
    throw new ModuleRegistryError(
      m.id,
      "the homeCount slot was removed (2026-12-19): Home's words carry the counts (homeLive reports what runs)",
    );
  }
  for (const mode of m.launch ?? []) {
    if (!SLOT_ID_FORMAT.test(mode.id)) {
      throw new ModuleRegistryError(
        m.id,
        `launch mode id "${mode.id}" must match ${SLOT_ID_FORMAT.source}`,
      );
    }
    const owner = launchIds.get(mode.id);
    if (owner !== undefined) {
      throw new ModuleRegistryError(
        m.id,
        `launch mode id "${mode.id}" is already registered by ${owner === m.id ? 'this module' : owner}`,
      );
    }
    if (typeof (mode as { useAvailability?: unknown }).useAvailability !== 'function') {
      throw new ModuleRegistryError(m.id, `launch mode "${mode.id}" has no useAvailability hook`);
    }
    if ((mode as { Controls?: unknown }).Controls == null) {
      throw new ModuleRegistryError(m.id, `launch mode "${mode.id}" has no Controls`);
    }
    if (!Number.isFinite(mode.priority)) {
      throw new ModuleRegistryError(m.id, `launch mode "${mode.id}" priority must be finite`);
    }
    launchIds.set(mode.id, m.id);
  }
  for (const slot of ['homeSuggestions', 'homeLive'] as const) {
    if (Array.isArray(m[slot])) {
      throw new ModuleRegistryError(m.id, `${slot} takes one source per module, not a list`);
    }
  }
}

/** The key of `spec.entityQuery` must be `[module id, 'entity', ref]` (D23). */
function validateEntityKey(m: ModuleManifest, spec: AnyRefSpec): void {
  const probe = `${spec.prefix}-1`;
  const key: readonly unknown[] = spec.entityQuery(probe).queryKey ?? [];
  if (key[0] !== m.id || key[1] !== 'entity' || key[2] !== probe || key.length !== 3) {
    throw new ModuleRegistryError(
      m.id,
      `entityQuery of "${spec.prefix}" must return a queryKey [${JSON.stringify(m.id)}, "entity", ref], got ${JSON.stringify(key)}`,
    );
  }
}

/** Rules for `nav.parent` and `tabs` (C16, ADR-0026). `all` has every module, whatever their order. */
export function validateNavigation(m: ModuleManifest, all: readonly ModuleManifest[]): void {
  if (m.nav.placement === 'tab') {
    // The type requires a parent; manifests from untyped code are checked here.
    const parentId = (m.nav as { parent?: string }).parent;
    if (parentId === undefined) {
      throw new ModuleRegistryError(m.id, 'nav.placement "tab" needs a nav.parent');
    }
    const parent = all.find((other) => other.id === parentId);
    if (!parent || parent.id === m.id) {
      throw new ModuleRegistryError(m.id, `nav.parent "${parentId}" is not another module`);
    }
    if (parent.nav.placement === 'hidden') {
      throw new ModuleRegistryError(m.id, `nav.parent "${parentId}" is hidden and shows no tabs`);
    }
    if (parent.nav.placement === 'tab') {
      throw new ModuleRegistryError(
        m.id,
        `nav.parent "${parentId}" is itself a tab; a tab cannot hold tabs`,
      );
    }
  }
  const tabIds = new Set<string>();
  for (const tab of m.tabs ?? []) {
    if (tabIds.has(tab.id)) throw new ModuleRegistryError(m.id, `duplicate tab id "${tab.id}"`);
    tabIds.add(tab.id);
    if (tab.to !== m.basePath && !tab.to.startsWith(`${m.basePath}/`)) {
      throw new ModuleRegistryError(
        m.id,
        `tab "${tab.id}" path "${tab.to}" must be under basePath "${m.basePath}"`,
      );
    }
  }
}

/**
 * Throws `ModuleRegistryError` for a manifest that breaks a rule. `navigation: 'later'` leaves
 * `validateNavigation` to a caller that does not have every module yet.
 */
export function createModuleRegistry(
  manifests: readonly ModuleManifest[],
  navigation: 'now' | 'later' = 'now',
): ModuleRegistry {
  const ids = new Set<string>();
  const basePaths = new Set<string>();
  const prefixes = new Map<string, AnyRefSpec>();
  const owners = new Map<string, ModuleManifest>(); // prefix -> owning module
  const externals = new Map<string, { spec: ExternalRefSpec; owner: ModuleManifest }>();
  const shellPrefixes = new Map<string, RefSpec<'shell'>>(
    SHELL_REF_SPECS.map((r) => [r.prefix, r]),
  );
  /** Launch mode id -> the module that registered it; the shell's own modes are reserved. */
  const launchIds = new Map<string, string>(SHELL_LAUNCH_IDS.map((id) => [id, 'the shell']));

  for (const m of manifests) {
    if (ids.has(m.id)) throw new ModuleRegistryError(m.id, 'duplicate id');
    ids.add(m.id);

    if (RESERVED_PATHS.includes(m.basePath)) {
      throw new ModuleRegistryError(m.id, `basePath "${m.basePath}" is reserved`);
    }
    if (!BASE_PATH_FORMAT.test(m.basePath)) {
      throw new ModuleRegistryError(
        m.id,
        `basePath "${m.basePath}" must match ${BASE_PATH_FORMAT.source}`,
      );
    }
    if (basePaths.has(m.basePath)) {
      throw new ModuleRegistryError(m.id, `duplicate basePath "${m.basePath}"`);
    }
    basePaths.add(m.basePath);

    for (const ref of m.refs ?? []) {
      if (!PREFIX_FORMAT.test(ref.prefix)) {
        throw new ModuleRegistryError(
          m.id,
          `ref prefix "${ref.prefix}" must match ${PREFIX_FORMAT.source}`,
        );
      }
      if (!COLLECTION_FORMAT.test(ref.collection)) {
        throw new ModuleRegistryError(
          m.id,
          `ref "${ref.prefix}" collection "${ref.collection}" must match ${COLLECTION_FORMAT.source}`,
        );
      }
      if (shellPrefixes.has(ref.prefix)) {
        throw new ModuleRegistryError(
          m.id,
          `ref prefix "${ref.prefix}" is owned by the shell and cannot be claimed by a module`,
        );
      }
      if (prefixes.has(ref.prefix)) {
        throw new ModuleRegistryError(m.id, `duplicate ref prefix "${ref.prefix}"`);
      }
      validateEntityKey(m, ref);
      prefixes.set(ref.prefix, ref);
      owners.set(ref.prefix, m);
    }

    for (const spec of m.externalRefs ?? []) {
      if (!NAMESPACE_FORMAT.test(spec.namespace)) {
        throw new ModuleRegistryError(
          m.id,
          `external ref namespace "${spec.namespace}" must match ${NAMESPACE_FORMAT.source}`,
        );
      }
      if (externals.has(spec.namespace)) {
        throw new ModuleRegistryError(m.id, `duplicate external ref namespace "${spec.namespace}"`);
      }
      externals.set(spec.namespace, { spec, owner: m });
    }

    validateHomeSlots(m, launchIds);
    validateSlots(m);

    if (!Number.isFinite(m.nav.order)) {
      throw new ModuleRegistryError(m.id, 'nav.order must be a finite number');
    }
  }

  if (navigation === 'now') for (const m of manifests) validateNavigation(m, manifests);

  const modules = [...manifests];
  const byId = new Map<string, ModuleManifest>(modules.map((m) => [m.id, m]));

  return {
    modules,
    get: (id) => byId.get(id),
    navEntries: () =>
      modules
        .filter((m) => m.nav.placement === 'top')
        .sort((a, b) => a.nav.order - b.nav.order || a.label.localeCompare(b.label)),
    visibleModules: (viewer) => modules.filter((m) => isModuleVisible(m, viewer)),
    refSpecFor: (prefix) => shellPrefixes.get(prefix) ?? prefixes.get(prefix),
    refSpecs: () => [...shellPrefixes.values(), ...prefixes.values()],
    externalRefSpecFor: (namespace) => externals.get(namespace),
    sectionsFor: (surface, viewer) =>
      modules
        .filter((m) => isModuleVisible(m, viewer))
        .flatMap((module) =>
          (module[surface] ?? [])
            .filter((section) => !section.roles || section.roles.includes(viewer.role))
            .map((section) => ({
              module,
              section,
              path: `/${surface}/${module.id}.${section.id}`,
            })),
        )
        .sort(
          (a, b) =>
            a.section.order - b.section.order || a.section.title.localeCompare(b.section.title),
        ),
    routeForRef: (ref, viewer) => {
      const parsed = parseRef(ref);
      if (!parsed.ok || parsed.value.type !== 'key') return undefined;
      const key = parsed.value;
      const owner = owners.get(key.prefix);
      if (owner && viewer && !isModuleVisible(owner, viewer)) return undefined;
      const spec = shellPrefixes.get(key.prefix) ?? prefixes.get(key.prefix);
      return spec?.route(refIdentity(key), key);
    },
  };
}
