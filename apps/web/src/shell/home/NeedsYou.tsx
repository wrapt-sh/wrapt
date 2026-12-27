import { newIdempotencyKey } from '@wrapt/api-client/query';
import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link, useRouter } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { guardedMutationFn } from '@/data/write-guard';
import { inboxCountsQuery, type InboxItem } from '@/shell/inbox/api';
import { useSubjectLabel } from '@/shell/inbox/InboxItemContent';
import { severityLabels } from '@/shell/inbox/labels';
import { useOpenConnection } from '@/shell/inbox/open-connection';
import { primaryActionLabel, primaryActionTarget } from '@/shell/inbox/primary-action';
import { ProjectIdChip } from '@/shell/inbox/ProjectIdChip';
import { overflowLabel, rowsForTab } from '@/shell/inbox/rows';
import { relativeTime } from '@/shell/inbox/time';
import { createInboxWrites, type InboxWrites } from '@/shell/inbox/writes';
import { usePeek } from '@/shell/peek/usePeek';
import { PersonName } from '@/shell/people/PersonName';
import { usePluginEnabled } from '@/shell/plugins/use-plugin-enabled';
import { useCurrentProject } from '@/shell/projects/selectors';
import type { Suggestion } from '@/shell/sdk/manifest';
import { useShellServices } from '@/shell/services';
import { ErrorState } from '@/shell/states/States';
import { ListLoading } from './HomeSection';
import { NEEDS_YOU_ROWS, needsYouQuery } from './queries';
import { useHomeSuggestions } from './Suggestions';

/** `project_id` arrives with PJ1b; until the generated client has it the row reads it through this. */
type ProjectItem = InboxItem & { project_id?: string | null };

/**
 * What the Needs you word needs (Home Focus plan D3, D4): the Inbox's Needs action count, the first
 * page of the tab and whether an item on it is `bad` (the word's red dot). Mounted with Home, so the
 * word has its count before its list is opened.
 */
export function useNeedsYou() {
  const { api } = useShellServices();
  const counts = useQuery(inboxCountsQuery(api));
  const query = useQuery(needsYouQuery(api));
  const items = query.data?.items ?? [];
  return {
    query,
    items,
    count: counts.isError ? undefined : counts.data?.needs_action,
    bad: items.some((item) => item.severity === 'bad'),
  };
}
export type NeedsYouData = ReturnType<typeof useNeedsYou>;

/**
 * Opens an item as the Inbox does, and marks it seen (SHL-FR-144): its primary action's target, or
 * its subject (the Inbox when there is neither). `subject` opens the subject instead, which an
 * action item's row does (its *Create task* is the action).
 */
function useOpenItem() {
  const { api, registry, user, features } = useShellServices();
  const tasksEnabled = usePluginEnabled('tasks');
  const router = useRouter();
  const peek = usePeek();
  const openConnection = useOpenConnection();
  const writes = useRef<InboxWrites | null>(null);
  useEffect(
    () => () => {
      writes.current?.dispose();
      writes.current = null;
    },
    [],
  );
  return (item: InboxItem, subject = false) => {
    const target =
      subject && item.subject_ref
        ? ({ kind: 'peek', ref: item.subject_ref } as const)
        : primaryActionTarget(
            item,
            registry
              .visibleModules({ role: user.role, features })
              .some((module) => module.inbox?.[item.type_id]),
            tasksEnabled,
          );
    if (item.seen_at == null) {
      writes.current ??= createInboxWrites({
        api: {
          ...api,
          request: <T,>(
            method: Parameters<typeof api.request>[0],
            path: Parameters<typeof api.request>[1],
            options?: Parameters<typeof api.request>[2],
          ) => guardedMutationFn(() => api.request<T>(method, path, options))(undefined),
        },
      });
      void writes.current.runWrite({
        action: 'seen',
        rows: rowsForTab([item], 'done'),
        idempotencyKey: newIdempotencyKey(),
      });
    }
    if (target.kind === 'custom' || target.kind === 'none') {
      void router.navigate({
        to: '/inbox/$tab',
        params: { tab: 'needs_action' },
        search: { item: item.id, ...(item.group_key ? { group: item.group_key } : {}) },
      } as never);
    } else if (target.kind === 'connection') void openConnection(target.id);
    else if (target.kind === 'navigate') void router.navigate({ href: target.href } as never);
    else void peek.open(target.ref);
  };
}

/** Where an item comes from, as the Inbox's row says it: its subject, who and when. */
function FromLine({ item }: { item: InboxItem }) {
  const subject = useSubjectLabel(item);
  return (
    <span className="lp-it-s">
      {subject ? <>{subject} · </> : null}
      <PersonName userId={item.actor_user_id} actorKind={item.actor_kind} /> ·{' '}
      <time dateTime={item.created_at}>{relativeTime(item.created_at)}</time>
    </span>
  );
}

