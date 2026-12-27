import { Button, Icon, StatusGlyph } from '@wrapt/ui';
import { useQueries } from '@tanstack/react-query';
import { Lock, Plus } from 'lucide-react';
import { EntityChip, usePeek, usePluginEnabled } from '@/shell/sdk';
import { actionStateLabel, fmtDay, taskStatusLabel } from '../format';
import { useActionItems } from '../hooks/useActionItems';
import { useActionsSearch } from '../hooks/useActionsSearch';
import { meetingQuery } from '../requests';
import { filtersOfActions, type ActionsSearch } from '../search-params';
import type { ActionItemRow } from '../types';
import { PersonDot } from './AvatarStack';
import { FilterChip } from './FilterChip';
import { TaskStatusGlyph } from './TaskStatusGlyph';
import { useTaskFacts } from './TaskLine';

const FAINT = 'text-xs text-fg-3';
const TH =
  'border-b border-line px-2.5 py-1.5 text-left text-[11.5px] font-medium whitespace-nowrap text-fg-3';
const TD = 'border-b border-line px-2.5 py-2 align-middle group-last/row:border-b-0';

/** A suggestion is not a task yet: Tasks decides, through its own panel. */
const notYet = (row: ActionItemRow): boolean => row.state === 'suggested';

/** The mockup's "Not a task yet" circle: the dashed backlog look, with its name. */
function NotATask({ state }: { state: string }) {
  return (
    <StatusGlyph
      status="backlog"
      label={state === 'suggested' ? 'Not a task yet' : actionStateLabel(state)}
    />
  );
}

function LinkedRow({ row, isPrivate }: { row: ActionItemRow; isPrivate: boolean }) {
  const taskRef = row.task_ref ?? undefined;
  const tasksOn = usePluginEnabled('tasks');
  const facts = useTaskFacts(taskRef ?? '', row.text);
  const peek = usePeek();
  // Only an accepted item has a task; a dismissed suggestion's task is gone with it.
  const linked = tasksOn && taskRef !== undefined && row.state === 'accepted';
  const offer = tasksOn && notYet(row) && row.owner_side !== 'external';
  return (
    <tr className="group/row" data-state={row.state}>
      <td className={`${TD} w-5`}>
        {linked ? (
          <TaskStatusGlyph status={facts.status ?? 'todo'} />
        ) : (
          <NotATask state={row.state} />
        )}
      </td>
      <td className={`${TD} min-w-60`}>
        <span className="inline-flex items-center gap-2">
          <span className={row.state === 'dismissed' ? 'text-fg-3 line-through' : undefined}>
            {row.text}
          </span>
          {isPrivate && (
            <span
              role="img"
              aria-label="Private meeting"
              title="Private: only the people in the meeting can see this"
              className="flex text-fg-3"
            >
              <Icon icon={Lock} size={12} />
            </span>
          )}
        </span>
      </td>
      <td className={TD}>
        {row.owner && (
          <span role="img" aria-label={`Owner: ${row.owner.name}`} className="inline-flex">
            <PersonDot
              person={{
                name: row.owner.name,
                external: row.owner.external,
                user_id: row.owner.user_id ?? null,
              }}
            />
          </span>
        )}
      </td>
      <td className={`${TD} whitespace-nowrap`}>
        <span className="inline-flex items-center gap-1.5">
          <EntityChip refId={row.meeting} title={row.meeting_title} className="min-w-0" />
          {row.meeting_at && <span className={FAINT}>{fmtDay(row.meeting_at)}</span>}
        </span>
      </td>
      <td className={`${TD} whitespace-nowrap`}>
        {linked ? (
          <span className="inline-flex items-center gap-1.5">
            <EntityChip refId={taskRef} className="min-w-0" />
            {facts.status && <span className={FAINT}>{taskStatusLabel(facts.status)}</span>}
          </span>
        ) : offer ? (
          <Button
            size="sm"
            variant="primary"
            disabled={!taskRef}
            title={taskRef ? undefined : 'Tasks does not have this suggestion yet'}
            onClick={(e) => {
              if (taskRef) void peek.open(taskRef, { invoker: e.currentTarget });
            }}
          >
            <Icon icon={Plus} size={14} />
            Create task
          </Button>
        ) : (
          <span className={FAINT}>{actionStateLabel(row.state)}</span>
        )}
      </td>
    </tr>
  );
}

