import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  Textarea,
} from '@wrapt/ui';
import { useId, type ReactNode } from 'react';
import { useShortcutScope } from '@/shell/keyboard/hooks';

export function DecisionDialog({
  title,
  description,
  onClose,
  children,
}: {
  title: string;
  description: string;
  onClose: () => void;
  children: ReactNode;
}) {
  useShortcutScope('overlay:review-decision');
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        {children}
      </DialogContent>
    </Dialog>
  );
}

export function NoteField({
  value,
  onChange,
  disabled = false,
}: {
  value: string;
  onChange: (value: string) => void;
  disabled?: boolean;
}) {
  const id = useId();
  const count = Array.from(value).length;
  return (
    <div className="space-y-1">
      <label htmlFor={id} className="text-sm font-medium">
        Note (optional)
      </label>
      <Textarea
        id={id}
        maxLength={2000}
        rows={3}
        value={value}
        disabled={disabled}
        aria-describedby={`${id}-count`}
        onChange={(event) => {
          onChange(event.target.value);
        }}
      />
      <p id={`${id}-count`} className="text-right text-sm text-fg-2 tabular-nums">
        {count} / 2,000
      </p>
    </div>
  );
}

export function DecisionValidation({ message }: { message: string | undefined }) {
  return message ? (
    <p role="alert" className="text-sm text-bad-ink">
      {message}
    </p>
  ) : null;
}
