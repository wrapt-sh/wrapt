import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Drawer,
  DrawerBody,
  DrawerContent,
  DrawerHeader,
  DrawerTitle,
  Pill,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@wrapt/ui';
import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useId, useState, type ReactNode } from 'react';
import { notify } from '@/data/notify';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { useStepUp, isStepUpRequired } from '@/shell/auth/StepUp';
import { useShortcutScope } from '@/shell/keyboard/hooks';
import type { AdminSearch } from '@/shell/routes/search-params';
import { WriteNote } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import { formatDate } from '@/shell/settings/format';

export const hiddenError = "Hidden: the event's content is restricted";
export const metadataNote =
  'Arguments and error messages are not shown here; they can hold restricted content';
export const date = formatDate;
export type Action = ReturnType<typeof useSystemAction>;
export type SystemSearch = { search: AdminSearch; onChange: (patch: Partial<AdminSearch>) => void };

/** A fresh key belongs to the user action; retries reuse it and check the write guard again. */
export function useSystemAction(message: string, maintenanceExempt = false) {
  const client = useQueryClient();
  const write = useWriteState({ maintenanceExempt });
  const stepUp = useStepUp();
  const mutation = useMutation({
    mutationFn: guardedMutationFn(
      (v: { run: (key: string) => Promise<unknown>; key: string }) => v.run(v.key),
      { maintenanceExempt },
    ),
  });
  const perform = <R,>(run: (key: string) => Promise<R>, success?: (data: R) => void) => {
    mutation.mutate(
      { run, key: newIdempotencyKey() },
      {
        onSuccess: (data) => {
          success?.(data as R);
          stepUp.dismiss();
          notify({ title: message });
          void client.invalidateQueries({
            predicate: (query) =>
              query.queryKey.some(
                (part) => typeof part === 'string' && part.startsWith('admin-system'),
              ),
          });
        },
        onError: stepUp.handle,
      },
    );
  };
  return { ...mutation, perform, stepUp, disabled: write.disabled || mutation.isPending };
}

export function ActionFeedback({ action, verb }: { action: Action; verb: string }) {
  return (
    <>
      {action.stepUp.prompt}
      {action.isError && !isStepUpRequired(action.error) && (
        <p role="alert" className="text-sm text-bad-ink">
          {writeErrorMessage(action.error, verb)}
        </p>
      )}
    </>
  );
}

export function Panel({
  title,
  children,
  tools,
}: {
  title: string;
  children: ReactNode;
  tools?: ReactNode;
}) {
  return (
    <section
      aria-label={title}
      className="min-w-0 overflow-hidden rounded-md border border-line bg-surface"
    >
      <div className="flex flex-wrap items-center gap-3 border-b border-line px-3.5 py-2.5">
        <h3 className="grow text-md font-semibold">{title}</h3>
        {tools}
      </div>
      {children}
    </section>
  );
}
export function Table({
  label,
  columns,
  children,
}: {
  label: string;
  columns: string[];
  children: ReactNode;
}) {
  return (
    <div className="overflow-x-auto">
      <table className="w-full border-collapse text-left text-md">
        <caption className="sr-only">{label}</caption>
        <thead>
          <tr className="border-b border-line text-sm text-fg-3">
            {columns.map((c) => (
              <th key={c} scope="col" className="px-2.5 py-1.5 font-medium whitespace-nowrap">
                {c === '' ? <span className="sr-only">Actions</span> : c}
              </th>
            ))}
          </tr>
        </thead>
        <tbody className="[&_td]:px-2.5 [&_td]:py-2 [&_tr]:border-b [&_tr]:border-line [&_tr:last-child]:border-0 [&_tr:hover]:bg-hover">
          {children}
        </tbody>
      </table>
    </div>
  );
}
/** The mockup's clickable row, with the same Enter and nested-link behaviour as Audit. */
export function DataRow({ onOpen, children }: { onOpen: () => void; children: ReactNode }) {
  return (
    <tr
      tabIndex={0}
      className="cursor-pointer focus-visible:bg-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent"
      onClick={(event) => {
        if (!(event.target instanceof Element) || !event.target.closest('a,button,input')) onOpen();
      }}
      onKeyDown={(event) => {
        if (event.key === 'Enter' && event.target === event.currentTarget) {
          event.preventDefault();
          onOpen();
        }
      }}
    >
      {children}
    </tr>
  );
}

