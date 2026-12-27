import { ApiError } from '@wrapt/api-client/query';
import { useStore } from 'zustand';
import { maintenanceStore, type MaintenanceStore } from '@/shell/system/maintenance-store';
import { useIsOnline } from '@/shell/system/use-online';
import { onlineManager } from '@tanstack/react-query';

export interface WriteGuardOptions {
  /** Defaults to the app's maintenance store. */
  maintenance?: MaintenanceStore;
  /** Settings routes remain writable in maintenance so an admin can switch it off. Offline still blocks. */
  maintenanceExempt?: boolean;
}

/**
 * The one write guard (plan D20). Every mutation of the app wraps its `mutationFn` in this: while
 * the browser is offline or the server is in read-only maintenance, the request is not sent and
 * the call fails with a non-retryable `ApiError` of kind `offline` or `maintenance`. It checks on
 * every call, so a retry is guarded too. With `networkMode: 'always'` (see `createAppQueryClient`)
 * TanStack never pauses a mutation, so nothing is queued and sent later on reconnection.
 */
export function guardedMutationFn<V, R>(
  fn: (variables: V) => Promise<R>,
  { maintenance = maintenanceStore, maintenanceExempt = false }: WriteGuardOptions = {},
): (variables: V) => Promise<R> {
  return (variables) => {
    if (!onlineManager.isOnline()) return Promise.reject(ApiError.offline());
    const { readOnly, message } = maintenance.getState();
    if (readOnly && !maintenanceExempt) return Promise.reject(ApiError.maintenance(message));
    return fn(variables);
  };
}

export interface WriteState {
  disabled: boolean;
  reason: 'offline' | 'maintenance' | null;
  /** Text for a disabled control's tooltip or note. */
  label: 'Offline' | 'Read-only maintenance' | null;
}

const ENABLED: WriteState = { disabled: false, reason: null, label: null };
const OFFLINE: WriteState = { disabled: true, reason: 'offline', label: 'Offline' };
const MAINTENANCE: WriteState = {
  disabled: true,
  reason: 'maintenance',
  label: 'Read-only maintenance',
};

/** Whether writes are allowed right now, and why not (not reactive: for callbacks outside React). */
export function getWriteState({
  maintenance = maintenanceStore,
  maintenanceExempt = false,
}: WriteGuardOptions = {}): WriteState {
  if (!onlineManager.isOnline()) return OFFLINE;
  return maintenance.getState().readOnly && !maintenanceExempt ? MAINTENANCE : ENABLED;
}

/** Whether writes are allowed right now, and why not; reactive to both causes. */
export function useWriteState({
  maintenance = maintenanceStore,
  maintenanceExempt = false,
}: WriteGuardOptions = {}): WriteState {
  const online = useIsOnline();
  const readOnly = useStore(maintenance, (s) => s.readOnly);
  if (!online) return OFFLINE;
  return readOnly && !maintenanceExempt ? MAINTENANCE : ENABLED;
}
