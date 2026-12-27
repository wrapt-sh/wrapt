import type { TaskSummary } from '../types';
import type { NewTaskPrefill } from './task-search';
import type { LinkPlan } from './use-task-actions';

/** Open New task from `from`'s menu, then link the created task to it (create-then-link). */
export type NewTaskLink = LinkPlan & { from: TaskSummary };

/** What the list and board call to open New task; `link` is only set by the context menu. */
export type OpenNewTask = (prefill: NewTaskPrefill, link?: NewTaskLink) => void;
