import { Button, Icon, Menu, MenuContent, MenuItem, MenuTrigger } from '@wrapt/ui';
import { Map as MapIcon, Maximize2, Minus, Plus, Redo2, Undo2 } from 'lucide-react';
import type { BoardUi } from '../../canvas/board-ui';
import { useStoreChange } from '../../canvas/store-hooks';
import { useBoardUiState } from '../../canvas/ui-hooks';

/** The zoom presets of the value menu, besides fit and zoom to selection. */
export const ZOOM_PRESETS: readonly number[] = [0.5, 1, 2];

const ICON_BUTTON = 'size-6 min-w-0 text-fg-2 hover:text-fg disabled:opacity-35';

/**
 * Undo, redo and zoom (mockup `.bd-zc`), bottom left. The value is a menu of presets (50, 100 and
 * 200 %, fit, zoom to selection); the mockup's click-to-reset is its "100%" entry. Undo and redo
 * act on this person's changes only. Read-only people keep zoom and the minimap.
 */
export function ZoomControl({ ui }: { ui: BoardUi }) {
  const store = ui.session.store;
  useStoreChange(store, 'any');
  const { readOnly, minimap } = useBoardUiState(ui);
  const zoom = store.viewport.zoom;
  return (
    <div
      data-bd-ui=""
      data-slot="zoom-control"
      className="bd-zc absolute bottom-3.5 left-3.5 z-10 flex items-center gap-0.5 rounded-[10px] border border-line bg-surface p-1 shadow-md"
    >
      <Button
        variant="ghost"
        size="icon-sm"
        className={ICON_BUTTON}
        aria-label="Undo"
        title="Undo (⌘Z)"
        disabled={readOnly || !store.canUndo}
        onClick={() => {
          ui.run({ type: 'undo' });
        }}
      >
        <Icon icon={Undo2} size={14} />
      </Button>
      <Button
        variant="ghost"
        size="icon-sm"
        className={ICON_BUTTON}
        aria-label="Redo"
        title="Redo (⇧⌘Z)"
        disabled={readOnly || !store.canRedo}
        onClick={() => {
          ui.run({ type: 'redo' });
        }}
      >
        <Icon icon={Redo2} size={14} />
      </Button>
      <span aria-hidden="true" className="mx-1 h-[18px] w-px self-center bg-line" />
      <Button
        variant="ghost"
        size="icon-sm"
        className={ICON_BUTTON}
        aria-label="Zoom out"
        onClick={() => {
          ui.run({ type: 'zoom', mode: 'out' });
        }}
      >
        <Icon icon={Minus} size={14} />
      </Button>
      <Menu>
        <MenuTrigger
          aria-label="Zoom level"
          title="Zoom presets"
          className="h-[26px] min-w-[46px] cursor-pointer rounded-md font-mono text-xs font-medium text-fg-2 hover:bg-hover hover:text-fg"
        >
          {`${String(Math.round(zoom * 100))}%`}
        </MenuTrigger>
        <MenuContent side="top" align="start">
          <MenuItem
            onClick={() => {
              ui.run({ type: 'zoom', mode: 'fit' });
            }}
          >
            Zoom to fit
          </MenuItem>
          <MenuItem
            onClick={() => {
              ui.run({ type: 'zoom', mode: 'selection' });
            }}
          >
            Zoom to selection
          </MenuItem>
          {ZOOM_PRESETS.map((preset) => (
            <MenuItem
              key={preset}
              onClick={() => {
                if (preset === 1) ui.run({ type: 'zoom', mode: 'reset' });
                else ui.setZoom(preset);
              }}
            >
              {`${String(preset * 100)}%`}
            </MenuItem>
          ))}
        </MenuContent>
      </Menu>
      <Button
        variant="ghost"
        size="icon-sm"
        className={ICON_BUTTON}
        aria-label="Zoom in"
        onClick={() => {
          ui.run({ type: 'zoom', mode: 'in' });
        }}
      >
        <Icon icon={Plus} size={14} />
      </Button>
      <Button
        variant="ghost"
        size="icon-sm"
        className={ICON_BUTTON}
        aria-label="Zoom to fit"
        title="Zoom to fit (1)"
        onClick={() => {
          ui.run({ type: 'zoom', mode: 'fit' });
        }}
      >
        <Icon icon={Maximize2} size={14} />
      </Button>
      <Button
        variant="ghost"
        size="icon-sm"
        className={`${ICON_BUTTON} aria-pressed:text-accent-ink`}
        aria-label="Toggle minimap"
        aria-pressed={minimap}
        title="Minimap (M)"
        onClick={() => {
          ui.run({ type: 'toggle-minimap' });
        }}
      >
        <Icon icon={MapIcon} size={14} />
      </Button>
    </div>
  );
}
