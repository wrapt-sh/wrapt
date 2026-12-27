import { STICKY_COLORS, STICKY_NAMES, STICKY_WHITE_TEXT } from '@wrapt/board-engine';
import { describe, expect, it } from 'vitest';
import { cssColor, shapeKind, stickyColors, STICKY_PALETTE } from './item-style';
import { boardItem } from './test-support';

describe('item styles (BD3 T4)', () => {
  it('has the sixteen sticky colours of the engine, in its order', () => {
    expect(STICKY_PALETTE).toBe(STICKY_NAMES);
    expect(STICKY_PALETTE).toHaveLength(16);
  });

  it.each(STICKY_NAMES)(
    'paints the sticky %s with the engine colour and a readable ink',
    (name) => {
      const { background, color } = stickyColors(boardItem({ t: 'sticky', s: { fill: name } }));
      expect(background).toBe(STICKY_COLORS[name]);
      expect(color).toBe(STICKY_WHITE_TEXT.has(name) ? '#ffffff' : '#1b1c1f');
    },
  );

  it('falls back to light yellow for a sticky without a colour or with an unknown one', () => {
    const fallback = STICKY_COLORS['light_yellow'];
    expect(stickyColors(boardItem({ t: 'sticky' })).background).toBe(fallback);
    expect(stickyColors(boardItem({ t: 'sticky', s: { fill: 'nonsense' } })).background).toBe(
      fallback,
    );
  });

  it('maps theme tokens to the app variables so the board follows dark mode', () => {
    expect(cssColor('surface', 'x')).toBe('var(--surface)');
    expect(cssColor('muted', 'x')).toBe('var(--fg-2)');
    expect(cssColor('accent', 'x')).toBe('var(--accent)');
    expect(cssColor('#123456', 'x')).toBe('#123456');
    expect(cssColor('none', 'x')).toBe('transparent');
    expect(cssColor('light_blue', 'x')).toBe(STICKY_COLORS['light_blue']);
    expect(cssColor(undefined, 'fallback')).toBe('fallback');
    expect(cssColor('unknown-token', 'fallback')).toBe('fallback');
    // A prototype key is not a colour.
    expect(cssColor('constructor', 'fallback')).toBe('fallback');
  });

  it('reads the shape kind, unknown kinds are rectangles', () => {
    const kind = (shape?: string) =>
      shapeKind(boardItem({ t: 'shape', ...(shape === undefined ? {} : { s: { shape } }) }));
    expect(kind()).toBe('rect');
    expect(kind('ellipse')).toBe('ellipse');
    expect(kind('terminator')).toBe('pill');
    expect(kind('decision')).toBe('diamond');
    for (const own of ['hexagon', 'star', 'cylinder', 'arrow', 'callout', 'process', 'document']) {
      expect(kind(own)).toBe(own);
    }
    expect(kind('blob')).toBe('rect');
  });
});
