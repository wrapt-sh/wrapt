import { Logo } from '@wrapt/ui';
import type { ReactNode } from 'react';

/**
 * The line icons and drawings of setup (`mockup/onboarding-art.js`, ADR-0130 section 14). The
 * colours come from classes in `setup.css`, so dark tints the same drawing.
 */

const square = (x: number, y: number) => <rect x={x} y={y} width="6.8" height="6.8" rx="1.6" />;

const GLYPHS = {
  laptop: (
    <>
      <rect x="4.5" y="5" width="15" height="10.5" rx="1.8" />
      <path d="M2.5 18.5h19" />
    </>
  ),
  mini: (
    <>
      <rect x="3.5" y="8.5" width="17" height="7.5" rx="2.4" />
      <path d="M7 18.5h10M16.8 12.3h.01" />
    </>
  ),
  server: (
    <>
      <rect x="4" y="4.5" width="16" height="6.5" rx="1.8" />
      <rect x="4" y="13" width="16" height="6.5" rx="1.8" />
      <path d="M7.5 7.75h.01M7.5 16.25h.01M11.5 7.75h5M11.5 16.25h5" />
    </>
  ),
  agents: (
    <>
      <rect x="6.5" y="6.5" width="11" height="11" rx="2.2" />
      <rect x="10" y="10" width="4" height="4" rx=".8" />
      <path d="M9.5 3.5v3M14.5 3.5v3M9.5 17.5v3M14.5 17.5v3M3.5 9.5h3M3.5 14.5h3M17.5 9.5h3M17.5 14.5h3" />
    </>
  ),
  puzzle: (
    <>
      {square(4, 4)}
      {square(4, 13.2)}
      {square(13.2, 13.2)}
      <path d="M16.6 4.2v6.4M13.4 7.4h6.4" />
    </>
  ),
  link: (
    <>
      <path d="M10 14a4 4 0 0 0 5.7 0l3-3A4 4 0 0 0 13 5.3l-1 1" />
      <path d="M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1" />
    </>
  ),
  review: (
    <>
      <rect x="5" y="4" width="14" height="16.5" rx="2.2" />
      <path d="M8.3 9.2l1.2 1.2 2-2.3M8.3 14.7l1.2 1.2 2-2.3M14.2 9.6h1.6M14.2 15.1h1.6" />
    </>
  ),
  gear: (
    <>
      <path d="M4 7.5h9M17 7.5h3M4 16.5h3M11 16.5h9" />
      <circle cx="15" cy="7.5" r="2" />
      <circle cx="9" cy="16.5" r="2" />
    </>
  ),
  person: (
    <>
      <circle cx="12" cy="8.2" r="3.7" />
      <path d="M4.8 19.5c.6-3.6 3.5-5.6 7.2-5.6s6.6 2 7.2 5.6" />
    </>
  ),
  team: (
    <>
      <circle cx="9" cy="8.5" r="3.2" />
      <path d="M2.8 18.8c.5-3.2 3-5 6.2-5s5.7 1.8 6.2 5" />
      <path d="M15.2 5.6a3.2 3.2 0 0 1 0 5.8M17.6 14.3c2 .7 3.3 2.3 3.6 4.5" />
    </>
  ),
  check: <path d="M5.5 12.5l4.3 4.3L18.5 8" />,
  key: (
    <>
      <circle cx="8" cy="15.5" r="3.8" />
      <path d="M10.8 12.7 19 4.5M15.5 8l2.6 2.6" />
    </>
  ),
  compass: (
    <>
      <circle cx="12" cy="12" r="8.2" />
      <path d="M15.2 8.8l-1.9 4.5-4.5 1.9 1.9-4.5z" />
    </>
  ),
  warn: (
    <>
      <path d="M12 4.2 20.6 19H3.4z" />
      <path d="M12 10v4M12 16.6h.01" />
    </>
  ),
  folder: (
    <path d="M3.5 7.5a2 2 0 0 1 2-2h3.6l2 2.2h7.4a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z" />
  ),
  globe: (
    <>
      <circle cx="12" cy="12" r="8.2" />
      <path d="M3.8 12h16.4M12 3.8c2.3 2.3 3.4 5 3.4 8.2s-1.1 5.9-3.4 8.2c-2.3-2.3-3.4-5-3.4-8.2s1.1-5.9 3.4-8.2z" />
    </>
  ),
  repo: (
    <>
      <circle cx="7" cy="5.8" r="2.2" />
      <circle cx="7" cy="18.2" r="2.2" />
      <circle cx="17" cy="8.3" r="2.2" />
      <path d="M7 8v8M17 10.5c0 3.8-5 3-9.2 5.7" />
    </>
  ),
  boxes: (
    <>
      <rect x="3.5" y="12.8" width="7.5" height="7" rx="1.4" />
      <rect x="13" y="12.8" width="7.5" height="7" rx="1.4" />
      <rect x="8.25" y="4" width="7.5" height="7" rx="1.4" />
    </>
  ),
  plus: (
    <>
      <rect x="3.5" y="5" width="17" height="14" rx="2.4" />
      <path d="M12 9v6M9 12h6" />
    </>
  ),
  later: (
    <>
      <circle cx="12" cy="12" r="8.2" />
      <path d="M12 7.4V12l3.1 2" />
    </>
  ),
  basic: (
    <>
      {square(4, 4)}
      {square(13.2, 4)}
      {square(4, 13.2)}
    </>
  ),
  full: (
    <>
      {square(4, 4)}
      {square(13.2, 4)}
      {square(4, 13.2)}
      {square(13.2, 13.2)}
    </>
  ),
} as const satisfies Record<string, ReactNode>;

export type GlyphName = keyof typeof GLYPHS;

