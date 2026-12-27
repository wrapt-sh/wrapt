import type { BoardItem, WorldRect } from '@wrapt/board-engine';
import type { CSSProperties, ReactNode } from 'react';

/** What every item view receives. */
export interface ItemViewProps {
  item: BoardItem;
  /** The item's rectangle in world units (frame-relative positions already resolved). */
  rect: WorldRect;
  selected: boolean;
  /** Whether this item's text is being edited. */
  editing: boolean;
  /** Whether the tag filter hides it (dimmed, mockup `.bi.dim`); it stays selectable. */
  dim?: boolean;
}

const BASE = 'bi absolute box-border z-[2] cursor-default select-none';
const SELECTED = 'sel outline-2 outline-offset-2 outline-accent';

/**
 * The box of an item (mockup `.bi`): position, size and rotation in world units, the selected and
 * locked states. The item types put their own look in `className` and `style` and their content
 * in `children`.
 */
export function ItemBox({
  view,
  type,
  className = '',
  style,
  label,
  children,
}: {
  view: ItemViewProps;
  type: string;
  className?: string;
  style?: CSSProperties;
  label: string;
  children: ReactNode;
}) {
  const { item, rect, selected } = view;
  const classes = [
    BASE,
    `bi-${type}`,
    selected ? SELECTED : '',
    view.dim === true ? 'dim opacity-25 transition-opacity duration-100' : '',
    item.lock ? 'locked cursor-not-allowed' : '',
    className,
  ]
    .filter((c) => c !== '')
    .join(' ');
  return (
    <div
      role="group"
      aria-label={label}
      data-bi={item.id}
      data-type={item.t}
      data-selected={selected ? 'true' : undefined}
      data-locked={item.lock ? 'true' : undefined}
      data-dim={view.dim === true ? 'true' : undefined}
      className={classes}
      style={{
        left: rect.x,
        top: rect.y,
        width: rect.w,
        height: rect.h,
        ...(rect.r % 360 === 0 ? {} : { transform: `rotate(${String(rect.r)}deg)` }),
        ...style,
      }}
    >
      {children}
    </div>
  );
}
