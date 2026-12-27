import { Menu, MenuContent, MenuItem, MenuTrigger } from '@wrapt/ui';
import type { ReactElement } from 'react';
import type { RowAction } from './row-action';

/** The row menu's popup (Base UI Menu), loaded on first use (WK2b D14). */
export default function RowMenu({
  trigger,
  canWrite,
  canMove,
  disabledReason,
  canUp,
  canDown,
  onAction,
  onClose,
}: {
  trigger: ReactElement;
  canWrite: boolean;
  /** Null: the page's place is not the person's matter, so the menu leaves it out (NTS-FR-91). */
  canMove: boolean | null;
  disabledReason: string | null;
  canUp: boolean;
  canDown: boolean;
  onAction: (action: RowAction) => void;
  onClose: () => void;
}) {
  return (
    <Menu
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <MenuTrigger render={trigger} />
      <MenuContent align="end" finalFocus={false}>
        <MenuItem
          disabled={!canWrite}
          onClick={() => {
            onAction('new-subpage');
          }}
        >
          New subpage
        </MenuItem>
        <MenuItem
          disabled={!canWrite}
          onClick={() => {
            onAction('rename');
          }}
        >
          Rename
        </MenuItem>
        <MenuItem
          disabled={!canWrite}
          onClick={() => {
            onAction('icon');
          }}
        >
          Change icon
        </MenuItem>
        {canMove !== null && (
          <>
            <MenuItem
              disabled={!canMove}
              onClick={() => {
                onAction('move');
              }}
            >
              Move to…
            </MenuItem>
            <MenuItem
              disabled={!canMove || !canUp}
              onClick={() => {
                onAction('up');
              }}
            >
              Move up
            </MenuItem>
            <MenuItem
              disabled={!canMove || !canDown}
              onClick={() => {
                onAction('down');
              }}
            >
              Move down
            </MenuItem>
            <MenuItem
              disabled={!canMove}
              onClick={() => {
                onAction('trash');
              }}
            >
              Move to trash
            </MenuItem>
          </>
        )}
        {disabledReason && <p className="px-2 py-1 text-sm text-fg-2">{disabledReason}</p>}
      </MenuContent>
    </Menu>
  );
}
