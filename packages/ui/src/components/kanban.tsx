import {
  closestCorners,
  DndContext,
  DragOverlay,
  MouseSensor,
  pointerWithin,
  TouchSensor,
  useDroppable,
  useDndContext,
  useSensor,
  useSensors,
  type CollisionDetection,
  type UniqueIdentifier,
} from '@dnd-kit/core';
import { SortableContext, useSortable, verticalListSortingStrategy } from '@dnd-kit/sortable';
import { CSS } from '@dnd-kit/utilities';
import { MoreHorizontal } from 'lucide-react';
import { useId, useState, type ComponentProps, type ReactNode } from 'react';
import { Icon } from '../glyphs/icon';
import { cn } from '../lib/cn';
import {
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuTrigger,
  virtualAnchor,
  type VirtualAnchor,
} from './menu';

export interface KanbanColumn<T extends { id: string }> {
  id: string;
  label: string;
  items: readonly T[];
  count?: number;
}
export interface KanbanMove {
  itemId: string;
  from: string;
  to: string;
  beforeId: string | null;
  afterId: string | null;
}
/** What `renderItemContextMenu` receives: the open state, where to anchor and the move actions. */
export interface KanbanItemContextMenu {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The cursor point or the focused element's bottom-left corner; pass it to `MenuContent`. */
  anchor: VirtualAnchor | undefined;
  move: (columnId: string, index: number) => void;
  moveBy: (delta: -1 | 1) => void;
  canMoveUp: boolean;
  canMoveDown: boolean;
  columnId: string;
}
export interface KanbanProps<T extends { id: string }> extends Omit<
  ComponentProps<'div'>,
  'children' | 'onDragEnd'
> {
  columns: readonly KanbanColumn<T>[];
  renderItem: (item: T) => ReactNode;
  /** Extra actions share the movement menu and all its pointer/keyboard entry points. */
  renderItemMenu?: (item: T) => ReactNode;
  /**
   * Replaces the built-in menu and the hover Actions button with the caller's own context menu,
   * opened by right-click (at the cursor), Shift+F10 and the ContextMenu key (at the focused
   * element). Render a `Menu` with `open`, `onOpenChange` and `MenuContent anchor={anchor}`.
   */
  renderItemContextMenu?: (item: T, menu: KanbanItemContextMenu) => ReactNode;
  /**
   * Shows a 44 px "more" button on every card that opens the same custom context menu by touch,
   * for screens with no right-click (the phone, OS3e). It never starts a drag. Only with
   * `renderItemContextMenu`.
   */
  touchMenuTrigger?: boolean | undefined;
  /** Extra classes on every column section. */
  columnClassName?: string | undefined;
  /** Extra classes on every card. */
  itemClassName?: string | undefined;
  disabled?: boolean | undefined;
  canReorder: (columnId: string) => boolean;
  onMove: (move: KanbanMove) => void;
  itemLabel: (id: string) => string;
  columnLabel: (id: string) => string;
  renderColumnHeader?: (column: KanbanColumn<T>) => ReactNode;
  renderColumnFooter?: (column: KanbanColumn<T>) => ReactNode;
}

// Prefer a card under the pointer to its enclosing column; geometry is the fallback.
const collisionDetection: CollisionDetection = (args) => {
  const hits = pointerWithin(args);
  if (hits.length > 0) {
    const cards = hits.filter(
      (hit) => args.droppableContainers.find((c) => c.id === hit.id)?.data.current?.kind === 'item',
    );
    return cards.length ? cards : hits;
  }
  return closestCorners(args);
};

