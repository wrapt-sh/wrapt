import { cssColor, numberStyle, textAlign } from '../item-style';
import { ItemBox, type ItemViewProps } from './Item';
import { ItemText } from './ItemText';

/** A free text (mockup `.bi-text`): text on the board, no box. */
export function Text(view: ItemViewProps) {
  const { item, editing } = view;
  return (
    <ItemBox
      view={view}
      type="text"
      label={`Text: ${item.text}`}
      className="px-1 py-0.5 text-fg"
      style={{
        color: cssColor(item.s['color'], 'var(--fg)'),
        fontSize: numberStyle(item, 'fs', 16),
        lineHeight: 1.3,
      }}
    >
      <ItemText item={item} editing={editing} style={{ textAlign: textAlign(item) }} />
    </ItemBox>
  );
}
