import { Avatar } from '@wrapt/ui';
import { useContext, useSyncExternalStore } from 'react';
import { createPortal } from 'react-dom';
import type { RefPickerStore } from './ref-picker.ts';
import { SurfaceIdContext } from './surface-context.ts';

/** The list under the caret while `[[query` is being typed (`[[`) or `@query` (the combobox pattern, see ref-picker.ts). */

const WIDTH = 320;
const MARGIN = 8;

function announcement(status: string, count: number, query: string): string {
  if (status === 'error') return 'Search failed';
  if (status === 'loading') return 'Searching…';
  if (status === 'ready') {
    if (count === 0) return 'No matches';
    return `${String(count)} ${count === 1 ? 'result' : 'results'}`;
  }
  return query === '' ? 'Type to search' : '';
}

export function RefPicker({ store }: { store: RefPickerStore }) {
  const state = useSyncExternalStore(store.subscribe, store.getState);
  const surfaceId = useContext(SurfaceIdContext);
  if (!state.active) return null;
  const left = state.coords === null ? MARGIN : Math.max(MARGIN, state.coords.left);
  const style = {
    left: Math.min(left, Math.max(MARGIN, window.innerWidth - WIDTH - MARGIN)),
    top: state.coords === null ? MARGIN : state.coords.bottom + 4,
  };
  const message = announcement(state.status, state.items.length, state.query);
  // The count is announced politely; a visible message shows only when there are no rows.
  const visible = state.status !== 'ready' || state.items.length === 0;
  return createPortal(
    <div className="wrapt-ref-picker" data-wrapt-editor-surface={surfaceId} style={style}>
      <ul
        id={store.listboxId}
        role="listbox"
        aria-label={state.mode === 'person' ? 'People' : 'Matching items'}
        aria-busy={state.status === 'loading'}
        className="wrapt-ref-picker__list"
      >
        {state.items.map((item, index) => {
          const key = item.type === 'person' ? `@${item.handle}` : item.ref.ref;
          const reason = item.type === 'person' && item.disabled;
          return (
            // The options are driven from the editor (aria-activedescendant); focus stays in the text.
            // eslint-disable-next-line jsx-a11y/click-events-have-key-events
            <li
              key={key}
              id={store.optionId(index)}
              role="option"
              aria-selected={index === state.activeIndex}
              aria-disabled={reason || undefined}
              aria-describedby={reason ? `${store.optionId(index)}-reason` : undefined}
              className={
                item.type === 'person'
                  ? 'wrapt-ref-picker__option wrapt-ref-picker__option--person'
                  : 'wrapt-ref-picker__option'
              }
              onMouseDown={(event) => {
                // keep the caret in the editor
                event.preventDefault();
              }}
              onMouseMove={() => {
                if (index !== state.activeIndex) store.setActive(index);
              }}
              onClick={() => {
                store.select(index);
              }}
            >
              {item.type === 'person' ? (
                <>
                  <Avatar name={item.person.name} seed={item.person.user_id} size="sm" />
                  <span className="wrapt-ref-picker__title">{item.person.name}</span>
                  <span className="wrapt-ref-picker__kind">@{item.handle}</span>
                  {item.disabled && (
                    <span
                      id={`${store.optionId(index)}-reason`}
                      className="wrapt-ref-picker__reason"
                    >
                      Can&apos;t be mentioned: the handle ends with ‘{item.handle.slice(-1)}’
                    </span>
                  )}
                </>
              ) : (
                <>
                  <span className="wrapt-ref-picker__ref">{item.ref.ref}</span>
                  <span className="wrapt-ref-picker__kind">{item.ref.kind}</span>
                  <span className="wrapt-ref-picker__title">{item.ref.title}</span>
                </>
              )}
            </li>
          );
        })}
      </ul>
      <div
        role="status"
        aria-live="polite"
        className={visible ? 'wrapt-ref-picker__status' : 'wrapt-sr-only'}
      >
        {message}
      </div>
    </div>,
    document.body,
  );
}
