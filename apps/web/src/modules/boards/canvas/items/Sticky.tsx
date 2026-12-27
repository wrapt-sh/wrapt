import { stickyColors, numberStyle, stringStyle, textAlign } from '../item-style';
import { ItemBox, type ItemViewProps } from './Item';
import { ItemTags } from './ItemTags';
import { ItemText } from './ItemText';

/** A sticky note (mockup `.bi-sticky`): a coloured square with text; white text on dark colours. */
export function Sticky(view: ItemViewProps) {
  const { item, editing } = view;
  const { background, color } = stickyColors(item);
  const valign = stringStyle(item, 'valign', 'top');
  return (
    <ItemBox
      view={view}
      type="sticky"
      label={`Sticky note: ${item.text}`}
      className={`flex overflow-hidden rounded-[3px] p-3.5 font-medium shadow-md ${
        valign === 'middle' ? 'items-center' : valign === 'bottom' ? 'items-end' : 'items-start'
      }`}
      style={{ background, color, fontSize: numberStyle(item, 'fs', 15), lineHeight: 1.35 }}
    >
      <ItemText
        item={item}
        editing={editing}
        style={{ textAlign: textAlign(item), width: '100%' }}
      />
      <ItemTags item={item} />
    </ItemBox>
  );
}
