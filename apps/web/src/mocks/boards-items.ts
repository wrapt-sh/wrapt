import { PORTABLE_FORMAT, PORTABLE_VERSION, type PortableBoard } from '@wrapt/board-engine';

/*
 * The fictional items of the Boards collaboration mock (BD3): a small retrospective with stickies
 * of several colours, a heading, a shape, a card, a frame with a child and a connector. The frame
 * and the connector are not built in the web part yet (BD4): the board must keep them untouched.
 * Style names follow the engine painter (`fill`, `fs`, `shape`); fictional text only.
 */

const RANKS = ['a0', 'a1', 'a2', 'a3', 'a4', 'a5', 'a6', 'a7', 'a8', 'a9', 'aA', 'aB', 'aC', 'aD'];

/** A 12 character item id from a number (the engine's id grammar). */
export const boardItemId = (n: number): string => `bd${String(n).padStart(10, '0')}`;

interface Spec {
  n: number;
  t: PortableBoard['items'][number]['t'];
  x: number;
  y: number;
  w: number;
  h: number;
  text?: string;
  s?: Record<string, unknown>;
  d?: Record<string, unknown>;
  p?: string;
  c?: Record<string, unknown>;
}

const SPECS: Spec[] = [
  { n: 1, t: 'text', x: 40, y: 20, w: 420, h: 44, text: 'Sprint retrospective', s: { fs: 28 } },
  {
    n: 2,
    t: 'sticky',
    x: 40,
    y: 100,
    w: 180,
    h: 160,
    text: 'Releases were calm',
    s: { fill: 'light_green' },
  },
  {
    n: 3,
    t: 'sticky',
    x: 240,
    y: 100,
    w: 180,
    h: 160,
    text: 'Pairing helped onboarding',
    s: { fill: 'light_green' },
  },
  {
    n: 4,
    t: 'sticky',
    x: 440,
    y: 100,
    w: 180,
    h: 160,
    text: 'Too many open reviews',
    s: { fill: 'light_pink' },
  },
  {
    n: 5,
    t: 'sticky',
    x: 640,
    y: 100,
    w: 180,
    h: 160,
    text: 'Flaky end-to-end test',
    s: { fill: 'light_pink' },
  },
  {
    n: 6,
    t: 'sticky',
    x: 40,
    y: 290,
    w: 180,
    h: 160,
    text: 'Try a review rota',
    s: { fill: 'light_blue' },
  },
  {
    n: 7,
    t: 'sticky',
    x: 240,
    y: 290,
    w: 180,
    h: 160,
    text: 'Quarantine the flaky test',
    s: { fill: 'dark_green' },
  },
  {
    n: 8,
    t: 'shape',
    x: 480,
    y: 310,
    w: 200,
    h: 110,
    text: 'Owner: Tom',
    s: { shape: 'roundrect', fill: 'surface' },
  },
  {
    n: 9,
    t: 'card',
    x: 720,
    y: 310,
    w: 260,
    h: 110,
    text: 'Agree on the rota in Monday planning',
    d: { title: 'Action item' },
  },
  { n: 10, t: 'frame', x: 40, y: 520, w: 460, h: 260, d: { title: 'Next steps' } },
  {
    n: 11,
    t: 'sticky',
    x: 24,
    y: 40,
    w: 160,
    h: 140,
    text: 'Book the retro room',
    s: { fill: 'light_yellow' },
    p: boardItemId(10),
  },
  {
    n: 12,
    t: 'connector',
    x: 0,
    y: 0,
    w: 0,
    h: 0,
    c: {
      a: { i: boardItemId(6), s: 'r', o: 0.5 },
      b: { i: boardItemId(7), s: 'l', o: 0.5 },
      shape: 'straight',
    },
  },
];

/** The portable document of a seeded board. */
export function fixtureBoardDocument(): PortableBoard {
  return {
    format: PORTABLE_FORMAT,
    version: PORTABLE_VERSION,
    items: SPECS.map((spec, index) => ({
      id: boardItemId(spec.n),
      t: spec.t,
      x: spec.x,
      y: spec.y,
      w: spec.w,
      h: spec.h,
      r: 0,
      z: RANKS[index] ?? 'aE',
      ...(spec.p === undefined ? {} : { p: spec.p }),
      s: spec.s ?? {},
      d: spec.d ?? {},
      text: spec.text ?? '',
      ...(spec.c === undefined ? {} : { c: spec.c }),
    })),
  };
}
