import { invalidateQueries } from '@/shell/sdk';
import { limaRunnerQuery, runnersQuery } from './queries';

/**
 * A Lima write was accepted, or the runner changed state: the Lima status and the runner list
 * (the `managed-lima` profile appears, changes or leaves with the VM's runner) are read again.
 */
export async function refreshLima(): Promise<void> {
  await Promise.all([
    invalidateQueries({ queryKey: limaRunnerQuery().queryKey, exact: true }),
    invalidateQueries({ queryKey: runnersQuery().queryKey, exact: true }),
  ]);
}