/** A line icon of setup; the text beside it carries the meaning. */
export function Glyph({ name }: { name: GlyphName }) {
  return (
    <svg className="ob3-g" viewBox="0 0 24 24" aria-hidden="true" focusable="false">
      {GLYPHS[name]}
    </svg>
  );
}

/** The Wrapt logo inside a drawing, centred on a point. */
function Mark({ x, y, size }: { x: number; y: number; size: number }) {
  return <Logo size={size} x={x - size / 2} y={y - size / 2} />;
}

/** A bar that stands for a line of text. */
const bar = (x: number, y: number, width: number, height = 2.6) => (
  <rect className="mu" x={x} y={y} width={width} height={height} rx={height / 2} />
);

interface BoxProps {
  x: number;
  y: number;
  width: number;
  height: number;
  children?: ReactNode;
}

function Window({ x, y, width, height, children }: BoxProps) {
  return (
    <g transform={`translate(${String(x)} ${String(y)})`}>
      <rect className="dv" width={width} height={height} rx="4.5" />
      <path className="hr" d={`M0 8.5h${String(width)}`} />
      {[5, 8.8, 12.6].map((cx) => (
        <circle key={cx} className="mu" cx={cx} cy="4.3" r="1.2" />
      ))}
      {children}
    </g>
  );
}

/** A window that shows Wrapt. */
function WraptWindow({ x, y, width, height }: Omit<BoxProps, 'children'>) {
  return (
    <Window x={x} y={y} width={width} height={height}>
      <Mark x={width / 2} y={(height + 8.5) / 2} size={Math.min(18, width * 0.42)} />
    </Window>
  );
}

function Laptop({ x, y, scale = 1, asleep = false }: LaptopProps) {
  return (
    <g transform={`translate(${String(x)} ${String(y)}) scale(${String(scale)})`}>
      <rect className="dv" width="76" height="49" rx="5" />
      <rect className={asleep ? 'sc off' : 'sc'} x="3.5" y="3.5" width="69" height="42" rx="2.4" />
      {asleep ? null : (
        <>
          <path className="hr" d="M22 3.5v42" />
          {bar(8, 10, 9, 2.4)}
          {bar(8, 16, 9, 2.4)}
          {bar(8, 22, 6.5, 2.4)}
          <Mark x={47} y={24.5} size={18} />
        </>
      )}
      <path className="dv" d="M-9 49h94v1.8a4 4 0 0 1-4 4H-5a4 4 0 0 1-4-4z" />
      <path className="mu" d="M31 49.4h14a2 2 0 0 1-2 1.9H33a2 2 0 0 1-2-1.9z" />
    </g>
  );
}
interface LaptopProps {
  x: number;
  y: number;
  scale?: number;
  asleep?: boolean;
}

function Mini({ x, y, scale = 1 }: Omit<LaptopProps, 'asleep'>) {
  return (
    <g transform={`translate(${String(x)} ${String(y)}) scale(${String(scale)})`}>
      <path className="mu" d="M9 17.5h48l-2.6 2.6H11.6z" />
      <rect className="dv" width="66" height="17.5" rx="5.5" />
      {bar(8, 7.6, 5.5, 2.4)}
      {bar(16, 7.6, 5.5, 2.4)}
      <circle className="on" cx="57" cy="8.8" r="1.8" />
    </g>
  );
}

function Person({ x, y }: { x: number; y: number }) {
  return (
    <g transform={`translate(${String(x)} ${String(y)})`}>
      <circle className="dv" r="11.5" />
      <circle className="fi" cy="-3" r="3.4" />
      <path
        className="fi"
        d="M-6.4 7.2C-5.7 3.4-3.2 1.7 0 1.7s5.7 1.7 6.4 5.5A11.5 11.5 0 0 1 0 9.4a11.5 11.5 0 0 1-6.4-2.2z"
      />
    </g>
  );
}

const DRAWINGS = {
  new: (
    <Window x={36} y={17} width={88} height={64}>
      <path className="hr" d="M25 8.5V64" />
      {bar(6, 16, 13)}
      {bar(6, 23, 13)}
      {bar(6, 30, 9)}
      <Mark x={56.5} y={36} size={22} />
    </Window>
  ),
  join: (
    <>
      <rect className="dv" x="36" y="21" width="88" height="58" rx="6" />
      <Mark x={54} y={38.5} size={17} />
      {bar(68, 33.5, 42, 3)}
      {bar(68, 40.5, 28, 3)}
      <path className="hr" d="M36 55h88" />
      <rect className="fi" x="46" y="62" width="30" height="9.5" rx="4.75" />
      {bar(82, 65.2, 18, 3)}
    </>
  ),
  laptop: <Laptop x={42} y={22} />,
  duo: (
    <>
      <path className="lk" d="M72 61c10 0 12 9 24 9" />
      <Laptop x={17} y={40} scale={0.68} asleep />
      <Mini x={97} y={65} scale={0.76} />
      <WraptWindow x={102} y={27} width={40} height={29} />
    </>
  ),
  people: (
    <>
      <path className="lk" d="M42 33c4 12 14 14 20 19M80 34v17M118 33c-4 12-14 14-20 19" />
      <Person x={38} y={25} />
      <Person x={80} y={20} />
      <Person x={122} y={25} />
      <WraptWindow x={54} y={50} width={52} height={36} />
    </>
  ),
} as const satisfies Record<string, ReactNode>;

export type DrawingName = keyof typeof DRAWINGS;

/** The picture of a choice, 160 by 100. */
export function Drawing({ name }: { name: DrawingName }) {
  return (
    <svg className="ob3-draw" viewBox="0 0 160 100" aria-hidden="true" focusable="false">
      {DRAWINGS[name]}
    </svg>
  );
}
