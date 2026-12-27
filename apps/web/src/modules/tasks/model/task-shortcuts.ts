/**
 * The task keyboard shortcuts that the context menu shows as hints. `TaskKeyboard` registers
 * every `keys` value below and the menu prints every `hint`, so a hint on screen is always a
 * binding that works. The property keys (S P A L T D) match `PROPERTY_HINTS` in the pickers.
 */
export const TASK_SHORTCUTS = {
  status: { keys: 's', hint: 'S' },
  priority: { keys: 'p', hint: 'P' },
  assignee: { keys: 'a', hint: 'A' },
  tags: { keys: 'l', hint: 'L' },
  type: { keys: 't', hint: 'T' },
  due: { keys: 'd', hint: 'D' },
  parent: { keys: 'shift+p', hint: '⇧P' },
  copyId: { keys: 'mod+.', hint: '⌘ .' },
  copyBranch: { keys: 'mod+shift+.', hint: '⌘ ⇧ .' },
  favourite: { keys: 'alt+f', hint: 'Alt F' },
  subscribe: { keys: 'shift+s', hint: 'Shift S' },
  remove: { keys: 'mod+backspace', hint: '⌘ ⌫' },
} as const;

export type TaskShortcutName = keyof typeof TASK_SHORTCUTS;
