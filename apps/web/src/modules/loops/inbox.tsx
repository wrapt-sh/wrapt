import { parseQueryKey } from '@wrapt/api-client/query';
import { buttonVariants } from '@wrapt/ui';
import { useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import type { ReactNode } from 'react';
import { EntityChip, useEntity } from '@/shell/sdk';
import { errorClassText, pauseBanner } from './format';
import type { RunEntity } from './types';

/*
 * The Inbox renderers of the three `loops.*` item types (D13). The shell draws the severity bar and
 * the title (the `[[refs]]` in it stay as AG7a wrote them) and mounts a renderer, handing it only
 * the item id, under the title in place of its default meta line. So the renderer reads the item
 * from the shell's Inbox lists in the query cache, as Threads' renderers do.
 */

interface InboxItemLike {
  id: string;
  subject_ref?: string | null;
}

const itemsOf = (data: unknown): InboxItemLike[] => {
  if (typeof data !== 'object' || data === null) return [];
  const record = data as { items?: unknown; pages?: unknown };
  if (Array.isArray(record.items)) return record.items as InboxItemLike[];
  if (Array.isArray(record.pages)) return record.pages.flatMap(itemsOf);
  return [];
};

/** The item with this id from any Inbox list the shell holds (the Inbox grid or a Home panel). */
function useInboxItem(id: string): InboxItemLike | undefined {
  const queryClient = useQueryClient();
  for (const query of queryClient.getQueryCache().findAll({
    predicate: (q) => {
      const key = parseQueryKey(q.queryKey);
      return key?.module === 'shell' && key.kind === 'list' && key.collection === 'inbox';
    },
  })) {
    const found = itemsOf(query.state.data).find((item) => item.id === id);
    if (found) return found;
  }
  return undefined;
}

const loopKeyOf = (ref: string): string => {
  const at = ref.indexOf('/');
  return at < 0 ? ref : ref.slice(0, at);
};

const runNumberOf = (ref: string): string => ref.slice(ref.lastIndexOf('-') + 1);

function Line({ children }: { children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 text-sm text-fg-2">{children}</div>
  );
}

function OpenLink({ to, params, label }: { to: string; params: object; label: string }) {
  return (
    <Link
      to={to}
      params={params}
      className={buttonVariants({ size: 'sm' })}
      onClick={(event) => {
        event.stopPropagation();
      }}
    >
      {label}
    </Link>
  );
}

/** What went wrong with the run, in words. The run is read for its error class only (metadata). */
function RunProblem({ runRef }: { runRef: string }) {
  const run = useEntity(runRef);
  const entity = run.data as RunEntity | undefined;
  const klass = entity?.run.error_class ?? (entity?.run.status === 'timed_out' ? 'timeout' : null);
  return <span>{errorClassText(klass)}</span>;
}

/** `loops.run_failed`: the run chip, the loop chip, the error class in words, *Open run*. */
export function RunFailed({ id }: { id: string }) {
  const item = useInboxItem(id);
  const runRef = item?.subject_ref;
  if (!runRef) return null;
  const loopKey = loopKeyOf(runRef);
  return (
    <Line>
      <EntityChip refId={runRef} />
      <EntityChip refId={loopKey} />
      <RunProblem runRef={runRef} />
      <OpenLink
        to="/loops/$key/runs/$run"
        params={{ key: loopKey, run: runNumberOf(runRef) }}
        label="Open run"
      />
    </Line>
  );
}

function LoopStopped({ id, reason }: { id: string; reason: string }) {
  const item = useInboxItem(id);
  const loopKey = item?.subject_ref;
  if (!loopKey) return null;
  return (
    <Line>
      <EntityChip refId={loopKey} />
      <span>{reason}</span>
      <OpenLink to="/loops/$key" params={{ key: loopKey }} label="Open loop" />
    </Line>
  );
}

/** `loops.auto_paused`: the loop chip, why it paused, *Open loop*. */
export function AutoPaused({ id }: { id: string }) {
  return <LoopStopped id={id} reason={pauseBanner({ cause: 'auto_failures' })} />;
}

/** `loops.permission_revoked`: the loop chip, that its owner lost access, *Open loop*. */
export function PermissionRevoked({ id }: { id: string }) {
  return <LoopStopped id={id} reason={pauseBanner({ cause: 'permission_revoked' })} />;
}
