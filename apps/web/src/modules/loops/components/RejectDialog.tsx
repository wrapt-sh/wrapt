import {
  Button,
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
import { REJECT_REASONS, type RejectReasonCode } from '../proposals';

/**
 * Rejects a change or discards a draft (D8, FR-36): the reason is one of the closed list and is
 * required; the note is optional.
 */
export default function RejectDialog({
  mode,
  busy,
  onConfirm,
  onClose,
}: {
  mode: 'reject' | 'discard';
  busy: boolean;
  onConfirm: (reason: RejectReasonCode, note: string) => void;
  onClose: () => void;
}) {
  const reasonId = useId();
  const noteId = useId();
  const [reason, setReason] = useState<RejectReasonCode | ''>('');
  const [note, setNote] = useState('');
  const label = mode === 'reject' ? 'Reject' : 'Discard';
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {mode === 'reject' ? 'Reject this change' : 'Discard this draft'}
          </DialogTitle>
          <DialogDescription>
            The reason tells the loop, and whoever tunes it, what to do differently.
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="flex flex-col gap-1.5">
            <label htmlFor={reasonId} className="text-sm font-medium text-fg-2">
              Reason
            </label>
            <select
              id={reasonId}
              value={reason}
              onChange={(event) => {
                setReason(event.target.value as RejectReasonCode | '');
              }}
              className="h-8 rounded-md border border-line-2 bg-surface px-2 text-md"
            >
              <option value="">Choose a reason</option>
              {REJECT_REASONS.map((r) => (
                <option key={r.value} value={r.value}>
                  {r.label}
                </option>
              ))}
            </select>
          </div>
          <div className="flex flex-col gap-1.5">
            <label htmlFor={noteId} className="text-sm font-medium text-fg-2">
              Note (optional)
            </label>
            <Textarea
              id={noteId}
              rows={3}
              maxLength={2000}
              value={note}
              onChange={(event) => {
                setNote(event.target.value);
              }}
            />
          </div>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button
            variant="primary"
            disabled={reason === '' || busy}
            onClick={() => {
              if (reason !== '') onConfirm(reason, note.trim());
            }}
          >
            {label}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
