import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { notify } from '@/data/notify';
import { guardedMutationFn } from '@/data/write-guard';
import { useStepUp } from '@/shell/auth/StepUp';
import { deriveEmailState } from '@/shell/mail/useEmailState';
import { usePluginEnabled } from '@/shell/plugins/use-plugin-enabled';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { writeErrorMessage } from '@/shell/states/write-error';
import {
  connect,
  problemReason,
  reconnect,
  type CatalogEntry,
  type Connection,
  type WriteResult,
} from './api';
import { ConnectDialog } from './ConnectDialog';
import { ConnectionCard } from './ConnectionCard';
import { DisconnectDialog } from './DisconnectDialog';
import { EmailLine } from './EmailLine';
import { GithubPeople } from './GithubPeople';
import { reasonMessage } from './format';
import { assignLocation, type Redirect } from './location';
import { useOAuthReturn } from './oauth-return';
import { catalogQuery, connectionsQuery } from './queries';

type ScopeKind = 'org' | 'user';
interface Item {
  entry: CatalogEntry;
  connection?: Connection | undefined;
}
type Dialog =
  | { kind: 'connect' | 'reconnect'; item: Item }
  | { kind: 'disconnect'; item: Item & { connection: Connection } };

const isLive = (c: Connection) => c.status !== 'revoked' && c.status !== 'expired';
const newest = (a: Connection, b: Connection) => b.updated_at.localeCompare(a.updated_at);

/**
 * One card per live connection of the scope (active first, then newest); the newest revoked one
 * when none is live; a Not connected card when there is none (plan D1).
 */
export function cardsFor(
  catalog: readonly CatalogEntry[],
  connections: readonly Connection[],
  scope: ScopeKind,
  /** The viewer's id: personal cards show only the viewer's own connections (admins are sent everyone's). */
  viewerId?: string,
): Item[] {
  const items: Item[] = [];
  for (const entry of catalog) {
    if (!entry.scope_kinds.includes(scope)) continue;
    const own = connections.filter(
      (c) =>
        c.provider === entry.id &&
        c.scope_kind === scope &&
        (scope !== 'user' || c.owner?.id === viewerId),
    );
    const live = own
      .filter(isLive)
      .sort(
        (a, b) => Number(b.status === 'active') - Number(a.status === 'active') || newest(a, b),
      );
    const shown = live.length > 0 ? live : [...own].sort(newest).slice(0, 1);
    if (shown.length === 0) items.push({ entry });
    else for (const connection of shown) items.push({ entry, connection });
  }
  return items;
}

/** The cards of one scope: Admin → Integrations (`org`) and Settings → My connections (`user`). */
export function ConnectionsList({
  scope,
  redirect = assignLocation,
}: {
  scope: ScopeKind;
  redirect?: Redirect;
}) {
  const { api, user } = useShellServices();
  const catalog = useQuery(catalogQuery(api));
  const connections = useQuery(connectionsQuery(api));
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const stepUp = useStepUp();
  // Mail off: no Email line and no reconnect-email button; the Google connection itself stays.
  const mailOn = usePluginEnabled('mail');
  useOAuthReturn(api, catalog.data);

  // OAuth providers have no form: the API answers with where to sign in (plan D5).
  const oauth = useMutation<WriteResult, Error, { item: Item; reconnecting: boolean }>({
    mutationFn: guardedMutationFn((v: { item: Item; reconnecting: boolean }) => {
      const key = newIdempotencyKey();
      return v.reconnecting && v.item.connection
        ? reconnect(api, v.item.connection.id, {}, key)
        : connect(api, { provider: v.item.entry.id, scope_kind: scope }, key);
    }),
    retry: false,
    onSuccess: (result, v) => {
      if (result.kind === 'oauth') redirect(result.start.authorize_url);
      else {
        // A 200 for an OAuth provider means the stored grant still works: connected.
        notify({ title: `${v.item.entry.name} connected` });
        void invalidateQueries({ queryKey: connectionsQuery(api).queryKey });
      }
    },
    onError: (error, v) => {
      // Both endpoints need a sign-in from the last 15 minutes: offer it, then the person repeats.
      if (stepUp.handle(error)) return;
      notify({
        title: reasonMessage(
          problemReason(error),
          v.item.entry.name,
          writeErrorMessage(error, 'connect'),
        ),
      });
    },
  });

  if (catalog.isPending || connections.isPending)
    return <LoadingState label="Loading integrations" />;
  if (catalog.isError || connections.isError) {
    return (
      <ErrorState
        title="Couldn't load integrations"
        onRetry={() => {
          void catalog.refetch();
          void connections.refetch();
        }}
      />
    );
  }
  const items = cardsFor(catalog.data, connections.data, scope, user.id);
  if (items.length === 0) return <EmptyState title="No integrations" />;

  const start = (kind: 'connect' | 'reconnect', item: Item) => {
    stepUp.dismiss();
    if (item.entry.auth_mode === 'oauth2')
      oauth.mutate({ item, reconnecting: kind === 'reconnect' });
    else setDialog({ kind, item });
  };
  const close = () => {
    setDialog(null);
  };
  // The Email line follows the person's own live Google connection (`none` shows no line).
  const emailLineOf = (connection: Connection) => {
    if (__WRAPT_CORE__ || !mailOn) return undefined;
    const state = deriveEmailState([connection], user.id);
    return state === 'none' ? undefined : (
      <EmailLine state={state} address={connection.display_name} redirect={redirect} />
    );
  };

  return (
    <div className="flex flex-col gap-3.5">
      {stepUp.prompt}
      {items.map((item) => (
        <ConnectionCard
          key={item.connection?.id ?? item.entry.id}
          entry={item.entry}
          connection={item.connection}
          onConnect={() => {
            start('connect', item);
          }}
          onReconnect={() => {
            start('reconnect', item);
          }}
          onDisconnect={() => {
            if (item.connection)
              setDialog({ kind: 'disconnect', item: { ...item, connection: item.connection } });
          }}
          extra={
            scope === 'org' && item.entry.id === 'github' ? (
              <GithubPeople connections={connections.data} />
            ) : undefined
          }
          emailRow={
            scope === 'user' && item.entry.id === 'google' && item.connection
              ? emailLineOf(item.connection)
              : undefined
          }
          onCopyWebhook={(path) => {
            void navigator.clipboard.writeText(path).then(() => {
              notify({ title: 'Webhook path copied' });
            });
          }}
        />
      ))}
      {dialog?.kind === 'disconnect' && (
        <DisconnectDialog
          entry={dialog.item.entry}
          connection={dialog.item.connection}
          onClose={close}
        />
      )}
      {(dialog?.kind === 'connect' || dialog?.kind === 'reconnect') && (
        <ConnectDialog
          key={dialog.item.connection?.id ?? dialog.item.entry.id}
          entry={dialog.item.entry}
          connection={dialog.item.connection}
          mode={dialog.kind}
          scope={scope}
          onClose={close}
          redirect={redirect}
        />
      )}
    </div>
  );
}
