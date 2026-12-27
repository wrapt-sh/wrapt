import { useLinkProps } from '@tanstack/react-router';
import type { ComponentProps, FocusEvent, MouseEvent, TouchEvent } from 'react';
import { cn } from '@wrapt/ui';

export interface ModelLinkProps extends Omit<ComponentProps<'a'>, 'href'> {
  /** A path of the app. */
  to: string;
  /** Whether this link is the current one, as decided by the navigation model. */
  current: boolean;
}

/**
 * A router link whose active state comes from the navigation model, not from the Link's own path
 * matching: TanStack's Link cannot know that Threads owns `/loops/*` while Loops is a tab, and it
 * forces `aria-current` on whatever it matches. So the link props (href, client-side navigation,
 * preloading) come from `useLinkProps` with its active styling switched off, and `aria-current`
 * and `data-status` are set here from `current` (plan 4.5).
 */
export function ModelLink({
  to,
  current,
  className,
  children,
  onClick,
  onMouseEnter,
  onMouseLeave,
  onFocus,
  onBlur,
  onTouchStart,
  ...rest
}: ModelLinkProps) {
  const linkProps = useLinkProps({ to, activeProps: {}, inactiveProps: {} } as never);
  // The caller's handler runs first; the router's client-side navigation stays unless it prevented.
  const handleClick = (event: MouseEvent<HTMLAnchorElement>) => {
    onClick?.(event);
    if (!event.defaultPrevented) linkProps.onClick?.(event);
  };
  // Hover, focus and touch drive the router's preloading, so the caller's handlers join them.
  const both =
    <E,>(own: ((event: E) => void) | undefined, router: unknown) =>
    (event: E) => {
      own?.(event);
      (router as ((event: E) => void) | undefined)?.(event);
    };
  const anchor = {
    ...linkProps,
    ...rest,
    onClick: handleClick,
    onMouseEnter: both<MouseEvent<HTMLAnchorElement>>(onMouseEnter, linkProps.onMouseEnter),
    onMouseLeave: both<MouseEvent<HTMLAnchorElement>>(onMouseLeave, linkProps.onMouseLeave),
    onFocus: both<FocusEvent<HTMLAnchorElement>>(onFocus, linkProps.onFocus),
    onBlur: both<FocusEvent<HTMLAnchorElement>>(onBlur, linkProps.onBlur),
    onTouchStart: both<TouchEvent<HTMLAnchorElement>>(onTouchStart, linkProps.onTouchStart),
  };
  return (
    <a
      {...anchor}
      className={cn(linkProps.className, className)}
      aria-current={current ? 'page' : undefined}
      data-status={current ? 'active' : undefined}
    >
      {children}
    </a>
  );
}
