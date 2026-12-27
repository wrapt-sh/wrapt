import { describe, it, expect } from 'vitest';
import { resolveConnector, resolveConnectorItem } from '../router/connector.ts';
import * as Y from 'yjs';
import { createBoardDoc, getItems } from '../model/doc.ts';
import { addItem, indexById, readAllItems } from '../model/items.ts';
import { setPlainText } from '../model/text.ts';
import { must } from '../store/fixtures.ts';
import type { BoardItem } from '../model/types.ts';
import { RecordingContext } from '../testing/recording-context.ts';
import { paintFixture } from './fixtures.ts';
import { connectorHeads, connectorLabel, paintConnector } from './paint-connector.ts';

function setup(
  c: Record<string, unknown>,
  s: Record<string, unknown> = {},
): { items: Map<string, BoardItem>; connector: BoardItem } {
  const a = paintFixture('a', 'sticky', [0, 0, 100, 60, 0, null]);
  const b = paintFixture('b', 'sticky', [300, 0, 100, 60, 0, null]);
  const connector = paintFixture('c', 'connector', [0, 0, 0, 0, 0, null], {
    c: { a: { i: 'a', s: 'r', o: 0.5 }, b: { i: 'b', s: 'l', o: 0.5 }, ...c },
    s,
  });
  return { items: new Map([a, b, connector].map((i) => [i.id, i])), connector };
}

function paint(c: Record<string, unknown>, s: Record<string, unknown> = {}): RecordingContext {
  const { items, connector } = setup(c, s);
  const resolved = resolveConnector(items, 'c');
  if (!resolved) throw new Error('unresolved');
  const ctx = new RecordingContext();
  paintConnector(ctx, resolved, connector, 1);
  return ctx;
}

