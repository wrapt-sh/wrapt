import { newIdempotencyKey } from '@wrapt/api-client/query';
import type { InviteView } from '@wrapt/api-client/platform';
import { Button } from '@wrapt/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { notify } from '@/data/notify';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import type { StepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import { writeErrorMessage } from '@/shell/states/write-error';
import { invitesQuery, usersQuery } from '../queries';
import { resendInvite, revokeInvite } from './api';
import { copyText } from './copy';

/**
 * The actions of an invite row (mockup `obRowActions`: nobody skips
 * onboarding): Copy new link for a pending or expired invite, Revoke for a pending one. A person
 * has none. The new link goes to the clipboard and nowhere else; the old one stops working.
 */
export function RowActions({ invite, stepUp }: { invite: InviteView; stepUp: StepUp }) {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const write = useWriteState();
  const refresh = () => {
    void queryClient.invalidateQueries({ queryKey: invitesQuery(api).queryKey });
    void queryClient.invalidateQueries({ queryKey: usersQuery(api).queryKey });
  };
  // `gcTime: 0`: the answer of a resend holds the new link, which must not outlive the click.
  const resend = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn((v: { idempotencyKey: string }) =>
      resendInvite(api, invite.id, { idempotencyKey: v.idempotencyKey }),
    ),
  });
  const revoke = useMutation({
    mutationFn: guardedMutationFn((v: { idempotencyKey: string }) =>
      revokeInvite(api, invite.id, { idempotencyKey: v.idempotencyKey }),
    ),
  });
  const busy = resend.isPending || revoke.isPending;
  return (
    <span className="inline-flex justify-end gap-0.5 whitespace-nowrap">
      <Button
        variant="ghost"
        size="sm"
        disabled={write.disabled || busy}
        onClick={() => {
          resend.mutate(
            { idempotencyKey: newIdempotencyKey() },
            {
              onSuccess: (answer) => {
                stepUp.dismiss();
                void copyText(answer.link).then((copied) => {
                  notify(
                    copied
                      ? { title: 'New link copied. The old link no longer works' }
                      : {
                          title: "Couldn't copy the new link",
                          description: 'The old link no longer works. Copy a new link again.',
                        },
                  );
                  refresh();
                });
              },
              onError: (error) => {
                if (stepUp.handle(error)) return;
                notify({ title: writeErrorMessage(error, 'make a new link') });
                refresh();
              },
            },
          );
        }}
      >
        Copy new link
      </Button>
      {invite.state === 'pending' && (
        <Button
          variant="ghost"
          size="sm"
          disabled={write.disabled || busy}
          onClick={() => {
            revoke.mutate(
              { idempotencyKey: newIdempotencyKey() },
              {
                onSuccess: () => {
                  notify({ title: `Invite for ${invite.email} revoked` });
                  refresh();
                },
                onError: (error) => {
                  notify({ title: writeErrorMessage(error, 'revoke the invite') });
                  refresh();
                },
              },
            );
          }}
        >
          Revoke
        </Button>
      )}
    </span>
  );
}
