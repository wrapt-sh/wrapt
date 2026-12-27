import type { ThemePreference } from '@wrapt/ui';
import type { Command } from '../sdk/manifest';

export interface GlobalCommandDeps {
  /** Applies a theme preference (and stores it in this browser). */
  setTheme: (preference: ThemePreference) => void;
  openHelp: () => void;
  /** Whether single-key shortcuts are on right now. */
  singleKeyOn: () => boolean;
  setSingleKey: (on: boolean) => void;
  /** Copies the current page's URL; rejects when the browser refuses. */
  copyLink: () => Promise<void>;
}

const THEMES: readonly { id: ThemePreference; title: string }[] = [
  { id: 'system', title: 'System' },
  { id: 'light', title: 'Light' },
  { id: 'dark', title: 'Dark' },
];

/**
 * The shell's own commands (SHL-FR-15, the ones this slice can do). Create task and New thread
 * arrive with their modules' manifests. The group label of all of them is "General".
 */
export function createGlobalCommands(deps: GlobalCommandDeps): Command[] {
  const on = deps.singleKeyOn();
  return [
    {
      id: 'shell.theme',
      title: 'Switch theme…',
      group: 'General',
      keywords: ['appearance', 'dark', 'light', 'mode'],
      placeholder: 'Choose a theme…',
      children: () =>
        THEMES.map((theme): Command => ({
          id: `shell.theme.${theme.id}`,
          title: theme.title,
          group: 'Theme',
          run: () => {
            deps.setTheme(theme.id);
          },
        })),
    },
    { id: 'shell.settings', title: 'Settings', group: 'General', href: '/settings' },
    {
      id: 'shell.shortcuts',
      title: 'Keyboard shortcuts',
      group: 'General',
      shortcut: '?',
      keywords: ['help', 'keys', 'hotkeys'],
      run: () => {
        deps.openHelp();
      },
    },
    {
      id: 'shell.single-key',
      title: on ? 'Turn single-key shortcuts off' : 'Turn single-key shortcuts on',
      group: 'General',
      keywords: ['accessibility', 'keyboard', 'hotkeys'],
      run: () => {
        deps.setSingleKey(!deps.singleKeyOn());
      },
    },
    {
      id: 'shell.copy-link',
      title: 'Copy link of the current page',
      group: 'General',
      keywords: ['url', 'share'],
      run: () => deps.copyLink(),
    },
  ];
}

/** `Search for "…"`: always offered for a non-empty query; opens the full results page. */
export function searchCommand(text: string): Command | undefined {
  const q = text.trim();
  if (q === '') return undefined;
  return {
    id: 'shell.search',
    title: `Search for "${q}"`,
    group: 'General',
    href: `/search?q=${encodeURIComponent(q)}`,
  };
}
