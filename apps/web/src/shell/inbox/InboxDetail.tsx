import { Button } from '@wrapt/ui';
import { lazy, Suspense } from 'react';
import { MarkdownText } from '@/shell/comments/MarkdownText';
import { EntityChip } from '@/shell/entity/EntityChip';
import { PersonName } from '@/shell/people/PersonName';
import { usePluginEnabled } from '@/shell/plugins/use-plugin-enabled';
import { useShellServices } from '@/shell/services';
import type { ForwardAction, InboxItem } from './api';
import { fullTime } from './time';
import { ItemActions } from './ItemActions';

const ApplyFailedPanel = lazy(() =>
  import('@/shell/review/ApplyFailedPanel').then((m) => ({ default: m.ApplyFailedPanel })),
);

export function InboxDetail({
  item,
  onAction,
  onPeek,
  onPrimary,
  onSelect,
  onClose,
}: {
  item: InboxItem;
  onAction: (action: ForwardAction, until?: Date) => void;
  onPeek: () => void;
  onPrimary: () => void;
  onSelect: () => void;
  onClose: () => void;
}) {
  const { registry, user, features } = useShellServices();
  const tasksEnabled = usePluginEnabled('tasks');
  const Custom =
    item.primary_action === 'custom'
      ? registry
          .visibleModules({ role: user.role, features })
          .find((module) => module.inbox?.[item.type_id])?.inbox?.[item.type_id]
      : undefined;
  return (
    <section aria-label="Item detail" className="flex min-w-0 flex-1 flex-col gap-4 p-5">
      <div className="flex items-start justify-between gap-3">
        <h2 className="text-xl font-semibold text-fg">{item.title}</h2>
        <Button variant="ghost" size="sm" onClick={onClose}>
          Close detail
        </Button>
      </div>
      <div className="flex flex-wrap items-center gap-2 text-sm text-fg-2">
        {item.subject_ref && <EntityChip refId={item.subject_ref} />}
        <PersonName userId={item.actor_user_id} actorKind={item.actor_kind} />
        <time dateTime={item.created_at} title={fullTime(item.created_at)}>
          {fullTime(item.created_at)}
        </time>
        {item.due_at && (
          <span>
            Due <time dateTime={item.due_at}>{fullTime(item.due_at)}</time>
          </span>
        )}
      </div>
      {item.type_id === 'review.apply_failed' && item.source_ref?.startsWith('PC-') && (
        <Suspense>
          <ApplyFailedPanel key={item.source_ref} proposalKey={item.source_ref} />
        </Suspense>
      )}
      {item.state === 'snoozed' && item.snoozed_until && (
        <p className="text-md text-fg-2">Snoozed until {fullTime(item.snoozed_until)}</p>
      )}
      {item.state === 'resolved' && (
        <p className="text-md text-fg-2">Resolved: {item.resolved_reason}</p>
      )}
      {item.state === 'done' && <p className="text-md text-fg-2">Done</p>}
      {!item.done_allowed && <p className="text-sm text-fg-2">Ends by itself</p>}
      <MarkdownText markdown={item.body_md} />
      <div className="flex items-center gap-2">
        {Custom ? (
          <Suspense>
            <Custom id={item.id} />
          </Suspense>
        ) : (
          item.subject_ref && (
            <Button size="sm" onClick={onPrimary}>
              {item.primary_action === 'reply'
                ? 'Reply'
                : item.primary_action === 'review'
                  ? 'Review'
                  : item.primary_action === 'create_task' && tasksEnabled
                    ? 'Create task'
                    : 'Open subject'}
            </Button>
          )
        )}
        <ItemActions item={item} onAction={onAction} onPeek={onPeek} onSelect={onSelect} />
      </div>
    </section>
  );
}
