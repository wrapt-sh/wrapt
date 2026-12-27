import type { Preferences, PreferencesPatchBody } from '@wrapt/api-client/platform';
import { ApiError, newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import { cn, Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useSearch } from '@tanstack/react-router';
import { useEffect, useRef, useState } from 'react';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { classLabels } from '@/shell/inbox/labels';
import type { InboxClass } from '@/shell/inbox/api';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { WriteNote } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import { PushRow } from './PushRow';
import { SectionFrame } from './SectionFrame';
import { preferencesQuery, setPreferencesQueryData } from './queries';
import { notificationTypes, validateNotificationLink } from './notification-link';

const classes: readonly InboxClass[] = [
  'assignment',
  'mention',
  'review_request',
  'action_item',
  'decision_due',
  'alert',
];
const choices = [
  { value: 'default', label: 'Default' },
  { value: 'on', label: 'On' },
  { value: 'off', label: 'Off' },
];
const channels = [
  { id: 'email_immediate', label: 'Email' },
  { id: 'email_digest', label: 'Digest' },
] as const;
interface PreferencesUpdate {
  kind: string;
  body: PreferencesPatchBody;
  version: number;
  idempotencyKey: string;
}

function unknownNotificationType(error: Error, kind: string) {
  return (
    kind.includes('.') &&
    error instanceof ApiError &&
    error.status === 422 &&
    error.code === 'validation_failed' &&
    error.problem?.errors?.some(
      (field) => field.pointer === `/notifications/${kind}` && field.code === 'unknown',
    )
  );
}

export function NotificationsSection() {
  const link = validateNotificationLink(useSearch({ strict: false }));
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const query = useQuery(preferencesQuery(api));
  const write = useWriteState();
  const [missingTypes, setMissingTypes] = useState<ReadonlySet<string>>(() => new Set());
  const linkedRow = useRef<HTMLTableRowElement>(null);
  const linkedSelect = useRef<HTMLButtonElement>(null);
  const focusedLink = useRef<string | null>(null);
  const focusTarget = link.type
    ? `${link.type}:${link.channel ?? 'email_immediate'}`
    : link.channel === 'email_digest'
      ? 'digest'
      : null;
  const type = link.type ? notificationTypes[link.type] : undefined;
  const typeLabel = `This notification: ${type?.label ?? link.type ?? ''}`;
  const save = useMutation<Preferences, Error, PreferencesUpdate>({
    mutationFn: guardedMutationFn(async (value: PreferencesUpdate): Promise<Preferences> =>
      unwrap(
        await api.request<Preferences>('PATCH', '/api/v1/me/preferences', {
          body: value.body,
          ifMatch: `"${String(value.version)}"`,
          idempotencyKey: value.idempotencyKey,
        }),
      ),
    ),
    onSuccess: (preferences) => {
      setPreferencesQueryData(preferences, queryClient);
    },
    onError: (error, value) => {
      if (error instanceof ApiError && error.status === 412) void query.refetch();
      if (unknownNotificationType(error, value.kind)) {
        setMissingTypes((previous) => new Set([...previous, value.kind]));
      }
    },
  });

  useEffect(() => {
    if (!focusTarget) {
      focusedLink.current = null;
      return;
    }
    if (
      !query.isSuccess ||
      write.disabled ||
      focusedLink.current === focusTarget ||
      !linkedSelect.current
    )
      return;
    linkedSelect.current.focus();
    linkedRow.current?.scrollIntoView({ block: 'nearest' });
    focusedLink.current = focusTarget;
  }, [focusTarget, query.isSuccess, write.disabled]);

  function channelChoices(kind: string, label: string, unavailable = false) {
    return channels.map((channel) => {
      const enabled = query.data?.notifications[kind]?.[channel.id];
      const target = link.type
        ? kind === link.type && channel.id === (link.channel ?? 'email_immediate')
        : link.channel === 'email_digest' && kind === classes[0] && channel.id === 'email_digest';
      return (
        <td key={channel.id} className="py-3 pr-4">
          <Select
            items={choices}
            value={enabled === true ? 'on' : enabled === false ? 'off' : 'default'}
            disabled={unavailable || write.disabled || save.isPending}
            onValueChange={(value) => {
              if (value === null || unavailable || write.disabled || save.isPending || !query.data)
                return;
              save.mutate({
                kind,
                body: {
                  notifications: {
                    [kind]: {
                      [channel.id]: value === 'on' ? true : value === 'off' ? false : null,
                    },
                  },
                },
                version: query.data.version,
                idempotencyKey: newIdempotencyKey(),
              });
            }}
          >
            <SelectTrigger
              ref={target ? linkedSelect : undefined}
              aria-label={`${channel.label} for ${label}`}
              aria-describedby={
                write.disabled
                  ? 'notification-write-state'
                  : focusTarget
                    ? 'notification-link-note'
                    : undefined
              }
              className="min-w-24"
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {choices.map((choice) => (
                <SelectItem key={choice.value} value={choice.value}>
                  {choice.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </td>
      );
    });
  }

  return (
    <SectionFrame title="Notifications">
      <p className="text-md text-fg-2">
        Default uses each notification’s usual delivery. In-app notifications are always on.
      </p>
      {focusTarget && (
        <p id="notification-link-note" className="text-md text-fg-2">
          You followed a link from an email. Turn this notification off here.
        </p>
      )}
      <div id="notification-write-state">
        <WriteNote />
      </div>
      <PushRow />
      {query.isPending ? (
        <LoadingState label="Loading notification preferences" />
      ) : query.isError ? (
        <ErrorState
          title="Couldn't load your notification preferences"
          onRetry={() => {
            void query.refetch();
          }}
        />
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full border-collapse text-left text-md">
            <caption className="sr-only">Notification preferences</caption>
            <thead>
              <tr className="border-b border-line text-sm text-fg-2">
                {['Class', 'In-app', 'Email', 'Digest'].map((label) => (
                  <th
                    key={label}
                    scope="col"
                    className={cn(
                      'py-2 pr-4 font-medium',
                      !link.type &&
                        link.channel === 'email_digest' &&
                        label === 'Digest' &&
                        'bg-selected text-fg',
                    )}
                  >
                    {label}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {link.type && (
                <tr
                  ref={linkedRow}
                  aria-current="true"
                  className="border-b border-line bg-selected text-fg"
                >
                  <th scope="row" className="py-3 pr-4 font-normal">
                    <div className="font-medium">
                      This notification:{' '}
                      {type ? type.label : <span className="font-mono">{link.type}</span>}
                    </div>
                    <div className="text-sm text-fg-2">
                      {type?.class ? classLabels[type.class] : 'Class unavailable'}
                    </div>
                    {missingTypes.has(link.type) && (
                      <p role="status" className="mt-1 text-sm text-fg-2">
                        This notification type no longer exists, so there is nothing to turn off
                      </p>
                    )}
                  </th>
                  <td className="py-3 pr-4 text-fg-2">In-app: always on</td>
                  {channelChoices(link.type, typeLabel, missingTypes.has(link.type))}
                </tr>
              )}
              {classes.map((kind) => {
                const label = classLabels[kind];
                return (
                  <tr key={kind} className="border-b border-line">
                    <th scope="row" className="py-3 pr-4 font-normal">
                      {label}
                    </th>
                    <td className="py-3 pr-4 text-fg-2">In-app: always on</td>
                    {channelChoices(kind, label)}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
      {save.isError && !unknownNotificationType(save.error, save.variables.kind) && (
        <p role="alert" className="text-md text-bad-ink">
          {save.error instanceof ApiError && save.error.status === 412
            ? 'Your preferences changed elsewhere. Try again.'
            : writeErrorMessage(save.error, 'save your notification preferences')}
        </p>
      )}
    </SectionFrame>
  );
}
