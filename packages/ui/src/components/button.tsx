// Source: shadcn/ui button (Base UI flavour).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (`.btn`, final override).
import { Button as BaseButton } from '@base-ui/react/button';
import { useRender } from '@base-ui/react/use-render';
import { cloneElement, isValidElement, useCallback, useState } from 'react';
import { cva, type VariantProps } from 'class-variance-authority';
import { cn, cnState } from '../lib/cn';

export const buttonVariants = cva(
  'inline-flex shrink-0 items-center justify-center gap-1.5 border text-md font-medium whitespace-nowrap transition-colors duration-(--dur-fast) select-none disabled:cursor-default disabled:opacity-50 data-disabled:cursor-default data-disabled:opacity-50',
  {
    variants: {
      variant: {
        default: 'border-line-2 bg-surface text-fg hover:bg-hover',
        primary:
          'border-primary bg-primary text-on-primary hover:border-primary-hover hover:bg-primary-hover',
        ghost: 'border-transparent bg-transparent text-fg-2 hover:bg-hover hover:text-fg',
      },
      size: {
        default: 'h-control rounded-[7px] px-2.5 max-md:h-11',
        sm: 'h-control-sm rounded-sm px-2 text-sm max-md:h-11',
        icon: 'size-control rounded-[7px] px-0 max-md:size-11',
        'icon-sm': 'size-control-sm rounded-sm px-0 max-md:size-11',
      },
    },
    defaultVariants: { variant: 'default', size: 'default' },
  },
);

export type ButtonProps = BaseButton.Props & VariantProps<typeof buttonVariants>;

/**
 * A button. For a link, pass `render={<a href=... />}` (or a router Link) together with
 * `nativeButton={false}`: the element keeps its own role (a link stays a link) and gets the same
 * look. The default border is `--line-2` because the label identifies the button (plan 4.5).
 */
export function Button({
  className,
  variant = 'default',
  size = 'default',
  render,
  nativeButton,
  ...props
}: ButtonProps) {
  const common = {
    'data-slot': 'button',
    'data-variant': variant,
    'data-size': size,
    className: cnState(buttonVariants({ variant, size }), className),
  };
  if (render !== undefined && nativeButton === false) {
    // The element is not a Base UI part, so a state callback is resolved here (its state is `{ disabled }`).
    const state = { disabled: props.disabled === true };
    const resolved = typeof className === 'function' ? className(state) : className;
    const { style, ...rest } = props;
    const resolvedStyle = typeof style === 'function' ? style(state) : style;
    return (
      <ButtonAsElement
        render={render as ButtonRender}
        {...common}
        {...rest}
        {...(resolvedStyle === undefined ? {} : { style: resolvedStyle })}
        className={cn(buttonVariants({ variant, size }), resolved)}
      />
    );
  }
  return (
    <BaseButton
      {...common}
      {...props}
      {...(render === undefined ? {} : { render })}
      {...(nativeButton === undefined ? {} : { nativeButton })}
    />
  );
}

type ButtonRender = NonNullable<Parameters<typeof useRender>[0]['render']>;

/**
 * Applies the button look to a non-button element without giving it `role="button"`. Base UI's own
 * disabled handling does not apply here, so a disabled link-button is made inert by hand, AFTER the
 * render element's own props are merged: out of the tab order, `aria-disabled`, and every click or
 * keyboard activation is stopped before any handler (the caller's or the render element's) runs.
 * The `href` is dropped too, so middle-click, the context menu and dragging cannot navigate.
 */
function ButtonAsElement({
  render,
  disabled,
  ...props
}: { render: ButtonRender } & Record<string, unknown>) {
  const inert = disabled === true;
  // `role="link"` is only right on an anchor (an `<a>` without `href` has no link role of its own).
  // Which DOM element a router Link component renders is only known after mount, so ask the node.
  const [isAnchor, setIsAnchor] = useState(false);
  const ref = useCallback((node: HTMLElement | null) => {
    if (node) setIsAnchor(node.tagName === 'A');
  }, []);
  // A component (a router Link) can compute its own `href` from other props, so a cloned
  // `href: undefined` is not enough: it also gets `disabled`, which routers honour by dropping it.
  const isComponent = isValidElement(render) && typeof render.type !== 'string';
  // A render callback returns its element only when called, so wrap it: a component it returns
  // gets `disabled` the same way the element form does.
  const renderWithDisabled: ButtonRender =
    inert && typeof render === 'function'
      ? (renderProps, state) => {
          const produced = render(renderProps, state);
          return isValidElement(produced) && typeof produced.type !== 'string'
            ? cloneElement(produced, { disabled: true } as Record<string, unknown>)
            : produced;
        }
      : render;
  const element = useRender({
    render: renderWithDisabled,
    props: inert
      ? { ...props, 'data-disabled': '', ...(isComponent ? { disabled: true } : {}) }
      : props,
    ref,
    defaultTagName: 'a',
  });
  if (!inert) return element;
  const stop = (event: React.SyntheticEvent) => {
    event.preventDefault();
    event.stopPropagation();
  };
  const stopKey = (event: React.KeyboardEvent) => {
    if (event.key === 'Enter' || event.key === ' ') stop(event);
  };
  return cloneElement(element, {
    tabIndex: -1,
    ...(isAnchor ? { role: 'link' } : {}),
    // No href: middle-click, the context menu and dragging cannot open the target.
    href: undefined,
    'aria-disabled': 'true',
    onClick: stop,
    onClickCapture: stop,
    onKeyDown: stopKey,
    onKeyDownCapture: stopKey,
    onKeyUp: stopKey,
    onKeyUpCapture: stopKey,
  } as Record<string, unknown>);
}
