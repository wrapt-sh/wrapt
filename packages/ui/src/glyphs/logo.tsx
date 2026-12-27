import type { ComponentProps } from 'react';
import { cn } from '../lib/cn';

export interface LogoProps extends Omit<ComponentProps<'svg'>, 'children'> {
  /** The accessible name. Without it the logo is decorative (`aria-hidden`). */
  label?: string;
  size?: number;
}

/**
 * The Wrapt logo, "Ribbon W": a dark tile with a W of two strokes, white runs over a blue ribbon
 * (`mockup/app.js` `LOGO`, 64-unit viewBox). The tile is dark in both themes; on dark grounds the
 * `--logo-edge` token draws a faint light edge so it does not vanish (it is transparent in light).
 */
export function Logo({ label, size = 20, className, ...props }: LogoProps) {
  const a11y = label
    ? ({ role: 'img', 'aria-label': label } as const)
    : ({ 'aria-hidden': true } as const);
  return (
    <svg
      data-slot="logo"
      width={size}
      height={size}
      viewBox="0 0 64 64"
      className={cn('shrink-0', className)}
      {...a11y}
      {...props}
    >
      {label && <title>{label}</title>}
      <rect width="64" height="64" rx="15" style={{ fill: 'var(--logo-ground)' }} />
      <rect
        data-part="edge"
        x=".5"
        y=".5"
        width="63"
        height="63"
        rx="14.5"
        fill="none"
        strokeWidth="1"
        style={{ stroke: 'var(--logo-edge)' }}
      />
      <g fill="none" strokeWidth="8.5" strokeLinecap="round" strokeLinejoin="round">
        <path d="M13 19 L23.5 46 L32 27" style={{ stroke: 'var(--logo-fold)' }} />
        <path d="M32 27 L40.5 46 L51 19" style={{ stroke: 'var(--logo-fold)' }} />
        <path d="M13 19 L23.5 46" style={{ stroke: 'var(--logo-face)' }} />
        <path d="M32 27 L40.5 46" style={{ stroke: 'var(--logo-face)' }} />
      </g>
    </svg>
  );
}
