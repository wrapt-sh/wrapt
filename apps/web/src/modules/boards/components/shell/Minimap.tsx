import {
  minimapPointToWorld,
  MinimapPainter,
  visibleWorldRect,
  type Ctx2D,
  type MinimapLayerFactory,
  type MinimapTransform,
} from '@wrapt/board-engine';
import { useEffect, useMemo, useRef, type PointerEvent } from 'react';
import type { BoardUi } from '../../canvas/board-ui';
import { useStoreChange } from '../../canvas/store-hooks';
import { useCanvasTheme } from '../../canvas/theme';
import { useSidePanelInsetValue } from '../../canvas/side-panel';
import { useBoardUiState } from '../../canvas/ui-hooks';

/** The minimap's size in px (mockup `bdMinimapHTML`: 176 by 116). */
export const MINIMAP = { width: 176, height: 116 } as const;

/** An offscreen canvas the painter caches the marks in; none where there is no canvas (jsdom). */
const createLayer: MinimapLayerFactory = (width, height) => {
  const layer = document.createElement('canvas');
  layer.width = width;
  layer.height = height;
  const ctx = layer.getContext('2d');
  return ctx ? { ctx: ctx as unknown as Ctx2D, image: layer } : null;
};

/**
 * The minimap (mockup `.bd-mini`), bottom right: every item as a small rectangle and the viewport
 * as a frame, drawn by the engine's minimap painter. A press or a drag centres the viewport on
 * that point. The mapping is fixed when the drag starts, so the frame follows the pointer
 * while the map's own extent changes with the viewport. `M` toggles it.
 */
export function Minimap({ ui }: { ui: BoardUi }) {
  const store = ui.session.store;
  const { minimap, size } = useBoardUiState(ui);
  // An open right-hand panel covers the corner: the map moves left of it (14 px gutter each side).
  const inset = useSidePanelInsetValue();
  const tick = useStoreChange(store, 'any');
  const theme = useCanvasTheme();
  const canvas = useRef<HTMLCanvasElement>(null);
  const drag = useRef<MinimapTransform | null>(null);
  const painter = useMemo(() => new MinimapPainter(createLayer), []);

  useEffect(() => {
    const element = canvas.current;
    if (!element || !minimap) return;
    const ctx = element.getContext('2d');
    if (!ctx) return;
    const ratio = globalThis.devicePixelRatio || 1;
    const frame = requestAnimationFrame(() => {
      const width = Math.round(MINIMAP.width * ratio);
      const height = Math.round(MINIMAP.height * ratio);
      if (element.width !== width || element.height !== height) {
        element.width = width;
        element.height = height;
      }
      ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
      painter.paint(
        ctx as unknown as Ctx2D,
        store,
        visibleWorldRect(store.viewport, size),
        MINIMAP,
        theme,
        ratio,
      );
    });
    return () => {
      cancelAnimationFrame(frame);
    };
    // `tick` stands for "the document or the viewport changed".
  }, [store, painter, minimap, size, theme, tick]);

  const centreOn = (event: PointerEvent<HTMLDivElement>, transform: MinimapTransform): void => {
    const box = canvas.current?.getBoundingClientRect();
    const point = { x: event.clientX - (box?.left ?? 0), y: event.clientY - (box?.top ?? 0) };
    const world = minimapPointToWorld(transform, point);
    const zoom = store.viewport.zoom;
    store.setViewport({
      zoom,
      x: size.width / 2 - world.x * zoom,
      y: size.height / 2 - world.y * zoom,
    });
  };

  const onPointerDown = (event: PointerEvent<HTMLDivElement>): void => {
    if (event.button !== 0) return;
    const transform = painter.transform(store, visibleWorldRect(store.viewport, size), MINIMAP);
    drag.current = transform;
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      // No pointer capture (jsdom): the drag still works over the minimap.
    }
    centreOn(event, transform);
  };

  const onPointerMove = (event: PointerEvent<HTMLDivElement>): void => {
    if (drag.current) centreOn(event, drag.current);
  };

  const end = (): void => {
    drag.current = null;
  };

  return (
    <div
      data-bd-ui=""
      data-slot="minimap"
      aria-label="Minimap"
      role="group"
      hidden={!minimap}
      style={inset > 0 ? { right: `calc(0.875rem * 2 + ${String(inset)}px)` } : undefined}
      className="bd-mini absolute right-3.5 bottom-3.5 z-10 cursor-pointer rounded-[10px] border border-line bg-surface p-1.5 shadow-md"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={end}
      onPointerCancel={end}
    >
      <canvas
        ref={canvas}
        width={MINIMAP.width}
        height={MINIMAP.height}
        style={{ width: MINIMAP.width, height: MINIMAP.height }}
        className="block rounded-sm"
      />
    </div>
  );
}
