import type { ShapeKind } from '../item-style';

/**
 * The outlines of the shapes the DOM cannot draw with a border, a radius or a clip (mockup
 * `BD_SHAPE_SVG`): drawn in a 100 x 100 box stretched to the item (`preserveAspectRatio="none"`),
 * with a stroke that does not scale. A second path marked as a line has no fill.
 */
export type ShapeOutline = Extract<
  ShapeKind,
  'hexagon' | 'star' | 'cylinder' | 'arrow' | 'callout' | 'process' | 'document'
>;

export const SHAPE_OUTLINES: readonly ShapeOutline[] = [
  'hexagon',
  'star',
  'cylinder',
  'arrow',
  'callout',
  'process',
  'document',
];

export function isShapeOutline(kind: string): kind is ShapeOutline {
  return (SHAPE_OUTLINES as readonly string[]).includes(kind);
}

export interface OutlinePaint {
  fill: string;
  stroke: string;
  strokeWidth: number;
}

/** The paths of one outline, painted with the item's fill and border. */
export function ShapeOutlinePaths({ kind, paint }: { kind: ShapeOutline; paint: OutlinePaint }) {
  const solid = {
    fill: paint.fill,
    stroke: paint.stroke,
    strokeWidth: paint.strokeWidth,
    strokeLinejoin: 'round' as const,
    vectorEffect: 'non-scaling-stroke',
  };
  const line = { ...solid, fill: 'none' };
  switch (kind) {
    case 'hexagon':
      return <polygon points="25,3 75,3 98,50 75,97 25,97 2,50" {...solid} />;
    case 'star':
      return (
        <polygon points="50,3 62,36 97,38 69,59 80,94 50,73 20,94 31,59 3,38 38,36" {...solid} />
      );
    case 'cylinder':
      return (
        <>
          <path d="M2 14A48 11 0 0 1 98 14V86A48 11 0 0 1 2 86Z" {...solid} />
          <path d="M2 14A48 11 0 0 0 98 14" {...line} />
        </>
      );
    case 'arrow':
      return <polygon points="2,30 60,30 60,4 98,50 60,96 60,70 2,70" {...solid} />;
    case 'callout':
      return <path d="M3 4H97V68H42L22 96L26 68H3Z" {...solid} />;
    case 'process':
      return (
        <>
          <rect x="2" y="6" width="96" height="88" {...solid} />
          <path d="M12 6V94M88 6V94" {...line} />
        </>
      );
    case 'document':
      return <path d="M2 6H98V80C76 68 70 98 50 88C30 78 24 98 2 86Z" {...solid} />;
  }
}