export function Status({ value }: { value: string }) {
  const label = value.replaceAll('_', ' ');
  return (
    <Pill
      variant={
        ['active', 'completed', 'resolved', 'running'].includes(value)
          ? 'ship'
          : ['blocked', 'discarded', 'failed'].includes(value)
            ? 'rec'
            : 'neutral'
      }
    >
      {label.charAt(0).toUpperCase() + label.slice(1)}
    </Pill>
  );
}
export function Facts({ items }: { items: [string, ReactNode][] }) {
  return (
    <dl className="grid grid-cols-[130px_minmax(0,1fr)] items-start gap-x-3.5 gap-y-2 text-md">
      {items.map(([label, value]) => (
        <div key={label} className="contents">
          <dt className="text-fg-3">{label}</dt>
          <dd className="min-w-0 break-words">{value ?? '—'}</dd>
        </div>
      ))}
    </dl>
  );
}
export function JsonBlock({ value }: { value: unknown }) {
  return (
    <pre className="max-w-full overflow-x-auto rounded-md border border-line bg-bg px-3 py-2.5 font-mono text-sm leading-relaxed whitespace-pre-wrap break-words">
      {JSON.stringify(value, null, 2)}
    </pre>
  );
}
export function TechnicalId({ value, label }: { value: string | null; label: string }) {
  const [feedback, setFeedback] = useState('');
  if (!value) return <>—</>;
  return (
    <span className="inline-flex items-center gap-1">
      <span className="font-mono text-sm" title={value}>
        {value.slice(0, 8)}…{value.slice(-4)}
      </span>
      <Button
        size="sm"
        variant="ghost"
        aria-label={`Copy ${label}`}
        onClick={() => {
          void navigator.clipboard.writeText(value).then(
            () => {
              setFeedback('Copied');
            },
            () => {
              setFeedback('Could not copy');
            },
          );
        }}
      >
        Copy
      </Button>
      {feedback && <span role="status">{feedback}</span>}
    </span>
  );
}
export function Choice({
  label,
  value,
  items,
  onChange,
  disabled = false,
}: {
  label: string;
  value: string;
  items: { value: string; label: string }[];
  onChange: (value: string) => void;
  disabled?: boolean;
}) {
  return (
    <Select
      items={items}
      value={value}
      disabled={disabled}
      onValueChange={(next) => {
        if (next !== null) onChange(next);
      }}
    >
      <SelectTrigger aria-label={label} className="w-auto min-w-28">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {items.map((item) => (
          <SelectItem key={item.value} value={item.value}>
            {item.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}
export function Field({ label, children }: { label: string; children: (id: string) => ReactNode }) {
  const id = useId();
  return (
    <div className="flex flex-col gap-1.5">
      <label htmlFor={id} className="text-sm font-medium text-fg-2">
        {label}
      </label>
      {children(id)}
    </div>
  );
}
export function SystemDrawer({
  title,
  onClose,
  children,
  maintenanceExempt = false,
}: {
  title: string;
  onClose: () => void;
  children: ReactNode;
  maintenanceExempt?: boolean;
}) {
  const [invoker] = useState(() =>
    document.activeElement instanceof HTMLElement ? document.activeElement : null,
  );
  useShortcutScope('overlay:admin-system', true);
  return (
    <Drawer
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DrawerContent finalFocus={() => invoker}>
        <DrawerHeader>
          <DrawerTitle>{title}</DrawerTitle>
        </DrawerHeader>
        <DrawerBody className="flex flex-col gap-5">
          {!maintenanceExempt && <WriteNote />}
          {children}
        </DrawerBody>
      </DrawerContent>
    </Drawer>
  );
}
export function Confirmation({
  title,
  description,
  label,
  action,
  onConfirm,
  onClose,
  children,
  disabled = false,
}: {
  title: string;
  description: string;
  label: string;
  action: Action;
  onConfirm: () => void;
  onClose: () => void;
  children?: ReactNode;
  disabled?: boolean;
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
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <WriteNote />
          {children}
          <ActionFeedback action={action} verb={label.toLowerCase()} />
        </DialogBody>
        <DialogFooter>
          <Button onClick={onClose}>Keep unchanged</Button>
          <Button variant="primary" disabled={disabled || action.disabled} onClick={onConfirm}>
            {label}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
