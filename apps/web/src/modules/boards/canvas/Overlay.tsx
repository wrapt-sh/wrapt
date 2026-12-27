import { worldToScreen, type Handle, type Ghost, type Guide, type Rect } from '@wrapt/board-engine';
import type { CSSProperties } from 'react';
import type { BoardUi } from './board-ui';
import { boardExtensions, ExtensionSlot, useRegistry } from './extensions';
import { cssColor } from './item-style';
import { useStoreChange } from './store-hooks';
import { usePreview } from './ui-hooks';

const HANDLE = 9;

/**
 * The overlay of the canvas: the gesture preview and the overlay slot (`boardExtensions.overlays`),
 * where other parts of the board screen draw over the canvas (Present mode, the find bar, side
 * panels). The slot's box takes no pointer events; each registration decides which of its own
 * elements do, and marks them `data-bd-ui` so the canvas leaves their pointer events alone.
 */
export function Overlay({ ui }: { ui: BoardUi }) {
  const hasOverlays = useRegistry(boardExtensions.overlays).length > 0;
  return (
    <>
      <GesturePreview ui={ui} />
      {hasOverlays && (
        <div
          data-slot="overlay-slots"
          className="pointer-events-none absolute inset-0 z-[9] [&>*]:pointer-events-auto"
        >
          <ExtensionSlot ui={ui} slot="overlays" />
        </div>
      )}
    </>
  );
}

/**
 * The gesture preview in screen space (above the items, never in the document): the marquee
 * (mockup `.bd-marq`), the snap guides, the outline of an item being created, and the resize and
 * rotate handles of the selection. The handles are only drawn here: the engine's select tool
 * hit-tests them, so every pointer event still goes to the canvas.
 */
function GesturePreview({ ui }: { ui: BoardUi }) {
  const store = ui.session.store;
  useStoreChange(store, 'viewport');
  const preview = usePreview(ui);
  const viewport = store.viewport;
  if (!preview) return null;
  const rectStyle = (rect: Rect, rotation = 0): CSSProperties => {
    const topLeft = worldToScreen(viewport, { x: rect.x, y: rect.y });
    return {
      left: topLeft.x,
      top: topLeft.y,
      width: rect.w * viewport.zoom,
      height: rect.h * viewport.zoom,
      ...(rotation % 360 === 0 ? {} : { transform: `rotate(${String(rotation)}deg)` }),
    };
  };
  const guideStyle = (guide: Guide): CSSProperties => {
    const from = worldToScreen(
      viewport,
      guide.axis === 'x' ? { x: guide.pos, y: guide.from } : { x: guide.from, y: guide.pos },
    );
    const length = (guide.to - guide.from) * viewport.zoom;
    return guide.axis === 'x'
      ? { left: from.x, top: from.y, width: 1, height: length }
      : { left: from.x, top: from.y, width: length, height: 1 };
  };
  const handleStyle = (handle: Handle): CSSProperties => {
    const at = worldToScreen(viewport, handle.point);
    return { left: at.x - HANDLE / 2, top: at.y - HANDLE / 2, width: HANDLE, height: HANDLE };
  };
  const created = preview.ghosts.filter((ghost: Ghost) => ghost.id === null);
  // The line the pen is drawing (mockup `.bd-pen`), in the pen's colour and width at this zoom.
  const pen = preview.stroke ?? null;
  const penPoints = pen?.points.map((point) => worldToScreen(viewport, point)) ?? [];
  const penFirst = penPoints[0];
  return (
    <div data-slot="preview" className="pointer-events-none absolute inset-0 z-[7] overflow-hidden">
      {pen !== null && penFirst !== undefined && (
        <svg
          data-slot="pen-preview"
          aria-hidden="true"
          className="bd-pen absolute inset-0 size-full overflow-visible"
        >
          {penPoints.length === 1 ? (
            <circle
              cx={penFirst.x}
              cy={penFirst.y}
              r={(pen.width * viewport.zoom) / 2}
              fill={cssColor(pen.color, 'var(--fg)')}
            />
          ) : (
            <polyline
              points={penPoints.map((point) => `${String(point.x)},${String(point.y)}`).join(' ')}
              fill="none"
              stroke={cssColor(pen.color, 'var(--fg)')}
              strokeWidth={pen.width * viewport.zoom}
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          )}
        </svg>
      )}
      {preview.marquee && (
        <div
          data-slot="marquee"
          className="bd-marq absolute border border-accent bg-accent/10"
          style={rectStyle(preview.marquee)}
        />
      )}
      {created.map((ghost, index) => (
        <div
          key={`ghost-${String(index)}`}
          data-slot="ghost"
          className="absolute border border-dashed border-accent bg-accent/5"
          style={rectStyle(ghost.rect, ghost.rotation)}
        />
      ))}
      {preview.guides.map((guide, index) => (
        <div
          key={`guide-${String(index)}`}
          data-slot="guide"
          className="absolute bg-accent"
          style={guideStyle(guide)}
        />
      ))}
      {preview.handles.map((handle) => (
        <div
          key={handle.kind}
          data-slot="handle"
          data-handle={handle.kind}
          className={
            handle.kind === 'rotate'
              ? 'absolute rounded-full border border-accent bg-surface'
              : 'absolute rounded-[2px] border border-accent bg-surface'
          }
          style={handleStyle(handle)}
        />
      ))}
    </div>
  );
}
