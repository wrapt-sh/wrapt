import { newIdempotencyKey } from '@wrapt/api-client/query';
import type { Page, SessionSummary } from '@wrapt/api-client/platform';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Pill,
} from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useState } from 'react';
import { signOut } from '@/boot/sign-out';
import { guardedMutationFn } from '@/data/write-guard';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { WriteGate, WriteNote } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import { formatDateTime, signInMethodLabel, summariseUserAgent } from './format';
import { sessionsQuery } from './queries';
import { SectionFrame } from './SectionFrame';

/**
 * SHL-FR-84: my browser sessions. Revoke asks first and is not optimistic: the row leaves when
 * the server confirms; a failure stays in the dialog. Revoking the session in use signs out.
 */
export function SessionsSection() {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const query = useQuery(sessionsQuery(api));
  const [target, setTarget] = useState<SessionSummary | null>(null);
  const revoke = useMutation({
    mutationFn: guardedMutationFn((v: { id: string; idempotencyKey: string }) =>
      api.revokeSession(v.id, { idempotencyKey: v.idempotencyKey }),
    ),
  });

  const close = () => {
    setTarget(null);
    revoke.reset();
  };
  const confirm = () => {
    if (!target) return;
    const session = target;
    revoke.mutate(
      { id: session.id, idempotencyKey: newIdempotencyKey() },
      {
        onSuccess: () => {
          if (session.current) {
            void signOut();
            return;
          }
          const key = sessionsQuery(api).queryKey;
          queryClient.setQueryData<Page<SessionSummary>>(key, (old) =>
            old ? { ...old, items: old.items.filter((s) => s.id !== session.id) } : old,
          );
          void queryClient.invalidateQueries({ queryKey: key });
          close();
        },
      },
    );
  };

  const items = query.data?.items ?? [];
  return (
    <SectionFrame
      title="Sessions"
      lead="The browsers signed in to your account. Revoke any you do not recognise."
    >
      <WriteNote />
      {query.isPending && <LoadingState label="Loading sessions" />}
      {query.isError && (
        <ErrorState
          title="Couldn't load your sessions"
          onRetry={() => {
            void query.refetch();
          }}
        />
      )}
      {query.data && items.length === 0 && (
        <EmptyState title="No sessions">
          You are not signed in anywhere else. Sign in again to see this device here.
        </EmptyState>
      )}
      {items.length > 0 && (
        <div className="overflow-x-auto">
          <table className="w-full min-w-[40rem] border-collapse text-left text-md">
            <caption className="sr-only">Your sessions</caption>
            <thead>
              <tr className="border-b border-line text-sm text-fg-2">
                <th scope="col" className="py-2 pr-4 font-medium">
                  Device
                </th>
                <th scope="col" className="py-2 pr-4 font-medium">
                  Signed in with
                </th>
                <th scope="col" className="py-2 pr-4 font-medium">
                  Created
                </th>
                <th scope="col" className="py-2 pr-4 font-medium">
                  Last active
                </th>
                <th scope="col" className="py-2 font-medium">
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {items.map((session) => {
                const device = summariseUserAgent(session.user_agent);
                return (
                  <tr key={session.id} className="border-b border-line">
                    <th scope="row" className="py-2 pr-4 font-normal">
                      <span className="flex flex-wrap items-center gap-2">
                        {device}
                        {session.current && <Pill variant="accent">This device</Pill>}
                      </span>
                      {session.ip && <span className="block text-sm text-fg-2">{session.ip}</span>}
                    </th>
                    <td className="py-2 pr-4">
                      {signInMethodLabel(session.sign_in_method, session.provider_name)}
                    </td>
                    <td className="py-2 pr-4">{formatDateTime(session.created_at)}</td>
                    <td className="py-2 pr-4">{formatDateTime(session.last_seen_at)}</td>
                    <td className="py-2 text-right">
                      <WriteGate>
                        {(disabled) => (
                          <Button
                            size="sm"
                            disabled={disabled}
                            aria-label={`Revoke ${device}${session.current ? ' (this device)' : ''}`}
                            onClick={() => {
                              setTarget(session);
                            }}
                          >
                            Revoke
                          </Button>
                        )}
                      </WriteGate>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}

      <p className="text-md text-fg-2">
        Manage how you sign in under{' '}
        <Link
          to="/settings/$section"
          params={{ section: 'account' }}
          className="text-accent-ink underline underline-offset-2"
        >
          My account
        </Link>
        .
      </p>

      <Dialog
        open={target !== null}
        onOpenChange={(open) => {
          if (!open) close();
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Revoke this session?</DialogTitle>
            <DialogDescription>
              {target?.current
                ? 'This is the session you are using. You will be signed out of this device.'
                : `${summariseUserAgent(target?.user_agent)} will be signed out and must sign in again.`}
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            {revoke.isError && (
              <p role="alert" className="text-md text-bad-ink">
                {writeErrorMessage(revoke.error, 'revoke the session')}
              </p>
            )}
          </DialogBody>
          <DialogFooter>
            <Button onClick={close}>Cancel</Button>
            <WriteGate>
              {(disabled) => (
                <Button variant="primary" disabled={disabled || revoke.isPending} onClick={confirm}>
                  {revoke.isPending ? 'Revoking…' : 'Revoke session'}
                </Button>
              )}
            </WriteGate>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </SectionFrame>
  );
}
