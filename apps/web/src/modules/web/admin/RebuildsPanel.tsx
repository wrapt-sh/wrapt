import type { SessionRebuild } from '@wrapt/api-client/platform';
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
  Pill,
  type PillVariant,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { PersonName } from '@/shell/sdk';
import type { WriteProblem } from '../errors';
import { rebuildsQuery, requestRebuild } from './api';
import { AdminPanel, Problems, useWrite } from './parts';

const POLL_MS = 5000;

/** Polls every 5 s while a rebuild is queued or running. */
export const rebuildPollInterval = (
  items: readonly Pick<SessionRebuild, 'status'>[] | undefined,
) => (items?.some((r) => r.status === 'queued' || r.status === 'running') ? POLL_MS : false);

const STATUS: Record<SessionRebuild['status'], { label: string; variant: PillVariant }> = {
  queued: { label: 'Queued', variant: 'idle' },
  running: { label: 'Running', variant: 'run' },
  done: { label: 'Done', variant: 'done' },
  failed: { label: 'Failed', variant: 'rec' },
  cancelled: { label: 'Cancelled', variant: 'neutral' },
};

const day = (iso: string): string =>
  new Date(`${iso}T00:00:00Z`).toLocaleDateString('en-GB', {
    day: 'numeric',
    month: 'short',
    year: 'numeric',
    timeZone: 'UTC',
  });
const when = (iso: string): string =>
  new Date(iso).toLocaleString('en-GB', {
    day: 'numeric',
    month: 'short',
    hour: '2-digit',
    minute: '2-digit',
  });

/** Today as `YYYY-MM-DD` in the property's time zone (the server's bound for `to`). */
export function todayIn(timezone: string, now: Date = new Date()): string {
  try {
    return new Intl.DateTimeFormat('en-CA', { timeZone: timezone }).format(now);
  } catch {
    return now.toISOString().slice(0, 10);
  }
}

/** Client checks of the form; `YYYY-MM-DD` strings compare as text. */
export function rebuildErrors(
  from: string,
  to: string,
  today: string,
): { from?: string; to?: string } {
  const out: { from?: string; to?: string } = {};
  if (from === '') out.from = 'Choose the first day.';
  if (to === '') out.to = 'Choose the last day.';
  else if (to > today) out.to = 'The last day cannot be after today.';
  if (from !== '' && to !== '' && from > to)
    out.from = 'The first day cannot be after the last day.';
  return out;
}

function Confirm({
  from,
  to,
  busy,
  problem,
  onConfirm,
  onClose,
}: {
  from: string;
  to: string;
  busy: boolean;
  problem: WriteProblem | undefined;
  onConfirm: () => void;
  onClose: () => void;
}) {
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle className="text-[16px]">Rebuild sessions?</DialogTitle>
          <DialogDescription className="text-sm text-fg-3">
            {day(from)} to {day(to)} are rebuilt under the channel rules active now.
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <Problems problem={problem} />
          {[...(problem?.fields ?? [])].map(([pointer, text]) => (
            <p key={pointer} role="alert" className="text-sm text-bad-ink">
              {text}
            </p>
          ))}
        </DialogBody>
        <DialogFooter>
          <Button type="button" onClick={onClose}>
            Cancel
          </Button>
          <Button type="button" variant="primary" disabled={busy} onClick={onConfirm}>
            Rebuild
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** Admin > Web analytics > Session rebuilds (DT5a A12, D7). */
export function RebuildsPanel({ property, timezone }: { property: string; timezone: string }) {
  const id = useId();
  const today = todayIn(timezone);
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const [local, setLocal] = useState<{ from?: string; to?: string }>({});
  const [confirming, setConfirming] = useState(false);
  const query = useQuery({
    ...rebuildsQuery(property),
    refetchInterval: (q) => rebuildPollInterval(q.state.data?.items),
  });
  const request = useWrite(
    () => requestRebuild(property, from, to),
    () => {
      setConfirming(false);
      setFrom('');
      setTo('');
    },
  );
  const fields = request.problem?.fields ?? new Map<string, string>();
  const items = query.data?.items ?? [];
  const active = rebuildPollInterval(items) !== false;

  const submit = (): void => {
    const errors = rebuildErrors(from, to, today);
    setLocal(errors);
    if (errors.from === undefined && errors.to === undefined) {
      request.clear();
      setConfirming(true);
    }
  };
  const fromError = local.from ?? fields.get('/from');
  const toError = local.to ?? fields.get('/to');

  return (
    <AdminPanel title="Session rebuilds">
      <form
        className="flex flex-wrap items-start gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
      >
        <div className="flex flex-col gap-1">
          <label htmlFor={`${id}-from`} className="text-sm font-medium text-fg-2">
            From
          </label>
          <Input
            id={`${id}-from`}
            type="date"
            max={today}
            value={from}
            aria-invalid={fromError !== undefined || undefined}
            onChange={(e) => {
              setFrom(e.target.value);
            }}
          />
          {fromError ? <p className="text-xs text-bad-ink">{fromError}</p> : null}
        </div>
        <div className="flex flex-col gap-1">
          <label htmlFor={`${id}-to`} className="text-sm font-medium text-fg-2">
            To
          </label>
          <Input
            id={`${id}-to`}
            type="date"
            max={today}
            value={to}
            aria-invalid={toError !== undefined || undefined}
            onChange={(e) => {
              setTo(e.target.value);
            }}
          />
          {toError ? <p className="text-xs text-bad-ink">{toError}</p> : null}
        </div>
        <div className="flex flex-col gap-1 pt-[21px]">
          <Button type="submit" variant="primary" size="sm" disabled={request.busy || active}>
            Rebuild sessions
          </Button>
        </div>
      </form>
      <div className="pt-1">
        <Problems problem={request.problem} />
      </div>
      {items.length > 0 ? (
        <ul aria-label="Session rebuilds" className="flex flex-col pt-3">
          {items.map((r) => (
            <li
              key={r.id}
              className="flex flex-wrap items-center gap-x-3 gap-y-1 border-t border-line py-2"
            >
              <span className="min-w-0 text-md">
                {day(r.from)} – {day(r.to)}
              </span>
              <Pill variant={STATUS[r.status].variant}>{STATUS[r.status].label}</Pill>
              <span className="text-sm text-fg-2 tabular-nums">
                {r.days_done} of {r.days_total} days
              </span>
              <span className="flex-1" />
              <span className="text-sm text-fg-3">
                requested by <PersonName userId={r.created_by} /> · {when(r.created_at)}
              </span>
              {r.error ? <p className="w-full text-sm text-bad-ink">{r.error}</p> : null}
            </li>
          ))}
        </ul>
      ) : (
        <p className="pt-3 text-md text-fg-3">
          {query.isPending ? 'Loading…' : 'No rebuilds yet.'}
        </p>
      )}
      {confirming ? (
        <Confirm
          from={from}
          to={to}
          busy={request.busy}
          problem={request.problem}
          onConfirm={() => {
            request.run(undefined);
          }}
          onClose={() => {
            setConfirming(false);
          }}
        />
      ) : null}
    </AdminPanel>
  );
}
