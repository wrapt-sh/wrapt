import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { DESTRUCTIVE } from './ui';

/** "Cancel the move?" (mockup `mv-cancel`). */
export function CancelDialog({
  busy,
  onConfirm,
  onClose,
}: {
  busy: boolean;
  onConfirm: () => void;
  onClose: () => void;
}) {
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Cancel the move?</DialogTitle>
          <DialogDescription>
            Wrapt starts accepting changes again here, held jobs go out, and Loops resume. Suspended
            threads stay suspended until someone resumes them. The server&apos;s partial copy is
            deleted.
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button onClick={onClose}>Keep moving</Button>
          <Button className={DESTRUCTIVE} disabled={busy} onClick={onConfirm}>
            Cancel the move
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** "Switch to the new address?" (mockup `mv-switch`). */
export function SwitchDialog({
  origin,
  busy,
  error,
  onConfirm,
  onClose,
}: {
  origin: string;
  busy: boolean;
  error: string | null;
  onConfirm: () => void;
  onClose: () => void;
}) {
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Switch to the new address?</DialogTitle>
          <DialogDescription>
            After the switch this computer stops serving Wrapt and shows where it moved. Everyone
            signs in again at {origin}.
          </DialogDescription>
        </DialogHeader>
        {error === null ? null : (
          <p role="alert" className="m-0 px-4 text-md text-bad-ink">
            {error}
          </p>
        )}
        <DialogFooter>
          <Button onClick={onClose}>Not yet</Button>
          <Button variant="primary" disabled={busy} onClick={onConfirm}>
            Switch to the new address
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