const OWNERS = [
  { id: 'me', label: 'Mine' },
  { id: 'all', label: 'Everyone' },
] as const;

const KINDS = [
  { id: 'suggested', label: 'Not yet tasks' },
  { id: 'accepted', label: 'Tasks' },
  { id: undefined, label: 'All' },
] as const;

/**
 * The Action items sub-tab (mockup `meetingActionsBody`): one panel with the action items of every
 * recorded call, the ones that are not tasks yet first. D23 adds "Mine" as the default and a state
 * filter, both in the URL.
 */
export function ActionItemsTable({ search }: { search: ActionsSearch }) {
  const setSearch = useActionsSearch();
  const list = useActionItems(filtersOfActions(search));
  // The lock: the item row does not say whether its meeting is private, the meeting does. Each
  // distinct meeting is read through the page's own query (the cache is shared); no lock until known.
  const keys = [...new Set(list.items.map((row) => row.meeting))];
  const privateKeys = useQueries({
    queries: keys.map((key) => meetingQuery(key)),
    combine: (results) => new Set(keys.filter((_, i) => results[i]?.data?.private === true)),
  });
  const owner = search.owner ?? 'me';
  const pending = list.items.filter(notYet).length;
  const total = `${String(list.items.length)}${list.hasMore ? '+' : ''}`;
  return (
    <div className="px-6 pt-5 pb-8">
      <section
        aria-labelledby="action-items-heading"
        className="min-w-0 rounded-md border border-line bg-surface shadow-sm"
      >
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2 px-3.5 py-2">
          <h2 id="action-items-heading" className="text-[13px] font-semibold">
            Action items from recorded calls
          </h2>
          <div role="group" aria-label="Whose items" className="flex items-center gap-1.5">
            {OWNERS.map((o) => (
              <FilterChip
                key={o.id}
                active={owner === o.id}
                onClick={() => {
                  setSearch({ owner: o.id === 'me' ? undefined : o.id });
                }}
              >
                {o.label}
              </FilterChip>
            ))}
          </div>
          <div role="group" aria-label="Kind of item" className="flex items-center gap-1.5">
            {KINDS.map((k) => (
              <FilterChip
                key={k.label}
                active={search.state === k.id}
                onClick={() => {
                  setSearch({ state: k.id });
                }}
              >
                {k.label}
              </FilterChip>
            ))}
          </div>
          <span className="flex-1" />
          {list.status === 'success' && (
            <span className="text-sm text-fg-3">
              {pending} not yet tasks · {total} in total
            </span>
          )}
        </div>
        <div className="overflow-x-auto px-3.5 pb-3.5">
          {list.status === 'pending' && (
            <div
              role="status"
              aria-label="Loading action items"
              className="h-24 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
            />
          )}
          {list.status === 'error' && (
            <div role="alert" className="flex flex-col items-start gap-2 py-2 text-sm text-fg-2">
              <span>Could not load the action items.</span>
              <Button size="sm" onClick={list.refetch}>
                Try again
              </Button>
            </div>
          )}
          {list.status === 'success' &&
            (list.items.length === 0 ? (
              <p className="py-1.5 text-md text-fg-3">No action items.</p>
            ) : (
              <table className="w-full border-collapse text-[12.5px]">
                <thead>
                  <tr>
                    <th className={TH}>
                      <span className="sr-only">State</span>
                    </th>
                    <th className={TH}>Action item</th>
                    <th className={TH}>Owner</th>
                    <th className={TH}>From</th>
                    <th className={TH}>Task</th>
                  </tr>
                </thead>
                <tbody>
                  {list.items.map((row) => (
                    <LinkedRow key={row.id} row={row} isPrivate={privateKeys.has(row.meeting)} />
                  ))}
                </tbody>
              </table>
            ))}
          {list.hasMore && (
            <div className="pt-2.5">
              <Button size="sm" variant="ghost" onClick={list.more}>
                Show more
              </Button>
            </div>
          )}
        </div>
      </section>
    </div>
  );
}
