import { describe, expect, it } from 'vitest';
import { ITEM_TYPES } from '../model/types.ts';
import type { BoardItem } from '../model/types.ts';
import { RecordingContext } from '../testing/recording-context.ts';
import { paintFixture } from './fixtures.ts';
import { paintMinimap } from './minimap.ts';
import { SHAPE_KINDS, SHAPE_VALUES, formatFileSize, paintItem } from './paint-item.ts';
import type { PaintItemOptions } from './paint-item.ts';
import { DARK_THEME, LIGHT_THEME, STICKY_COLORS } from './palette.ts';

const opts: PaintItemOptions = { theme: LIGHT_THEME };

function paint(
  item: Parameters<typeof paintItem>[1],
  options: PaintItemOptions = opts,
): RecordingContext {
  const ctx = new RecordingContext();
  paintItem(ctx, item, 1, options);
  return ctx;
}

// The path calls between the first beginPath and the first fill: the outline of a shape.
function outline(ctx: RecordingContext): string {
  const names = ctx.names();
  const start = names.indexOf('beginPath');
  const end = names.indexOf('fill');
  return JSON.stringify(ctx.calls.slice(start, end).map((call) => [call.name, call.args]));
}

describe('shapes', () => {
  it('lists the fifteen engine kinds and pill', () => {
    expect(SHAPE_KINDS).toHaveLength(15);
    expect(SHAPE_VALUES).toHaveLength(16);
    expect(SHAPE_VALUES).toContain('pill');
  });

  it('paints every shape kind with a fill, an outline and its own path', () => {
    const outlines = new Map<string, string>();
    for (const kind of SHAPE_VALUES) {
      const item = paintFixture('s', 'shape', [0, 0, 120, 80, 0, null], { s: { shape: kind } });
      const ctx = paint(item);
      expect(ctx.named('fill'), kind).toHaveLength(1);
      expect(ctx.named('stroke'), kind).toHaveLength(1);
      outlines.set(kind, outline(ctx));
    }
    // Two pairs draw the same outline: terminator and pill, diamond and decision.
    expect(outlines.get('pill')).toBe(outlines.get('terminator'));
    expect(outlines.get('decision')).toBe(outlines.get('diamond'));
    expect(new Set(outlines.values()).size).toBe(14);
  });

  it('paints every shape kind flat in level-of-detail mode', () => {
    for (const kind of SHAPE_VALUES) {
      const item = paintFixture('s', 'shape', [0, 0, 120, 80, 0, null], { s: { shape: kind } });
      const ctx = paint(item, { theme: LIGHT_THEME, lod: true });
      expect(ctx.named('fill'), kind).toHaveLength(1);
    }
  });
});

describe('stroke painter', () => {
  const base = paintFixture('k', 'stroke', [100, 100, 200, 100, 0, null], {
    s: { color: 'red', width: 6 },
    d: { pts: [0, 0, 50, 25, 100, 50], bw: 100, bh: 50 },
  });

  it('maps the base space points through the geometry', () => {
    const ctx = paint(base);
    expect(ctx.named('moveTo')[0]?.args).toEqual([100, 100]);
    expect(ctx.named('lineTo').map((call) => call.args)).toEqual([
      [200, 150],
      [300, 200],
    ]);
    const line = ctx.named('stroke')[0];
    expect(line?.state.lineWidth).toBe(6);
    expect(line?.state.strokeStyle).toBe(STICKY_COLORS['red']);
  });

  it('scales with the item: a resize writes only g and the line follows', () => {
    const smaller = { ...base, g: [100, 100, 100, 50, 0, null] as typeof base.g };
    const ctx = paint(smaller);
    expect(ctx.named('lineTo').map((call) => call.args)).toEqual([
      [150, 125],
      [200, 150],
    ]);
    // The width is in world units and does not scale.
    expect(ctx.named('stroke')[0]?.state.lineWidth).toBe(6);
  });

  it('draws a dot for a single point', () => {
    const dot = paintFixture('k', 'stroke', [10, 20, 1, 1, 0, null], {
      s: { width: 8 },
      d: { pts: [0, 0], bw: 1, bh: 1 },
    });
    const ctx = paint(dot);
    expect(ctx.named('arc')[0]?.args.slice(0, 3)).toEqual([10, 20, 4]);
    expect(ctx.named('fill')).toHaveLength(1);
    expect(ctx.named('stroke')).toHaveLength(0);
  });

  it('uses the ink colour and width 3 by default and draws nothing without points', () => {
    const plain = paintFixture('k', 'stroke', [0, 0, 10, 10, 0, null], {
      d: { pts: [0, 0, 10, 10] },
    });
    const line = paint(plain).named('stroke')[0];
    expect(line?.state.strokeStyle).toBe(LIGHT_THEME.tokens['ink']);
    expect(line?.state.lineWidth).toBe(3);
    expect(paint(paintFixture('k', 'stroke', [0, 0, 10, 10, 0, null])).named('stroke')).toEqual([]);
    const dark = new RecordingContext();
    paintItem(dark, plain, 1, { theme: DARK_THEME });
    expect(dark.named('stroke')[0]?.state.strokeStyle).toBe(DARK_THEME.tokens['ink']);
  });

  it('stays a line when zoomed out', () => {
    const ctx = paint(base, { theme: LIGHT_THEME, lod: true });
    expect(ctx.named('stroke')).toHaveLength(1);
    expect(ctx.named('fillRect')).toHaveLength(0);
  });
});

