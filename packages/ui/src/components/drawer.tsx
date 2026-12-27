// Source: shadcn/ui drawer (Base UI `drawer`, a right-hand sheet with a backdrop and swipe to dismiss).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (`.drawer`, final override).
import { Drawer as BaseDrawer } from '@base-ui/react/drawer';
import { X } from 'lucide-react';
import { useLayoutEffect, useRef, useState } from 'react';
import { Icon } from '../glyphs/icon';
import { cn, cnState } from '../lib/cn';
import { Button } from './button';

export function Drawer({ swipeDirection = 'right', ...props }: BaseDrawer.Root.Props) {
  return <BaseDrawer.Root swipeDirection={swipeDirection} {...props} />;
}

export function DrawerTrigger(props: BaseDrawer.Trigger.Props) {
  return <BaseDrawer.Trigger data-slot="drawer-trigger" {...props} />;
}

export function DrawerClose(props: BaseDrawer.Close.Props) {
  return <BaseDrawer.Close data-slot="drawer-close" {...props} />;
}

export interface DrawerContentProps extends BaseDrawer.Popup.Props {
  /** Where to portal to; default is `document.body`. Stories use it to lay out a narrow screen. */
  container?: HTMLElement | null | undefined;
}

/**
 * The backdrop (`--scrim`, `--z-scrim`) and the sheet (`--z-drawer`): 560 px at most, full width
 * below 600 px (a container query on the viewport element, which is the window in the app), with
 * safe-area insets.
 */
export function DrawerContent({ className, children, container, ...props }: DrawerContentProps) {
  return (
    <BaseDrawer.Portal {...(container ? { container } : {})}>
      <BaseDrawer.Backdrop
        data-slot="drawer-backdrop"
        className="fixed inset-0 z-(--z-scrim) bg-scrim transition-opacity duration-(--dur) data-ending-style:opacity-0 data-starting-style:opacity-0"
      />
      <BaseDrawer.Viewport
        data-slot="drawer-viewport"
        className="@container fixed inset-0 z-(--z-drawer) flex items-stretch justify-end"
      >
        <BaseDrawer.Popup
          data-slot="drawer-content"
          className={cnState(
            'flex h-full w-full flex-col border-l border-line bg-bg pt-[env(safe-area-inset-top,0px)] pr-[env(safe-area-inset-right,0px)] pb-[env(safe-area-inset-bottom,0px)] text-fg shadow-md outline-none transition-[translate,opacity] duration-(--dur) [transform:translateX(var(--drawer-swipe-movement-x))] data-ending-style:translate-x-6 data-ending-style:opacity-0 data-starting-style:translate-x-6 data-starting-style:opacity-0 data-swiping:duration-0 @min-[600px]:w-[560px]',
            className,
          )}
          {...props}
        >
          {children}
        </BaseDrawer.Popup>
      </BaseDrawer.Viewport>
    </BaseDrawer.Portal>
  );
}

/** Title row with the Close button at the end. */
export function DrawerHeader({ className, children, ...props }: React.ComponentProps<'div'>) {
  return (
    <div
      data-slot="drawer-header"
      className={cn('flex items-start gap-2 border-b border-line px-4 py-3', className)}
      {...props}
    >
      <div className="flex min-w-0 flex-1 flex-col gap-1">{children}</div>
      <BaseDrawer.Close render={<Button variant="ghost" size="icon-sm" aria-label="Close" />}>
        <Icon icon={X} />
      </BaseDrawer.Close>
    </div>
  );
}

export function DrawerTitle({ className, ...props }: BaseDrawer.Title.Props) {
  return (
    <BaseDrawer.Title
      data-slot="drawer-title"
      className={cnState('text-xl font-semibold', className)}
      {...props}
    />
  );
}

export function DrawerDescription({ className, ...props }: BaseDrawer.Description.Props) {
  return (
    <BaseDrawer.Description
      data-slot="drawer-description"
      className={cnState('text-md text-fg-2', className)}
      {...props}
    />
  );
}

/**
 * The scrollable body. It is a tab stop only while it overflows (so a keyboard user can scroll it;
 * axe: scrollable-region-focusable), re-checked when it or its content changes size.
 */
export function DrawerBody({ className, ref, ...props }: React.ComponentProps<'div'>) {
  const element = useRef<HTMLDivElement | null>(null);
  const [overflows, setOverflows] = useState(false);
  useLayoutEffect(() => {
    const el = element.current;
    if (el === null) return;
    const check = () => {
      setOverflows(el.scrollHeight > el.clientHeight);
    };
    check();
    const observer = new ResizeObserver(check);
    observer.observe(el);
    for (const child of el.children) observer.observe(child);
    return () => {
      observer.disconnect();
    };
  });
  return (
    <div
      data-slot="drawer-body"
      ref={(node) => {
        element.current = node;
        if (typeof ref === 'function') ref(node);
        else if (ref) ref.current = node;
      }}
      // Focusable only while scrollable.
      // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex
      tabIndex={overflows ? 0 : undefined}
      className={cn('flex flex-1 flex-col gap-5 overflow-y-auto px-5 pt-4.5 pb-7', className)}
      {...props}
    />
  );
}

export function DrawerFooter({ className, ...props }: React.ComponentProps<'div'>) {
  return (
    <div
      data-slot="drawer-footer"
      className={cn('flex justify-end gap-2 border-t border-line px-4 py-3', className)}
      {...props}
    />
  );
}
