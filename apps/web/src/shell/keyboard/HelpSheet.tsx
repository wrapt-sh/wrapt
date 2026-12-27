import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  Kbd,
  Switch,
} from '@wrapt/ui';
import { Fragment, useMemo } from 'react';
import { useHelpStore } from './help-store';
import { useShortcuts, useShortcutScope, useShortcutRuntime, useShortcutState } from './hooks';
import { formatKeys } from './keys';

const GROUP_ORDER = ['General', 'Go to'];

const groupId = (group: string): string => `help-group-${group.replace(/\W+/g, '-').toLowerCase()}`;

/**
 * The keyboard help sheet (lazy; PRD-00 §6.2): every registered binding with its label and keys,
 * grouped by `group`, generated from the registry, and the "Single-key shortcuts" switch (the
 * WCAG 2.1.4 off-switch). Opened by `?`, the account menu's item and, later, the palette.
 * While open it pushes the `overlay:help` scope and binds Esc there, so Esc closes only this sheet.
 */
export default function HelpSheet() {
  const open = useHelpStore((s) => s.open);
  const closeHelp = useHelpStore((s) => s.closeHelp);
  const { platform } = useShortcutRuntime();
  const bindings = useShortcutState((s) => s.bindings);
  const singleKey = useShortcutState((s) => s.singleKey);
  const setSingleKey = useShortcutState((s) => s.setSingleKey);

  useShortcutScope('overlay:help', open);
  const escape = useMemo(
    () =>
      open
        ? [
            {
              id: 'help.close',
              keys: 'esc',
              scope: 'overlay:help' as const,
              group: 'Dialogs',
              label: 'Close the dialog',
              run: closeHelp,
            },
          ]
        : [],
    [open, closeHelp],
  );
  useShortcuts(escape);

  const groups = useMemo(() => {
    const byGroup = new Map<string, typeof bindings>();
    for (const binding of bindings) {
      byGroup.set(binding.group, [...(byGroup.get(binding.group) ?? []), binding]);
    }
    const rank = (name: string) => {
      const at = GROUP_ORDER.indexOf(name);
      return at < 0 ? GROUP_ORDER.length : at;
    };
    return [...byGroup.entries()].sort(([a], [b]) => rank(a) - rank(b) || a.localeCompare(b));
  }, [bindings]);

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) closeHelp();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Keyboard shortcuts</DialogTitle>
          <DialogDescription>
            Press a sequence such as G then I one key after the other.
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="flex items-center gap-2.5">
            <Switch id="help-single-key" checked={singleKey} onCheckedChange={setSingleKey} />
            <label htmlFor="help-single-key" className="text-md font-medium text-fg">
              Single-key shortcuts
            </label>
          </div>
          <p className="-mt-1.5 text-sm text-fg-2">
            Turn off to avoid triggering shortcuts by accident. Shortcuts with Ctrl, Alt or Cmd keep
            working.
          </p>
          {groups.map(([group, items]) => (
            <section key={group} aria-labelledby={groupId(group)}>
              <h3 id={groupId(group)} className="mb-1 text-sm font-semibold text-fg-2">
                {group}
              </h3>
              <ul className="flex flex-col">
                {items.map((binding) => (
                  <li
                    key={binding.id}
                    className="flex items-center justify-between gap-4 border-t border-line py-1.5 text-md first:border-t-0"
                  >
                    <span className="text-fg">{binding.label}</span>
                    <span className="flex flex-none items-center gap-1">
                      {formatKeys(binding.chords, platform).map((label, index) => (
                        <Fragment key={index}>
                          {index > 0 && <span className="sr-only">then</span>}
                          <Kbd>{label}</Kbd>
                        </Fragment>
                      ))}
                    </span>
                  </li>
                ))}
              </ul>
            </section>
          ))}
        </DialogBody>
      </DialogContent>
    </Dialog>
  );
}