/** Controlled, generic board. The caller owns data, persistence, paging and the rendered bound. */
export function Kanban<T extends { id: string }>({
  columns,
  renderItem,
  renderItemMenu,
  renderItemContextMenu,
  touchMenuTrigger = false,
  columnClassName,
  itemClassName,
  disabled = false,
  canReorder,
  onMove,
  itemLabel,
  columnLabel,
  renderColumnHeader,
  renderColumnFooter,
  className,
  ...props
}: KanbanProps<T>) {
  const contextId = useId();
  const sensors = useSensors(
    useSensor(MouseSensor, { activationConstraint: { distance: 4 } }),
    useSensor(TouchSensor, { activationConstraint: { delay: 250, tolerance: 5 } }),
  );
  // The dragged card is drawn by a DragOverlay so it keeps following the pointer when it leaves
  // its own sortable context; the real card stays behind as a dimmed placeholder.
  const [dragging, setDragging] = useState<{ id: string; width: number } | null>(null);
  const draggingItem = dragging
    ? columns.flatMap((column) => column.items).find((item) => item.id === dragging.id)
    : undefined;
  const columnId = (id: string) => `column:${contextId}:${id}`;
  function location(id: UniqueIdentifier) {
    for (const column of columns) {
      if (columnId(column.id) === id) return { column, index: column.items.length };
      const index = column.items.findIndex((item) => item.id === id);
      if (index >= 0) return { column, index };
    }
    return undefined;
  }
  function moveTo(itemId: string, to: string, index: number): KanbanMove | undefined {
    const from = location(itemId);
    const target = columns.find((c) => c.id === to);
    if (!from || !target || (from.column.id === to && !canReorder(to))) return undefined;
    const rest = target.items.filter((item) => item.id !== itemId);
    const at = Math.max(0, Math.min(index, rest.length));
    return {
      itemId,
      from: from.column.id,
      to,
      beforeId: canReorder(to) ? (rest[at]?.id ?? null) : null,
      afterId: canReorder(to) ? (rest[at - 1]?.id ?? null) : null,
    };
  }
  function destination(active: UniqueIdentifier, over: UniqueIdentifier | undefined) {
    const source = location(active);
    const target = over === undefined ? undefined : location(over);
    if (!source || !target || active === over) return undefined;
    return moveTo(String(active), target.column.id, target.index);
  }
  function overLabel(active: UniqueIdentifier, over: UniqueIdentifier | undefined) {
    const move = destination(active, over);
    const target = move ? columns.find((c) => c.id === move.to) : location(active)?.column;
    if (!target) return undefined;
    const beforeIndex = move?.beforeId
      ? target.items.filter((i) => i.id !== active).findIndex((i) => i.id === move.beforeId)
      : -1;
    const position = move
      ? beforeIndex >= 0
        ? beforeIndex + 1
        : canReorder(target.id)
          ? target.items.filter((i) => i.id !== active).length + 1
          : 1
      : target.items.findIndex((i) => i.id === active) + 1;
    const size = target.items.length + (location(active)?.column.id === target.id ? 0 : 1);
    return `${itemLabel(String(active))} is over ${columnLabel(target.id)}, position ${String(position)} of ${String(size)}`;
  }
  return (
    <DndContext
      id={contextId}
      sensors={sensors}
      collisionDetection={collisionDetection}
      accessibility={{
        screenReaderInstructions: {
          draggable: renderItemContextMenu
            ? 'Drag a card to move it. For movement without dragging, open its context menu by right-click, Shift+F10 or the ContextMenu key; there is no Actions button. Choose a move action from the menu.'
            : 'Drag a card to move it. For movement without dragging, open its Actions menu by right-click, Shift+F10, the ContextMenu key, or the Actions button shown on hover or focus. Choose Move to, Move up or Move down.',
        },
        announcements: {
          onDragStart: ({ active }) => `Picked up ${itemLabel(String(active.id))}`,
          onDragOver: ({ active, over }) =>
            active.id === over?.id ? undefined : overLabel(active.id, over?.id),
          onDragEnd: ({ active, over }) => {
            const move = destination(active.id, over?.id);
            return move
              ? `Moved ${itemLabel(String(active.id))} to ${columnLabel(move.to)}`
              : `Moving ${itemLabel(String(active.id))} was cancelled`;
          },
          onDragCancel: ({ active }) => `Moving ${itemLabel(String(active.id))} was cancelled`,
        },
      }}
      onDragStart={({ active }) => {
        setDragging({
          id: String(active.id),
          width: active.rect.current.initial?.width ?? 0,
        });
      }}
      onDragCancel={() => {
        setDragging(null);
      }}
      onDragEnd={({ active, over }) => {
        setDragging(null);
        const move = destination(active.id, over?.id);
        if (move && !disabled) onMove(move);
      }}
    >
      <div
        data-slot="kanban"
        className={cn(
          'grid auto-cols-[minmax(250px,1fr)] grid-flow-col items-start gap-3.5 overflow-x-auto px-6 py-4 text-fg',
          className,
        )}
        {...props}
      >
        {columns.map((column) => (
          <Column
            key={column.id}
            column={column}
            droppableId={columnId(column.id)}
            className={columnClassName}
            header={renderColumnHeader?.(column)}
            footer={renderColumnFooter?.(column)}
          >
            {column.items.map((item, index) => (
              <Card
                key={item.id}
                item={item}
                label={itemLabel(item.id)}
                reorder={canReorder(column.id)}
                first={index === 0}
                last={index === column.items.length - 1}
                columns={columns}
                currentColumn={column.id}
                columnLabel={columnLabel}
                onMove={(to, at) => {
                  const move = moveTo(item.id, to, at);
                  if (move) onMove(move);
                }}
                index={index}
                disabled={disabled}
                menu={renderItemMenu?.(item)}
                className={itemClassName}
                touchTrigger={touchMenuTrigger}
                contextMenu={
                  renderItemContextMenu ? (menu) => renderItemContextMenu(item, menu) : undefined
                }
              >
                {renderItem(item)}
              </Card>
            ))}
          </Column>
        ))}
      </div>
      <DragOverlay dropAnimation={null}>
        {draggingItem && dragging ? (
          <div
            data-slot="kanban-card-overlay"
            aria-hidden="true"
            inert
            style={{ width: dragging.width > 0 ? dragging.width : undefined }}
            className="flex cursor-grabbing flex-col gap-2 rounded-md border border-line-2 bg-surface px-3 py-2.5 shadow-md"
          >
            {renderItem(draggingItem)}
          </div>
        ) : null}
      </DragOverlay>
    </DndContext>
  );
}

