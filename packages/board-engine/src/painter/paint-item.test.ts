import { describe, it, expect } from 'vitest';
import { createBoardDoc } from '../model/doc.ts';
import { addItem, readItem } from '../model/items.ts';
import type { AddItemSpec } from '../model/items.ts';
import type { BoardItem } from '../model/types.ts';
import { RecordingContext } from '../testing/recording-context.ts';
import { paintFixture } from './fixtures.ts';
import { paintItem, wrapText } from './paint-item.ts';
import type { PaintItemOptions } from './paint-item.ts';
import { DARK_THEME, LIGHT_THEME, STICKY_COLORS, STICKY_NAMES } from './palette.ts';

const opts: PaintItemOptions = { theme: LIGHT_THEME };

function paint(
  item: Parameters<typeof paintItem>[1],
  options: PaintItemOptions = opts,
): RecordingContext {
  const ctx = new RecordingContext();
  paintItem(ctx, item, 1, options);
  return ctx;
}

describe('wrapText', () => {
  const measure = (s: string): number => 7 * s.length;
  it('wraps at spaces, keeps newlines and splits long words', () => {
    expect(wrapText(measure, 'aaa bbb ccc', 56)).toEqual(['aaa bbb', 'ccc']);
    expect(wrapText(measure, 'one\n\ntwo', 100)).toEqual(['one', '', 'two']);
    expect(wrapText(measure, 'abcdefghij', 28)).toEqual(['abcd', 'efgh', 'ij']);
    expect(wrapText(measure, '', 28)).toEqual(['']);
  });
});

