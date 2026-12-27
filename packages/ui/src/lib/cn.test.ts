import { describe, expect, it } from 'vitest';
import { cn } from './cn';

describe('cn', () => {
  it('drops falsy values and joins the rest', () => {
    expect(cn('a', false, null, undefined, '', 'b')).toBe('a b');
    expect(cn('a', { b: true, c: false }, ['d'])).toBe('a b d');
  });

  it('keeps a colour and a size that share the text- prefix', () => {
    expect(cn('text-fg-2', 'text-sm')).toBe('text-fg-2 text-sm');
    expect(cn('text-sm', 'text-fg-2')).toBe('text-sm text-fg-2');
    expect(cn('text-2xs', 'text-fg-3')).toBe('text-2xs text-fg-3');
  });

  it('keeps the last of two sizes', () => {
    expect(cn('text-sm', 'text-xs')).toBe('text-xs');
    expect(cn('text-base', 'text-2xs')).toBe('text-2xs');
  });

  it('keeps the last of two colours', () => {
    expect(cn('bg-surface', 'bg-sunken')).toBe('bg-sunken');
    expect(cn('text-fg', 'text-fg-3')).toBe('text-fg-3');
  });

  it('keeps the last of two radii', () => {
    expect(cn('rounded-sm', 'rounded-lg')).toBe('rounded-lg');
    expect(cn('rounded-xs', 'rounded-md')).toBe('rounded-md');
  });

  it('keeps the last of two shadows, including shadow-btn', () => {
    expect(cn('shadow-sm', 'shadow-md')).toBe('shadow-md');
    expect(cn('shadow-sm', 'shadow-btn')).toBe('shadow-btn');
    expect(cn('shadow-btn', 'shadow-sm')).toBe('shadow-sm');
  });

  it('keeps the last of two heights from the density tokens', () => {
    expect(cn('h-control', 'h-control-sm')).toBe('h-control-sm');
    expect(cn('h-control', 'h-row')).toBe('h-row');
    expect(cn('h-8', 'h-bar')).toBe('h-bar');
  });

  it('keeps the last of two trackings', () => {
    expect(cn('tracking-body', 'tracking-eyebrow')).toBe('tracking-eyebrow');
  });

  it('keeps the last of two border colours, and a width beside a colour', () => {
    expect(cn('border-line-2', 'border-line-control')).toBe('border-line-control');
    expect(cn('border', 'border-line-2')).toBe('border border-line-2');
  });

  it('keeps the last of two paddings', () => {
    expect(cn('px-2', 'px-3')).toBe('px-3');
  });

  it('does not merge unrelated utilities', () => {
    expect(cn('font-mono', 'font-medium')).toBe('font-mono font-medium');
    expect(cn('bg-surface', 'shadow-btn', 'rounded-md')).toBe('bg-surface shadow-btn rounded-md');
  });
});
