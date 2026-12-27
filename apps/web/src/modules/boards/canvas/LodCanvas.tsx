import {
  BoardScene,
  matchesTagFilter,
  paintScene,
  type BoardItem,
  type Ctx2D,
  type Size,
} from '@wrapt/board-engine';
import { useEffect, useMemo, useRef } from 'react';
import { projectCardItem } from './cards/card-display';
import { useCardFaceVersion } from './cards/use-card-faces';
import type { BoardEditStore } from './edit-store';
import { cardFaceResolver } from './find/card-face';
import { useStoreChange } from './store-hooks';
import { useCanvasTheme } from './theme';

const NO_TAGS: readonly string[] = [];

/** How faint an item the tag filter hides is painted (the DOM's `.dim` is 25%). */
export const DIM_OPACITY = 0.25;

/**
 * Canvas mode (ADR-0100): above 400 items in the viewport or below 30% zoom the board is one
 * `<canvas>` painted by the engine at level of detail (flat shapes with a title line). One paint
 * per animation frame; nothing here writes to the document. Pointer input still goes through
 * the same tool controller, which hit-tests with the spatial index and needs no DOM items.
 */
export function LodCanvas({
  store,
  size,
  tags = NO_TAGS,
}: {
  store: BoardEditStore;
  size: Size;
  /** The tag filter: an item without any of these is painted faint (empty: no filter). */
  tags?: readonly string[];
}) {
  const ref = useRef<HTMLCanvasElement>(null);
  const theme = useCanvasTheme();
  const tick = useStoreChange(store, 'any');
  // The card faces change with the viewer's access, not with the document.
  const faces = useCardFaceVersion();
  const scene = useMemo(() => new BoardScene(store), [store]);
  useEffect(() => {
    const canvas = ref.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    const ratio = globalThis.devicePixelRatio || 1;
    const frame = requestAnimationFrame(() => {
      const width = Math.round(size.width * ratio);
      const height = Math.round(size.height * ratio);
      // Resizing clears the bitmap and resets the context, so only when the size changed.
      if (canvas.width !== width || canvas.height !== height) {
        canvas.width = width;
        canvas.height = height;
      }
      ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
      // Only the items the scene paints are projected; the tag filter is decided on the raw item.
      const project = (item: BoardItem): BoardItem => {
        const shown = projectCardItem(item, cardFaceResolver);
        if (tags.length > 0 && !matchesTagFilter(item, tags)) {
          return { ...shown, s: { ...shown.s, opacity: DIM_OPACITY } };
        }
        return shown;
      };
      paintScene(ctx as unknown as Ctx2D, scene, store.viewport, size, {
        theme,
        lod: true,
        background: true,
        project,
      });
    });
    return () => {
      cancelAnimationFrame(frame);
    };
    // `tick` stands for "the document or the viewport changed", `faces` for "a card face changed".
  }, [store, scene, size, theme, tick, faces, tags]);
  return (
    <canvas
      ref={ref}
      data-slot="lod-canvas"
      aria-hidden="true"
      className="absolute inset-0 size-full"
      style={{ width: size.width, height: size.height }}
    />
  );
}
