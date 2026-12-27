import { Button, Checkbox } from '@wrapt/ui';
import { useId } from 'react';
import { useWriteState } from '@/data/write-guard';
import type { ForwardAction } from './api';
import type { InboxRow } from './rows';
import { itemCount } from './rows';
import { checkCap, doneBlocked } from './selection';
import { SnoozeMenu } from './SnoozeMenu';
export function BulkBar({
  rows,
  selection,
  onSelectAll,
  onClear,
  onAction,
  snoozeOpen,
  onSnoozeOpen,
  onSnooze,
  snoozeFinalFocus,
}: {
  rows: readonly InboxRow[];
  selection: ReadonlySet<string>;
  onSelectAll: () => void;
  onClear: () => void;
  onAction: (action: ForwardAction) => void;
  snoozeOpen: boolean;
  onSnoozeOpen: (open: boolean) => void;
  onSnooze: (until: Date) => void;
  snoozeFinalFocus?: (() => HTMLElement | null) | undefined;
}) {
  const checkboxId = useId();
  const selected = rows.filter((row) => selection.has(row.key));
  const cap = checkCap(selected),
    blocked = doneBlocked(selected),
    guard = useWriteState();
  const disabled = !cap.ok || guard.disabled;
  return (
    <div className="border-b border-line px-3 py-2">
      <label htmlFor={checkboxId} className="flex items-center gap-2 text-sm text-fg-2">
        <Checkbox
          id={checkboxId}
          aria-label="Select all in view"
          checked={rows.length > 0 && selected.length === rows.length}
          indeterminate={selected.length > 0 && selected.length < rows.length}
          onCheckedChange={onSelectAll}
        />
        Select all in view
      </label>
      {selected.length > 0 && (
        <div
          role="toolbar"
          aria-label="Selected items"
          className="mt-2 flex flex-wrap items-center gap-1"
        >
          <span role="status" aria-live="polite" className="mr-1 text-sm text-fg-2">
            {itemCount(selected)} selected
          </span>
          <Button
            size="sm"
            variant="ghost"
            disabled={disabled || !!blocked}
            title={!cap.ok ? cap.message : (blocked ?? guard.label ?? undefined)}
            onClick={() => {
              onAction('done');
            }}
          >
            Done
          </Button>
          <SnoozeMenu
            finalFocus={snoozeFinalFocus}
            open={snoozeOpen}
            onOpenChange={onSnoozeOpen}
            onSnooze={onSnooze}
            disabled={disabled}
          />
          <Button
            size="sm"
            variant="ghost"
            disabled={disabled}
            onClick={() => {
              onAction('seen');
            }}
          >
            Mark read
          </Button>
          <Button
            size="sm"
            variant="ghost"
            disabled={disabled}
            onClick={() => {
              onAction('unread');
            }}
          >
            Mark unread
          </Button>
          <Button size="sm" variant="ghost" onClick={onClear}>
            Clear
          </Button>
        </div>
      )}
      {!cap.ok && (
        <p role="status" className="mt-1 text-sm text-fg-2">
          {cap.message}
        </p>
      )}
      {blocked && selected.length > 0 && <p className="mt-1 text-sm text-fg-2">{blocked}</p>}
      {guard.label && <p className="text-sm text-fg-2">{guard.label}</p>}
    </div>
  );
}
