import type { BoardItem } from '@wrapt/board-engine';
import { LIGHT_THEME } from '@wrapt/board-engine';
import { RecordingContext } from '@wrapt/board-engine/testing';
import { describe, expect, it, vi } from 'vitest';
import {
  exportFileName,
  exportBoardPng,
  exportSize,
  MAX_EXPORT_SIDE,
  type ExportCanvas,
} from './export-png';
import { boardItem, itemId } from './test-support';

function sticky(n: number, x: number, y: number, extra: Partial<BoardItem> = {}): BoardItem {
  return boardItem({
    t: 'sticky',
    id: itemId(n),
    g: [x, y, 100, 100, 0, null],
    z: `a${String(n)}`,
    text: `note ${String(n)}`,
    ...extra,
  });
}

function fakeCanvas() {
  const ctx = new RecordingContext();
  const made: { width: number; height: number }[] = [];
  const blob = new Blob(['png'], { type: 'image/png' });
  const createCanvas = (width: number, height: number): ExportCanvas => {
    made.push({ width, height });
    return {
      width,
      height,
      getContext: () => ctx,
      toBlob: (done) => {
        done(blob);
      },
    };
  };
  return { ctx, made, blob, createCanvas };
}

describe('PNG export (BD3 T7)', () => {
  const items = [sticky(1, 0, 0), sticky(2, 300, 100)];

  it('paints the whole board into a canvas the size of its bounds at 1x and 2x', async () => {
    const one = fakeCanvas();
    const blob = await exportBoardPng(
      items,
      { scale: 1, transparent: false, theme: LIGHT_THEME },
      {
        createCanvas: one.createCanvas,
      },
    );
    expect(blob).toBe(one.blob);
    // 400 x 200 of items plus 32 of padding on every side.
    expect(one.made).toEqual([{ width: 464, height: 264 }]);
    expect(one.ctx.names()).toContain('fillRect');
    expect(one.ctx.names()).toContain('fillText');

    const two = fakeCanvas();
    await exportBoardPng(
      items,
      { scale: 2, transparent: false, theme: LIGHT_THEME },
      {
        createCanvas: two.createCanvas,
      },
    );
    expect(two.made).toEqual([{ width: 928, height: 528 }]);
    const scale = two.ctx.named('scale')[0];
    expect(scale?.args).toEqual([2, 2]);
  });

  it('fills the theme background, and leaves it clear when transparent', async () => {
    const solid = fakeCanvas();
    await exportBoardPng(
      items,
      { scale: 1, transparent: false, theme: LIGHT_THEME },
      {
        createCanvas: solid.createCanvas,
      },
    );
    const background = solid.ctx.named('fillRect')[0];
    expect(background?.args).toEqual([0, 0, 464, 264]);

    const clear = fakeCanvas();
    await exportBoardPng(
      items,
      { scale: 1, transparent: true, theme: LIGHT_THEME },
      {
        createCanvas: clear.createCanvas,
      },
    );
    expect(clear.ctx.named('fillRect').some((call) => call.args[2] === 464)).toBe(false);
  });

  it('exports only the selected items and what they bring', async () => {
    const some = fakeCanvas();
    await exportBoardPng(
      items,
      { scale: 1, transparent: true, theme: LIGHT_THEME, ids: [itemId(2)] },
      {
        createCanvas: some.createCanvas,
      },
    );
    // One 100 x 100 sticky with the padding.
    expect(some.made).toEqual([{ width: 164, height: 164 }]);
    const texts = some.ctx.named('fillText').map((call) => call.args[0]);
    expect(texts.join(' ')).toContain('note');
    expect(texts.join(' ')).not.toContain('1');
  });

  it('rejects an empty selection', async () => {
    const empty = fakeCanvas();
    await expect(
      exportBoardPng(
        items,
        { scale: 1, transparent: false, theme: LIGHT_THEME, ids: ['nope'] },
        {
          createCanvas: empty.createCanvas,
        },
      ),
    ).rejects.toThrow(/nothing to export/i);
    await expect(
      exportBoardPng(
        [],
        { scale: 1, transparent: false, theme: LIGHT_THEME },
        {
          createCanvas: empty.createCanvas,
        },
      ),
    ).rejects.toThrow(/nothing to export/i);
  });

  it('lowers the scale of a board too large for one image', () => {
    const size = exportSize({ x: 0, y: 0, w: 20_000, h: 1000 }, 2);
    expect(size.width).toBeLessThanOrEqual(MAX_EXPORT_SIDE);
    expect(size.capped).toBe(true);
    expect(size.scale).toBeLessThan(1);
    expect(exportSize({ x: 0, y: 0, w: 400, h: 300 }, 2)).toEqual({
      width: 800,
      height: 600,
      scale: 2,
      capped: false,
    });
  });

  it('draws loaded images and survives one that does not load', async () => {
    const withImages = [
      sticky(1, 0, 0),
      boardItem({ t: 'image', id: itemId(2), g: [200, 0, 80, 60, 0, null], d: { file: 'f-ok' } }),
      boardItem({ t: 'image', id: itemId(3), g: [300, 0, 80, 60, 0, null], d: { file: 'f-bad' } }),
    ];
    const picture = { picture: true };
    const loadImage = vi.fn((file: string) =>
      file === 'f-ok' ? Promise.resolve(picture) : Promise.reject(new Error('404')),
    );
    const canvas = fakeCanvas();
    await exportBoardPng(
      withImages,
      { scale: 1, transparent: true, theme: LIGHT_THEME },
      {
        createCanvas: canvas.createCanvas,
        loadImage,
      },
    );
    expect(loadImage).toHaveBeenCalledTimes(2);
    expect(canvas.ctx.named('drawImage').map((call) => call.args[0])).toContain(picture);
  });

  it('fails when the browser gives no bitmap', async () => {
    const broken = (): ExportCanvas => ({
      width: 1,
      height: 1,
      getContext: () => null,
      toBlob: (done) => {
        done(null);
      },
    });
    await expect(
      exportBoardPng(
        items,
        { scale: 1, transparent: false, theme: LIGHT_THEME },
        {
          createCanvas: broken,
        },
      ),
    ).rejects.toThrow();
    const noBlob = fakeCanvas();
    await expect(
      exportBoardPng(
        items,
        { scale: 1, transparent: false, theme: LIGHT_THEME },
        {
          createCanvas: (w, h) => ({
            ...noBlob.createCanvas(w, h),
            toBlob: (done) => {
              done(null);
            },
          }),
        },
      ),
    ).rejects.toThrow(/png/i);
  });
});