describe('paintConnector', () => {
  it('strokes a straight line with a closing arrow at b by default', () => {
    const ctx = paint({ shape: 'straight' });
    const moves = ctx.named('moveTo');
    expect(moves[0]?.args).toEqual([100, 30]);
    expect(ctx.named('lineTo')[0]?.args).toEqual([300, 30]);
    expect(ctx.named('stroke')).toHaveLength(2); // the line and the open arrowhead
    expect(ctx.named('stroke')[0]?.state.lineWidth).toBe(2);
    // arrowhead tip is at the end point
    expect(ctx.named('lineTo')[1]?.args).toEqual([300, 30]);
  });

  it('draws a curved connector with bezierCurveTo', () => {
    const ctx = paint({ shape: 'curved' });
    expect(ctx.named('bezierCurveTo')).toHaveLength(1);
    expect(ctx.named('lineTo').length).toBe(2); // only the arrowhead
  });

  it('draws an elbow as a polyline', () => {
    const { items, connector } = setup({ shape: 'elbow' });
    const b = items.get('b');
    if (!b) throw new Error('missing');
    items.set('b', { ...b, g: [300, 200, 100, 60, 0, null] });
    const resolved = resolveConnector(items, 'c');
    if (!resolved) throw new Error('unresolved');
    const ctx = new RecordingContext();
    paintConnector(ctx, resolved, connector, 1);
    expect(ctx.named('lineTo').length).toBeGreaterThanOrEqual(3);
  });

  it('honours width, dash, colour and arrowhead kinds', () => {
    const ctx = paint(
      { shape: 'straight', ah: 'triangle', bh: 'dot' },
      { sw: 4, dash: 'dashed', stroke: 'red' },
    );
    const line = ctx.named('stroke')[0];
    expect(line?.state.lineWidth).toBe(4);
    expect(line?.state.strokeStyle).toBe('#ee7585');
    expect(line?.state.lineDash.length).toBe(2);
    expect(ctx.named('arc')).toHaveLength(1);
    expect(ctx.named('fill')).toHaveLength(2); // filled triangle at a, dot at b
    expect(ctx.named('fill')[0]?.state.fillStyle).toBe('#ee7585');
  });

  it('draws no arrowhead for none and reads heads and labels', () => {
    const none = paint({ shape: 'straight', bh: 'none' });
    expect(none.named('stroke')).toHaveLength(1);
    const { connector } = setup({ ah: 'diamond', bh: 'open', lb: 'because' });
    expect(connectorHeads(connector)).toEqual({ a: 'diamond', b: 'arrow' });
    expect(connectorLabel(connector)).toBe('because');
    expect(connectorLabel(setup({ label: 'x' }).connector)).toBe('x');
    expect(connectorLabel(setup({}).connector)).toBe('');
  });

  it('draws the label on a plate at the label point', () => {
    const ctx = paint({ shape: 'straight', lb: 'became' });
    expect(ctx.texts()).toEqual(['became']);
    const plate = ctx.named('fillRect')[0];
    expect(plate?.args[2]).toBe(7 * 6 + 10);
    expect(ctx.named('fillText')[0]?.args.slice(1, 3)).toEqual([200, 30]);
  });

  it('draws only the line in level-of-detail mode', () => {
    const { items, connector } = setup({ shape: 'straight', lb: 'x', ah: 'arrow' });
    const resolved = resolveConnector(items, 'c');
    if (!resolved) throw new Error('unresolved');
    const ctx = new RecordingContext();
    paintConnector(ctx, resolved, connector, 0.1, { lod: true });
    expect(ctx.named('stroke')).toHaveLength(1);
    expect(ctx.named('fillText')).toHaveLength(0);
    expect(ctx.named('stroke')[0]?.state.lineWidth).toBe(10); // at least one screen pixel
  });

  it('points the arrowheads into each end with the base 8 units back along the line', () => {
    const ctx = paint({ shape: 'straight', ah: 'arrow', bh: 'arrow' });
    const headA = ctx.calls.filter((c) => c.name === 'moveTo' || c.name === 'lineTo');
    const idx = headA.findIndex((c) => c.name === 'moveTo' && c.args[0] === 108);
    expect(headA[idx + 1]?.args).toEqual([100, 30]);
    expect(headA[idx + 2]?.args[0]).toBe(108);
    const idxB = headA.findIndex((c) => c.name === 'moveTo' && c.args[0] === 292);
    expect(headA[idxB + 1]?.args).toEqual([300, 30]);
    expect(headA[idxB + 2]?.args[0]).toBe(292);
  });

  it('renders the label of a connector whose c.lb is a text fragment', () => {
    const doc = createBoardDoc();
    const spec = { z: 'a0', by: 'user:x', ts: 0 };
    addItem(doc, { id: 'aaaaaaaaaaaa', t: 'sticky', g: [0, 0, 100, 60, 0, null], ...spec });
    addItem(doc, { id: 'bbbbbbbbbbbb', t: 'sticky', g: [300, 0, 100, 60, 0, null], ...spec });
    addItem(doc, {
      id: 'cccccccccccc',
      t: 'connector',
      g: [0, 0, 0, 0, 0, null],
      c: { a: { i: 'aaaaaaaaaaaa', s: 'r', o: 0.5 }, b: { i: 'bbbbbbbbbbbb', s: 'l', o: 0.5 } },
      ...spec,
    });
    const c = getItems(doc).get('cccccccccccc')?.get('c');
    if (!(c instanceof Y.Map)) throw new Error('no c');
    const fragment = new Y.XmlFragment();
    c.set('lb', fragment);
    setPlainText(fragment, 'because');
    const items = indexById(readAllItems(doc));
    const connector = must(items.get('cccccccccccc'));
    expect(connectorLabel(connector)).toBe('because');
    const resolved = resolveConnectorItem(connector, items);
    if (!resolved) throw new Error('unresolved');
    const ctx = new RecordingContext();
    paintConnector(ctx, resolved, connector, 1);
    expect(ctx.texts()).toEqual(['because']);
  });
});
