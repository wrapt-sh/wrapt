import { parseQueryKey } from '@wrapt/api-client/query';
import { invalidateQueries } from '@/shell/sdk';

/*
 * Precise invalidation for Loops (ADR-0021 §5a). A write or a live event refreshes the key
 * families it can change, named here. The plugin catalogue, templates, schedule previews, reference
 * titles and the run history pages are not read again after a definition write. Always through the
 * SDK `invalidateQueries`.
 */

interface Keyed {
  queryKey: readonly unknown[];
}

/** The loop a Loops aux query belongs to: params are the key itself or `{key, ...}`. */
const paramsRef = (params: unknown): unknown =>
  typeof params === 'object' && params !== null && 'key' in params ? params.key : params;

const inList = (q: Keyed, collection: string): boolean => {
  const key = parseQueryKey(q.queryKey);
  return key?.module === 'loops' && key.kind === 'list' && key.collection === collection;
};

/** The shell's review lists (`['shell', 'list', 'proposals', ...]`): a loop's outputs waiting. */
const isProposals = (q: Keyed): boolean => {
  const key = parseQueryKey(q.queryKey);
  return key?.module === 'shell' && key.kind === 'list' && key.collection === 'proposals';
};

/** The loop entity `ref` (every loop when omitted). Run entities (`L-n/run-m`) are not loops. */
const isLoopEntity = (q: Keyed, ref?: string): boolean => {
  const key = parseQueryKey(q.queryKey);
  return (
    key?.module === 'loops' &&
    key.kind === 'entity' &&
    !key.ref.includes('/') &&
    (ref === undefined || key.ref === ref)
  );
};

const isRunEntity = (q: Keyed, ref?: string): boolean => {
  const key = parseQueryKey(q.queryKey);
  return (
    key?.module === 'loops' &&
    key.kind === 'entity' &&
    key.ref.includes('/') &&
    (ref === undefined || key.ref.startsWith(`${ref}/`))
  );
};

const isAuxOf = (q: Keyed, names: readonly string[], ref?: string): boolean => {
  const key = parseQueryKey(q.queryKey);
  return (
    key?.module === 'loops' &&
    key.kind === 'aux' &&
    names.includes(key.name) &&
    (ref === undefined || paramsRef(key.params) === ref)
  );
};

/** The activity feed of runs (`loop_runs`, `{scope: 'activity'}`): it shows loop names and states. */
const isRunActivity = (q: Keyed): boolean => {
  const key = parseQueryKey(q.queryKey);
  return (
    key?.module === 'loops' &&
    key.kind === 'list' &&
    key.collection === 'loop_runs' &&
    (key.params as { scope?: unknown } | undefined)?.scope === 'activity'
  );
};

const DEFINITION_AUX = ['versions', 'version', 'access'] as const;

/**
 * After a definition write (create, edit, save draft, publish, pause, resume, archive, freeze):
 * the loops lists, the loop entities (all, or `ref`), the loop's `versions`, `version` and `access`
 * the run activity feed (a rename, pause or archive changes the names and states it shows) and the
 * shell's review lists (kept: a pause or archive changes what waits for review). Not the
 * per-loop run history, run logs, templates, plugin tools, schedule previews or reference titles. The same
 * set serves the 412 path.
 */
export function invalidateLoopDefinitions(ref?: string): Promise<void> {
  return invalidateQueries({
    predicate: (q) =>
      inList(q, 'loops') ||
      isLoopEntity(q, ref) ||
      isAuxOf(q, DEFINITION_AUX, ref) ||
      isRunActivity(q) ||
      isProposals(q),
  });
}

/**
 * After a command that starts or ends a run of loop `ref` (Run now, Test, Cancel run, Pause with
 * cancel_running): the definition set plus the run history lists, the run entities and the run
 * logs of that loop (the activity list in collection `loop_runs` too).
 */
export function invalidateLoopRunCommand(ref: string): Promise<void> {
  return invalidateQueries({
    predicate: (q) =>
      inList(q, 'loops') ||
      isLoopEntity(q, ref) ||
      isAuxOf(q, DEFINITION_AUX, ref) ||
      isProposals(q) ||
      inList(q, 'loop_runs') ||
      isRunEntity(q, ref) ||
      isAuxOf(q, ['run-events'], ref),
  });
}

/**
 * A live run event: the loops lists (counts), the loop and run entities (last-run dot, stats, run
 * state) and the review lists. The run history pages were just read, and the catalogue aux
 * queries do not change with a run.
 */
export function invalidateLoopRunLive(): Promise<void> {
  return invalidateQueries({
    predicate: (q) => inList(q, 'loops') || isLoopEntity(q) || isRunEntity(q) || isProposals(q),
  });
}
