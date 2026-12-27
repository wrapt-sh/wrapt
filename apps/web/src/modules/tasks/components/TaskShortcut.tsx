import { useShortcut, type ShortcutBinding } from '@/shell/sdk';

export function TaskShortcut({
  id,
  keys,
  label,
  run,
  scope = 'list:tasks',
  when,
}: {
  id: string;
  keys: string;
  label: string;
  run: ShortcutBinding['run'];
  scope?: ShortcutBinding['scope'];
  when?: ShortcutBinding['when'];
}) {
  useShortcut({
    id: `tasks.${id}`,
    keys,
    label,
    group: 'Tasks',
    scope,
    run,
    ...(when ? { when } : {}),
  });
  return null;
}