describe('PNG export of the V1 kinds (BD7a)', () => {
  const stroke = boardItem({
    t: 'stroke',
    id: itemId(1),
    g: [0, 0, 100, 40, 0, null],
    z: 'a1',
    s: { color: '#3b6fd8', width: 4 },
    d: { pts: [0, 0, 50, 40, 100, 0], bw: 100, bh: 40 },
  });
  const table = boardItem({
    t: 'table',
    id: itemId(2),
    g: [200, 0, 300, 90, 0, null],
    z: 'a2',
    d: {
      cells: [
        ['Experiment', 'Owner'],
        ['Annual first', 'Maya'],
      ],
    },
  });
  const embed = boardItem({
    t: 'embed',
    id: itemId(3),
    g: [0, 200, 300, 74, 0, null],
    z: 'a3',
    d: { url: 'https://docs.example/guides/rollout' },
  });
  const file = boardItem({
    t: 'file',
    id: itemId(4),
    g: [400, 200, 300, 72, 0, null],
    z: 'a4',
    d: { file: 'file-1', name: 'plan.pdf', size: 3000, mime: 'application/pdf' },
  });

  it('draws a stroke, a table, an embed card and a file card, and fetches no picture', async () => {
    const out = fakeCanvas();
    const loadImage = vi.fn(() => Promise.reject(new Error('no pictures here')));
    await exportBoardPng(
      [stroke, table, embed, file],
      { scale: 1, transparent: false, theme: LIGHT_THEME },
      { createCanvas: out.createCanvas, loadImage },
    );
    expect(loadImage).not.toHaveBeenCalled();
    const names = out.ctx.names();
    expect(names).toContain('lineTo');
    expect(names).toContain('stroke');
    const text = out.ctx
      .named('fillText')
      .map((call) => String(call.args[0]))
      .join(' ');
    for (const part of ['Experiment', 'Annual first', 'Maya', 'docs.example', 'plan.pdf']) {
      expect(text, part).toContain(part);
    }
  });

  it('exports the selection of a V1 item alone', async () => {
    const out = fakeCanvas();
    await exportBoardPng(
      [stroke, table],
      { scale: 1, transparent: false, theme: LIGHT_THEME, ids: [itemId(2)] },
      { createCanvas: out.createCanvas },
    );
    // 300 x 90 plus 32 of padding on every side.
    expect(out.made).toEqual([{ width: 364, height: 154 }]);
  });
});

describe('the file name', () => {
  it('is the board title with .png', () => {
    expect(exportFileName('Sprint 41 retro')).toBe('Sprint 41 retro.png');
  });

  it('drops characters a file system refuses and trims', () => {
    expect(exportFileName('  Q4 / plan: "v2"?  ')).toBe('Q4 plan v2.png');
    expect(exportFileName('a\u0000b\tc')).toBe('abc.png');
  });

  it('falls back to "board" for a title with nothing left', () => {
    expect(exportFileName('///')).toBe('board.png');
    expect(exportFileName('')).toBe('board.png');
  });

  it('keeps a long title within a sensible length', () => {
    expect(exportFileName('x'.repeat(500)).length).toBeLessThanOrEqual(124);
  });
});
