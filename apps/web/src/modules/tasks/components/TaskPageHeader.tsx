import { Button, Icon } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { ChevronLeft, ChevronRight, Star } from 'lucide-react';
import type { ReactNode } from 'react';
import { useFavourites, useToggleFavourite } from '../hooks/use-task-actions';
import { useAdoptPeekContext, useTaskContext, useTaskContextId } from '../hooks/use-task-context';

/**
 * The page's top bar: breadcrumb (Tasks, key and title), star, the "..." menu and, when a list
 * opened this task, its position with previous and next. The peek has no header bar.
 */
export function TaskPageHeader({
  taskKey,
  title,
  menu,
}: {
  taskKey: string;
  title: string;
  menu?: ReactNode;
}) {
  // The star is the task favourite: per person on the server, the same as the context menu's.
  const starred = useFavourites().has(taskKey);
  const toggleFavourite = useToggleFavourite(taskKey);
  useAdoptPeekContext(taskKey);
  const ctx = useTaskContext(taskKey, useTaskContextId(), true);
  return (
    <header className="flex min-h-10 items-center gap-2 border-b border-line px-4 py-1.5 text-md md:px-6">
      <nav aria-label="Breadcrumb" className="flex min-w-0 flex-1 items-center gap-1.5">
        <Link to="/tasks" className="shrink-0 text-fg-2 hover:text-fg">
          Tasks
        </Link>
        <span aria-hidden="true" className="text-fg-3">
          ›
        </span>
        <span className="shrink-0 font-mono text-sm text-fg-2">{taskKey}</span>
        <span aria-current="page" className="min-w-0 truncate">
          {title}
        </span>
        <Button
          size="sm"
          variant="ghost"
          aria-pressed={starred}
          aria-label={starred ? `Unstar ${taskKey}` : `Star ${taskKey}`}
          onClick={() => {
            void toggleFavourite();
          }}
        >
          <Icon
            icon={Star}
            size={14}
            className={starred ? 'fill-current text-warn-ink' : 'text-fg-3'}
          />
        </Button>
        {menu}
      </nav>
      {ctx.position !== null && ctx.total !== null && (
        <div className="flex shrink-0 items-center gap-1 text-sm text-fg-2">
          <span aria-label={`Task ${String(ctx.position)} of ${String(ctx.total)}`}>
            {ctx.position} / {ctx.total}
          </span>
          <Button
            size="sm"
            variant="ghost"
            aria-label="Previous task"
            disabled={ctx.prevKey === null}
            onClick={ctx.goPrev}
          >
            <Icon icon={ChevronLeft} size={14} />
          </Button>
          <Button
            size="sm"
            variant="ghost"
            aria-label="Next task"
            disabled={ctx.nextKey === null}
            onClick={ctx.goNext}
          >
            <Icon icon={ChevronRight} size={14} />
          </Button>
        </div>
      )}
    </header>
  );
}
