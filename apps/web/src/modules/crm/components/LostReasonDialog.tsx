import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useId, useState } from 'react';
import { useShortcutScope } from '@/shell/sdk';

/** What closing does with the deal's open next-action task (ADR-0086). */
export type NextActionsChoice = 'complete' | 'keep';

export interface LostReasonDialogProps {
  open: boolean;
  /** The company's name, for the title. */
  company: string;
  /** The pipeline's lost reasons, offered as one-click answers. */
  reasons?: readonly string[];
  /** `null` marks the deal lost without a reason (CRM-FR-05: never required). */
  onSubmit?: (reason: string | null, next?: NextActionsChoice) => void;
  /** The deal has an open next action: ask whether to complete or keep it (ADR-0086). */
  hasNextAction?: boolean;
  /** Closing the dialog without answering cancels the move. */
  onOpenChange?: (open: boolean) => void;
}

/**
 * The prompt a drop on Lost opens (CRM-FR-05): pick one of the pipeline's reasons or write one;
 * "Skip" and an empty answer mark the deal lost with no reason. Cancel (or Esc) leaves it open.
 */
export function LostReasonDialog({
  open,
  company,
  reasons = [],
  onSubmit,
  hasNextAction = false,
  onOpenChange,
}: LostReasonDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange ?? (() => undefined)}>
      <DialogContent>
        {open && (
          <ReasonForm
            company={company}
            reasons={reasons}
            hasNextAction={hasNextAction}
            onSubmit={(reason, next) => onSubmit?.(reason, next)}
            onCancel={() => onOpenChange?.(false)}
          />
        )}
      </DialogContent>
    </Dialog>
  );
}

function ReasonForm({
  company,
  reasons,
  hasNextAction,
  onSubmit,
  onCancel,
}: {
  company: string;
  reasons: readonly string[];
  hasNextAction: boolean;
  onSubmit: (reason: string | null, next?: NextActionsChoice) => void;
  onCancel: () => void;
}) {
  useShortcutScope('overlay:crm-lost');
  const [reason, setReason] = useState('');
  const [next, setNext] = useState<NextActionsChoice>('keep');
  const id = useId();
  const answer = reason.trim();
  const submit = (value: string | null) => {
    onSubmit(value, hasNextAction ? next : undefined);
  };
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        submit(answer === '' ? null : answer);
      }}
    >
      <DialogHeader>
        <DialogTitle>Why was {company} lost?</DialogTitle>
        <DialogDescription>
          Pick a reason or write your own. You can skip it and add one later.
        </DialogDescription>
      </DialogHeader>
      <DialogBody className="space-y-3">
        {reasons.length > 0 && (
          <div role="group" aria-label="Lost reasons" className="flex flex-wrap gap-1.5">
            {reasons.map((item) => (
              <Button
                key={item}
                type="button"
                size="sm"
                variant={answer === item ? 'primary' : 'default'}
                aria-pressed={answer === item}
                onClick={() => {
                  setReason(item);
                }}
              >
                {item}
              </Button>
            ))}
          </div>
        )}
        <div className="space-y-1.5">
          <label htmlFor={id} className="block text-sm font-medium text-fg-2">
            Reason
          </label>
          <Input
            id={id}
            value={reason}
            maxLength={200}
            placeholder="Optional"
            onChange={(event) => {
              setReason(event.target.value);
            }}
          />
        </div>
        {hasNextAction && <NextActionChoice value={next} onChange={setNext} />}
      </DialogBody>
      <DialogFooter>
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button
          type="button"
          onClick={() => {
            submit(null);
          }}
        >
          Skip
        </Button>
        <Button type="submit" variant="primary">
          Mark as lost
        </Button>
      </DialogFooter>
    </form>
  );
}

/** The open next-action task of a closing deal: complete it or keep it open. */
function NextActionChoice({
  value,
  onChange,
}: {
  value: NextActionsChoice;
  onChange: (next: NextActionsChoice) => void;
}) {
  return (
    <div role="group" aria-label="Next action task" className="space-y-1.5">
      <p className="text-sm font-medium text-fg-2">The open next-action task</p>
      <div className="flex gap-1.5">
        {(
          [
            ['complete', 'Complete'],
            ['keep', 'Keep open'],
          ] as const
        ).map(([choice, label]) => (
          <Button
            key={choice}
            type="button"
            size="sm"
            variant={value === choice ? 'primary' : 'default'}
            aria-pressed={value === choice}
            onClick={() => {
              onChange(choice);
            }}
          >
            {label}
          </Button>
        ))}
      </div>
    </div>
  );
}

export interface WonNextActionDialogProps {
  open: boolean;
  company: string;
  onSubmit?: (next: NextActionsChoice) => void;
  onOpenChange?: (open: boolean) => void;
}

/** Won with an open next action: a small confirm that asks to complete or keep the task. */
export function WonNextActionDialog({
  open,
  company,
  onSubmit,
  onOpenChange,
}: WonNextActionDialogProps) {
  useShortcutScope('overlay:crm-won', open);
  return (
    <Dialog open={open} onOpenChange={onOpenChange ?? (() => undefined)}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Mark {company} as won</DialogTitle>
          <DialogDescription>
            The deal has an open next-action task. Complete it, or keep it open?
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button
            type="button"
            variant="ghost"
            onClick={() => {
              onOpenChange?.(false);
            }}
          >
            Cancel
          </Button>
          <Button
            type="button"
            onClick={() => {
              onSubmit?.('keep');
            }}
          >
            Keep open
          </Button>
          <Button
            type="button"
            variant="primary"
            onClick={() => {
              onSubmit?.('complete');
            }}
          >
            Complete
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
