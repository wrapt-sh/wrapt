// The palette subpath, not the package root: the root pulls Yjs and the whole engine into the
// Boards list chunk (PF-19). The root re-exports this same module, so the colours are the same.
import { STICKY_COLORS } from '@wrapt/board-engine/palette';
import type { TemplatePreview } from './types';

export const THUMB_W = 160;
export const THUMB_H = 100;
const PAD = 30;

export interface ThumbCell {
  key: string;
  frame: boolean;
  x: number;
  y: number;
  w: number;
  h: number;
  fill: string | undefined;
}

/** The shapes fitted into the 160x100 box like the mockup's `boardThumb`. */
export function fitPreview(preview: TemplatePreview): ThumbCell[] {
  const bw = preview.width + PAD * 2;
  const bh = preview.height + PAD * 2;
  const k = Math.min(THUMB_W / bw, THUMB_H / bh);
  const ox = (THUMB_W - bw * k) / 2 - (preview.x - PAD) * k;
  const oy = (THUMB_H - bh * k) / 2 - (preview.y - PAD) * k;
  return preview.shapes.map((s, i) => {
    const frame = s.t === 'frame';
    return {
      key: `${s.t}-${String(i)}`,
      frame,
      x: s.x * k + ox,
      y: s.y * k + oy,
      w: frame ? s.w * k : Math.max(3, s.w * k),
      h: frame ? s.h * k : Math.max(3, s.h * k),
      fill: s.t === 'sticky' && typeof s.color === 'string' ? STICKY_COLORS[s.color] : undefined,
    };
  });
}
