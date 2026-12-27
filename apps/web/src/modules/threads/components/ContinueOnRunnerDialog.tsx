import {
  Button,
  Checkbox,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Pill,
} from '@wrapt/ui';
import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { Check, Info } from 'lucide-react';
import { useRef, useState, type SyntheticEvent } from 'react';
import { guardedMutationFn, invalidateQueries, notify } from '@/shell/sdk';
import { optionsQuery, threadQuery } from '../api';
import { isThreadsRefreshTarget } from '../context/refresh';
import { errorDetail } from '../errors';
import { fieldErrors } from '../form-errors';
import { reportFailure } from '../hooks/use-thread-actions';
import { continueOnRunner, finishThread, getThread } from '../requests';
import {
  continueBranch,
  continueMode,
  continueRunners,
  runnerLastSeen,
  runnerSelectable,
  runnerWaitText,
} from '../runner-state';
import { OPTION, RunnerStatePill } from './runner-parts';
import type { Thread } from '../types';

/** What the dialog says will happen, before the button (mockup `MODALS.continuerunner`). */
function Outcome({ thread, waitingFor }: { thread: Thread; waitingFor: string | null }) {
  const branch = continueBranch(thread);
  if (continueMode(thread) === 'moved')
    return <>{thread.key} has not started. It will start on the runner you pick.</>;
  return (
    <>
      Wrapt starts a new thread on the runner you pick,
      {branch !== null ? (
        <>
          {' '}
          from branch <span className="font-mono">{branch}</span> where it was pushed, else from the
          base branch,
        </>
      ) : (
        ' from the base branch,'
      )}{' '}
      and links the two with a summary.
      {waitingFor !== null ? (
        <>
          {' '}
          Work {thread.key} has not pushed stays on <span className="font-mono">{waitingFor}</span>.
        </>
      ) : null}
    </>
  );
}

/**
 * "Continue on another runner" (OV4e D7): the owner of a thread that waits for its runner picks an
 * open runner they may use. A thread that has not started is moved; one with a sandbox is pinned
 * to its runner, so a new thread continues it from its pushed branch, and "End TH-n too" can end
 * the old one afterwards.
 */
/** One bordered row per runner (mockup `.rn-opts .rn-opt`); the chosen one has the accent ring. */
const ROW = `${OPTION.replace('rounded-md', 'rounded-lg')} border border-line-2 aria-selected:border-accent aria-selected:[box-shadow:0_0_0_1px_var(--accent)]`;

