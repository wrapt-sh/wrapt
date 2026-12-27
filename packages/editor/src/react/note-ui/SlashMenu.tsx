import { useContext, useLayoutEffect, useRef, useSyncExternalStore, useEffect } from 'react';
import { createPortal } from 'react-dom';
import { SurfaceIdContext } from '../surface-context.ts';
import type { SlashStore } from './slash-menu.ts';

/** The slash menu's list (mockup `.slash`, `renderSlash` in mockup/app.js). The editor keeps focus. */

const MARGIN = 8;
const GAP = 6;

export function SlashMenu({ store }: { store: SlashStore }) {
  const state = useSyncExternalStore(store.subscribe, store.getState);
  const root = useRef<HTMLDivElement>(null);
  const surfaceId = useContext(SurfaceIdContext);

  // Under the block, or above it when there is no room (the mockup's placement).
  useLayoutEffect(() => {
    const el = root.current;
    if (el === null || state.coords === null) return;
    const below = state.coords.bottom + GAP + el.offsetHeight < window.innerHeight;
    el.style.left = `${String(Math.max(MARGIN, Math.min(state.coords.left, window.innerWidth - el.offsetWidth - MARGIN)))}px`;
    el.style.top = `${String(below ? state.coords.bottom + GAP : Math.max(MARGIN, state.coords.top - el.offsetHeight - GAP))}px`;
  });

  useLayoutEffect(() => {
    root.current?.querySelector('.sel')?.scrollIntoView({ block: 'nearest' });
  }, [state.index, state.active]);

  // A press outside the menu closes it (the mockup's document `mousedown`).
  useEffect(() => {
    if (!state.active) return;
    const close = (event: MouseEvent): void => {
      if (event.target instanceof Node && root.current?.contains(event.target) === true) return;
      store.close();
    };
    document.addEventListener('mousedown', close);
    return () => {
      document.removeEventListener('mousedown', close);
    };
  }, [state.active, store]);

  if (!state.active) return null;
  const indexOf = new Map(state.flat.map((item, i) => [item, i]));
  return createPortal(
    // eslint-disable-next-line jsx-a11y/no-static-element-interactions -- keeps the caret in the editor; the rows are the controls
    <div
      ref={root}
      className="slash"
      data-wrapt-editor-surface={surfaceId}
      onMouseDown={(event) => {
        // keep the caret in the editor
        event.preventDefault();
      }}
    >
      <div id={store.listboxId} role="listbox" aria-label="Blocks">
        {state.groups.map(({ group, items }) => (
          <div key={group} role="group" aria-label={group}>
            <div className="sl-h" aria-hidden="true">
              {group}
            </div>
            {items.map((item) => {
              const index = indexOf.get(item) ?? 0;
              return (
                <button
                  key={item.kind}
                  type="button"
                  id={store.optionId(index)}
                  role="option"
                  tabIndex={-1}
                  aria-selected={index === state.index}
                  className={index === state.index ? 'sl-it sel' : 'sl-it'}
                  onMouseMove={() => {
                    if (index !== state.index) store.setActive(index);
                  }}
                  onClick={() => {
                    store.select(index);
                  }}
                >
                  <span className="gl" aria-hidden="true">
                    {item.glyph}
                  </span>
                  <span className="sl-label">{item.label}</span>
                  {item.shortcut !== '' && (
                    <span className="kb" aria-hidden="true">
                      {item.shortcut}
                    </span>
                  )}
                </button>
              );
            })}
          </div>
        ))}
      </div>
      {state.flat.length === 0 && (
        <div className="sl-none" role="status">
          No blocks match
        </div>
      )}
      <div className="sl-foot" aria-hidden="true">
        <span>Close menu</span>
        <span className="kb">esc</span>
      </div>
    </div>,
    document.body,
  );
}
