import type { LucideIcon, LucideProps } from 'lucide-react';

export interface IconProps extends Omit<LucideProps, 'ref' | 'size' | 'strokeWidth'> {
  /** The Lucide icon component, for example `Search` from `lucide-react`. */
  icon: LucideIcon;
  /** The accessible name. Without it the icon is decorative (`aria-hidden`). */
  label?: string;
  size?: number;
}

/** A Lucide icon at the design system's 16 px and stroke 1.7. */
export function Icon({ icon: Glyph, label, size = 16, ...props }: IconProps) {
  return label ? (
    <Glyph
      data-slot="icon"
      role="img"
      aria-label={label}
      aria-hidden={undefined}
      size={size}
      strokeWidth={1.7}
      {...props}
    />
  ) : (
    <Glyph data-slot="icon" aria-hidden="true" size={size} strokeWidth={1.7} {...props} />
  );
}
