import { Icon, buttonVariants } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { FlaskConical } from 'lucide-react';
import type { TaskExtraProps } from '@/shell/sdk';
import { taskExperimentsQuery } from '../requests';
import { rowResult } from './AbRow';
import { StatusPill } from './StatusPill';
import { outcomeOf } from '../format';

/**
 * The A/B test of a task, in the task drawer (mockup `tvAb`: the heading "A/B test", a link row
 * with the key, title, status pill and lift) or, on an `ab` task without one, the *Set up the
 * A/B test* button that opens the New A/B test modal with the task as its origin.
 */
export function TaskExperimentSection({ taskKey, taskType, taskTitle }: TaskExtraProps) {
  const tests = useQuery(taskExperimentsQuery(taskKey));
  const items = tests.data?.items ?? [];
  if (tests.status !== 'success') return null;
  if (items.length === 0 && taskType !== 'ab') return null;
  return (
    <section aria-labelledby="task-ab-heading" className="flex flex-col gap-2" id="ab-test">
      <h3 id="task-ab-heading" className="text-md font-semibold">
        A/B test
      </h3>
      {items.map((e) => {
        const result = rowResult(e);
        return (
          <Link
            key={e.key}
            to="/ab/$ref"
            params={{ ref: e.key }}
            className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-1.75 text-left text-md hover:bg-hover"
          >
            <Icon icon={FlaskConical} size={14} />
            <span className="font-mono text-xs font-medium text-fg-3 tabular-nums">{e.key}</span>
            <span className="min-w-0 flex-1 truncate">{e.title}</span>
            <StatusPill status={e.status} decision={outcomeOf(e)} />
            {result ? (
              <span className="text-sm text-fg-3" title={result.title}>
                {result.text}
              </span>
            ) : null}
          </Link>
        );
      })}
      {items.length === 0 ? (
        <div>
          <Link
            to="/ab"
            search={{ new: 1, task: taskKey, title: taskTitle }}
            className={buttonVariants({ variant: 'default', size: 'sm' })}
          >
            <Icon icon={FlaskConical} size={14} />
            Set up the A/B test
          </Link>
        </div>
      ) : null}
    </section>
  );
}

/** The chip of a task card or row: the key and status of the test the task proposed. */
export function TaskExperimentChip({ taskKey }: TaskExtraProps) {
  const tests = useQuery(taskExperimentsQuery(taskKey));
  const first = tests.data?.items[0];
  if (!first) return null;
  return (
    <span
      className="inline-flex items-center gap-1 text-xs text-fg-3"
      title={`${first.key}: ${first.title}`}
    >
      <Icon icon={FlaskConical} size={12} />
      {first.key}
    </span>
  );
}
