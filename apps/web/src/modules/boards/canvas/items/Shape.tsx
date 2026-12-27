import { cssColor, numberStyle, SHAPE_CLIPS, shapeKind, textAlign } from '../item-style';
import { ItemBox, type ItemViewProps } from './Item';
import { ItemText } from './ItemText';
import { isShapeOutline, ShapeOutlinePaths } from './shape-svg';

/** The look of the outline layer per kind (mockup `.bi-shp` and its `sh-*` variants). */
const OUTLINE: Readonly<Record<string, string>> = {
  rect: 'rounded-md',
  roundrect: 'rounded-lg',
  pill: 'rounded-full',
  ellipse: 'rounded-[50%]',
  diamond: 'rounded-sm scale-[.7] rotate-45',
  triangle: '',
  parallelogram: '',
};

/**
 * A shape (mockup `.bi-shape`): a filled, stroked outline with centred text. The outline is its
 * own layer so the diamond can rotate without turning the text.
 */
export function Shape(view: ItemViewProps) {
  const { item, editing } = view;
  const kind = shapeKind(item);
  const clip = SHAPE_CLIPS[kind];
  const stroke = numberStyle(item, 'sw', 2);
  const fill = cssColor(item.s['fill'], 'var(--surface)');
  const border = cssColor(item.s['stroke'], 'var(--fg-2)');
  return (
    <ItemBox
      view={view}
      type="shape"
      label={`Shape: ${item.text}`}
      className={`sh-${kind} grid place-items-center text-center font-medium`}
      style={{
        fontSize: numberStyle(item, 'fs', 14),
        color: cssColor(item.s['color'], 'var(--fg)'),
      }}
    >
      {isShapeOutline(kind) ? (
        <svg
          data-slot="shape-outline"
          viewBox="0 0 100 100"
          preserveAspectRatio="none"
          aria-hidden="true"
          className="bi-shs absolute inset-0 -z-10 size-full overflow-visible"
        >
          <ShapeOutlinePaths kind={kind} paint={{ fill, stroke: border, strokeWidth: stroke }} />
        </svg>
      ) : (
        <div
          data-slot="shape-outline"
          className={`bi-shp absolute inset-0 -z-10 border-fg-2 bg-surface ${OUTLINE[kind] ?? ''}`}
          style={{
            background: fill,
            borderColor: border,
            borderWidth: clip === undefined ? stroke : 0,
            borderStyle: 'solid',
            ...(clip === undefined ? {} : { clipPath: clip }),
          }}
        />
      )}
      <ItemText
        item={item}
        editing={editing}
        className="relative px-2.5 py-1"
        style={{ textAlign: textAlign(item, 'center') }}
      />
    </ItemBox>
  );
}
