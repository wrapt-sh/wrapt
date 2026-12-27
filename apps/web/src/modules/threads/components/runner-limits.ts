import type { Thread } from '../types';

/** The runner summary on a thread (`Thread.runner`, capability facts only). */
export type RunnerSummary = NonNullable<Thread['runner']>;

export interface RunnerLimits {
  /** `warn` only when the agent shares the server's user or has process isolation. */
  tone: 'warn' | 'neutral';
  limits: string[];
  /** The visible sentence under the header for host runners, else null. */
  note: string | null;
}

const SERVER_USER = 'server-user';

/**
 * The limits of a runner, from its capability facts (mockup `runnerLimits`, `runnerNote`): texts are
 * the mockup's. Fields the API did not send add no limit.
 */
export function runnerLimits(runner: RunnerSummary): RunnerLimits {
  const limits: string[] = [];
  const host = runner.kind === 'host';
  const serverUser = host && runner.runs_as === SERVER_USER;
  const user = typeof runner.runs_as === 'string' ? runner.runs_as : null;
  if (host && user !== null) {
    limits.push(serverUser ? 'Runs as the server’s user' : `Runs as ${user}`);
  }
  if (runner.egress === 'open') limits.push('No egress control');
  if (runner.snapshots === false) limits.push('No snapshots');
  if (runner.docker_in_thread === 'none') limits.push('No Docker in thread');
  if (runner.persistence === 'directory') limits.push('A directory, not a volume');
  if (runner.isolation === 'process') limits.push('Process isolation');
  let note: string | null = null;
  if (host && user !== null) {
    note = serverUser
      ? 'Runs as the server’s user with its files.'
      : `Runs as ${user}, not as the server.`;
  }
  return {
    tone: serverUser || runner.isolation === 'process' ? 'warn' : 'neutral',
    limits,
    note,
  };
}
