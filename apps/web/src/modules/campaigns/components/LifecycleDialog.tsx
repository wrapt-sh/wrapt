import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  cn,
} from '@wrapt/ui';
import type { ReactNode } from 'react';

/**
 * The frame of the page's small dialogs (stop, pause, reopen): a form with the mockup's
 * `modal-h`, `modal-b` and `modal-f`, an inline error line and the submit button. The submit
 * button is red for a stop (`danger`).
 */
export function LifecycleDialog({
  open,
  onOpenChange,
  title,
  subtitle,
  submitLabel,
  danger = false,
  pending,
  error,
  onSubmit,
  children,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  subtitle?: string;
  submitLabel: string;
  danger?: boolean;
  pending: boolean;
  error: string | undefined;
  onSubmit: () => void;
  children: ReactNode;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-[520px]">
        <form
          onSubmit={(event) => {
            event.preventDefault();
            onSubmit();
          }}
        >
          <DialogHeader>
            <DialogTitle className="text-[16px]">{title}</DialogTitle>
            {subtitle ? (
              <DialogDescription className="text-sm text-fg-3">{subtitle}</DialogDescription>
            ) : null}
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            {children}
            {error ? (
              <p role="alert" className="text-[12.5px] text-bad-ink">
                {error}
              </p>
            ) : null}
          </DialogBody>
          <DialogFooter>
            <Button
              type="button"
              onClick={() => {
                onOpenChange(false);
              }}
            >
              Cancel
            </Button>
            <Button
              type="submit"
              variant="primary"
              disabled={pending}
              className={cn(
                danger &&
                  'border-bad-ink bg-bad-ink hover:border-bad-ink hover:bg-bad-ink hover:opacity-90',
              )}
            >
              {submitLabel}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
