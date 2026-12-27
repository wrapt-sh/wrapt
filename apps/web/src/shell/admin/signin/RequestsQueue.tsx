import {
  Button,
  Pill,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@wrapt/ui';
import { useInfiniteQuery, useMutation, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import type { StepUp } from '@/shell/auth/StepUp';
import { formatDateTime } from '@/shell/settings/format';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { writeErrorMessage } from '@/shell/states/write-error';
import { usersQuery } from '../queries';
import { Panel, Table } from '../system/shared';
import {
  approveRequest,
  denyRequest,
  isHidden,
  type ApprovalRole,
  type SignupRequest,
} from './api';
import { refreshRequests, signupPolicyQuery, signupRequestsQuery } from './queries';

const ROLES: readonly { value: ApprovalRole; label: string }[] = [
  { value: 'member', label: 'Member' },
  { value: 'guest', label: 'Guest' },
  { value: 'admin', label: 'Admin' },
];

const TAG =
  'inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

/**
 * The requests queue of Admin > Sign-in (mockup `requestsQueue`): people who asked to join in
 * Approval mode. A waiting request is approved with a role (the select starts at the default of
 * the sign-up card) or denied after a confirmation; both need a recent sign-in. The decided ones
 * follow with who decided and when, by name. The queue is hidden from a person who may not see it
 * (`404`): it says "Not available".
 */
export function RequestsQueue({
  stepUp,
  defaultRole,
}: {
  stepUp: StepUp;
  defaultRole: 'member' | 'guest';
}) {
  const { api } = useShellServices();
  const write = useWriteState();
  const pending = useInfiniteQuery(signupRequestsQuery(api, 'pending'));
  const approved = useInfiniteQuery(signupRequestsQuery(api, 'approved'));
  const denied = useInfiniteQuery(signupRequestsQuery(api, 'denied'));
  const policy = useQuery(signupPolicyQuery(api));
  const users = useQuery(usersQuery(api));
  const [chosen, setChosen] = useState<Record<string, ApprovalRole>>({});
  const [denying, setDenying] = useState<string | undefined>(undefined);
  const [failure, setFailure] = useState<string | undefined>(undefined);
  const decide = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn((decision: { id: string; role: ApprovalRole | undefined }) =>
      decision.role === undefined
        ? denyRequest(api, decision.id)
        : approveRequest(api, decision.id, decision.role),
    ),
  });

  const nameOf = (id: string | null): string | undefined =>
    id === null ? undefined : users.data?.items.find((u) => u.id === id)?.display_name;

  const run = (id: string, role: ApprovalRole | undefined) => {
    setFailure(undefined);
    decide.mutate(
      { id, role },
      {
        onSuccess: () => {
          stepUp.dismiss();
          setDenying(undefined);
          refreshRequests();
          // An approved person is a new user: read the users again so the name resolves.
          if (role !== undefined) void invalidateQueries({ queryKey: usersQuery(api).queryKey });
        },
        onError: (error) => {
          setDenying(undefined);
          if (stepUp.handle(error)) return;
          const action = role === undefined ? 'deny the request' : 'approve the request';
          setFailure(writeErrorMessage(error, action));
          refreshRequests();
        },
      },
    );
  };

  if (pending.isPending) {
    return (
      <Panel title="Requests">
        <div className="p-4">
          <LoadingState label="Loading the requests" />
        </div>
      </Panel>
    );
  }
  if (pending.isError) {
    return (
      <Panel title="Requests">
        <div className="p-4">
          {isHidden(pending.error) ? (
            <p className="text-md text-fg-2">Not available</p>
          ) : (
            <ErrorState
              title="Couldn't load the requests"
              onRetry={() => {
                void pending.refetch();
              }}
            />
          )}
        </div>
      </Panel>
    );
  }

  const waiting = pending.data.pages.flatMap((page) => page.items);
  // The decided history: approved and denied are separate lists, newest request first.
  const decided = [
    ...(approved.data?.pages.flatMap((page) => page.items) ?? []),
    ...(denied.data?.pages.flatMap((page) => page.items) ?? []),
  ].sort((a, b) => b.requested_at.localeCompare(a.requested_at));
  const historyBusy = approved.isFetchingNextPage || denied.isFetchingNextPage;
  const moreHistory = approved.hasNextPage || denied.hasNextPage;
  const historyLoading = approved.isPending || denied.isPending;
  const head = (
    <span className="text-sm text-fg-2">
      {`${String(waiting.length)}${pending.hasNextPage ? '+' : ''} waiting`}
      {policy.data?.mode === 'approval' ? '' : ' · new requests arrive only in approval mode'}
    </span>
  );
  if (waiting.length === 0 && decided.length === 0 && !historyLoading) {
    return (
      <Panel title="Requests" tools={head}>
        <p className="p-4 text-md text-fg-2">No one has asked for access.</p>
      </Panel>
    );
  }
  const busy = decide.isPending || write.disabled;

  const emailOf = (request: SignupRequest): string =>
    request.email ?? nameOf(request.user_id) ?? 'Approved person';

  return (
    <Panel title="Requests" tools={head}>
      {failure !== undefined && (
        <p role="alert" className="px-3.5 pt-3 text-md text-bad-ink">
          {failure}
        </p>
      )}
      {waiting.length === 0 ? (
        <p className="p-4 text-md text-fg-2">Nothing waiting. New requests appear here.</p>
      ) : (
        <Table label="Waiting requests" columns={['Email', 'Role', 'Requested', '']}>
          {waiting.map((request) => {
            const email = emailOf(request);
            const role = chosen[request.id] ?? defaultRole;
            return (
              <tr key={request.id}>
                <td className="font-mono">{email}</td>
                <td>
                  <Select
                    items={ROLES}
                    value={role}
                    onValueChange={(next) => {
                      if (next === null) return;
                      setChosen((old) => ({ ...old, [request.id]: next }));
                    }}
                  >
                    <SelectTrigger aria-label={`Role for ${email}`} className="w-28">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {ROLES.map((item) => (
                        <SelectItem key={item.value} value={item.value}>
                          {item.label}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </td>
                <td>{formatDateTime(request.requested_at)}</td>
                <td className="text-right">
                  {denying === request.id ? (
                    <span className="inline-flex flex-wrap items-center justify-end gap-2 text-[12.5px]">
                      <span>Deny this request?</span>
                      <Button
                        size="sm"
                        disabled={busy}
                        onClick={() => {
                          run(request.id, undefined);
                        }}
                      >
                        Deny
                      </Button>
                      <Button
                        variant="ghost"
                        size="sm"
                        onClick={() => {
                          setDenying(undefined);
                        }}
                      >
                        Cancel
                      </Button>
                    </span>
                  ) : (
                    <span className="inline-flex justify-end gap-0.5 whitespace-nowrap">
                      <Button
                        variant="primary"
                        size="sm"
                        disabled={busy}
                        aria-label={`Approve ${email}`}
                        onClick={() => {
                          run(request.id, role);
                        }}
                      >
                        Approve
                      </Button>
                      <Button
                        variant="ghost"
                        size="sm"
                        disabled={busy}
                        aria-label={`Deny ${email}`}
                        onClick={() => {
                          setDenying(request.id);
                        }}
                      >
                        Deny
                      </Button>
                    </span>
                  )}
                </td>
              </tr>
            );
          })}
        </Table>
      )}
      {pending.hasNextPage && (
        <div className="px-3.5 py-3">
          <Button
            size="sm"
            disabled={pending.isFetchingNextPage}
            onClick={() => {
              void pending.fetchNextPage();
            }}
          >
            Load more
          </Button>
        </div>
      )}
      {(decided.length > 0 || moreHistory) && (
        <div className="border-t border-line">
          <div className="px-3.5 pt-3 text-xs font-medium tracking-eyebrow text-fg-3 uppercase">
            Decided
          </div>
          <Table
            label="Decided requests"
            columns={['Email', 'Decision', 'Role', 'Decided by', 'When']}
          >
            {decided.map((request) => (
              <tr key={request.id}>
                <td className="font-mono">{emailOf(request)}</td>
                <td>
                  <Pill variant={request.status === 'approved' ? 'run' : 'done'}>
                    {request.status === 'approved' ? 'Approved' : 'Denied'}
                  </Pill>
                </td>
                <td>
                  {request.role === null ? (
                    <span className="text-fg-3">–</span>
                  ) : (
                    <span className={TAG}>{request.role}</span>
                  )}
                </td>
                <td>{nameOf(request.decided_by) ?? <span className="text-fg-3">–</span>}</td>
                <td>{formatDateTime(request.decided_at)}</td>
              </tr>
            ))}
          </Table>
          {moreHistory && (
            <div className="px-3.5 py-3">
              <Button
                size="sm"
                disabled={historyBusy}
                onClick={() => {
                  if (approved.hasNextPage) void approved.fetchNextPage();
                  if (denied.hasNextPage) void denied.fetchNextPage();
                }}
              >
                Load more
              </Button>
            </div>
          )}
        </div>
      )}
    </Panel>
  );
}
