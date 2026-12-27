import type { ModuleId } from './sdk/manifest';

/**
 * One module's override of its manifest `nav`. A tab needs its parent, so `placement: 'tab'`
 * without `parent` does not compile (and `buildNav` would otherwise drop the module silently).
 */
export type NavOverride = { order?: number } & (
  { placement?: 'top' | 'hidden'; parent?: undefined } | { placement: 'tab'; parent: ModuleId }
);

/** Overrides of the manifests' own `nav` (ADR-0026, ADR-0020): this file holds overrides and the order. */
export interface NavConfig {
  /** Module-rail order, ids of the shell's Home (`home`) and modules. Ids not listed follow by `nav.order`. */
  order: readonly (ModuleId | 'home')[];
  overrides: Partial<Record<ModuleId, NavOverride>>;
}

/**
 * The core modules of the rail (UR1): Home, Threads and Loops come first and the rail draws a
 * separator after the last of them that is present. They lead `NAV.order`.
 */
export const CORE_TOP: readonly (ModuleId | 'home')[] = ['home', 'threads', 'loops'];

export const NAV: NavConfig = {
  // Owner's module order (SHL-FR-01), core modules first (UR1). 'home' is the shell's Home.
  order: [
    ...CORE_TOP,
    'tasks',
    'meetings',
    'notes',
    'boards',
    'web',
    'product',
    'revenue',
    'ab',
    'crm',
    'campaigns',
  ],
  // Loops is a top-level item (D10). An override here is for tests and one-off placements only.
  overrides: {},
};