describe('paintItem', () => {
  it('paints a sticky: filled rect in its token colour, clipped centred text', () => {
    const sticky = paintFixture('s1', 'sticky', [10, 20, 150, 150, 0, null], {
      s: { fill: 'light_blue' },
      text: 'Hello',
    });
    const ctx = paint(sticky);
    expect(ctx.named('rect')[0]?.args).toEqual([10, 20, 150, 150]);
    const fills = ctx.named('fill');
    expect(fills[0]?.state.fillStyle).toBe('#b4d4f6');
    expect(ctx.named('clip')).toHaveLength(1);
    const text = ctx.named('fillText')[0];
    expect(text?.args[0]).toBe('Hello');
    expect(text?.state.textAlign).toBe('center');
    expect(text?.state.fillStyle).toBe('#1b1c1f');
    expect(ctx.names()[0]).toBe('save');
    expect(ctx.names()[ctx.names().length - 1]).toBe('restore');
  });

  it('maps every sticky token to its design hex', () => {
    for (const name of STICKY_NAMES) {
      const ctx = paint(
        paintFixture('s', 'sticky', [0, 0, 100, 100, 0, null], { s: { fill: name } }),
      );
      expect(ctx.named('fill')[0]?.state.fillStyle).toBe(STICKY_COLORS[name]);
    }
  });

  it('uses white text on dark stickies', () => {
    const ctx = paint(
      paintFixture('s', 'sticky', [0, 0, 150, 150, 0, null], { s: { fill: 'black' }, text: 'x' }),
    );
    expect(ctx.named('fillText')[0]?.state.fillStyle).toBe('#ffffff');
  });

  it('wraps sticky text with the measured width and font size', () => {
    const sticky = paintFixture('s', 'sticky', [0, 0, 100, 100, 0, null], {
      s: { fs: 10 },
      text: 'aaaa bbbb cccc',
    });
    const ctx = paint(sticky);
    // inner width 100 - 28 = 72 -> 10 chars per line
    expect(ctx.texts()).toEqual(['aaaa bbbb', 'cccc']);
    expect(ctx.named('fillText')[0]?.state.font).toContain('10px');
    const ys = ctx.named('fillText').map((c) => Number(c.args[2]));
    expect((ys[1] ?? 0) - (ys[0] ?? 0)).toBeCloseTo(13);
  });

  it('rotates about the centre', () => {
    const ctx = paint(paintFixture('s', 'sticky', [100, 100, 50, 30, 90, null]));
    const names = ctx.names();
    expect(names.slice(1, 4)).toEqual(['translate', 'rotate', 'translate']);
    expect(ctx.named('translate')[0]?.args).toEqual([125, 115]);
    expect(ctx.named('rotate')[0]?.args[0]).toBeCloseTo(Math.PI / 2);
    expect(paint(paintFixture('s', 'sticky', [0, 0, 5, 5, 0, null])).named('rotate')).toHaveLength(
      0,
    );
  });

  it('applies opacity inside the saved state', () => {
    const ctx = paint(
      paintFixture('s', 'sticky', [0, 0, 50, 30, 0, null], { s: { opacity: 0.5 } }),
    );
    expect(ctx.named('fill')[0]?.state.globalAlpha).toBe(0.5);
    expect(ctx.globalAlpha).toBe(1);
  });

  it('paints text without a fill', () => {
    const ctx = paint(paintFixture('t', 'text', [0, 0, 200, 40, 0, null], { text: 'Title' }));
    expect(ctx.named('fill')).toHaveLength(0);
    expect(ctx.named('fillText')[0]?.state.textAlign).toBe('left');
    expect(ctx.named('fillText')[0]?.state.font).toContain('16px');
  });

  it('paints every shape kind as a path with a stroke', () => {
    const kinds = {
      rect: 'rect',
      roundrect: 'arc',
      ellipse: 'ellipse',
      diamond: 'closePath',
      triangle: 'closePath',
      parallelogram: 'closePath',
      hexagon: 'closePath',
      star: 'closePath',
      cylinder: 'ellipse',
      arrow: 'closePath',
      callout: 'closePath',
      process: 'rect',
      decision: 'closePath',
      terminator: 'arc',
      document: 'bezierCurveTo',
    };
    for (const [kind, marker] of Object.entries(kinds)) {
      const ctx = paint(
        paintFixture('sh', 'shape', [0, 0, 120, 80, 0, null], { s: { shape: kind }, text: 'Hi' }),
      );
      expect(ctx.names(), kind).toContain(marker);
      expect(ctx.named('stroke'), kind).toHaveLength(1);
      expect(ctx.named('fill'), kind).toHaveLength(1);
    }
    const star = paint(
      paintFixture('sh', 'shape', [0, 0, 100, 100, 0, null], { s: { shape: 'star' } }),
    );
    expect(star.named('lineTo')).toHaveLength(9);
    const diamond = paint(
      paintFixture('sh', 'shape', [0, 0, 100, 60, 0, null], { s: { shape: 'diamond' } }),
    );
    expect(diamond.named('moveTo')[0]?.args).toEqual([50, 0]);
  });

  it('falls back to a rectangle for an unknown shape and dashes strokes', () => {
    const ctx = paint(
      paintFixture('sh', 'shape', [0, 0, 120, 80, 0, null], {
        s: { shape: 'blob', dash: 'dashed' },
      }),
    );
    expect(ctx.named('rect')[0]?.args).toEqual([0, 0, 120, 80]);
    expect(ctx.named('stroke')[0]?.state.lineDash.length).toBe(2);
  });

  it('paints a card with a bold title and muted body', () => {
    const ctx = paint(
      paintFixture('c', 'card', [0, 0, 240, 100, 0, null], {
        d: { title: 'Title' },
        text: 'Some body text',
      }),
    );
    expect(ctx.texts()).toEqual(['Title', 'Some body text']);
    expect(ctx.named('fillText')[0]?.state.font).toContain('600');
    expect(ctx.named('fillText')[1]?.state.fillStyle).toBe(LIGHT_THEME.tokens['muted']);
  });

  it('paints a ref card with title or ref, and the unavailable state', () => {
    const ok = paint(
      paintFixture('r', 'ref_card', [0, 0, 240, 80, 0, null], {
        d: { ref: 'T-12', title: 'Fix login' },
      }),
    );
    expect(ok.texts()).toEqual(['T-12', 'Fix login']);
    const refOnly = paint(
      paintFixture('r', 'ref_card', [0, 0, 240, 80, 0, null], { d: { ref: 'T-12' } }),
    );
    expect(refOnly.texts()).toEqual(['T-12']);
    const gone = paint(
      paintFixture('r', 'ref_card', [0, 0, 240, 80, 0, null], {
        d: { ref: 'T-12', title: 'Secret', unavailable: true },
      }),
    );
    expect(gone.texts()).toEqual(['Unavailable']);
  });

  it('paints a frame with a title above it that keeps its screen size', () => {
    const frame = paintFixture('f', 'frame', [100, 100, 400, 300, 0, null], {
      d: { title: 'Plan' },
    });
    const ctx = new RecordingContext();
    paintItem(ctx, frame, 0.5, opts);
    const title = ctx.named('fillText')[0];
    expect(title?.args.slice(0, 3)).toEqual(['Plan', 100, 100 - 12]);
    expect(title?.state.font).toContain('26px');
    expect(title?.state.textBaseline).toBe('bottom');
    expect(ctx.named('fill')[0]?.state.fillStyle).toBe(LIGHT_THEME.tokens['frame']);
    const dark = new RecordingContext();
    paintItem(dark, frame, 1, { theme: DARK_THEME });
    expect(dark.named('fill')[0]?.state.fillStyle).toBe(DARK_THEME.tokens['frame']);
  });

  it('paints an image placeholder with alt text, or the resolved image', () => {
    const image = paintFixture('i', 'image', [0, 0, 200, 100, 0, null], {
      d: { file: 'file-1', alt: 'Diagram' },
    });
    const placeholder = paint(image);
    expect(placeholder.texts()).toEqual(['Diagram']);
    expect(placeholder.named('drawImage')).toHaveLength(0);
    const loaded = paint(image, {
      theme: LIGHT_THEME,
      resolveImage: () => 'BITMAP',
    });
    expect(loaded.named('drawImage')[0]?.args).toEqual(['BITMAP', 0, 0, 200, 100]);
    const missing = paint(image, {
      theme: LIGHT_THEME,
      resolveImage: () => undefined,
    });
    expect(missing.named('drawImage')).toHaveLength(0);
  });

  it('paints a file with its name', () => {
    const ctx = paint(
      paintFixture('x', 'file', [0, 0, 200, 60, 0, null], { d: { name: 'spec.pdf' } }),
    );
    expect(ctx.texts()).toEqual(['spec.pdf']);
  });

  it('uses the world rect option for frame children', () => {
    const child = paintFixture('c', 'sticky', [10, 10, 100, 100, 0, 'f']);
    const ctx = new RecordingContext();
    paintItem(ctx, child, 1, {
      theme: LIGHT_THEME,
      rect: { x: 510, y: 310, w: 100, h: 100, r: 0 },
    });
    expect(ctx.named('rect')[0]?.args).toEqual([510, 310, 100, 100]);
  });

  it('draws flat shapes with a title line in level-of-detail mode', () => {
    const sticky = paintFixture('s', 'sticky', [0, 0, 150, 150, 0, null], {
      s: { fill: 'green' },
      text: 'Some long text',
    });
    const ctx = new RecordingContext();
    paintItem(ctx, sticky, 0.1, { theme: LIGHT_THEME, lod: true });
    expect(ctx.named('fillText')).toHaveLength(0);
    expect(ctx.named('clip')).toHaveLength(0);
    expect(ctx.named('fill')[0]?.state.fillStyle).toBe('#93d35a');
    const line = ctx.named('fillRect');
    expect(line).toHaveLength(1);
    expect(line[0]?.args[3]).toBeCloseTo(30);
    const empty = new RecordingContext();
    paintItem(empty, paintFixture('s', 'sticky', [0, 0, 150, 150, 0, null]), 0.1, {
      theme: LIGHT_THEME,
      lod: true,
    });
    expect(empty.named('fillRect')).toHaveLength(0);
    const ellipse = new RecordingContext();
    paintItem(
      ellipse,
      paintFixture('e', 'shape', [0, 0, 100, 50, 0, null], { s: { shape: 'ellipse' } }),
      0.1,
      {
        theme: LIGHT_THEME,
        lod: true,
      },
    );
    expect(ellipse.names()).toContain('ellipse');
  });

  it('skips connectors (they have their own painter)', () => {
    expect(paint(paintFixture('c', 'connector', [0, 0, 0, 0, 0, null])).calls).toEqual([]);
  });
});

