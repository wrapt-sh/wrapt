import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { Suspense, useId, useState, type SyntheticEvent } from 'react';
import { PeoplePicker, PersonName, notify } from '@/shell/sdk';
import { errorDetail, problemReason } from '../errors';
import { useThreadActions } from '../hooks/use-thread-actions';
import type { Thread } from '../types';

export type LifecycleDialogKind = 'finish' | 'stop' | 'handover';

const RESULT_MAX = 2000;

function Shell({
  title,
  description,
  onClose,
  onSubmit,
  children,
  footer,
}: {
  title: string;
  description?: string;
  onClose: () => void;
  onSubmit: (event: SyntheticEvent) => void;
  children?: React.ReactNode;
  footer: React.ReactNode;
}) {
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <form onSubmit={onSubmit} className="flex flex-col">
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            {description ? <DialogDescription>{description}</DialogDescription> : null}
          </DialogHeader>
          <div className="flex flex-col gap-3 px-5 py-3">{children}</div>
          <DialogFooter>
            <Button type="button" onClick={onClose}>
              Cancel
            </Button>
            {footer}
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

/**
 * Finish asks for a result line. A `409 uncommitted_changes` turns the dialog into the warning,
 * and the same button then retries with `force` (D10).
 */
function FinishDialog({ thread, onClose }: { thread: Thread; onClose: () => void }) {
  const actions = useThreadActions(thread);
  const resultId = useId();
  const [result, setResult] = useState('');
  const [warn, setWarn] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    actions
      .finish(result.trim(), warn)
      .then(onClose, (failure: unknown) => {
        if (problemReason(failure) === 'uncommitted_changes') setWarn(true);
        else setError(errorDetail(failure, 'Could not finish the thread.'));
      })
      .finally(() => {
        setBusy(false);
      });
  };
  return (
    <Shell
      title="Finish thread"
      description="The VM is released. A finished thread cannot be continued."
      onClose={onClose}
      onSubmit={submit}
      footer={
        <Button
          type="submit"
          variant="primary"
          disabled={busy || actions.writeState.disabled || result.length > RESULT_MAX}
        >
          {warn ? 'Finish anyway' : 'Finish'}
        </Button>
      }
    >
      {warn ? (
        <p role="alert" className="text-md text-bad-ink">
          This thread has uncommitted changes. Finish anyway?
        </p>
      ) : null}
      <div className="flex flex-col gap-1">
        <label htmlFor={resultId} className="text-sm font-medium">
          Result
        </label>
        <Input
          id={resultId}
          value={result}
          autoComplete="off"
          placeholder="For example: PR merged to staging"
          onChange={(event) => {
            setResult(event.target.value);
          }}
        />
      </div>
      {error ? (
        <p role="alert" className="text-sm text-bad-ink">
          {error}
        </p>
      ) : null}
    </Shell>
  );
}

function StopDialog({ thread, onClose }: { thread: Thread; onClose: () => void }) {
  const actions = useThreadActions(thread);
  const [busy, setBusy] = useState(false);
  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    setBusy(true);
    actions
      .stop()
      .then(onClose, () => {
        // The failure was reported; keep the dialog so the person can try again or cancel.
      })
      .finally(() => {
        setBusy(false);
      });
  };
  return (
    <Shell
      title="Stop this thread?"
      description="The agent stops now and the machine is suspended. You can resume the thread later."
      onClose={onClose}
      onSubmit={submit}
      footer={
        <Button type="submit" variant="primary" disabled={busy || actions.writeState.disabled}>
          Stop thread
        </Button>
      }
    />
  );
}

function HandoverDialog({ thread, onClose }: { thread: Thread; onClose: () => void }) {
  const actions = useThreadActions(thread);
  const [to, setTo] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    if (to === null) return;
    setBusy(true);
    setError(null);
    actions
      .handover(to)
      .then(
        () => {
          onClose();
          notify({ title: 'Handover requested', description: 'They are asked to accept it.' });
        },
        (failure: unknown) => {
          setError(errorDetail(failure, 'Could not hand the thread over.'));
        },
      )
      .finally(() => {
        setBusy(false);
      });
  };
  return (
    <Shell
      title="Hand over this thread"
      description="The new owner is asked to accept. Until they do, you stay the owner."
      onClose={onClose}
      onSubmit={submit}
      footer={
        <Button
          type="submit"
          variant="primary"
          disabled={to === null || busy || actions.writeState.disabled}
        >
          Hand over
        </Button>
      }
    >
      <div className="flex flex-col gap-1">
        <span className="text-sm font-medium">New owner</span>
        <Suspense fallback={<span className="text-sm text-fg-3">Loading people…</span>}>
          <PeoplePicker
            label="New owner"
            placeholder="Choose a person"
            value={to}
            onChange={(id) => {
              setTo(id === thread.owner_id ? null : id);
            }}
          />
        </Suspense>
        {to ? (
          <span className="text-sm text-fg-2">
            <PersonName userId={to} /> gets the thread when they accept.
          </span>
        ) : null}
      </div>
      {error ? (
        <p role="alert" className="text-sm text-bad-ink">
          {error}
        </p>
      ) : null}
    </Shell>
  );
}

/** One of the lifecycle dialogs; the menu loads this chunk on first use. */
export default function LifecycleDialog({
  kind,
  thread,
  onClose,
}: {
  kind: LifecycleDialogKind;
  thread: Thread;
  onClose: () => void;
}) {
  switch (kind) {
    case 'finish':
      return <FinishDialog thread={thread} onClose={onClose} />;
    case 'stop':
      return <StopDialog thread={thread} onClose={onClose} />;
    case 'handover':
      return <HandoverDialog thread={thread} onClose={onClose} />;
  }
}
