import { setItemData } from '@wrapt/board-engine';
import { useEffect, useRef, useState } from 'react';
import { frameName } from '../frames/frame-ui';
import { useFrameCount } from '../frames/useFrames';
import { cssColor, stringData } from '../item-style';
import { useBoardUiOptional } from '../ui-hooks';
import { ItemBox, type ItemViewProps } from './Item';

/** The longest frame title the field takes. */
export const MAX_FRAME_TITLE = 120;

/**
 * The title of a frame while it is renamed: a field in the title bar. Enter and leaving the field
 * keep the name, Escape drops the change; an empty name goes back to "Frame". The field is marked
 * `data-bd-editor` so the canvas leaves its pointer events and keys alone.
 */
function FrameTitleField({ id, initial }: { id: string; initial: string }) {
  const ui = useBoardUiOptional();
  const [value, setValue] = useState(initial);
  const field = useRef<HTMLInputElement>(null);
  const finished = useRef(false);
  useEffect(() => {
    field.current?.focus();
    field.current?.select();
  }, []);
  if (ui === null) return null;
  const finish = (keep: boolean): void => {
    if (finished.current) return;
    finished.current = true;
    const store = ui.session.store;
    const title = value.trim();
    if (keep && title !== initial.trim()) {
      store.gestureEnd();
      setItemData(store, [id], { title: title === '' ? undefined : title });
      store.gestureEnd();
    }
    ui.stopEditing();
  };
  return (
    <input
      ref={field}
      data-bd-editor=""
      aria-label="Frame name"
      value={value}
      maxLength={MAX_FRAME_TITLE}
      className="h-5 w-40 rounded border border-accent bg-surface px-1 text-[13px] font-medium text-fg outline-none"
      onChange={(event) => {
        setValue(event.target.value);
      }}
      onKeyDown={(event) => {
        if (event.key === 'Enter') {
          event.preventDefault();
          finish(true);
        } else if (event.key === 'Escape') {
          event.preventDefault();
          event.stopPropagation();
          finish(false);
        }
      }}
      onBlur={() => {
        finish(true);
      }}
    />
  );
}

/**
 * A frame (mockup `.bi-frame`): a translucent box with its title bar above it, the name and how
 * many items it holds (`bi-ft`, `bi-ftn`, `bi-fc`). It sits behind every other item whatever its
 * rank (z-index 0 against 2), is picked by its border and title (the engine's hit test) and is
 * renamed by a double click on the title. The count is live: items dropped in or dragged out
 * change it without this view's own props changing.
 */
export function Frame(view: ItemViewProps) {
  const { item, editing } = view;
  const ui = useBoardUiOptional();
  const count = useFrameCount(ui === null ? null : ui.session.store, item.id);
  const name = frameName(item);
  const title = stringData(item, 'title');
  return (
    <ItemBox
      view={view}
      type="frame"
      label={`Frame: ${name}`}
      className="rounded-[10px] border-[1.5px] border-line-2"
      style={{
        zIndex: 0,
        background: cssColor(
          item.s['fill'],
          'color-mix(in oklab, var(--surface) 70%, transparent)',
        ),
        borderColor: cssColor(item.s['stroke'], 'var(--line-2)'),
      }}
    >
      <div
        data-slot="frame-title"
        className="bi-ft absolute top-[-26px] left-0 flex items-center gap-2 text-[13px] font-medium whitespace-nowrap text-fg-2"
      >
        {editing && ui !== null && !ui.state.get().readOnly ? (
          <FrameTitleField id={item.id} initial={title} />
        ) : (
          <span
            data-slot="frame-name"
            className="bi-ftn"
            onDoubleClick={(event) => {
              // The engine only edits text items; the rename is this view's, so the canvas's own
              // double click (which would find nothing to edit) is not told.
              event.stopPropagation();
              ui?.startEditing(item.id);
            }}
          >
            {name}
          </span>
        )}
        <span data-slot="frame-count" className="bi-fc font-mono text-[11px] text-fg-3">
          {count}
        </span>
      </div>
    </ItemBox>
  );
}
