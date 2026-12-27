import { Button, Icon, Menu, MenuContent, MenuItem, MenuSeparator, MenuTrigger } from '@wrapt/ui';
import { MoreHorizontal } from 'lucide-react';
import { useState } from 'react';
import { useWriteState } from '@/data/write-guard';
import { useShortcutScope } from '@/shell/keyboard/hooks';
import type { InboxItem, ForwardAction } from './api';
import { SnoozeItems } from './SnoozeMenu';
export interface ItemActionProps {
  item: InboxItem;
  onAction: (action: ForwardAction, until?: Date) => void;
  onPeek: () => void;
  onSelect: () => void;
  tabIndex?: number;
  onFocus?: () => void;
  className?: string;
}
export function ItemActions({
  item,
  onAction,
  onPeek,
  onSelect,
  tabIndex,
  onFocus,
  className,
}: ItemActionProps) {
  const [open, setOpen] = useState(false),
    [snooze, setSnooze] = useState(false);
  const guard = useWriteState();
  useShortcutScope(`overlay:inbox-row-${item.id}`, open);
  return (
    <Menu
      open={open}
      onOpenChange={(value) => {
        setOpen(value);
        if (!value) setSnooze(false);
      }}
    >
      <MenuTrigger
        data-inbox-menu-trigger
        className={className}
        render={<Button variant="ghost" size="icon-sm" />}
        aria-label={`Actions for ${item.title}`}
        tabIndex={tabIndex}
        onFocus={onFocus}
      >
        <Icon icon={MoreHorizontal} />
      </MenuTrigger>
      <MenuContent>
        {snooze ? (
          <SnoozeItems
            onSnooze={(until) => {
              onAction('snooze', until);
              setOpen(false);
              setSnooze(false);
            }}
          />
        ) : (
          <>
            {item.done_allowed && (
              <MenuItem
                disabled={guard.disabled}
                onClick={() => {
                  onAction('done');
                }}
              >
                Done
              </MenuItem>
            )}
            <MenuItem
              disabled={guard.disabled || ['done', 'resolved'].includes(item.state)}
              closeOnClick={false}
              onClick={() => {
                setSnooze(true);
              }}
            >
              Snooze ▸
            </MenuItem>
            <MenuItem
              disabled={guard.disabled}
              onClick={() => {
                onAction(item.seen_at == null ? 'seen' : 'unread');
              }}
            >
              {item.seen_at == null ? 'Mark read' : 'Mark unread'}
            </MenuItem>
            {item.subject_ref && !item.overflow && (
              <MenuItem onClick={onPeek}>Open subject</MenuItem>
            )}
            <MenuSeparator />
            <MenuItem onClick={onSelect}>Select</MenuItem>
          </>
        )}
      </MenuContent>
    </Menu>
  );
}
