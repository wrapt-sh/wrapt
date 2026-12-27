import {
  expandRect,
  presentedFrames,
  resolveWorldRect,
  zoomToRect,
  type Size,
} from '@wrapt/board-engine';
import { Button, Icon } from '@wrapt/ui';
import { ArrowLeft, ArrowRight, X } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import type { BoardUi } from '../../canvas/board-ui';
import { isInteractive } from '../../canvas/edit-store';
import {
  DEFAULT_FRAME_NAME,
  frameName,
  frameUi,
  stopPresenting,
  TITLE_ROOM,
} from '../../canvas/frames/frame-ui';
import { useCell } from '../../canvas/frames/useFrames';
import { ItemLayer } from '../../canvas/ItemLayer';
import { useStoreChange } from '../../canvas/store-hooks';

/** Screen px around the presented frame. */
const PRESENT_PADDING = 56;
/** World units around the frame whose items are drawn too (they show over its edge). */
const NEIGHBOURHOOD = 400;

function useWindowSize(): Size {
  const [size, setSize] = useState<Size>({
    width: window.innerWidth,
    height: window.innerHeight,
  });
  useEffect(() => {
    const onResize = (): void => {
      setSize({ width: window.innerWidth, height: window.innerHeight });
    };
    window.addEventListener('resize', onResize);
    return () => {
      window.removeEventListener('resize', onResize);
    };
  }, []);
  return size;
}

function Stage({ ui, frames, index }: { ui: BoardUi; frames: readonly string[]; index: number }) {
  const store = ui.session.store;
  const revision = useStoreChange(store, 'doc');
  const size = useWindowSize();
  const stage = useRef<HTMLDivElement>(null);
  const frameId = frames[index];
  const last = frames.length - 1;
  const next = (): void => {
    frameUi(ui).step.set(Math.min(index + 1, last));
  };
  const previous = (): void => {
    frameUi(ui).step.set(Math.max(index - 1, 0));
  };
  const exit = (): void => {
    stopPresenting(ui);
  };

  // The board's own keys must not act behind the presentation (a letter would pick a tool, an
  // arrow would nudge): the stage takes every key before the shortcut registry sees it.
  const keys = useRef({ next, previous, exit });
  useEffect(() => {
    keys.current = { next, previous, exit };
  });
  useEffect(() => {
    const onKey = (event: KeyboardEvent): void => {
      event.stopPropagation();
      switch (event.key) {
        case 'Escape':
          event.preventDefault();
          keys.current.exit();
          break;
        case 'ArrowRight':
        case 'ArrowDown':
        case ' ':
        case 'PageDown':
          event.preventDefault();
          keys.current.next();
          break;
        case 'ArrowLeft':
        case 'ArrowUp':
        case 'PageUp':
          event.preventDefault();
          keys.current.previous();
          break;
        default:
          break;
      }
    };
    window.addEventListener('keydown', onKey, true);
    return () => {
      window.removeEventListener('keydown', onKey, true);
    };
  }, []);

  // Focus goes into the presentation and back to where it was.
  useEffect(() => {
    const before = document.activeElement;
    stage.current?.focus({ preventScroll: true });
    return () => {
      if (before instanceof HTMLElement) before.focus({ preventScroll: true });
    };
  }, []);

  const view = useMemo(() => {
    if (frameId === undefined) return null;
    const rect = resolveWorldRect(store.items(), frameId);
    if (!rect) return null;
    const box = { x: rect.x, y: rect.y - TITLE_ROOM, w: rect.w, h: rect.h + TITLE_ROOM };
    const viewport = zoomToRect(size, box, PRESENT_PADDING);
    // The items to draw: the ones near the frame, in stacking order.
    const near = new Set(
      store.index.search(expandRect(box, NEIGHBOURHOOD)).map((entry) => entry.id),
    );
    const ids = store
      .sortedItems()
      .filter((item) => near.has(item.id) && isInteractive(item.t))
      .map((item) => item.id);
    return { viewport, ids };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `revision` is the document's change counter
  }, [store, frameId, size, revision]);

  const frame = frameId === undefined ? undefined : store.item(frameId);
  const name = frame === undefined ? DEFAULT_FRAME_NAME : frameName(frame);
  return createPortal(
    <div
      ref={stage}
      role="dialog"
      aria-modal="true"
      aria-label={`Presentation: ${name}`}
      data-slot="present"
      tabIndex={-1}
      className="fixed inset-0 z-[60] overflow-hidden bg-bg text-fg outline-none"
    >
      {view !== null && (
        <div
          data-slot="present-world"
          className="bd-world absolute top-0 left-0 h-0 w-0 origin-top-left"
          style={{
            transform: `translate3d(${String(view.viewport.x)}px, ${String(view.viewport.y)}px, 0) scale(${String(view.viewport.zoom)})`,
          }}
        >
          <ItemLayer ui={ui} ids={view.ids} />
        </div>
      )}
      {/* A click anywhere on the stage steps forward; keys are handled for the whole window. */}
      <button
        type="button"
        data-slot="present-advance"
        aria-label="Advance"
        tabIndex={-1}
        className="absolute inset-0 cursor-pointer"
        onClick={next}
      />
      <div
        data-slot="present-bar"
        className="absolute top-3.5 right-3.5 flex items-center gap-0.5 rounded-[10px] border border-line bg-surface p-1 shadow-md"
      >
        <Button
          variant="ghost"
          size="icon-sm"
          className="size-6 min-w-0 text-fg-2"
          aria-label="Previous frame"
          disabled={index === 0}
          onClick={previous}
        >
          <Icon icon={ArrowLeft} size={14} />
        </Button>
        <span
          aria-live="polite"
          className="min-w-[46px] text-center font-mono text-xs font-medium text-fg-2"
        >
          {`${String(index + 1)} / ${String(frames.length)}`}
        </span>
        <Button
          variant="ghost"
          size="icon-sm"
          className="size-6 min-w-0 text-fg-2"
          aria-label="Next frame"
          disabled={index === last}
          onClick={next}
        >
          <Icon icon={ArrowRight} size={14} />
        </Button>
        <span aria-hidden="true" className="mx-1 h-[18px] w-px self-center bg-line" />
        <Button variant="ghost" size="sm" className="h-6 gap-1 px-2 text-fg-2" onClick={exit}>
          <Icon icon={X} size={14} />
          Exit
        </Button>
      </div>
    </div>,
    document.body,
  );
}

/**
 * Present mode: a full-screen view of the presented frames, one at a time, fitted to the screen.
 * Arrow right, arrow down, Space and a click go forward, arrow left and up back, Escape or Exit
 * leaves. It is a view of the board, not the editor: nothing in it can be changed, no presence
 * cursors are drawn, and the board's viewport and selection under it are not moved. Anyone who
 * can open the board can present. The mockup only shows a toast for Present, so this overlay uses
 * its tokens (`.bd-zc` for the bar) and is listed as an intentional difference.
 */
export function PresentMode({ ui }: { ui: BoardUi }) {
  const step = useCell(frameUi(ui).step);
  const store = ui.session.store;
  useStoreChange(store, 'doc');
  const frames = presentedFrames(store.sortedItems());
  const leave = step !== null && frames.length === 0;
  useEffect(() => {
    if (leave) stopPresenting(ui);
  }, [leave, ui]);
  if (step === null || frames.length === 0) return null;
  return <Stage ui={ui} frames={frames} index={Math.min(step, frames.length - 1)} />;
}