/** Caller classes come before the drag-over highlight, so a column background cannot hide it. */
export function columnClasses(highlight: boolean, className: string | undefined): string {
  return cn(
    'flex min-h-35 min-w-0 flex-col gap-2 rounded-[10px] bg-transparent p-1',
    className,
    highlight && 'bg-selected',
  );
}

function Column<T extends { id: string }>({
  column,
  droppableId,
  children,
  header,
  footer,
  className,
}: {
  className?: string | undefined;
  column: KanbanColumn<T>;
  droppableId: string;
  children: ReactNode;
  header?: ReactNode;
  footer?: ReactNode;
}) {
  const { setNodeRef, isOver } = useDroppable({ id: droppableId, data: { kind: 'column' } });
  const { over } = useDndContext();
  return (
    <section
      ref={setNodeRef}
      aria-label={column.label}
      data-slot="kanban-column"
      className={columnClasses(isOver || over?.data.current?.columnId === column.id, className)}
    >
      <header>
        {header ?? (
          <h3 className="flex h-7.5 items-center gap-2 px-1.5 text-base font-medium">
            {column.label}{' '}
            <span className="font-mono text-2xs font-normal text-fg-3">
              {column.count ?? column.items.length}
            </span>
          </h3>
        )}
      </header>
      <SortableContext
        id={droppableId}
        items={column.items.map((item) => item.id)}
        strategy={verticalListSortingStrategy}
      >
        <ul aria-label={`${column.label} items`} className="flex flex-col gap-2">
          {children}
        </ul>
      </SortableContext>
      {footer !== undefined && <footer>{footer}</footer>}
    </section>
  );
}

// Navigation buttons/links remain part of the drag surface. Editors, menus and
// controls marked data-no-drag keep their own mouse and touch gestures.
function isDragControl(target: EventTarget) {
  return (
    target instanceof Element &&
    target.closest(
      'input,textarea,select,[contenteditable]:not([contenteditable="false"]),[data-no-drag],[role="menu"]',
    ) !== null
  );
}

