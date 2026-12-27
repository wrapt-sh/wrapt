import { getRichText, type BoardItem } from '@wrapt/board-engine';
import type { CSSProperties } from 'react';
import { useBoardUiOptional } from '../ui-hooks';
import { RichEditor, RICH_TEXT_CLASS } from '../text/RichEditor';
import { RichText } from '../text/RichText';
import { itemFragment } from '../text/write';

/**
 * The text of an item (mockup `.bi-tx`). Shown, it is the item's `tx` fragment as rich text (bold,
 * italic, strike, links, bullet lists); while `editing` it is the text editor bound to that
 * fragment. Without a board (a view rendered on its own) it is the plain-text projection. The
 * markup (the `bi-tx` element with `data-edit`) is the same in both states.
 */
export function ItemText({
  item,
  editing,
  className,
  style,
}: {
  item: BoardItem;
  /** True while this item's text is being edited. */
  editing: boolean;
  className?: string;
  style?: CSSProperties;
}) {
  const ui = useBoardUiOptional();
  if (ui !== null && editing && !ui.state.get().readOnly) {
    return (
      <RichEditor
        ui={ui}
        id={item.id}
        {...(className === undefined ? {} : { className })}
        {...(style === undefined ? {} : { style })}
      />
    );
  }
  const fragment = ui === null ? undefined : itemFragment(ui.session.doc, item.id);
  return (
    <div
      data-edit={item.id}
      style={style}
      className={`bi-tx ${RICH_TEXT_CLASS} ${className ?? ''}`}
    >
      {fragment ? <RichText blocks={getRichText(fragment)} /> : item.text}
    </div>
  );
}
