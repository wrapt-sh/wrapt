import { describe, expect, it } from 'vitest';
import { contrastRatio, isTranslucent, parseColor, relativeLuminance, toHex } from './color';

describe('parseColor', () => {
  it('expands #abc to #aabbcc', () => {
    expect(toHex(parseColor('#abc'))).toBe('#aabbcc');
  });
  it('parses #rrggbb and #rrggbbaa', () => {
    expect(toHex(parseColor('#5e6ad2'))).toBe('#5e6ad2');
    expect(parseColor('#5e6ad280').a).toBeCloseTo(0.502, 2);
  });
  it('parses rgb() and rgba() in comma and space syntax', () => {
    expect(toHex(parseColor('rgb(94, 106, 210)'))).toBe('#5e6ad2');
    expect(toHex(parseColor('rgb(94 106 210)'))).toBe('#5e6ad2');
    expect(parseColor('rgba(12, 13, 20, 0.28)').a).toBeCloseTo(0.28);
    expect(parseColor('rgb(0 0 0 / 50%)').a).toBeCloseTo(0.5);
  });
  it('flags alpha below 1 as translucent', () => {
    expect(isTranslucent(parseColor('rgba(12, 13, 20, 0.28)'))).toBe(true);
    expect(isTranslucent(parseColor('#fff'))).toBe(false);
  });
  it('converts oklch() to sRGB within 1/255 of references', () => {
    const near = (actual: string, expected: string) => {
      const a = parseColor(actual);
      const e = parseColor(expected);
      for (const k of ['r', 'g', 'b'] as const) {
        expect(Math.abs(a[k] - e[k])).toBeLessThanOrEqual(1 / 255 + 1e-9);
      }
    };
    near('oklch(1 0 0)', '#ffffff');
    near('oklch(0 0 0)', '#000000');
    near('oklch(0.5 0 0)', '#636363');
    near('oklch(0.628 0.2577 29.23)', '#ff0000');
    near('oklch(62.8% 0.2577 29.23)', '#ff0000');
  });
  it('throws on unsupported syntax', () => {
    expect(() => parseColor('banana')).toThrow(/banana/);
    expect(() => parseColor('color-mix(in oklab, red, blue)')).toThrow();
  });
});

describe('contrast', () => {
  it('is 21 for black on white and 1 for identical colours', () => {
    expect(contrastRatio(parseColor('#000'), parseColor('#fff'))).toBeCloseTo(21, 5);
    expect(contrastRatio(parseColor('#fff'), parseColor('#000'))).toBeCloseTo(21, 5);
    expect(contrastRatio(parseColor('#777'), parseColor('#777'))).toBeCloseTo(1, 5);
  });
  it('matches a known pair to two decimals (#767676 on white is 4.54)', () => {
    expect(contrastRatio(parseColor('#767676'), parseColor('#fff'))).toBeCloseTo(4.54, 2);
  });
  it('luminance of white is 1 and of black is 0', () => {
    expect(relativeLuminance(parseColor('#fff'))).toBeCloseTo(1, 6);
    expect(relativeLuminance(parseColor('#000'))).toBe(0);
  });
  it('rejects translucent colours', () => {
    expect(() => contrastRatio(parseColor('rgba(0,0,0,.5)'), parseColor('#fff'))).toThrow(
      /translucent/,
    );
  });
});
