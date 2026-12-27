import { strokeLocalPoints, strokeWidth } from '@wrapt/board-engine';
import { cssColor } from '../item-style';
import { ItemBox, type ItemViewProps } from './Item';

/**
 * A pen stroke (mockup `.bi-stroke`): the polyline of `d.pts` mapped from the base space
 * `d.bw` x `d.bh` into the item's box (`x * w / bw`, `y * h / bh`), the same mapping the painter
 * and the hit test use. The view box is the box itself, so the line width and the radius of a dot
 * stay constant in world units whatever the resize (a resize writes only the geometry). A stroke
 * of one point is a dot.
 */
export function Stroke(view: ItemViewProps) {
  const { item } = view;
  const { w, h } = view.rect;
  const points = strokeLocalPoints(item, { w, h });
  const width = strokeWidth(item.s);
  const color = cssColor(item.s['color'], 'var(--fg)');
  const first = points[0];
  return (
    <ItemBox
      view={view}
      type="stroke"
      label="Pen stroke"
      className="[&:not(.sel):hover]:outline-1 [&:not(.sel):hover]:outline-offset-2 [&:not(.sel):hover]:outline-line-2 [&:not(.sel):hover]:outline-dashed"
    >
      <svg
        data-slot="stroke-svg"
        viewBox={`0 0 ${String(w)} ${String(h)}`}
        preserveAspectRatio="none"
        aria-hidden="true"
        className="bi-stk absolute inset-0 size-full overflow-visible"
      >
        {points.length === 1 && first !== undefined ? (
          <circle cx={first.x} cy={first.y} r={width / 2} fill={color} />
        ) : (
          <polyline
            points={points.map((point) => `${String(point.x)},${String(point.y)}`).join(' ')}
            fill="none"
            stroke={color}
            strokeWidth={width}
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        )}
      </svg>
    </ItemBox>
  );
}
