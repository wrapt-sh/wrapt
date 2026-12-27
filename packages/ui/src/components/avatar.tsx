import type { CSSProperties } from 'react';
import { cn } from '../lib/cn';
import { initialsOf } from '../lib/initials';

export interface AvatarProps {
  name: string;
  seed?: string;
  size?: 'sm' | 'lg';
  /**
   * `circle` (default) or `square`: a rounded square with an agent mark's corner (`--r-xs`), for a
   * person beside agents' marks, as in a thread's chat.
   */
  shape?: 'circle' | 'square';
  title?: string;
  /**
   * Names the avatar for assistive technology (`role="img"`) when it carries information beyond a
   * name beside it, as the console's viewers do. Without it the avatar is decorative.
   */
  label?: string;
  className?: string;
}

/**
 * Decorative initials beside a person's name, with a stable per-person hue (ID2 D12). The initials
 * are drawn from `data-initials` by CSS, so they never become part of the surrounding text (copying
 * "@Maya Lind" from a comment yields no "ML").
 */
export function Avatar({
  name,
  seed,
  size = 'sm',
  shape = 'circle',
  title,
  label,
  className,
}: AvatarProps) {
  const value = seed ?? name;
  let hash = 2166136261;
  for (let i = 0; i < value.length; i++)
    hash = Math.imul(hash ^ value.charCodeAt(i), 16777619) >>> 0;
  // FNV-1a alone moves the hue by about 179 degrees per step of the last character, so ids that
  // differ only at the end alternate between two colours; murmur3's finaliser spreads them.
  hash ^= hash >>> 16;
  hash = Math.imul(hash, 0x85ebca6b) >>> 0;
  hash ^= hash >>> 13;
  hash = Math.imul(hash, 0xc2b2ae35) >>> 0;
  hash ^= hash >>> 16;
  hash >>>= 0;
  return (
    <span
      data-avatar=""
      data-shape={shape === 'square' ? 'square' : undefined}
      data-initials={initialsOf(name)}
      {...(label === undefined ? { 'aria-hidden': true } : { role: 'img', 'aria-label': label })}
      title={title}
      style={{ '--av-h': hash % 360 } as CSSProperties}
      className={cn(size === 'sm' ? 'size-5 text-[8.5px]' : 'size-[26px] text-[10px]', className)}
    />
  );
}
