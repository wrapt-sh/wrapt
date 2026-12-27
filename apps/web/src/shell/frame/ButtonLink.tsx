import { Button, type ButtonProps } from '@wrapt/ui';
import { Link, type LinkProps } from '@tanstack/react-router';

export type ButtonLinkProps = Omit<ButtonProps, 'render' | 'nativeButton'> &
  Pick<LinkProps, 'to' | 'params' | 'search' | 'hash' | 'replace' | 'preload'>;

/**
 * A `@wrapt/ui` Button rendered as a router Link (`nativeButton={false}`): it keeps its role
 * (a link stays a link) and looks like a button. When `disabled`, the Link gets `disabled` too,
 * so the computed `href` is dropped: middle-click, the context menu and dragging cannot open the
 * target (the ADR-0022 follow-up). The Button makes it inert: out of the tab order, `aria-disabled`,
 * and no click or key reaches a handler.
 */
export function ButtonLink({
  to,
  params,
  search,
  hash,
  replace,
  preload,
  disabled,
  ...buttonProps
}: ButtonLinkProps) {
  const linkOptions = { to, params, search, hash, replace, preload, disabled } as LinkProps;
  return (
    <Button
      {...buttonProps}
      {...(disabled === undefined ? {} : { disabled })}
      nativeButton={false}
      render={<Link {...linkOptions} />}
    />
  );
}