function fromDoc(spec: Partial<AddItemSpec> & Pick<AddItemSpec, 't' | 'g'>): BoardItem {
  const doc = createBoardDoc();
  const id = addItem(doc, { z: 'a0', by: 'user:x', ts: 0, ...spec });
  const item = readItem(doc, id);
  if (!item) throw new Error('missing item');
  return item;
}

describe('paintItem on document snapshots', () => {
  it('paints the frame title from d.title (frames have no text fragment)', () => {
    const frame = fromDoc({ t: 'frame', g: [100, 100, 400, 300, 0, null], d: { title: 'Plan' } });
    expect(frame.text).toBe('');
    expect(paint(frame).texts()).toEqual(['Plan']);
  });

  it('paints a card title from d.title and the body from its text, without promoting a line', () => {
    const both = fromDoc({
      t: 'card',
      g: [0, 0, 240, 100, 0, null],
      d: { title: 'Launch' },
      text: 'First line\nsecond',
    });
    expect(paint(both).texts()).toEqual(['Launch', 'First line', 'second']);
    const bodyOnly = fromDoc({ t: 'card', g: [0, 0, 240, 100, 0, null], text: 'Just body' });
    const ctx = paint(bodyOnly);
    expect(ctx.texts()).toEqual(['Just body']);
    expect(ctx.named('fillText')[0]?.state.font).toContain('400');
    const fromBody = fromDoc({
      t: 'card',
      g: [0, 0, 240, 100, 0, null],
      d: { title: 'T', body: 'From d.body' },
    });
    expect(paint(fromBody).texts()).toEqual(['T', 'From d.body']);
  });
});
