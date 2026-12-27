import { useQuery } from '@tanstack/react-query';
import { GMAIL_SEND_SCOPE } from '@wrapt/api-client/platform';
import type { Connection } from '@/shell/integrations/api';
import { connectionsQuery } from '@/shell/integrations/queries';
import { useMailServices } from './services';
import type { EmailState } from './types';

const isLive = (c: Connection) => c.status !== 'revoked' && c.status !== 'expired';

/** The person's own live Google connection, the active one first (admins are sent everyone's). */
export function ownGoogleConnection(
  connections: readonly Connection[] | undefined,
  userId: string,
): Connection | undefined {
  return (connections ?? [])
    .filter(
      (c) =>
        c.provider === 'google' && c.scope_kind === 'user' && c.owner?.id === userId && isLive(c),
    )
    .sort((a, b) => Number(b.status === 'active') - Number(a.status === 'active'))[0];
}

/**
 * The email state of `userId` from the connections list (ADR-0110, decision 1 of the ML2 plan):
 * `none` without a Google connection; else the connection's `email.state` (`enabled`,
 * `not_enabled` is `off`, `reconnect_needed` is `reauth`); without that field, `reauth` when it
 * needs reauth, `enabled` when it is active and holds `gmail.send`, else `off`.
 */
export function deriveEmailState(
  connections: readonly Connection[] | undefined,
  userId: string,
): EmailState {
  const google = ownGoogleConnection(connections, userId);
  if (!google) return 'none';
  // The server's own answer (ML1 plan section 3.1) wins; the scope check is the fallback for a
  // connection that carries no `email` field.
  switch (google.email?.state) {
    case 'enabled':
      return 'enabled';
    case 'not_enabled':
      return 'off';
    case 'reconnect_needed':
      return 'reauth';
    default:
      break;
  }
  if (google.status === 'needs_reauth') return 'reauth';
  if (google.status !== 'active') return 'off';
  return google.granted_scopes.includes(GMAIL_SEND_SCOPE) ? 'enabled' : 'off';
}

export interface EmailStateResult {
  state: EmailState;
  /** The connections have not loaded yet: `state` is `none` until they do. */
  isLoading: boolean;
  /** The person's Google connection, for the reconnect call. */
  connection: Connection | undefined;
}

/** Whether the signed-in person can send email: `enabled`, `off`, `reauth` or `none`. */
export function useEmailState(): EmailStateResult {
  const { api, user } = useMailServices();
  const connections = useQuery(connectionsQuery(api));
  return {
    state: deriveEmailState(connections.data, user.id),
    isLoading: connections.isPending,
    connection: ownGoogleConnection(connections.data, user.id),
  };
}
