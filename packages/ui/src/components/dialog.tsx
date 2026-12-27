// Source: shadcn/ui dialog (Base UI flavour).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (`.modal`, final override).
import { Dialog as BaseDialog } from '@base-ui/react/dialog';
import { X } from 'lucide-react';
import { Icon } from '../glyphs/icon';
import { cn, cnState } from '../lib/cn';
import { Button } from './button';

export function Dialog(props: BaseDialog.Root.Props) {
  return <BaseDialog.Root {...props} />;
}

export function DialogTrigger(props: BaseDialog.Trigger.Props) {
  return <BaseDialog.Trigger data-slot="dialog-trigger" {...props} />;
}

export function DialogClose(props: BaseDialog.Close.Props) {
  return <BaseDialog.Close data-slot="dialog-close" {...props} />;
}

export interface DialogContentProps extends BaseDialog.Popup.Props {
  /** Where to portal to; default is `document.body`. Stories use it to lay out a narrow screen. */
  container?: HTMLElement | null | undefined;
}

/**
 * The backdrop (`--scrim`, `--z-overlay`) and the popup (`--z-dialog`): centred, 560 px wide at
 * most, `--r-lg`, `shadow-md`, from 600 px up; full screen below 600 px (PRD-00 6.3), with
 * safe-area insets (a container query on the viewport element, which is the window in the app).
 * Focus is trapped inside; Esc closes; focus returns to the trigger.
 */
export function DialogContent({ className, children, container, ...props }: DialogContentProps) {
  return (
    <BaseDialog.Portal {...(container ? { container } : {})}>
      <BaseDialog.Backdrop
        data-slot="dialog-backdrop"
        className="fixed inset-0 z-(--z-overlay) bg-scrim transition-opacity duration-(--dur-fast) data-ending-style:opacity-0 data-starting-style:opacity-0"
      />
      <BaseDialog.Viewport
        data-slot="dialog-viewport"
        className="@container fixed inset-0 z-(--z-dialog) flex items-stretch justify-center"
      >
        <BaseDialog.Popup
          data-slot="dialog-content"
          className={cnState(
            'relative flex h-full w-full flex-col overflow-y-auto bg-surface pt-[env(safe-area-inset-top,0px)] pr-[env(safe-area-inset-right,0px)] pb-[env(safe-area-inset-bottom,0px)] pl-[env(safe-area-inset-left,0px)] text-fg outline-none transition-opacity duration-(--dur-fast) data-ending-style:opacity-0 data-starting-style:opacity-0 @min-[600px]:h-auto @min-[600px]:self-center @min-[600px]:max-h-[calc(100%-48px)] @min-[600px]:w-[min(560px,calc(100%-32px))] @min-[600px]:rounded-lg @min-[600px]:border @min-[600px]:border-line-2 @min-[600px]:p-0 @min-[600px]:shadow-md',
            className,
          )}
          {...props}
        >
          {children}
          <BaseDialog.Close
            render={<Button variant="ghost" size="icon-sm" aria-label="Close" />}
            className="absolute top-3 right-3 mt-[env(safe-area-inset-top,0px)] mr-[env(safe-area-inset-right,0px)] @min-[600px]:mt-0 @min-[600px]:mr-0"
          >
            <Icon icon={X} />
          </BaseDialog.Close>
        </BaseDialog.Popup>
      </BaseDialog.Viewport>
    </BaseDialog.Portal>
  );
}

export function DialogHeader({ className, ...props }: React.ComponentProps<'div'>) {
  return (
    <div
      data-slot="dialog-header"
      className={cn('flex flex-col gap-1 px-5 pt-4 pr-12', className)}
      {...props}
    />
  );
}

export function DialogTitle({ className, ...props }: BaseDialog.Title.Props) {
  return (
    <BaseDialog.Title
      data-slot="dialog-title"
      className={cnState('text-xl font-semibold', className)}
      {...props}
    />
  );
}

export function DialogDescription({ className, ...props }: BaseDialog.Description.Props) {
  return (
    <BaseDialog.Description
      data-slot="dialog-description"
      className={cnState('text-md text-fg-2', className)}
      {...props}
    />
  );
}

export function DialogBody({ className, ...props }: React.ComponentProps<'div'>) {
  return (
    <div
      data-slot="dialog-body"
      className={cn('flex flex-col gap-3.5 px-5 py-4', className)}
      {...props}
    />
  );
}

export function DialogFooter({ className, ...props }: React.ComponentProps<'div'>) {
  return (
    <div
      data-slot="dialog-footer"
      className={cn('flex justify-end gap-2 border-t border-line px-5 pt-3 pb-4', className)}
      {...props}
    />
  );
}
