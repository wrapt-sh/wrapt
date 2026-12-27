import { Button } from '@wrapt/ui';
import { useEffect, useState, type ReactNode } from 'react';
import { maintenanceStore, useMaintenance, type MaintenanceStore } from './maintenance-store';
import { moveStore, useMoving, type MoveStore } from './move-store';
import { OutdatedClient } from './OutdatedClient';
import { useIsOnline } from './use-online';
import { useStatus, statusStore, type ConnectionInput, type StatusStore } from './status-store';
import { useVersionState, versionStore, type VersionStore } from './version-store';

/** The socket must be down this long before "Reconnecting…" shows (PRD-00 SHL-FR-06). */
export const RECONNECTING_AFTER_MS = 5_000;

const ROW =
  'flex min-h-8 flex-wrap items-center gap-x-3 gap-y-1 border-b border-line px-4 py-1.5 text-sm';

/**
 * Whether to show "Reconnecting…": the socket is in fallback, or has not been open for more than
 * 5 s. A timer re-renders at the moment the threshold passes.
 */
export function useReconnecting(
  connection: ConnectionInput,
  now: () => number = Date.now,
): boolean {
  const [, tick] = useState(0);
  const { state, downSince } = connection;
  const waiting = state === 'connecting' || state === 'reconnecting';
  const remaining = waiting && downSince !== null ? downSince + RECONNECTING_AFTER_MS - now() : 0;
  useEffect(() => {
    if (remaining <= 0) return;
    const id = setTimeout(() => {
      tick((n) => n + 1);
    }, remaining);
    return () => {
      clearTimeout(id);
    };
  }, [remaining]);
  if (state === 'fallback') return true;
  return waiting && downSince !== null && remaining <= 0;
}

export interface SystemBannersProps {
  /** Reloads the page; `location.reload` by default. */
  onReload?: () => void;
  /** Defaults to the app's stores; stories and tests pass their own. */
  status?: StatusStore;
  version?: VersionStore;
  maintenance?: MaintenanceStore;
  move?: MoveStore;
  now?: () => number;
}

function Note({ children }: { children: ReactNode }) {
  return (
    <div role="status" className={`${ROW} bg-sunken text-fg`}>
      {children}
    </div>
  );
}

/**
 * The strip above the view, to the right of the module rail (PRD-00 SHL-FR-05 and SHL-FR-06): reconnecting, new version,
 * read-only maintenance, offline. The environment is not a banner: it shows in the logo (owner
 * decision, 2026-10-26). It sits in the document flow, so it pushes the page
 * down instead of covering it. When this client is too old, a blocking prompt replaces the app.
 */
export function SystemBanners({
  onReload = () => {
    window.location.reload();
  },
  status = statusStore,
  version = versionStore,
  maintenance = maintenanceStore,
  move = moveStore,
  now,
}: SystemBannersProps) {
  const { connection } = useStatus(status);
  const skew = useVersionState(version);
  const { readOnly, message } = useMaintenance(maintenance);
  const moving = useMoving(move);
  const online = useIsOnline();
  const reconnecting = useReconnecting(connection, now);

  if (online && !reconnecting && !readOnly && !moving && skew === 'current') {
    return null;
  }
  return (
    <div data-slot="system-banners">
      {skew === 'required' ? <OutdatedClient onReload={onReload} /> : null}
      {!online ? (
        <Note>
          <b className="font-semibold">Offline</b>
          <span>Changes are paused until you are back online</span>
        </Note>
      ) : null}
      {reconnecting ? <Note>Reconnecting…</Note> : null}
      {readOnly ? (
        <Note>
          <b className="font-semibold">Read-only maintenance</b>
          {message === undefined ? null : <span>{message}</span>}
        </Note>
      ) : null}
      {moving ? (
        <Note>
          <b className="font-semibold">Wrapt is moving.</b>{' '}
          <span>Changes are paused until the move finishes.</span>
        </Note>
      ) : null}
      {skew === 'available' ? (
        <Note>
          <span>New version available</span>
          <Button size="sm" onClick={onReload}>
            Reload
          </Button>
        </Note>
      ) : null}
    </div>
  );
}
