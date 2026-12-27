import { readFileSync } from 'node:fs';
import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { initialsOf } from '../lib/initials';
import { contrastRatio, parseColor, toHex } from '../tokens/color';
import { parseTokenBlocks, resolveTheme } from '../tokens/parse';
import { Avatar } from './avatar';

describe('Avatar', () => {
  it.each(['light', 'dark'] as const)(
    'keeps every id hue above 4.5:1 in the %s theme with the avatar token formulas',
    (theme) => {
      const css = readFileSync(`${import.meta.dirname}/../tokens.css`, 'utf8');
      expect(css).toContain('background: oklch(var(--av-l) var(--av-c) var(--av-h))');
      expect(css).toContain('color: oklch(var(--av-fg) 0.06 var(--av-h))');
      const tokens = resolveTheme(parseTokenBlocks(css), theme);
      const lightness = tokens['--av-l'],
        chroma = tokens['--av-c'],
        foreground = tokens['--av-fg'];
      if (lightness === undefined || chroma === undefined || foreground === undefined)
        throw new Error('Missing avatar tokens');
      const ratios = Array.from({ length: 360 }, (_, hue) => {
        const fg = parseColor(`oklch(${foreground} 0.06 ${String(hue)})`);
        const bg = parseColor(`oklch(${lightness} ${chroma} ${String(hue)})`);
        // Cover sRGB rounding as well as the unrounded OKLCH conversion.
        return [contrastRatio(fg, bg), contrastRatio(parseColor(toHex(fg)), parseColor(toHex(bg)))];
      }).flat();
      expect(Math.min(...ratios)).toBeGreaterThanOrEqual(4.5);
    },
  );
  it('is decorative, or an image named by its label when it carries information (OS5c-3)', () => {
    const view = render(<Avatar name="Maya Lind" title="Maya Lind" />);
    const plain = view.container.querySelector('[data-avatar]');
    expect(plain).toHaveAttribute('aria-hidden', 'true');
    expect(plain).not.toHaveAttribute('role');
    view.rerender(<Avatar name="Maya Lind" title="You: can type" label="You: can type" />);
    const named = view.getByRole('img', { name: 'You: can type' });
    expect(named).toHaveAttribute('data-initials', 'ML');
    expect(named).toHaveAttribute('title', 'You: can type');
    expect(named).not.toHaveAttribute('aria-hidden');
  });
  it.each([
    ['Maya Lind', 'ML'],
    ['José', 'J'],
    ['  ', ''],
    [' Ines  Claire Moreau ', 'IM'],
    ['😀 Vega', '😀V'],
  ])('initials of %s are %s', (name, initials) => {
    expect(initialsOf(name)).toBe(initials);
  });
  it('uses stable FNV-1a hues (with a finaliser) over UTF-16 seed code units, independent of the display name', () => {
    const { container, rerender } = render(<Avatar name="Maya Lind" seed="😀" />);
    const avatar = container.querySelector<HTMLElement>('[data-avatar]');
    if (!avatar) throw new Error('Avatar was not rendered');
    let hash = 2166136261;
    for (const unit of [0xd83d, 0xde00]) hash = Math.imul(hash ^ unit, 16777619) >>> 0;
    // murmur3's finaliser spreads ids that differ only in their last characters.
    hash ^= hash >>> 16;
    hash = Math.imul(hash, 0x85ebca6b) >>> 0;
    hash ^= hash >>> 13;
    hash = Math.imul(hash, 0xc2b2ae35) >>> 0;
    hash ^= hash >>> 16;
    hash >>>= 0;
    expect(avatar.style.getPropertyValue('--av-h')).toBe(String(hash % 360));
    rerender(<Avatar name="Maya Moreau" seed="😀" />);
    expect(avatar.style.getPropertyValue('--av-h')).toBe(String(hash % 360));
  });
  it('spreads ids that differ only in their last character over many hues', () => {
    const ids = Array.from(
      { length: 8 },
      (_, i) => `0192f3a0-0000-7000-8000-00000000000${String(i + 1)}`,
    );
    const { container } = render(
      <>
        {ids.map((id) => (
          <Avatar key={id} name="Same Name" seed={id} />
        ))}
      </>,
    );
    const hues = [...container.querySelectorAll<HTMLElement>('[data-avatar]')].map((a) =>
      Number(a.style.getPropertyValue('--av-h')),
    );
    expect(new Set(hues.map((h) => Math.round(h / 30))).size).toBeGreaterThanOrEqual(5);
  });
  it('gives eight names at least six hues, and hides decorative initials in both sizes', () => {
    const names = [
      'Maya Lind',
      'Tom Becker',
      'Ines Moreau',
      'Omar Haddad',
      'Lena Vogel',
      'Gwen Hart',
      'José Álvarez',
      'Bea Stone',
    ];
    const { container } = render(
      <>
        {names.map((name, index) => (
          <Avatar key={name} name={name} size={index % 2 ? 'lg' : 'sm'} className="extra" />
        ))}
      </>,
    );
    const avatars = [...container.querySelectorAll<HTMLElement>('[data-avatar]')];
    expect(
      new Set(avatars.map((a) => a.style.getPropertyValue('--av-h'))).size,
    ).toBeGreaterThanOrEqual(6);
    for (const avatar of avatars) {
      expect(avatar).toHaveAttribute('aria-hidden', 'true');
      expect(avatar).toHaveClass('extra');
    }
    expect(avatars[0]).toHaveClass('size-5', 'text-[8.5px]');
    expect(avatars[1]).toHaveClass('size-[26px]', 'text-[10px]');
  });
  it("is a circle by default and, as a square, takes an agent mark's corner radius", () => {
    const css = readFileSync(`${import.meta.dirname}/../tokens.css`, 'utf8');
    expect(css).toMatch(
      /\[data-avatar\]\[data-shape='square'\] \{\s*border-radius: var\(--r-xs\);/,
    );
    const { container, rerender } = render(<Avatar name="Maya Lind" />);
    const avatar = container.querySelector('[data-avatar]');
    expect(avatar).not.toHaveAttribute('data-shape');
    rerender(<Avatar name="Maya Lind" shape="square" />);
    expect(avatar).toHaveAttribute('data-shape', 'square');
    rerender(<Avatar name="Maya Lind" shape="circle" />);
    expect(avatar).not.toHaveAttribute('data-shape');
  });
  it('defaults to the mockup small size, centres semibold initials and accepts a native title', () => {
    const { container, rerender } = render(<Avatar name="Maya Lind" title="Maya Lind" />);
    const avatar = container.querySelector('[data-avatar]');
    expect(avatar).toHaveClass('size-5', 'text-[8.5px]');
    expect(avatar).toHaveAttribute('title', 'Maya Lind');
    expect(avatar).toHaveAttribute('aria-hidden', 'true');
    // The initials are drawn by CSS from data-initials, never as text (copying a mention skips them).
    expect(avatar).toHaveAttribute('data-initials', 'ML');
    expect(avatar).toHaveTextContent('');
    rerender(<Avatar name="Maya Lind" />);
    expect(avatar).not.toHaveAttribute('title');
  });
});
