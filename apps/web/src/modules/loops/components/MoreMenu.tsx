import { Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from '@wrapt/ui';
import type { ReactElement } from 'react';

export type LoopMenuAction = 'edit' | 'versions' | 'duplicate' | 'archive';

export interface LoopMenuItems {
  edit: boolean;
  versions: boolean;
  duplicate: boolean;
  archive: boolean;
}

/** The overflow menu's popup (Base UI Menu), loaded on first use: Edit, Versions, Duplicate, Archive. */
export default function MoreMenu({
  trigger,
  items,
  onAction,
  onClose,
}: {
  trigger: ReactElement;
  items: LoopMenuItems;
  onAction: (action: LoopMenuAction) => void;
  onClose: () => void;
}) {
  const item = (action: LoopMenuAction, label: string) =>
    items[action] ? (
      <MenuItem
        onClick={() => {
          onAction(action);
        }}
      >
        {label}
      </MenuItem>
    ) : null;
  return (
    <Menu
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <MenuTrigger render={trigger} />
      <MenuContent align="end" finalFocus={false}>
        {item('edit', 'Edit')}
        {item('versions', 'Versions')}
        {item('duplicate', 'Duplicate')}
        {items.archive && <MenuSeparator />}
        {item('archive', 'Archive')}
      </MenuContent>
    </Menu>
  );
}
