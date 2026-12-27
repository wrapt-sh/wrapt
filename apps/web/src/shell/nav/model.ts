import type { Viewer } from '../gating';
import type { NavConfig } from '../nav.config';
import type { ModuleRegistry } from '../registry';
import type { ModuleId, ModuleManifest, ModuleNav, SlotComponent } from '../sdk/manifest';

/** The id of a module-rail item: a module, or the shell's Home. */
export type NavItemId = ModuleId | 'home';

/** One link of the module rail. */
export interface NavItem {
  id: NavItemId;
  label: string;
  /** The manifest's icon name (Home: `home`). */
  icon: string;
  to: string;
  /** The module's `navIndicator`, rendered inside the item. */
  Indicator?: SlotComponent | undefined;
}

/** One status item of the module rail (SHL-FR-04). */
export interface NavStatusItem {
  /** `<module id>/<item id>`. */
  key: string;
  Item: SlotComponent;
}

/** The module rail shows at most this many status items (SHL-FR-04). */
export const MAX_STATUS_ITEMS = 3;

/** One tab of a view bar. For a module placed as a tab, `id` is the module id and `to` its base path. */
export interface NavTab {
  id: string;
  label: string;
  to: string;
  count?: number | undefined;
  actionable?: boolean | undefined;
  /** The tab's `Count` slot: a module's own tab's `Count`, or the `navCount` of a module placed as a tab. */
  Count?: SlotComponent | undefined;
}

/** What the view bar shows for a path. */
export interface NavView {
  /** The top item this view belongs to. */
  id: NavItemId;
  title: string;
  icon: string;
  tabs: readonly NavTab[];
  /** The tab whose path is the longest segment-aware prefix of the path, if any. */
  activeTab: NavTab | undefined;
}

export interface NavModel {
  /** Home plus the visible modules placed in the module rail, in the configured order. */
  top: readonly NavItem[];
  /** View-bar tabs for each top module: its own `tabs` plus the modules placed as its tabs. */
  groups: Readonly<Record<string, readonly NavTab[]>>;
  /** Status items of the visible modules, by `order` then module order, at most three. */
  statusItems: readonly NavStatusItem[];
  /** The top item that owns `pathname` (Threads on `/loops/*` while Loops is a tab). */
  activeTop: (pathname: string) => NavItem | undefined;
  /** The view bar for a module path or Home; `undefined` for shell routes and unknown paths. */
  view: (pathname: string) => NavView | undefined;
}

const HOME: NavItem = { id: 'home', label: 'Home', icon: 'home', to: '/' };

/** `prefix` is `path` or one of its parents at a `/` boundary: `/web` matches `/web/x`, never `/webinars`. */
function isPathPrefix(prefix: string, path: string): boolean {
  return path === prefix || path.startsWith(`${prefix}/`);
}

function normalise(pathname: string): string {
  return pathname.length > 1 && pathname.endsWith('/') ? pathname.slice(0, -1) : pathname;
}

/** The longest `to` that is a segment-aware prefix of `path`, or `undefined`. */
function longestMatch<T extends { to: string }>(items: readonly T[], path: string): T | undefined {
  let best: T | undefined;
  for (const item of items) {
    if (!isPathPrefix(item.to, path)) continue;
    if (!best || item.to.length > best.to.length) best = item;
  }
  return best;
}

/** The manifest's `nav` with the override of `nav.config.ts` on top. */
function effectiveNav(m: ModuleManifest, config: NavConfig): ModuleNav {
  const merged = { ...m.nav, ...config.overrides[m.id] } as ModuleNav;
  // A module moved out of the tabs no longer has a parent.
  if (merged.placement === 'tab') return merged;
  return { placement: merged.placement, order: merged.order };
}

/**
 * Throws when an override leaves a module placed as a tab without a usable parent: no parent, a
 * parent that is not another module, one placed `hidden`, or one that is itself a tab. Called at
 * boot, because `buildNav` would otherwise drop the module without a word. Overrides for modules
 * the registry does not hold are ignored (the Loops line waits for its module), and so is a tab whose parent is missing.
 */
export function validateNavConfig(registry: ModuleRegistry, config: NavConfig): void {
  const effective = new Map<string, ModuleNav>(
    registry.modules.map((m) => [m.id, effectiveNav(m, config)]),
  );
  for (const [id, nav] of effective) {
    if (nav.placement !== 'tab') continue;
    const parentId = (nav as { parent?: string }).parent;
    if (parentId === undefined) throw new Error(`nav.config: "${id}" is a tab and needs a parent`);
    const parent = effective.get(parentId);
    if (parentId === id) {
      throw new Error(`nav.config: parent "${parentId}" of "${id}" is not another module`);
    }
    // A parent the registry does not hold (Threads before its screens merge, or not enabled) drops
    // the tab in `buildNav`; the config is typed with `ModuleId`, so it is not a typo.
    if (!parent) continue;
    if (parent.placement !== 'top') {
      throw new Error(
        `nav.config: parent "${parentId}" of "${id}" is ${parent.placement === 'tab' ? 'itself a tab' : 'hidden'}; a tab needs a top module`,
      );
    }
  }
}

const byOrderThenLabel = (
  a: { order: number; label: string },
  b: { order: number; label: string },
): number => a.order - b.order || a.label.localeCompare(b.label);

/**
 * Builds the navigation model from the registry, the overrides in `nav.config.ts` and the viewer
 * (ADR-0026, plan 4.5). Pure: the module rail, the view-bar tabs and the active item are derived
 * from the manifests, so the UI never decides placement itself. A module the viewer cannot see
 * (role or feature gate) or that is switched off in the current project (`disabledModules`) is
 * absent from `top`, `groups`, `statusItems` and path matching.
 */