export default function ContinueOnRunnerDialog({
  thread,
  onClose,
}: {
  thread: Thread;
  onClose: () => void;
}) {
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const options = useQuery(optionsQuery());
  const { key } = thread;
  const waitingFor = thread.queue_runner?.name ?? null;
  const pinned = continueMode(thread) === 'continued';
  const runners = continueRunners(options.data?.runners ?? [], waitingFor);
  const defaultName = options.data?.default_runner?.name ?? null;
  const [runner, setRunner] = useState<string | null>(null);
  const [endOld, setEndOld] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const attempt = useRef<{ runner: string; key: string } | undefined>(undefined);

  /** The version read last (a click after a refresh must carry the new one). */
  const version = (): number =>
    queryClient.getQueryData<Thread>(threadQuery(key).queryKey)?.version ?? thread.version;

  const submit = useMutation({
    mutationFn: guardedMutationFn((vars: { runner: string; key: string }) =>
      continueOnRunner(key, vars.runner, version(), vars.key),
    ),
    retry: false,
  });

  /** The thread, the lists and the pool changed. */
  const refresh = (): void => {
    void invalidateQueries({ predicate: (q) => isThreadsRefreshTarget(q, { streamLive: false }) });
  };

  const onSubmit = (event: SyntheticEvent) => {
    event.preventDefault();
    setError(null);
    const picked = runners.find((r) => r.name === runner);
    if (!picked) {
      setError('Pick a runner.');
      return;
    }
    if (attempt.current?.runner !== picked.name)
      attempt.current = { runner: picked.name, key: newIdempotencyKey() };
    void submit.mutateAsync({ runner: picked.name, key: attempt.current.key }).then(
      async (result) => {
        refresh();
        onClose();
        if (result.outcome === 'moved') {
          const waits = runnerWaitText(picked);
          notify({
            title: `${key} moved to ${picked.name}${waits === null ? ' and is starting' : ''}`,
            ...(waits !== null ? { description: waits } : {}),
          });
          return;
        }
        const created = result.thread.key;
        let ended = false;
        if (endOld) {
          try {
            const fresh = await getThread(key);
            await finishThread(key, fresh.version, { result: `Ended; continued as ${created}` });
            ended = true;
            refresh();
          } catch (failure) {
            notify({
              title: `${key} could not be ended`,
              description: errorDetail(failure, 'Try again from its menu.'),
            });
          }
        }
        notify({
          title: `Started ${created} on ${picked.name}${ended ? `, ${key} ended` : ''}`,
        });
        void navigate({ to: '/threads/$key', params: { key: created }, search: {} });
      },
      (failure: unknown) => {
        if (toApiError(failure).kind === 'version_conflict') {
          reportFailure('Could not continue the thread', failure);
          onClose();
          return;
        }
        setError(
          fieldErrors(failure)['runner'] ?? errorDetail(failure, 'Could not continue the thread.'),
        );
      },
    );
  };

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
            <DialogTitle>Continue on another runner</DialogTitle>
            <DialogDescription>
              {thread.title}
              {waitingFor !== null ? (
                <>
                  {' · waiting for '}
                  <span className="font-mono">{waitingFor}</span>
                </>
              ) : null}
            </DialogDescription>
          </DialogHeader>
          <div className="flex flex-col gap-3 px-5 py-3">
            {options.isError ? (
              <p role="alert" className="text-sm text-bad-ink">
                Could not load the runners.
              </p>
            ) : options.data ? (
              <div role="listbox" aria-label="Runner" className="flex flex-col gap-1">
                {runners.map((r) => {
                  const selected = r.name === runner;
                  const disabled = !runnerSelectable(r.state);
                  const seen = r.state === 'offline' ? runnerLastSeen(r) : null;
                  return (
                    <button
                      key={r.name}
                      type="button"
                      role="option"
                      aria-selected={selected}
                      aria-disabled={disabled ? true : undefined}
                      className={ROW}
                      onClick={() => {
                        if (disabled) return;
                        setRunner(r.name);
                        setError(null);
                      }}
                    >
                      <span className="min-w-0 flex-1 truncate font-mono">{r.name}</span>
                      {defaultName === r.name ? <Pill variant="accent">Default</Pill> : null}
                      {seen !== null ? (
                        <span className="text-xs text-fg-3">Last seen {seen}</span>
                      ) : null}
                      <RunnerStatePill runner={r} />
                      {selected ? (
                        <Icon icon={Check} size={14} className="text-accent-ink" />
                      ) : null}
                    </button>
                  );
                })}
              </div>
            ) : (
              <p className="text-sm text-fg-3">Loading…</p>
            )}
            <div
              role="note"
              className="flex items-start gap-1.75 rounded-md bg-sunken px-2.5 py-1.5 text-sm text-fg-2"
            >
              <Icon icon={Info} size={13} className="mt-0.5 flex-none" />
              <span>
                <Outcome thread={thread} waitingFor={pinned ? waitingFor : null} />
              </span>
            </div>
            {pinned ? (
              <label className="flex items-center gap-2 text-md">
                <Checkbox
                  aria-label={`End ${key} too`}
                  checked={endOld}
                  onCheckedChange={(on) => {
                    setEndOld(on);
                  }}
                />
                <span aria-hidden="true">End {key} too</span>
              </label>
            ) : null}
            {error !== null ? (
              <p role="alert" className="text-sm text-bad-ink">
                {error}
              </p>
            ) : null}
          </div>
          <DialogFooter>
            <Button type="button" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={submit.isPending}>
              {pinned ? 'Start new thread' : 'Move thread'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
