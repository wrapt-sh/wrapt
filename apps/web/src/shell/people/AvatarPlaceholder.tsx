import { cn, type AvatarProps } from '@wrapt/ui';

/** Neutral circles (or squares) keep the avatar's footprint while its name is loading or unavailable. */
export function AvatarPlaceholder({
  size = 'sm',
  shape = 'circle',
  className,
  unknown = false,
  title,
}: Pick<AvatarProps, 'size' | 'shape' | 'className' | 'title'> & { unknown?: boolean }) {
  return (
    <span
      data-person-avatar={unknown ? 'unknown' : 'loading'}
      aria-hidden="true"
      title={unknown ? 'Unknown person' : title}
      className={cn(
        'inline-grid flex-none place-items-center bg-sunken font-semibold tracking-[.02em]',
        shape === 'square' ? 'rounded-xs' : 'rounded-full',
        size === 'sm' ? 'size-5 text-[8.5px]' : 'size-[26px] text-[10px]',
        unknown && 'text-fg-2 shadow-[inset_0_0_0_1px_var(--line-2)]',
        className,
      )}
    >
      {unknown ? '?' : null}
    </span>
  );
}