function Card<T extends { id: string }>({
  item,
  label,
  reorder,
  first,
  last,
  columns,
  currentColumn,
  columnLabel,
  onMove,
  index,
  children,
  disabled,
  menu,
  className,
  contextMenu,
  touchTrigger,
}: {
  className?: string | undefined;
  touchTrigger?: boolean | undefined;
  contextMenu?: ((menu: KanbanItemContextMenu) => ReactNode) | undefined;
  item: T;
  label: string;
  reorder: boolean;
  first: boolean;
  last: boolean;
  columns: readonly KanbanColumn<T>[];
  currentColumn: string;
  columnLabel: (id: string) => string;
  onMove: (column: string, index: number) => void;
  index: number;
  children: ReactNode;
  disabled: boolean;
  menu?: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const [anchor, setAnchor] = useState<VirtualAnchor | undefined>(undefined);
  const custom = contextMenu !== undefined;
  const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({
    id: item.id,
    data: { kind: 'item', columnId: currentColumn },
    disabled,
  });
  return (
    // Menu shortcuts are delegated from the interactive card content; keep list semantics.
    // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
    <li
      ref={setNodeRef}
      data-kanban-item={item.id}
      data-slot="kanban-card"
      style={{ transform: CSS.Transform.toString(transform), transition }}
      className={cn(
        'group/kanban-card relative flex touch-manipulation flex-col gap-2 rounded-md border border-line bg-surface px-3 py-2.5 shadow-sm hover:border-line-2',
        isDragging && 'z-10 opacity-40',
        className,
      )}
      aria-describedby={attributes['aria-describedby']}
      onContextMenu={(event) => {
        // The custom menu is portalled but its events still bubble here: ignore them.
        if (custom && !event.currentTarget.contains(event.target as Node)) return;
        if (disabled || (event.target instanceof Element && event.target.closest('[role="menu"]')))
          return;
        event.preventDefault();
        if (custom) setAnchor(virtualAnchor(event.clientX, event.clientY));
        setOpen(true);
      }}
      onKeyDown={(event) => {
        if (
          !disabled &&
          !event.defaultPrevented &&
          (event.key === 'ContextMenu' || (event.key === 'F10' && event.shiftKey))
        ) {
          if (custom && !event.currentTarget.contains(event.target as Node)) return;
          event.preventDefault();
          event.stopPropagation();
          if (custom) {
            const rect = (event.target as Element).getBoundingClientRect();
            setAnchor(virtualAnchor(rect.left, rect.bottom));
          }
          setOpen(true);
        }
      }}
      onMouseDown={(event) => {
        if (custom && !event.currentTarget.contains(event.target as Node)) return;
        if (event.button !== 0 || isDragControl(event.target)) return;
        listeners?.onMouseDown?.(event);
      }}
      onTouchStart={(event) => {
        if (custom && !event.currentTarget.contains(event.target as Node)) return;
        if (isDragControl(event.target)) return;
        listeners?.onTouchStart?.(event);
      }}
    >
      {contextMenu?.({
        open,
        onOpenChange: setOpen,
        anchor,
        move: onMove,
        moveBy: (delta) => {
          if (reorder) onMove(currentColumn, index + delta);
        },
        canMoveUp: reorder && !first,
        canMoveDown: reorder && !last,
        columnId: currentColumn,
      })}
      {custom && touchTrigger === true && (
        <button
          type="button"
          data-no-drag
          data-slot="kanban-touch-more"
          disabled={disabled}
          aria-label={`More actions for ${label}`}
          aria-haspopup="menu"
          aria-expanded={open}
          className="absolute top-0 right-0 z-10 inline-grid size-11 place-items-center rounded-md text-fg-3 outline-offset-2 active:bg-hover focus-visible:outline-2 focus-visible:outline-accent"
          onPointerDown={(event) => {
            // The drag sensors listen on the card: a press on this button is not a drag.
            event.stopPropagation();
          }}
          onClick={(event) => {
            event.stopPropagation();
            const rect = event.currentTarget.getBoundingClientRect();
            setAnchor(virtualAnchor(rect.left, rect.bottom));
            setOpen(true);
          }}
        >
          <Icon icon={MoreHorizontal} size={18} />
        </button>
      )}
      {!custom && (
        <div data-no-drag className="absolute top-1 right-1 z-10">
          <Menu open={open} onOpenChange={setOpen}>
            <MenuTrigger
              disabled={disabled}
              className="inline-grid size-5.5 place-items-center rounded-[5px] bg-surface text-fg-3 opacity-0 [@media(hover:none)]:opacity-100 outline-offset-2 group-focus-within/kanban-card:opacity-100 group-hover/kanban-card:opacity-100 hover:bg-hover hover:text-fg focus-visible:outline-2 focus-visible:outline-accent data-popup-open:opacity-100"
              aria-label={`Actions for ${label}`}
              onClick={(event) => {
                event.stopPropagation();
              }}
            >
              <Icon icon={MoreHorizontal} size={14} />
            </MenuTrigger>
            <MenuContent>
              {menu}
              <MenuGroup>
                <MenuGroupLabel>Move to</MenuGroupLabel>
                {columns
                  .filter((c) => c.id !== currentColumn)
                  .map((column) => (
                    <MenuItem
                      key={column.id}
                      onClick={(event) => {
                        event.stopPropagation();
                        onMove(column.id, 0);
                      }}
                    >
                      Move to ▸ {columnLabel(column.id)}
                    </MenuItem>
                  ))}
              </MenuGroup>
              {reorder && (
                <>
                  <MenuItem
                    disabled={first}
                    onClick={(event) => {
                      event.stopPropagation();
                      onMove(currentColumn, index - 1);
                    }}
                  >
                    Move up
                  </MenuItem>
                  <MenuItem
                    disabled={last}
                    onClick={(event) => {
                      event.stopPropagation();
                      onMove(currentColumn, index + 1);
                    }}
                  >
                    Move down
                  </MenuItem>
                </>
              )}
            </MenuContent>
          </Menu>
        </div>
      )}
      {children}
    </li>
  );
}
