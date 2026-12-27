import { newIdempotencyKey } from '@wrapt/api-client/query';
import type { Page, PatSummary } from '@wrapt/api-client/platform';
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
import { useState } from 'react';
import { guardedMutationFn } from '@/data/write-guard';
import { isStepUpRequired, useStepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { WriteGate, WriteNote } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import { CreateTokenDialog } from './CreateTokenDialog';
import { formatDate } from './format';
import { tokensQuery } from './queries';
import { describeScopes } from './scopes';
import { SectionFrame } from './SectionFrame';

/** SHL-FR-83: my personal access tokens. Create, list with last used, revoke (ADR-0009). */
export function TokensSection() {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const query = useQuery(tokensQuery(api));
  const stepUp = useStepUp();
  const [creating, setCreating] = useState(false);
  const [target, setTarget] = useState<PatSummary | null>(null);
  const revoke = useMutation({
    mutationFn: guardedMutationFn((v: { id: string; idempotencyKey: string }) =>
      api.revokeToken(v.id, { idempotencyKey: v.idempotencyKey }),
    ),
  });

  const closeRevoke = () => {
    setTarget(null);
    revoke.reset();
    stepUp.dismiss();
  };
  const confirmRevoke = () => {
    if (!target) return;
    const token = target;
    revoke.mutate(
      { id: token.id, idempotencyKey: newIdempotencyKey() },
      {
        onSuccess: () => {
          const key = tokensQuery(api).queryKey;
          queryClient.setQueryData<Page<PatSummary>>(key, (old) =>
            old ? { ...old, items: old.items.filter((t) => t.id !== token.id) } : old,
          );
          void queryClient.invalidateQueries({ queryKey: key });
          closeRevoke();
        },
        onError: (error) => {
          stepUp.handle(error);
        },
      },
    );
  };

  const items = query.data?.items ?? [];
  const create = (
    <WriteGate>
      {(disabled) => (
        <Button
          variant="primary"
          disabled={disabled}
          onClick={() => {
            setCreating(true);
          }}
        >
          Create token
        </Button>
      )}
    </WriteGate>
  );
  return (
    <SectionFrame
      title="Tokens"
      lead="Personal access tokens let the CLI and agents act as you, within their scopes. A token is shown once, when you create it."
      actions={create}
    >
      <WriteNote />
      {query.isPending && <LoadingState label="Loading tokens" />}
      {query.isError && (
        <ErrorState
          title="Couldn't load your tokens"
          onRetry={() => {
            void query.refetch();
          }}
        />
      )}
      {query.data && items.length === 0 && (
        <EmptyState title="No tokens yet">
          Create one to use the wrapt CLI or to give an agent your access.
        </EmptyState>
      )}
      {items.length > 0 && (
        <div className="overflow-x-auto">
          <table className="w-full min-w-[44rem] border-collapse text-left text-md">
            <caption className="sr-only">Your personal access tokens</caption>
            <thead>
              <tr className="border-b border-line text-sm text-fg-2">
                <th scope="col" className="py-2 pr-4 font-medium">
                  Name
                </th>
                <th scope="col" className="py-2 pr-4 font-medium">
                  Scopes
                </th>
                <th scope="col" className="py-2 pr-4 font-medium">
                  Created
                </th>
                <th scope="col" className="py-2 pr-4 font-medium">
                  Expires
                </th>
                <th scope="col" className="py-2 pr-4 font-medium">
                  Last used
                </th>
                <th scope="col" className="py-2 font-medium">
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {items.map((token) => (
                <tr key={token.id} className="border-b border-line">
                  <th scope="row" className="py-2 pr-4 font-medium">
                    {token.name}
                  </th>
                  <td className="py-2 pr-4">
                    <span className="flex flex-wrap gap-1">
                      {describeScopes(token.scopes).map((scope) => (
                        <Pill key={scope}>{scope}</Pill>
                      ))}
                    </span>
                  </td>
                  <td className="py-2 pr-4">{formatDate(token.created_at)}</td>
                  <td className="py-2 pr-4">{formatDate(token.expires_at)}</td>
                  <td className="py-2 pr-4">{formatDate(token.last_used_at)}</td>
                  <td className="py-2 text-right">
                    <WriteGate>
                      {(disabled) => (
                        <Button
                          size="sm"
                          disabled={disabled}
                          aria-label={`Revoke ${token.name}`}
                          onClick={() => {
                            setTarget(token);
                          }}
                        >
                          Revoke
                        </Button>
                      )}
                    </WriteGate>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      <CreateTokenDialog open={creating} onOpenChange={setCreating} />

      <Dialog
        open={target !== null}
        onOpenChange={(open) => {
          if (!open) closeRevoke();
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Revoke this token?</DialogTitle>
            <DialogDescription>
              {target ? `"${target.name}"` : 'This token'} stops working at once. Anything that uses
              it must be given a new token.
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            {stepUp.prompt}
            {revoke.isError && !isStepUpRequired(revoke.error) && (
              <p role="alert" className="text-md text-bad-ink">
                {writeErrorMessage(revoke.error, 'revoke the token')}
              </p>
            )}
          </DialogBody>
          <DialogFooter>
            <Button onClick={closeRevoke}>Cancel</Button>
            <WriteGate>
              {(disabled) => (
                <Button
                  variant="primary"
                  disabled={disabled || revoke.isPending}
                  onClick={confirmRevoke}
                >
                  {revoke.isPending ? 'Revoking…' : 'Revoke token'}
                </Button>
              )}
            </WriteGate>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </SectionFrame>
  );
}
