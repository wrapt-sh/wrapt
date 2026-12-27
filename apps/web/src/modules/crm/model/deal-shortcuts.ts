/**
 * The deal keyboard shortcuts that the context menu shows as hints. The Pipeline board registers
 * every `keys` value below and the menu prints every `hint`, so a hint on screen is always a
 * binding that works. The property keys (S A N) match `DEAL_PROPERTY_HINTS` in the pickers.
 */
export const DEAL_SHORTCUTS = {
  stage: { keys: 's', hint: 'S' },
  owner: { keys: 'a', hint: 'A' },
  nextAction: { keys: 'n', hint: 'N' },
  open: { keys: 'enter', hint: '↵' },
  openFullPage: { keys: 'mod+enter', hint: '⌘ ↵' },
  copyKey: { keys: 'mod+.', hint: '⌘ .' },
} as const;

export type DealShortcutName = keyof typeof DEAL_SHORTCUTS;
