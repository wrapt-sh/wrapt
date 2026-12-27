import { parseQueryKey } from '@wrapt/api-client/query';
import { invalidateQueries } from '@/shell/sdk';

/*
 * Precise invalidation for the Threads module (ADR-0021 §5a). A pool write reaches the shared
 * accounts and the pool summary, not the whole module: chat history, approvals, members, context
 * and previews of a thread are not changed by an account dialog and keep their `staleTime`.
 * Every refresh goes through the SDK `invalidateQueries` (it moves the read epoch).
 */

// `options` (the start dialog) carries capacity and queue reasons that a pool change or a new
// thread (it takes a slot) alters.
const POOL = ['pool.buckets', 'pool.summary', 'options'] as const;
const THREAD_CREATED = ['counts', 'pool.summary', 'pool.buckets', 'options'] as const;

/** An aux query of `threads` whose name is one of `names`. */
const auxIn =
  (names: readonly string[]) =>
  (queryKey: readonly unknown[]): boolean => {
    const key = parseQueryKey(queryKey);
    return key?.module === 'threads' && key.kind === 'aux' && names.includes(key.name);
  };

/** A pool account write (add, edit, slots, credential, remove) and its version conflict. */
export function invalidatePool(): Promise<void> {
  const match = auxIn(POOL);
  return invalidateQueries({ predicate: (q) => match(q.queryKey) });
}

/** Pool writes that can record the shared-login acceptance: adds `pool.acceptances`. */
export function invalidatePoolAcceptance(): Promise<void> {
  const match = auxIn([...POOL, 'pool.acceptances']);
  return invalidateQueries({ predicate: (q) => match(q.queryKey) });
}

/**
 * A thread was created: the thread lists, the open and finished totals, and the pool (a new
 * thread can lease an account). Not chat history, approvals, members, context or previews.
 */
export function invalidateThreadCreated(): Promise<void> {
  const aux = auxIn(THREAD_CREATED);
  return invalidateQueries({
    predicate: (q) => {
      const key = parseQueryKey(q.queryKey);
      if (key?.module !== 'threads') return false;
      if (key.kind === 'list') return key.collection === 'threads';
      return aux(q.queryKey);
    },
  });
}

/** A pairing was made, confirmed or cancelled (OV4b): the runner list and the pairings. */
export function invalidateRunnerPairings(): Promise<void> {
  const match = auxIn(['admin-runners', 'admin-runner-pairings']);
  return invalidateQueries({ predicate: (q) => match(q.queryKey) });
}

const RUNNER_SERVERS = [
  'admin-runners',
  'admin-runner-pairings',
  'admin-runner-servers',
  'admin-runner-server',
  'admin-runner-server-destroy-check',
] as const;

/**
 * A cloud runner server was created, polled, purged or destroyed, or the realtime event
 * `threads.runner.changed` (actions `server_created`, `server_running`, `server_failed`,
 * `server_destroyed` and the existing ones) arrived: the servers and their destroy checks, the
 * runner list (a server brings its runners, destroying retires them) and the pairings (a new
 * server brings a pending one). Not the Add a machine options or the DigitalOcean choices.
 */
export function invalidateRunnerServers(): Promise<void> {
  const match = auxIn(RUNNER_SERVERS);
  return invalidateQueries({ predicate: (q) => match(q.queryKey) });
}
