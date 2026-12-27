import {
  Button,
  Checkbox,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Textarea,
} from '@wrapt/ui';
import { useId, useState } from 'react';

/**
 * Pause a loop (D7): a reason is required (1 to 500 characters, shown as the banner) and the person
 * may also cancel the run in progress (`cancel_running`).
 */
export default function PauseDialog({
  name,
  busy,
  disabledReason,
  onConfirm,
  onClose,
}: {
  name: string;
  busy: boolean;
  disabledReason?: string | null;
  onConfirm: (reason: string, cancelRunning: boolean) => void;
  onClose: () => void;
}) {
  const field = useId();
  const cancelId = useId();
  const [reason, setReason] = useState('');
  const [cancel, setCancel] = useState(false);
  const trimmed = reason.trim();
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Pause this loop</DialogTitle>
          <DialogDescription>
            {name} will not start new runs until someone resumes it. The reason is shown to everyone
            who opens the loop.
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="flex flex-col gap-1.5">
            <label htmlFor={field} className="text-sm font-medium text-fg-2">
              Reason
            </label>
            <Textarea
              id={field}
              rows={3}
              maxLength={500}
              value={reason}
              onChange={(event) => {
                setReason(event.target.value);
              }}
              placeholder="Why is it paused?"
            />
          </div>
          <div className="flex items-center gap-2 text-md">
            <Checkbox id={cancelId} checked={cancel} onCheckedChange={setCancel} />
            <label htmlFor={cancelId}>Also cancel the run in progress</label>
          </div>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button
            variant="primary"
            disabled={trimmed === '' || busy || Boolean(disabledReason)}
            title={disabledReason ?? undefined}
            onClick={() => {
              onConfirm(trimmed, cancel);
            }}
          >
            Pause loop
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
