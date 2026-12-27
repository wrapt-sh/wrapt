import {
  Button,
  DialogBody,
  DialogFooter,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@wrapt/ui';
import { useState } from 'react';
import { WriteGate, WriteNote } from '@/shell/states/WriteGate';
import type { RejectBody, RejectReason } from './api';
import { DecisionDialog, DecisionValidation, NoteField } from './DecisionDialog';
import { rejectReasonLabels } from './labels';

const reasons = Object.entries(rejectReasonLabels).map(([value, label]) => ({ value, label }));
export function RejectDialog({
  pending,
  error,
  onClose,
  onSubmit,
}: {
  pending: boolean;
  error: string | undefined;
  onClose: () => void;
  onSubmit: (body: RejectBody) => void;
}) {
  const [reason, setReason] = useState<RejectReason | null>(null);
  const [note, setNote] = useState('');
  return (
    <DecisionDialog
      title="Reject proposal"
      description="Choose a reason to send back to the proposer."
      onClose={onClose}
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (reason && Array.from(note).length <= 2000)
            onSubmit({ reason_code: reason, ...(note ? { note } : {}) });
        }}
      >
        <DialogBody>
          <div className="space-y-1">
            <span className="text-sm font-medium">Reason (required)</span>
            <Select
              items={reasons}
              value={reason}
              onValueChange={(value) => {
                setReason(value);
              }}
              disabled={pending}
            >
              <SelectTrigger aria-label="Reason" className="w-full">
                <SelectValue placeholder="Select a reason" />
              </SelectTrigger>
              <SelectContent>
                {reasons.map(({ value, label }) => (
                  <SelectItem key={value} value={value}>
                    {label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <NoteField value={note} onChange={setNote} disabled={pending} />
          <DecisionValidation message={error} />
          <WriteNote />
        </DialogBody>
        <DialogFooter>
          <Button onClick={onClose}>Cancel</Button>
          <WriteGate>
            {(blocked) => (
              <Button
                type="submit"
                variant="primary"
                disabled={blocked || pending || !reason || Array.from(note).length > 2000}
              >
                Reject
              </Button>
            )}
          </WriteGate>
        </DialogFooter>
      </form>
    </DecisionDialog>
  );
}
