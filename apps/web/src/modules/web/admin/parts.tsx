import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  cn,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Copy } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { notify } from '@/shell/sdk';
import { problemOf, STALE_MESSAGE, type WriteProblem } from '../errors';

/** A mockup `.panel` of an Admin section (`poolBody`): a heading line with a faint note. */
export function AdminPanel({
  title,
  note,
  actions,
  children,
}: {
  title: string;
  note?: ReactNode;
  actions?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section aria-label={title} className="min-w-0 rounded-lg border border-line bg-surface">
      <div className="flex flex-wrap items-center gap-2 px-3.5 pt-3 pb-2.5">
        <h2 className="text-base font-semibold">{title}</h2>
        <span className="flex-1" />
        {note ? <span className="text-sm text-fg-3">{note}</span> : null}
        {actions}
      </div>
      <div className="px-3.5 pb-3.5">{children}</div>
    </section>
  );
}

/** The mockup's `.settings-rows > .set-row`: a label with a faint hint, then the control. */
export function SetRow({
  label,
  hint,
  htmlFor,
  children,
  className,
}: {
  label: string;
  hint?: string;
  htmlFor?: string;
  children: ReactNode;
  className?: string;
}) {
  return (
    <div
      className={cn(
        'flex flex-wrap items-center justify-between gap-x-4 gap-y-1.5 border-t border-line py-2.5 first:border-t-0',
        className,
      )}
    >
      <div className="min-w-0">
        <label htmlFor={htmlFor} className="text-md">
          {label}
        </label>
        {hint ? <div className="text-sm text-fg-3">{hint}</div> : null}
      </div>
      <div className="min-w-0">{children}</div>
    </div>
  );
}

/** A write and what went wrong with it, as the dialogs and forms show it. */
export function useWrite<A, T>(
  fn: (arg: A) => Promise<T>,
  onDone?: (result: T, arg: A) => void,
  /** A `412`: the item changed under the form; the section shows the reload notice. */
  onStale?: () => void,
) {
  const [problem, setProblem] = useState<WriteProblem>();
  const mutation = useMutation({
    mutationFn: fn,
    retry: false,
    onSuccess: (result, arg) => {
      setProblem(undefined);
      onDone?.(result, arg);
    },
    onError: (error) => {
      const next = problemOf(error);
      setProblem(next);
      if (next.stale) onStale?.();
    },
  });
  return {
    problem,
    busy: mutation.isPending,
    run: (arg: A): void => {
      setProblem(undefined);
      mutation.mutate(arg);
    },
    clear: (): void => {
      setProblem(undefined);
    },
  };
}

/** The errors no field shows. The `412` has its own notice (`StaleNotice`) at the top of the section. */
export function Problems({ problem }: { problem: WriteProblem | undefined }) {
  if (!problem) return null;
  return (
    <>
      {problem.other.map((text) => (
        <p key={text} role="alert" className="text-sm text-bad-ink">
          {text}
        </p>
      ))}
    </>
  );
}

/** `412`: someone changed the item; the forms below already show the latest version. */
export function StaleNotice({ onReload }: { onReload: () => void }) {
  return (
    <p
      role="alert"
      className="flex flex-wrap items-center gap-2 rounded-sm bg-sunken px-2.5 py-1.5 text-sm"
    >
      <span>{STALE_MESSAGE}</span>
      <Button type="button" size="sm" onClick={onReload}>
        Reload
      </Button>
    </p>
  );
}

export function CopyButton({ text, label }: { text: string; label: string }) {
  return (
    <Button
      type="button"
      size="sm"
      aria-label={label}
      onClick={() => {
        void navigator.clipboard.writeText(text).then(() => {
          notify({ title: 'Copied' });
        });
      }}
    >
      <Icon icon={Copy} size={14} />
      Copy
    </Button>
  );
}

/** Asks before something that cannot be undone or that changes what the tracker must send. */
export function ConfirmDialog({
  open,
  title,
  description,
  confirm,
  busy,
  problem,
  onConfirm,
  onClose,
}: {
  open: boolean;
  title: string;
  description: string;
  confirm: string;
  busy: boolean;
  problem: WriteProblem | undefined;
  onConfirm: () => void;
  onClose: () => void;
}) {
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle className="text-[16px]">{title}</DialogTitle>
          <DialogDescription className="text-sm text-fg-3">{description}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <Problems problem={problem} />
        </DialogBody>
        <DialogFooter>
          <Button type="button" onClick={onClose}>
            Cancel
          </Button>
          <Button type="button" variant="primary" disabled={busy} onClick={onConfirm}>
            {confirm}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** A write key's secret, shown once (it cannot be fetched again). */
export function SecretBox({ secret, label }: { secret: string; label: string }) {
  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-center gap-2">
        <code
          aria-label={`${label} secret`}
          className="min-w-0 flex-1 rounded-sm bg-sunken px-2.5 py-2 font-mono text-[12px] break-all"
        >
          {secret}
        </code>
        <CopyButton text={secret} label={`Copy ${label} secret`} />
      </div>
      <p className="text-sm text-fg-3">This secret cannot be shown again. Copy it now.</p>
    </div>
  );
}
