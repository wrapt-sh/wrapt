import { Button, Menu, MenuContent, MenuItem, MenuTrigger } from '@wrapt/ui';
import { useShellServices } from '@/shell/services';
import { useShortcutScope } from '@/shell/keyboard/hooks';
import { snoozePresets } from './snooze';

export function SnoozeItems({ onSnooze }: { onSnooze: (until: Date) => void }) {
  const { bootstrap } = useShellServices();
  const preferences = bootstrap.preferences;
  return snoozePresets(
    new Date(),
    preferences.time_zone ?? bootstrap.user.timezone,
    preferences.working_days,
  ).map((preset) => (
    <MenuItem
      key={preset.id}
      onClick={() => {
        onSnooze(preset.until);
      }}
    >
      <span>{preset.label}</span>
      <span className="ml-auto pl-4 text-sm text-fg-2">{preset.display}</span>
    </MenuItem>
  ));
}
export function SnoozeMenu({
  open,
  onOpenChange,
  onSnooze,
  disabled = false,
  hidden = false,
  finalFocus,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onSnooze: (until: Date) => void;
  disabled?: boolean;
  hidden?: boolean;
  finalFocus?: (() => HTMLElement | null) | undefined;
}) {
  useShortcutScope('overlay:inbox-snooze', open);
  return (
    <Menu open={open} onOpenChange={onOpenChange}>
      <MenuTrigger
        render={<Button variant="ghost" size="sm" className={hidden ? 'sr-only' : undefined} />}
        disabled={disabled}
        tabIndex={hidden ? -1 : undefined}
      >
        Snooze
      </MenuTrigger>
      <MenuContent finalFocus={finalFocus}>
        <SnoozeItems onSnooze={onSnooze} />
      </MenuContent>
    </Menu>
  );
}
