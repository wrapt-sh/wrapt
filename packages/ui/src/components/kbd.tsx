import type { ComponentProps } from 'react';
import { cn } from '../lib/cn';

/** Keyboard key cap. Mockup `.kbd` (final rule: 500 11px/1 Inter, 4px radius, 3px 5px padding). */
export function Kbd({ className, ...props }: ComponentProps<'kbd'>) {
  return (
    <kbd
      data-slot="kbd"
      className={cn(
        'inline-block rounded-xs border border-line-2 bg-transparent px-1.25 py-0.75 font-sans text-2xs leading-none font-medium text-fg-3',
        className,
      )}
      {...props}
    />
  );
}
