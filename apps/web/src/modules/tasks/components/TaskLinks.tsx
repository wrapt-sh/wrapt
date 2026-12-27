import { Button, Icon, Menu, MenuContent, MenuItem, MenuTrigger } from '@wrapt/ui';
import { Plus } from 'lucide-react';
import { Suspense } from 'react';
import { Backlinks, EntityRow, useEntity, useWriteState } from '@/shell/sdk';
import type { Source, TaskSummary } from '../types';
import { TaskLoading } from './TaskLoading';
import { TaskPullRequests } from './TaskPullRequests';
import { TaskRelations } from './TaskRelations';

/** What the task came from: the meeting, note or page, and the words it was taken from. */
function SourceRow({ source }: { source: Source }) {
  const entity = useEntity(source.ref);
  const title = (entity.data as { title?: unknown } | undefined)?.title;
  const refId = `${source.ref}${source.anchor ?? ''}`;
  const named = typeof title === 'string' && title !== '';
  return (
    <div id="came-from" role="group" aria-label="Came from">
      <EntityRow
        refId={refId}
        meta={named ? `Came from · ${refId}` : 'Came from'}
        title={named ? title : refId}
      />
      {source.excerpt && (
        <blockquote
          title={source.excerpt}
          className="mt-0.5 mb-1 ml-2 line-clamp-3 border-l-2 border-line-2 pl-3 text-sm leading-4.25 whitespace-pre-wrap text-fg-2"
        >
          {source.excerpt}
        </blockquote>
      )}
    </div>
  );
}

/**
 * Everything the task points at, in the rail (mockup `tvLinks`): what it came from, its relations,
 * pull requests and branches, and the pages that attach or mention it. Each part keeps its own data
 * and mutations; the "+" menu is the single place to add one. The panel holds what the menu opens,
 * because this list moves below the work on a narrow window.
 */
export function TaskLinks({
  task,
  source,
  loaded,
  canAttach,
  link,
  onLinkChange,
  onAttach,
  onRelate,
}: {
  task: TaskSummary;
  /** Where the task came from (a meeting, a note); `undefined` until the full task loaded. */
  source: Source | null | undefined;
  loaded: boolean;
  /** The viewer may see and add files. */
  canAttach: boolean;
  /** The pull request URL being typed; `null` while its field is closed. */
  link: string | null;
  onLinkChange: (link: string | null) => void;
  onAttach: () => void;
  onRelate: () => void;
}) {
  const write = useWriteState();
  return (
    <section id="resources" aria-labelledby="task-links-heading" className="group/links min-w-0">
      <div className="mb-1 flex min-h-5 items-center justify-between gap-2">
        <h3 id="task-links-heading" className="text-sm font-medium text-fg-3">
          Links
        </h3>
        <Menu>
          <MenuTrigger
            render={<Button size="icon-sm" variant="ghost" className="-my-1 -mr-1.5" />}
            aria-label="Add link"
            disabled={write.disabled}
            title={write.label ?? 'Add link'}
          >
            <Icon icon={Plus} size={14} />
          </MenuTrigger>
          <MenuContent>
            <MenuItem
              onClick={() => {
                onLinkChange('');
              }}
            >
              Link pull request
            </MenuItem>
            <MenuItem onClick={onRelate}>Add relation</MenuItem>
            <MenuItem disabled={!canAttach} onClick={onAttach}>
              Attach file
            </MenuItem>
          </MenuContent>
        </Menu>
      </div>
      <div className="flex flex-col gap-px">
        {loaded ? source && <SourceRow source={source} /> : <TaskLoading label="Loading source" />}
        <section id="relations" aria-label="Relations" className="empty:hidden">
          <TaskRelations taskKey={task.key} />
        </section>
        <section id="pull-requests" aria-label="Pull requests" className="empty:hidden">
          <TaskPullRequests taskKey={task.key} field={{ url: link, onUrlChange: onLinkChange }} />
        </section>
        <div id="linked" className="empty:hidden">
          {/* Notes and other pages that attach or mention this task, from the shared link graph. */}
          <Suspense fallback={<TaskLoading label="Loading links" />}>
            <Backlinks
              subject={task.key}
              kinds={['mentions', 'attached']}
              title="Linked"
              emptyText=""
              variant="rows"
            />
          </Suspense>
        </div>
      </div>
      <p className="hidden text-[12.5px] text-fg-3 group-not-has-[a,input,[role=status],[role=alert]]/links:block">
        Pull requests, tasks and notes
      </p>
    </section>
  );
}
