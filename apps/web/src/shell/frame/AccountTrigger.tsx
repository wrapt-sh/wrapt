import { Avatar, Button, cn, initialsOf } from '@wrapt/ui';
import type { ComponentProps } from 'react';
import { usePhoneLayout } from './use-phone-layout';

/**
 * The trigger button: the same look and accessible name whether it is the eager placeholder or
 * the Base UI menu trigger, so swapping it in shifts nothing. The initials are the visible text
 * of the avatar, so the accessible name carries them too ("Account menu ML"): WCAG 2.5.3 label
 * in name, which lets voice control say "click ML".
 */
export function AccountTrigger({
  name,
  seed,
  className,
  ...props
}: { name: string; seed: string } & Omit<ComponentProps<typeof Button>, 'children'>) {
  // 44 px on a phone (OS3e), 34 px in the rail.
  const phone = usePhoneLayout();
  return (
    <Button
      variant="ghost"
      size="icon"
      aria-label={`Account menu ${initialsOf(name)}`}
      aria-haspopup="menu"
      aria-expanded={false}
      className={cn(phone ? 'size-11' : 'size-[34px]', 'flex-none rounded-md', className)}
      {...props}
    >
      <Avatar name={name} seed={seed} size="lg" title={name} />
    </Button>
  );
}
