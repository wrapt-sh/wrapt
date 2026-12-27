import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import type { SubmitEvent, ReactNode } from 'react';
import { useShortcutScope } from '@/shell/sdk';
import { ErrorLine } from './form';

/**
 * The frame of the A/B confirm modals (mockup `.modal`: header, body, footer with Cancel and one
 * primary action): a form, so Enter submits, with the write's error line above the buttons.
 */
export function AbDialog({
  title,
  description,
  scope,
  error,
  submitLabel,
  pending = false,
  closeOnly = false,
  onSubmit,
  onClose,
  children,
}: {
  title: string;
  description?: string | undefined;
  /** The shortcut scope that holds the list's keys while the modal is open. */
  scope: `overlay:${string}`;
  error?: string | undefined;
  submitLabel: string;
  pending?: boolean | undefined;
  /** After the write: the footer has only *Close*. */
  closeOnly?: boolean | undefined;
  onSubmit: () => void;
  onClose: () => void;
  children: ReactNode;
}) {
  useShortcutScope(scope);
  const submit = (event: SubmitEvent): void => {
    event.preventDefault();
    onSubmit();
  };
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <form onSubmit={submit} noValidate>
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            {description ? <DialogDescription>{description}</DialogDescription> : null}
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            {children}
            <ErrorLine message={error} />
          </DialogBody>
          <DialogFooter>
            {closeOnly ? (
              <Button type="button" variant="primary" onClick={onClose}>
                Close
              </Button>
            ) : (
              <>
                <Button type="button" onClick={onClose}>
                  Cancel
                </Button>
                <Button type="submit" variant="primary" disabled={pending}>
                  {submitLabel}
                </Button>
              </>
            )}
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
