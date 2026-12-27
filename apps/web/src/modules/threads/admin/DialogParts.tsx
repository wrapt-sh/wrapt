import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import type { ReactNode, SyntheticEvent } from 'react';

/** The form dialog of the Admin sections: a title, the fields, an error line, Cancel and a submit. */
export function Shell({
  title,
  description,
  onClose,
  onSubmit,
  children,
  submit,
  busy,
  error,
  cancel = 'Cancel',
  danger,
  back,
}: {
  title: string;
  description?: string;
  onClose: () => void;
  onSubmit: () => void;
  children: ReactNode;
  /** The submit button's label; `null` leaves it out (the dialog only informs). */
  submit: string | null;
  busy: boolean;
  error: string | null;
  /** The label of the button that closes without acting (mockup: "Close" when nothing can be done). */
  cancel?: string;
  /** A destructive submit (mockup `plg-danger-solid`). */
  danger?: boolean;
  /** A step that can go back: a ghost *Back* button first in the footer (mockup `crBack`). */
  back?: (() => void) | undefined;
}) {
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <form
          onSubmit={(event: SyntheticEvent) => {
            event.preventDefault();
            onSubmit();
          }}
          className="flex flex-col"
        >
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            {description ? <DialogDescription>{description}</DialogDescription> : null}
          </DialogHeader>
          <div className="flex flex-col gap-3 px-5 py-3">
            {children}
            {error ? (
              <p role="alert" className="text-md text-bad-ink">
                {error}
              </p>
            ) : null}
          </div>
          <DialogFooter>
            {back ? <BackButton onClick={back} /> : null}
            <Button type="button" onClick={onClose}>
              {cancel}
            </Button>
            {submit === null ? null : (
              <Button
                type="submit"
                variant="primary"
                disabled={busy}
                className={
                  danger
                    ? 'border-bad-ink bg-bad-ink text-on-primary hover:border-bad-ink hover:bg-bad-ink'
                    : ''
                }
              >
                {submit}
              </Button>
            )}
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

export function Field({
  label,
  error,
  hint,
  children,
  htmlFor,
}: {
  label: string;
  error?: string | undefined;
  hint?: string;
  children: ReactNode;
  htmlFor?: string;
}) {
  return (
    <div className="flex flex-col gap-1">
      <label htmlFor={htmlFor} className="text-sm font-medium">
        {label}
      </label>
      {children}
      {hint ? <span className="text-sm text-fg-3">{hint}</span> : null}
      {error ? <span className="text-sm text-bad-ink">{error}</span> : null}
    </div>
  );
}

/** The mockup's `.cr-back`: a ghost button that leads the footer and returns to the step before. */
export function BackButton({ onClick }: { onClick: () => void }) {
  return (
    <Button type="button" variant="ghost" className="mr-auto" onClick={onClick}>
      Back
    </Button>
  );
}
