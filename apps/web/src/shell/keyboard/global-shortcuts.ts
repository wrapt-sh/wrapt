import type { CoreModuleId, ModuleId } from '../sdk/manifest';
import type { NavModel } from '../nav/model';
import type { ShortcutBinding } from './registry';

/**
 * The letter after `g` for each module (PRD-00 §6.2): the shell's table, keyed by module id.
 * `g y` (My tasks) is a second target of Tasks and has no module of its own. A plugin module that is
 * not listed here (ModuleId is open since PL2) simply has no `g` letter.
 */
export const MODULE_SEQUENCE_KEYS: Readonly<Record<CoreModuleId, string>> = {
  tasks: 't',
  meetings: 'm',
  threads: 'r',
  loops: 'l',
  notes: 'n',
  boards: 'b',
  web: 'w',
  product: 'p',
  revenue: 'v',
  ab: 'a',
  crm: 'c',
  campaigns: 'k',
};

export interface GlobalShortcutDeps {
  nav: NavModel;
  /** The modules the viewer may see (the gating helper's answer). */
  isVisible: (id: ModuleId) => boolean;
  /** Client-side navigation to a path with an optional search object. */
  go: (to: string, search?: Record<string, string>) => void;
  togglePalette: () => void;
  openHelp: () => void;
  /**
   * Opens Ask from anywhere, or closes it when it is open (home-launchpad E14). Absent where Ask
   * is not offered (`Bootstrap.ask`, E15): then `mod+j` is not bound at all.
   */
  toggleAsk?: (() => void) | undefined;
}

/** Where `g <letter>` goes for a module: its top-menu item, or its tab under the parent. */
export function moduleTarget(nav: NavModel, id: ModuleId): string | undefined {
  const top = nav.top.find((item) => item.id === id);
  if (top) return top.to;
  for (const tabs of Object.values(nav.groups)) {
    const tab = tabs.find((t) => t.id === id);
    if (tab) return tab.to;
  }
  return undefined;
}

/**
 * The shell's global bindings (plan 4.7): `mod+k`, `mod+j` where Ask is offered, `?`, `g h`, `g i`
 * and one `g <letter>` per module, each bound only when the module is visible to the viewer and
 * placed in the navigation. `mod+k` and `mod+j` pass overlays (registry.ts).
 */
export function createGlobalBindings(deps: GlobalShortcutDeps): ShortcutBinding[] {
  const bindings: ShortcutBinding[] = [
    {
      id: 'global.palette',
      keys: 'mod+k',
      scope: 'global',
      group: 'General',
      label: 'Open the command palette',
      run: deps.togglePalette,
    },
    ...(deps.toggleAsk
      ? [
          {
            id: 'global.ask',
            keys: 'mod+j',
            scope: 'global' as const,
            group: 'General',
            label: 'Ask from anywhere',
            run: deps.toggleAsk,
          },
        ]
      : []),
    {
      id: 'global.help',
      keys: '?',
      scope: 'global',
      group: 'General',
      label: 'Show keyboard shortcuts',
      run: deps.openHelp,
    },
    {
      id: 'global.home',
      keys: 'g h',
      scope: 'global',
      group: 'Go to',
      label: 'Go to Home',
      run: () => {
        deps.go('/');
      },
    },
    {
      id: 'global.inbox',
      keys: 'g i',
      scope: 'global',
      group: 'Go to',
      label: 'Go to Inbox',
      run: () => {
        deps.go('/inbox');
      },
    },
  ];

  const labels = new Map<ModuleId, string>();
  for (const item of deps.nav.top) if (item.id !== 'home') labels.set(item.id, item.label);
  for (const tabs of Object.values(deps.nav.groups)) {
    for (const tab of tabs) labels.set(tab.id, tab.label);
  }

  for (const [id, letter] of Object.entries(MODULE_SEQUENCE_KEYS) as [CoreModuleId, string][]) {
    const to = moduleTarget(deps.nav, id);
    if (to === undefined || !deps.isVisible(id)) continue;
    bindings.push({
      id: `global.go.${id}`,
      keys: `g ${letter}`,
      scope: 'global',
      group: 'Go to',
      label: `Go to ${labels.get(id) ?? id}`,
      run: () => {
        deps.go(to);
      },
    });
    if (id === 'tasks') {
      bindings.push({
        id: 'global.go.my-tasks',
        keys: 'g y',
        scope: 'global',
        group: 'Go to',
        label: 'Go to My tasks',
        run: () => {
          deps.go(to, { owner: 'me' });
        },
      });
    }
  }
  return bindings;
}