function NeedRow({
  item,
  suggestion,
  open,
}: {
  item: InboxItem;
  suggestion: Suggestion | undefined;
  open: (item: InboxItem, subject?: boolean) => void;
}) {
  const tasksEnabled = usePluginEnabled('tasks');
  const current = useCurrentProject();
  const { take, dismiss } = useHomeSuggestions();
  const projectId = (item as ProjectItem).project_id;
  const title = item.overflow ? overflowLabel(item) : item.title;
  // An action item opens its meeting; Create task stands beside it (mockup `lpNeedRow`, `r.open`).
  const actionItem =
    !item.overflow &&
    item.primary_action === 'create_task' &&
    tasksEnabled &&
    item.subject_ref != null;
  const verb = primaryActionLabel(item, tasksEnabled);
  // Where it comes from, as the row says it: a connection by the screen it opens, not its id.
  const subject = useSubjectLabel(item);
  return (
    <li className="lp-it" data-ref={item.subject_ref ?? undefined} data-item={item.id}>
      <button
        type="button"
        className="lp-it-m"
        title={[title, item.overflow ? null : subject].filter(Boolean).join(' · ')}
        onClick={() => {
          open(item, actionItem);
        }}
      >
        <span aria-hidden="true" data-sev={item.severity} className={`sev ${item.severity}`} />
        <span className="sr-only">{severityLabels[item.severity]}. </span>
        <span className="lp-it-w">
          <span className="lp-it-t">{title}</span>
          {item.overflow ? null : <FromLine item={item} />}
        </span>
        {projectId && projectId !== current?.id ? <ProjectIdChip projectId={projectId} /> : null}
        {suggestion || actionItem ? null : <span className="lp-it-v">{verb}</span>}
      </button>
      {suggestion || actionItem ? (
        <span className="lp-it-a">
          {suggestion ? (
            <button
              type="button"
              className="lp-x"
              aria-label="Hide this suggestion until tomorrow"
              title="Hide this suggestion until tomorrow"
              onClick={() => {
                dismiss(suggestion);
              }}
            >
              <Icon icon={X} size={14} />
            </button>
          ) : null}
          {actionItem ? (
            <Button
              variant="ghost"
              size="sm"
              onClick={() => {
                open(item);
              }}
            >
              {verb}
            </Button>
          ) : null}
          {suggestion ? (
            <Button
              size="sm"
              title={`${suggestion.title}. Fills the box; you send it.`}
              onClick={() => {
                take(suggestion);
              }}
            >
              {suggestion.verb}
            </Button>
          ) : null}
        </span>
      ) : null}
    </li>
  );
}

/**
 * Needs you, opened from its word (mockup `lpNeeds`, `lpNeedRow`; PRD-00 SHL-FR-144, Home Focus
 * plan D4): the person's open items in Needs action order, one line each with its severity, the
 * title, where it comes from, another project's chip and at the end its action, or the suggestion
 * about it. The first five, and any later item with a suggestion; then *Show N more* and *Inbox*
 * with the count.
 */
export function NeedsYouList({ needs }: { needs: NeedsYouData }) {
  const { cards } = useHomeSuggestions();
  const open = useOpenItem();
  const [more, setMore] = useState(false);
  const { query, items, count } = needs;

  if (query.isError) {
    return (
      <div className="lp-fold-state">
        <ErrorState
          title="Couldn't load items"
          onRetry={() => {
            void query.refetch();
          }}
        />
      </div>
    );
  }
  if (query.isPending) return <ListLoading label="Loading items…" />;

  // Each suggestion stands on the first item about its ref (mockup `lpNeeds`).
  const used = new Set<Suggestion>();
  const all = items.map((item) => {
    const suggestion = item.subject_ref
      ? cards.find((c) => c.ref === item.subject_ref && !used.has(c))
      : undefined;
    if (suggestion) used.add(suggestion);
    return { item, suggestion };
  });
  const rows = more ? all : all.filter((row, i) => i < NEEDS_YOU_ROWS || row.suggestion);
  const rest = all.length - rows.length;
  return (
    <>
      {rows.length === 0 ? (
        <p className="lp-none">Nothing needs you.</p>
      ) : (
        <ul className="lp-list">
          {rows.map(({ item, suggestion }) => (
            <NeedRow key={item.id} item={item} suggestion={suggestion} open={open} />
          ))}
        </ul>
      )}
      <div className="lp-fold-f">
        {rest > 0 || more ? (
          <button
            type="button"
            id="lp-more"
            className="lp-link"
            onClick={() => {
              setMore((now) => !now);
            }}
          >
            {more ? 'Show fewer' : `Show ${String(rest)} more`}
          </button>
        ) : null}
        <span className="spacer" />
        <Link to="/inbox/$tab" params={{ tab: 'needs_action' }} className="lp-link">
          Inbox
          {count === undefined ? null : <span className="lp-n">{count}</span>}
        </Link>
      </div>
    </>
  );
}
