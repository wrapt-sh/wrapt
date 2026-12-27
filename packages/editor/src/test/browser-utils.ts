/** Helpers for the real-browser tests and the stories: colours as the browser reports them. */

export type Rgba = { r: number; g: number; b: number; a: number };

/** Any CSS colour (rgb, oklch, color-mix result) as sRGB 0..255 plus alpha, via a 1x1 canvas. */
export function toRgba(css: string): Rgba {
  const canvas = document.createElement('canvas');
  canvas.width = 1;
  canvas.height = 1;
  const ctx = canvas.getContext('2d', { willReadFrequently: true });
  if (ctx === null) throw new Error('no 2d canvas');
  ctx.clearRect(0, 0, 1, 1);
  ctx.fillStyle = css;
  ctx.fillRect(0, 0, 1, 1);
  const [r = 0, g = 0, b = 0, a = 0] = ctx.getImageData(0, 0, 1, 1).data;
  return { r, g, b, a: a / 255 };
}

/** The colour a token resolves to in the current theme, as an sRGB value. */
export function tokenRgba(token: string): Rgba {
  const probe = document.createElement('span');
  probe.style.color = `var(${token})`;
  document.body.append(probe);
  const value = getComputedStyle(probe).color;
  probe.remove();
  return toRgba(value);
}

const channel = (v: number): number => {
  const s = v / 255;
  return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
};

const luminance = ({ r, g, b }: Rgba): number =>
  0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);

/** WCAG contrast ratio of two opaque colours. */
export function contrast(a: Rgba, b: Rgba): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number];
  return (hi + 0.05) / (lo + 0.05);
}

/** True when two colours are the same sRGB value (within one step per channel). */
export function sameColor(a: Rgba, b: Rgba): boolean {
  return (
    Math.abs(a.r - b.r) <= 1 &&
    Math.abs(a.g - b.g) <= 1 &&
    Math.abs(a.b - b.b) <= 1 &&
    Math.abs(a.a - b.a) < 0.01
  );
}

/** Waits for the next animation frame, so styles and layout are applied. */
export const nextFrame = (): Promise<void> =>
  new Promise((resolve) => {
    requestAnimationFrame(() => {
      resolve();
    });
  });

/** The key `Mod` stands for on this platform, as `userEvent.keyboard` names it. */
export const MOD_KEY = navigator.platform.includes('Mac') ? 'Meta' : 'Control';

/** The text of an editor without the remote carets' name tags. */
export function plainText(root: HTMLElement): string {
  const clone = root.cloneNode(true) as HTMLElement;
  for (const tag of clone.querySelectorAll('.wrapt-caret')) tag.remove();
  return clone.textContent;
}

/** The slot token (`--s1` … `--s6`) of a rendered remote caret. */
export function slotToken(caret: HTMLElement): string {
  const slot = caret.dataset['slot'];
  if (slot === undefined) throw new Error('the caret has no data-slot');
  return `--${slot}`;
}
