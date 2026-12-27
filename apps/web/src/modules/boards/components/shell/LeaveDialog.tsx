import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useRef } from 'react';

/** The question of the leave guard; mounted only while it is asked. */
export default function LeaveDialog({
  onLeave,
  onStay,
}: {
  onLeave: () => void;
  onStay: () => void;
}) {
  const stay = useRef<HTMLButtonElement>(null);
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onStay();
      }}
    >
      <DialogContent initialFocus={stay}>
        <DialogHeader>
          <DialogTitle>Changes on this board are not saved yet</DialogTitle>
          <DialogDescription>Your unsaved changes will be lost if you leave now.</DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button variant="ghost" onClick={onLeave}>
            Leave anyway
          </Button>
          <Button ref={stay} onClick={onStay}>
            Stay
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
