import { readTags } from '@wrapt/board-engine';
import { cssColor, numberStyle, stringData } from '../item-style';
import { ItemBox, type ItemViewProps } from './Item';
import { ItemText } from './ItemText';

/**
 * A card (mockup `.bi-card`): a white card with a title, the body text and a tag row. The title is
 * `d.title`; a card without one shows its text as the title, as in the mockup.
 */
export function Card(view: ItemViewProps) {
  const { item, editing } = view;
  const title = stringData(item, 'title');
  return (
    <ItemBox
      view={view}
      type="card"
      label={`Card: ${title === '' ? item.text : title}`}
      className="flex flex-col gap-2 overflow-hidden rounded-lg border border-line-2 bg-surface px-3 py-2.5 shadow-sm"
      style={{
        background: cssColor(item.s['fill'], 'var(--surface)'),
        borderColor: cssColor(item.s['stroke'], 'var(--line-2)'),
      }}
    >
      {title !== '' && (
        <div
          data-slot="card-title"
          className="bi-ct text-[13.5px]/[1.35] font-medium text-fg"
          style={{ fontSize: numberStyle(item, 'fs', 13.5) }}
        >
          {title}
        </div>
      )}
      <ItemText
        item={item}
        editing={editing}
        className={
          title === ''
            ? 'bi-ct text-[13.5px]/[1.35] font-medium text-fg'
            : 'text-[12.5px] text-fg-2'
        }
      />
      <div className="bi-cs flex items-center gap-1.5">
        {(readTags(item.d).length === 0 ? ['Card'] : readTags(item.d)).map((tag) => (
          <span
            key={tag}
            className="tag inline-flex h-[18px] items-center rounded bg-sunken px-1.5 text-[11px] font-medium text-fg-2"
          >
            {tag}
          </span>
        ))}
      </div>
    </ItemBox>
  );
}
