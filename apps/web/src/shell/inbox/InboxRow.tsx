import { Button, Checkbox, cn } from '@wrapt/ui';
import { memo, type MouseEvent } from 'react';
import { ItemActions } from './ItemActions';
import type { InboxRow as Row } from './rows';
import { overflowLabel } from './rows';
import { InboxItemContent } from './InboxItemContent';
import { usePluginEnabled } from '@/shell/plugins/use-plugin-enabled';
import { usePhoneLayout } from '@/shell/frame/use-phone-layout';
import { inboxRowHeight } from './row-height';
import { primaryActionDisabled, primaryActionLabel } from './primary-action';
import type { ForwardAction } from './api';
/**
 * What a row asks the grid to do. The grid passes one stable object for every row, so a row
 * re-renders only when its own props change (a `J` press touches two rows, not the window).
 */
export interface InboxRowHandlers {
  focus: (row: Row, column: number) => void;
  select: (row: Row, range?: boolean) => void;
  open: (row: Row) => void;
  peek: (row: Row) => void;
  primary: (row: Row) => void;
  action: (row: Row, action: ForwardAction, until?: Date) => void;
}
export interface InboxRowProps {
  row: Row;
  index: number;
  selected: boolean;
  hasSelection: boolean;
  /** The cell holding the grid's roving tab stop when this is the focused row; else undefined. */
  focusedColumn: number | undefined;
  /** The row's offset in a virtual window; undefined when every row renders in flow. */
  top: number | undefined;
  handlers: InboxRowHandlers;
}
/**
 * The screen rebuilds its row objects on every render, so compare a row by its key and item (the
 * whole of `InboxRow`); the query keeps an unchanged item's identity across refetches.
 */
function sameRowProps(previous: InboxRowProps, next: InboxRowProps): boolean {
  return (
    previous.row.key === next.row.key &&
    previous.row.item === next.row.item &&
    previous.index === next.index &&
    previous.selected === next.selected &&
    previous.hasSelection === next.hasSelection &&
    previous.focusedColumn === next.focusedColumn &&
    previous.top === next.top &&
    previous.handlers === next.handlers
  );
}
export const InboxRow = memo(function InboxRow({
  row,
  index,
  selected,
  hasSelection,
  focusedColumn,
  top,
  handlers,
}: InboxRowProps) {
  const { item } = row;
  const tasksEnabled = usePluginEnabled('tasks');
  const height = inboxRowHeight(usePhoneLayout());
  const tab = (column: number) => (focusedColumn === column ? 0 : -1);
  const title = item.overflow ? overflowLabel(item) : item.title;
  const onFocus = (column: number) => {
    handlers.focus(row, column);
  };
  const onSelect = (range?: boolean) => {
    handlers.select(row, range);
  };
  const onOpen = () => {
    handlers.open(row);
  };
  const onPeek = () => {
    handlers.peek(row);
  };
  const onPrimary = () => {
    handlers.primary(row);
  };
  const onAction = (action: ForwardAction, until?: Date) => {
    handlers.action(row, action, until);
  };
  function click(event: MouseEvent) {
    if (event.shiftKey) onSelect(true);
    else onOpen();
  }
  return (
    // eslint-disable-next-line jsx-a11y/interactive-supports-focus -- ADR-0026: roving focus belongs to the four cells, without a second row tab stop.
    <div
      role="row"
      aria-rowindex={index + 1}
      aria-selected={selected}
      data-row-key={row.key}
      data-item-id={item.id}
      data-index={index}
      style={top === undefined ? undefined : { position: 'absolute', width: '100%', top, height }}
      onContextMenu={(event) => {
        if (event.target instanceof Element && event.target.closest('[role="menu"]')) return;
        event.preventDefault();
        const trigger = event.currentTarget.querySelector<HTMLButtonElement>(
          '[data-inbox-menu-trigger]',
        );
        if (trigger?.getAttribute('aria-expanded') !== 'true') trigger?.click();
      }}
      onKeyDownCapture={(event) => {
        if (
          event.defaultPrevented ||
          event.nativeEvent.isComposing ||
          (event.target instanceof Element && event.target.closest('[role="menu"]')) ||
          !(event.key === 'ContextMenu' || (event.key === 'F10' && event.shiftKey))
        )
          return;
        const trigger = event.currentTarget.querySelector<HTMLButtonElement>(
          '[data-inbox-menu-trigger]',
        );
        if (!trigger || trigger.disabled) return;
        event.preventDefault();
        event.stopPropagation();
        trigger.click();
      }}
      className={cn(
        'group/inbox-row grid min-h-10 max-md:min-h-12 grid-cols-[32px_minmax(0,1fr)_auto_32px] items-center gap-1 border-b border-line px-2 text-md focus-within:bg-hover',
        selected && 'bg-selected',
      )}
    >
      <div role="gridcell" data-column="0" className="flex justify-center">
        <Checkbox
          className={cn(
            'group-focus-within/inbox-row:opacity-100 group-hover/inbox-row:opacity-100',
            hasSelection ? 'opacity-100' : 'opacity-0 [@media(hover:none)]:opacity-100',
          )}
          aria-label={`Select ${title}`}
          checked={selected}
          onCheckedChange={(_checked, details) => {
            onSelect('shiftKey' in details.event && details.event.shiftKey === true);
          }}
          tabIndex={tab(0)}
          onFocus={() => {
            onFocus(0);
          }}
        />
      </div>
      <div
        role="gridcell"
        data-column="1"
        tabIndex={tab(1)}
        onFocus={() => {
          onFocus(1);
        }}
        onClick={click}
        onKeyDown={(event) => {
          if (event.altKey || event.ctrlKey || event.metaKey || event.nativeEvent.isComposing)
            return;
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            event.stopPropagation();
            if (event.key === 'Enter') onOpen();
            else onPeek();
          }
        }}
        className="relative min-w-0 cursor-default py-1 pr-1 pl-3 outline-offset-2"
      >
        <InboxItemContent item={item} />
      </div>
      <div role="gridcell" data-column="2">
        <Button
          size="sm"
          tabIndex={tab(2)}
          onFocus={() => {
            onFocus(2);
          }}
          onClick={onPrimary}
          disabled={primaryActionDisabled(item)}
          aria-label={`${primaryActionLabel(item, tasksEnabled)} ${title}`}
        >
          {primaryActionLabel(item, tasksEnabled)}
        </Button>
      </div>
      <div role="gridcell" data-column="3">
        <ItemActions
          className="opacity-0 [@media(hover:none)]:opacity-100 group-focus-within/inbox-row:opacity-100 group-hover/inbox-row:opacity-100 data-popup-open:opacity-100"
          item={item}
          tabIndex={tab(3)}
          onFocus={() => {
            onFocus(3);
          }}
          onAction={onAction}
          onPeek={onPeek}
          onSelect={() => {
            onSelect();
          }}
        />
      </div>
    </div>
  );
}, sameRowProps);