function lineStarts(ctx: RecordingContext): unknown[] {
  return ctx.named('moveTo').map((call) => call.args);
}

describe('table painter', () => {
  const cells = [
    ['Plan', 'Price'],
    ['Team', '12'],
  ];
  const wide = (d: Record<string, unknown>, s: Record<string, unknown> = {}, w = 400): BoardItem =>
    paintFixture('t', 'table', [0, 0, w, 90, 0, null], { d, s });

  it('paints the cells row by row with a bold header row', () => {
    const ctx = paint(wide({ cells, widths: [100, 300] }));
    expect(ctx.texts()).toEqual(['Plan', 'Price', 'Team', '12']);
    const fonts = ctx.named('fillText').map((call) => call.state.font);
    expect(fonts[0]).toContain('600');
    expect(fonts[1]).toContain('600');
    expect(fonts[2]).toContain('400');
    expect(ctx.named('clip')).toHaveLength(4);
  });

  it('draws the grid with columns in proportion to the widths', () => {
    const starts = lineStarts(paint(wide({ cells, widths: [100, 300] })));
    expect(starts).toContainEqual([0, 45]);
    expect(starts).toContainEqual([100, 0]);
    // Without widths the columns are equal.
    expect(lineStarts(paint(wide({ cells })))).toContainEqual([200, 0]);
  });

  it('follows a resize of g: the columns scale with the item', () => {
    const starts = lineStarts(paint(wide({ cells, widths: [100, 300] }, {}, 800)));
    expect(starts).toContainEqual([200, 0]);
  });

  it('has no bold row when the header is off, and an empty table paints no text', () => {
    const ctx = paint(wide({ cells }, { header: false }));
    const fonts = ctx.named('fillText').map((call) => call.state.font);
    expect(fonts.every((font) => font.includes('400'))).toBe(true);
    expect(paint(paintFixture('t', 'table', [0, 0, 300, 90, 0, null])).texts()).toEqual([]);
  });

  it('survives broken and oversized cells', () => {
    const big = Array.from({ length: 30 }, () => Array.from({ length: 30 }, () => 'x'));
    expect(() => paint(wide({ cells: big }))).not.toThrow();
    expect(() => paint(wide({ cells: 7 }))).not.toThrow();
  });
});

describe('embed painter', () => {
  const g = [0, 0, 320, 200, 0, null] as [number, number, number, number, number, null];

  it('paints the host name only when there is no title (an unfetched or agent embed)', () => {
    const embed = paintFixture('e', 'embed', g, { d: { url: 'https://docs.example/launch?x=1' } });
    expect(paint(embed).texts()).toEqual(['docs.example']);
    expect(paint(paintFixture('e', 'embed', g)).texts()).toEqual(['Embed']);
  });

  it('paints site, title and description once a preview is stored', () => {
    const embed = paintFixture('e', 'embed', g, {
      d: {
        url: 'https://docs.example/launch',
        title: 'Launch plan',
        description: 'Steps',
        site: 'Docs',
      },
    });
    expect(paint(embed).texts()).toEqual(['Docs', 'Launch plan', 'Steps']);
  });

  it('falls back to the host for the site line', () => {
    const embed = paintFixture('e', 'embed', g, {
      d: { url: 'https://docs.example/launch', title: 'Launch plan' },
    });
    expect(paint(embed).texts()).toEqual(['docs.example', 'Launch plan']);
  });

  it('never draws an image (no preview image is fetched)', () => {
    const embed = paintFixture('e', 'embed', g, { d: { url: 'https://docs.example', title: 'T' } });
    const ctx = paint(embed, { theme: LIGHT_THEME, resolveImage: () => 'BITMAP' });
    expect(ctx.named('drawImage')).toHaveLength(0);
  });
});

