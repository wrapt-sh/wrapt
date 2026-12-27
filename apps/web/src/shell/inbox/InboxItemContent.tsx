import { cn } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Suspense } from 'react';
import { connectionsQuery } from '@/shell/integrations/queries';
import { useShellServices } from '@/shell/services';
import { PersonName } from '@/shell/people/PersonName';
import { ProjectIdChip } from './ProjectIdChip';
import type { InboxItem } from './api';
import { foldedLabel, groupLabel, overflowLabel } from './rows';
import { severityLabels } from './labels';
import { fullTime, relativeTime } from './time';

const CONNECTION_REF = 'integrations:connection:';

/** The destination a connection item sends the viewer to, from the cached connections (never the raw ref). */
export function useSubjectLabel(item: InboxItem): string | null {
  const { api, user } = useShellServices();
  const isConnection = item.subject_ref?.startsWith(CONNECTION_REF) ?? false;
  const cached = useQuery({ ...connectionsQuery(api), enabled: false });
  if (!isConnection) return item.subject_ref ?? null;
  const id = item.subject_ref?.slice(CONNECTION_REF.length);
  const found = cached.data?.find((c) => c.id === id);
  const org = found ? found.scope_kind === 'org' : user.role === 'admin';
  return org ? 'Admin → Integrations' : 'Settings → My connections';
}

/** `project_id` arrives with PJ1b; until the generated client has it the row reads it through this. */
type ProjectItem = InboxItem & { project_id?: string | null };

const severityBars = { bad: 'bg-bad', warn: 'bg-warn', info: 'bg-s1' };

/** The same severity, title and metadata in an Inbox grid cell or a Home list row. */
export function InboxItemContent({ item }: { item: InboxItem }) {
  const { registry, user, features } = useShellServices();
  const Renderer = registry
    .visibleModules({ role: user.role, features })
    .find((module) => module.inbox?.[item.type_id])?.inbox?.[item.type_id];
  const subject = useSubjectLabel(item);
  const isConnection = item.subject_ref?.startsWith(CONNECTION_REF) ?? false;
  const title = item.overflow ? overflowLabel(item) : item.title;
  const projectId = (item as ProjectItem).project_id;
  // The chip hides itself with one project or an unknown id (`mockup` `.prj-chip`, PRD-14 PRJ-FR-40).
  const chip = projectId ? <ProjectIdChip projectId={projectId} /> : null;
  return (
    <>
      <span
        aria-hidden="true"
        className={cn('absolute inset-y-2 left-0 w-0.5 rounded-full', severityBars[item.severity])}
      />
      <span className="sr-only">{severityLabels[item.severity]}. </span>
      <div className="flex items-center gap-1.5">
        {Renderer && !item.overflow ? chip : null}
        <span className="truncate font-medium text-fg">{title}</span>
        {groupLabel(item) && <span className="shrink-0 text-xs text-fg-2">{groupLabel(item)}</span>}
        {!item.overflow && foldedLabel(item) && (
          <span className="shrink-0 text-xs text-fg-2">{foldedLabel(item)}</span>
        )}
        {!item.done_allowed && <span className="shrink-0 text-xs text-fg-2">Ends by itself</span>}
        {item.seen_at == null && (
          <span className="inline-flex shrink-0 items-center">
            <span aria-hidden="true" className="size-1.5 rounded-full bg-primary" />
            <span className="sr-only">Unread</span>
          </span>
        )}
      </div>
      {!item.overflow && (
        <Suspense fallback={<span className="text-sm text-fg-2">{subject}</span>}>
          {Renderer ? (
            <Renderer id={item.id} />
          ) : (
            <div className="truncate text-sm text-fg-2">
              {chip}
              {subject && (
                <>
                  <span className={isConnection ? undefined : 'font-mono'}>{subject}</span> ·{' '}
                </>
              )}
              <PersonName userId={item.actor_user_id} actorKind={item.actor_kind} /> ·{' '}
              <time dateTime={item.created_at} title={fullTime(item.created_at)}>
                {relativeTime(item.created_at)}
              </time>
              {item.due_at && (
                <>
                  {' '}
                  · Due{' '}
                  <time dateTime={item.due_at} title={fullTime(item.due_at)}>
                    {relativeTime(item.due_at)}
                  </time>
                </>
              )}
            </div>
          )}
        </Suspense>
      )}
    </>
  );
}
