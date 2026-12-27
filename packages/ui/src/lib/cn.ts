import { clsx, type ClassValue } from 'clsx';
import { extendTailwindMerge } from 'tailwind-merge';

/**
 * tailwind-merge, told about our token-backed theme names (theme.gen.css) so it classifies them
 * correctly. Without this, `text-2xs` would read as a colour, `shadow-btn` as a shadow colour and
 * `h-control` as no known utility, and conflicts would not resolve.
 *
 * Keep in step with the mappings in scripts/gen-theme.ts: `--fs-*` (text), `--shadow-btn`,
 * `--spacing-control/-control-sm/-row/-bar`, and `--tracking-*`. Colours (bg-surface, text-fg-3,
 * border-line-control) and radii (rounded-xs/sm/md/lg) need no entry: tailwind-merge treats any
 * other value as a colour and knows the t-shirt radii.
 */
const twMerge = extendTailwindMerge({
  extend: {
    theme: {
      text: ['2xs', 'xs', 'sm', 'md', 'base', 'lg', 'xl', '2xl'],
      shadow: ['btn'],
      spacing: ['control', 'control-sm', 'row', 'bar'],
      tracking: ['body', 'heading', 'eyebrow'],
    },
  },
});

/** Joins class names (clsx) and resolves Tailwind conflicts, the last one winning. */
export function cn(...inputs: ClassValue[]): string {
  return twMerge(clsx(inputs));
}

/**
 * `cn` for a Base UI part, whose `className` is a string or a function of the part's state:
 * a string is merged as usual; a function is called with the state and its result is merged.
 */
export function cnState<State>(
  base: ClassValue,
  className: string | ((state: State) => string | undefined) | undefined,
): string | ((state: State) => string) {
  if (typeof className === 'function') {
    return (state: State) => cn(base, className(state));
  }
  return cn(base, className);
}