export function buildNav(
  registry: ModuleRegistry,
  config: NavConfig,
  viewer: Viewer,
  disabledModules: readonly string[] = [],
): NavModel {
  // A module switched off in the current project (PJ2 D5) is absent like one the viewer cannot see.
  const visible = registry.visibleModules(viewer).filter((m) => !disabledModules.includes(m.id));
  const effective = new Map<ModuleId, ModuleNav>(
    visible.map((m) => [m.id, effectiveNav(m, config)]),
  );
  const navOf = (m: ModuleManifest): ModuleNav => effective.get(m.id) ?? m.nav;

  // Top modules, by nav.order then label; the configured order wins for the ids it lists.
  const topModules = visible.filter((m) => navOf(m).placement === 'top');
  const sorted = [...topModules].sort((a, b) =>
    byOrderThenLabel({ ...navOf(a), label: a.label }, { ...navOf(b), label: b.label }),
  );
  const toItem = (m: ModuleManifest): NavItem => ({
    id: m.id,
    label: m.label,
    icon: m.icon,
    to: m.basePath,
    ...(m.navIndicator ? { Indicator: m.navIndicator } : {}),
  });
  const itemById = new Map<NavItemId, NavItem>([
    ['home', HOME],
    ...sorted.map((m): [NavItemId, NavItem] => [m.id, toItem(m)]),
  ]);
  const top: NavItem[] = [];
  for (const id of config.order) {
    const item = itemById.get(id);
    if (item && !top.includes(item)) top.push(item);
  }
  if (!top.includes(HOME)) top.unshift(HOME);
  for (const item of itemById.values()) if (!top.includes(item)) top.push(item);

  // Tabs: a module's own tabs, plus the modules placed as tabs under it. A tab whose parent is
  // missing, hidden from the viewer or itself a tab is unreachable and dropped.
  const topIds = new Set<string>(topModules.map((m) => m.id));
  const tabSources = new Map<string, (NavTab & { order: number })[]>(
    topModules.map((m) => [
      m.id,
      (m.tabs ?? []).map((t) => ({
        id: t.id,
        label: t.label,
        to: t.to,
        order: t.order,
        ...(t.Count ? { Count: t.Count } : {}),
      })),
    ]),
  );
  const childBases = new Map<string, string[]>(topModules.map((m) => [m.id, []]));
  for (const m of visible) {
    const nav = navOf(m);
    if (nav.placement !== 'tab' || !topIds.has(nav.parent)) continue;
    tabSources.get(nav.parent)?.push({
      id: m.id,
      label: m.label,
      to: m.basePath,
      order: nav.order,
      ...(m.navCount ? { Count: m.navCount } : {}),
    });
    childBases.get(nav.parent)?.push(m.basePath);
  }
  // A module placed as a tab whose parent is missing (Loops before Threads merges) has no top item
  // and no tab; its view bar shows its own title, so a screen of it is never "Not found".
  const orphans = visible.filter((m) => {
    const nav = navOf(m);
    return nav.placement === 'tab' && !topIds.has(nav.parent);
  });
  const groups: Record<string, readonly NavTab[]> = {};
  for (const [id, tabs] of tabSources) {
    groups[id] = tabs.sort(byOrderThenLabel).map(({ id: tabId, label, to, Count }) => ({
      id: tabId,
      label,
      to,
      ...(Count ? { Count } : {}),
    }));
  }

  // Everything under a top item's umbrella, for activeTop: its base path, its tabs, its children.
  const umbrellas = topModules.map((m) => ({
    item: toItem(m),
    paths: [m.basePath, ...(groups[m.id] ?? []).map((t) => t.to), ...(childBases.get(m.id) ?? [])],
  }));

  const activeTop = (pathname: string): NavItem | undefined => {
    const path = normalise(pathname);
    if (path === '/') return HOME;
    let best: { item: NavItem; length: number } | undefined;
    for (const { item, paths } of umbrellas) {
      for (const p of paths) {
        if (isPathPrefix(p, path) && (!best || p.length > best.length)) {
          best = { item, length: p.length };
        }
      }
    }
    return best?.item;
  };

  const view = (pathname: string): NavView | undefined => {
    const path = normalise(pathname);
    const item = activeTop(path);
    if (!item) {
      const own = longestMatch(
        orphans.map((m) => ({ m, to: m.basePath })),
        path,
      )?.m;
      return own
        ? { id: own.id, title: own.label, icon: own.icon, tabs: [], activeTab: undefined }
        : undefined;
    }
    if (item.id === 'home') {
      return { id: 'home', title: item.label, icon: item.icon, tabs: [], activeTab: undefined };
    }
    const tabs = groups[item.id] ?? [];
    return {
      id: item.id,
      title: item.label,
      icon: item.icon,
      tabs,
      activeTab: longestMatch(tabs, path),
    };
  };

  // Status items: every visible module's, ordered by `order`, then by module order (stable sort).
  const statusItems = visible
    .flatMap((m) => (m.statusItems ?? []).map((s) => ({ s, key: `${m.id}/${s.id}` })))
    .sort((a, b) => a.s.order - b.s.order)
    .slice(0, MAX_STATUS_ITEMS)
    .map(({ s, key }): NavStatusItem => ({ key, Item: s.Item }));

  return { top, groups, statusItems, activeTop, view };
}
