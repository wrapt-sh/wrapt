import { reorderPresentation } from '@wrapt/board-engine';
import { Button, Icon, SegmentedControl } from '@wrapt/ui';
import {
  ChevronsUpDown,
  Frame,
  ListChecks,
  Minus,
  Play,
  RectangleHorizontal,
  Shapes,
  StickyNote,
  Type,
  type LucideIcon,
} from 'lucide-react';
import { useRef, type DragEvent, type KeyboardEvent } from 'react';
import type { BoardUi } from '../../canvas/board-ui';
import { focusItem } from '../../canvas/focus-item';
import {
  frameUi,
  movePresented,
  presentedIndex,
  startPresenting,
  togglePresentation,
  zoomToFrame,
  type FrameRow,
  type OutlineRow,
  type PanelTab,
} from '../../canvas/frames/frame-ui';
import { useCell, useFrameRows, useOutlineRows } from '../../canvas/frames/useFrames';
import { useBoardUiState } from '../../canvas/ui-hooks';

const TABS = [
  { value: 'frames', label: 'Frames' },
  { value: 'outline', label: 'Outline' },
] as const;

const ROW =
  'bd-fr group flex cursor-pointer items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] text-fg hover:bg-hover';

/** The icon of an item type in the outline (the mockup's, from the icons the app already uses). */
const OUTLINE_ICONS: Readonly<Record<string, LucideIcon>> = {
  frame: Frame,
  ref_card: ListChecks,
  sticky: StickyNote,
  shape: Shapes,
  text: Type,
  card: RectangleHorizontal,
};

/**
 * One frame of the Frames tab (mockup `.bd-fr`): grip, number, name, count and the presentation
 * toggle. The row zooms to the frame; a presented row drags to reorder (Alt with the arrow keys
 * does the same from the keyboard); the toggle is a separate button.
 */
function FrameRowView({
  ui,
  row,
  readOnly,
  draggingRef,
}: {
  ui: BoardUi;
  row: FrameRow;
  readOnly: boolean;
  draggingRef: { current: string | null };
}) {
  const store = ui.session.store;
  const reorderable = row.presented && !readOnly;
  const onDrop = (event: DragEvent<HTMLDivElement>): void => {
    const from = draggingRef.current;
    draggingRef.current = null;
    if (from === null || !reorderable || from === row.id) return;
    event.preventDefault();
    const index = presentedIndex(store, row.id);
    if (index >= 0) movePresented(store, from, index);
  };
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>): void => {
    if (!event.altKey || !reorderable) return;
    if (event.key !== 'ArrowUp' && event.key !== 'ArrowDown') return;
    event.preventDefault();
    store.gestureEnd();
    reorderPresentation(store, [row.id], event.key === 'ArrowUp' ? 'backward' : 'forward');
    store.gestureEnd();
  };
  return (
    // The row only carries the drag and the Alt+arrow reorder; its buttons are the controls.
    // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
    <div
      role="group"
      aria-label={row.name}
      data-slot="frame-row"
      data-frame={row.id}
      className={ROW}
      draggable={reorderable}
      onDragStart={(event) => {
        draggingRef.current = row.id;
        event.dataTransfer.effectAllowed = 'move';
      }}
      onDragEnd={() => {
        draggingRef.current = null;
      }}
      onDragOver={(event) => {
        if (draggingRef.current !== null && reorderable) event.preventDefault();
      }}
      onDrop={onDrop}
      onKeyDown={onKeyDown}
    >
      <button
        type="button"
        className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 text-left"
        aria-label={`${row.name}, ${String(row.count)} ${row.count === 1 ? 'item' : 'items'}`}
        onClick={() => {
          zoomToFrame(ui, row.id);
        }}
      >
        <span aria-hidden="true" className="grip grid cursor-grab place-items-center text-fg-3">
          <Icon icon={ChevronsUpDown} size={14} />
        </span>
        <span
          aria-hidden="true"
          className="bd-frn w-3.5 text-center font-mono text-[11px] text-fg-3"
        >
          {row.number}
        </span>
        <span className="grow truncate">{row.name}</span>
        <span aria-hidden="true" className="text-[11.5px] text-fg-3">
          {row.count}
        </span>
      </button>
      <Button
        variant="ghost"
        size="icon-sm"
        className="size-6 min-w-0 text-fg-2"
        aria-label={row.presented ? 'Remove from presentation' : 'Add to presentation'}
        aria-pressed={row.presented}
        disabled={readOnly}
        onClick={() => {
          togglePresentation(store, row.id, !row.presented);
        }}
      >
        <Icon icon={row.presented ? Play : Minus} size={14} />
      </Button>
    </div>
  );
}

function OutlineRowView({ ui, row }: { ui: BoardUi; row: OutlineRow }) {
  return (
    <button
      type="button"
      data-slot="outline-row"
      data-item={row.id}
      className={ROW}
      onClick={() => {
        focusItem(ui, row.id);
      }}
    >
      <span aria-hidden="true" className="grid place-items-center text-fg-3">
        <Icon icon={OUTLINE_ICONS[row.type] ?? RectangleHorizontal} size={14} />
      </span>
      <span className="grow truncate">{row.label}</span>
    </button>
  );
}

/**
 * The frame panel (mockup `.bd-panel`), left of the canvas: tabs Frames and Outline. Frames lists
 * the presentation first, then the other frames, with the footer "n of m in presentation" and
 * Present. Outline lists up to 40 items and zooms to the one clicked. Open by default; the board
 * bar toggles it.
 */
export function FramePanel({ ui }: { ui: BoardUi }) {
  const state = frameUi(ui);
  const open = useCell(state.panel);
  const tab = useCell(state.tab);
  const frames = useFrameRows(ui);
  const outline = useOutlineRows(ui);
  const { readOnly } = useBoardUiState(ui);
  const draggingRef = useRef<string | null>(null);
  if (!open) return null;
  const presented = frames.filter((row) => row.presented).length;
  return (
    <aside
      data-slot="frame-panel"
      aria-label="Frames"
      className="bd-panel flex min-h-0 w-[244px] flex-none flex-col border-r border-line bg-surface"
    >
      <div className="bd-ptabs px-3 pt-2.5 pb-1.5">
        <SegmentedControl<PanelTab>
          label="Panel"
          options={TABS}
          value={tab}
          onValueChange={(next) => {
            state.tab.set(next);
          }}
        />
      </div>
      {tab === 'frames' ? (
        <>
          <div className="bd-flist flex min-h-0 flex-1 flex-col gap-px overflow-auto px-1.5 py-1">
            {frames.length === 0 ? (
              <div className="empty px-3 py-5 text-[13px] text-fg-3">
                No frames yet. Press F to add one.
              </div>
            ) : (
              frames.map((row) => (
                <FrameRowView
                  key={row.id}
                  ui={ui}
                  row={row}
                  readOnly={readOnly}
                  draggingRef={draggingRef}
                />
              ))
            )}
          </div>
          <div className="bd-pf flex items-center gap-2.5 border-t border-line px-3 py-2.5">
            <Button
              size="sm"
              onClick={() => {
                startPresenting(ui);
              }}
            >
              <Icon icon={Play} size={14} />
              Present
            </Button>
            <span className="text-[11.5px] text-fg-3">
              {`${String(presented)} of ${String(frames.length)} in presentation`}
            </span>
          </div>
        </>
      ) : (
        <div className="bd-flist flex min-h-0 flex-1 flex-col gap-px overflow-auto px-1.5 py-1">
          {outline.map((row) => (
            <OutlineRowView key={row.id} ui={ui} row={row} />
          ))}
        </div>
      )}
    </aside>
  );
}