describe('file painter', () => {
  const g = [0, 0, 240, 74, 0, null] as [number, number, number, number, number, null];

  it('paints the name and the size', () => {
    const file = paintFixture('f', 'file', g, { d: { name: 'brief.pdf', size: 2048 } });
    expect(paint(file).texts()).toEqual(['brief.pdf', '2.0 KB']);
  });

  it('paints the name alone without a size, and a fallback without a name', () => {
    const named = paintFixture('f', 'file', g, { d: { name: 'a.txt' } });
    expect(paint(named).texts()).toEqual(['a.txt']);
    expect(paint(paintFixture('f', 'file', g)).texts()).toEqual(['File']);
  });

  it('formats sizes', () => {
    expect(formatFileSize(0)).toBe('0 B');
    expect(formatFileSize(812)).toBe('812 B');
    expect(formatFileSize(1536)).toBe('1.5 KB');
    expect(formatFileSize(3 * 1024 * 1024)).toBe('3.0 MB');
    expect(formatFileSize(5 * 1024 * 1024 * 1024)).toBe('5.0 GB');
    expect(formatFileSize(undefined)).toBe('');
    expect(formatFileSize(-1)).toBe('');
    expect(formatFileSize(Number.NaN)).toBe('');
  });
});

describe('every item kind', () => {
  it('paints each kind with empty data, full and flat, in both themes, without throwing', () => {
    for (const type of ITEM_TYPES) {
      if (type === 'connector') continue;
      const item = paintFixture('x', type, [0, 0, 200, 100, 0, null]);
      for (const theme of [LIGHT_THEME, DARK_THEME]) {
        for (const lod of [false, true]) {
          const ctx = new RecordingContext();
          expect(
            () => {
              paintItem(ctx, item, 1, { theme, lod });
            },
            `${type} ${theme.name} ${String(lod)}`,
          ).not.toThrow();
          expect(ctx.names()[0]).toBe('save');
          expect(ctx.names()[ctx.names().length - 1]).toBe('restore');
        }
      }
    }
  });

  it('paints no placeholder label for the V1 kinds', () => {
    for (const type of ['stroke', 'embed', 'table', 'file'] as const) {
      const texts = paint(paintFixture('x', type, [0, 0, 200, 100, 0, null])).texts();
      expect(texts, type).not.toContain(type);
    }
  });

  it('shows one title line when zoomed out', () => {
    const lodOpts = { theme: LIGHT_THEME, lod: true };
    const table = paintFixture('t', 'table', [0, 0, 300, 90, 0, null], {
      d: { cells: [['Plan']] },
    });
    expect(paint(table, lodOpts).named('fillRect')).toHaveLength(1);
    const embed = paintFixture('e', 'embed', [0, 0, 300, 90, 0, null], {
      d: { url: 'https://docs.example' },
    });
    expect(paint(embed, lodOpts).named('fillRect')).toHaveLength(1);
    const file = paintFixture('f', 'file', [0, 0, 300, 90, 0, null], { d: { name: 'a.pdf' } });
    expect(paint(file, lodOpts).named('fillRect')).toHaveLength(1);
    const bare = paintFixture('f', 'file', [0, 0, 300, 90, 0, null]);
    expect(paint(bare, lodOpts).named('fillRect')).toHaveLength(0);
  });
});

describe('minimap', () => {
  it('draws a stroke as a thin line in its colour, not as a box', () => {
    const stroke = paintFixture('k', 'stroke', [0, 0, 100, 50, 0, null], {
      s: { color: 'blue' },
      d: { pts: [0, 0, 50, 40, 100, 50], bw: 100, bh: 50 },
    });
    const ctx = new RecordingContext();
    paintMinimap(ctx, [stroke], { x: 0, y: 0, w: 100, h: 50 }, { width: 108, height: 58 });
    const line = ctx.named('stroke');
    expect(line).toHaveLength(1);
    expect(line[0]?.state.strokeStyle).toBe(STICKY_COLORS['blue']);
    expect(line[0]?.state.lineWidth).toBe(1);
    // The background and the viewport tint are the only filled rectangles.
    expect(ctx.named('fillRect')).toHaveLength(2);
    expect(ctx.named('lineTo')).toHaveLength(2);
  });

  it('thins a long stroke to a few points', () => {
    const pts = Array.from({ length: 2000 }, (_, index) => (index % 2 === 0 ? index / 2 : 5));
    const stroke = paintFixture('k', 'stroke', [0, 0, 1000, 10, 0, null], {
      d: { pts, bw: 1000, bh: 10 },
    });
    const ctx = new RecordingContext();
    paintMinimap(ctx, [stroke], { x: 0, y: 0, w: 1000, h: 10 }, { width: 208, height: 58 });
    expect(ctx.named('lineTo').length).toBeLessThanOrEqual(70);
  });
});
