import type { TaskSummary, TaskType } from '../types';

export const storyViewer = { id: 'person-1', name: 'Maya Vale' };
export const storyClock = { now: new Date('2026-10-24T12:00:00Z'), zone: 'Europe/Belgrade' };
export const storyTypes: TaskType[] = [
  {
    key: 'dev',
    label: 'Development',
    color: '#5E6AD2', // color-check-ignore: the server's stored seed, mapped by typeColor
    icon: 'code',
    template_md: '',
    position: 1,
    archived_at: null,
    fields: [],
  },
];
export const storyRows: TaskSummary[] = [
  {
    id: 'task-1',
    key: 'T-1',
    title: 'Make onboarding easier to follow',
    status: 'todo',
    priority: 'high',
    visibility: 'org',
    type: 'dev',
    assignee_id: storyViewer.id,
    labels: [{ id: 'label-1', name: 'Product', color: '' }],
    due_date: '2026-10-23',
    parent: null,
    rank: 'a0',
    children: { total: 5, done: 3 },
    blocked: true,
    updated_at: '2026-10-24T10:00:00Z',
    version: 1,
  },
  {
    id: 'task-2',
    key: 'T-2',
    title: 'Review the workspace invitation flow',
    status: 'todo',
    priority: 'medium',
    visibility: 'org',
    type: 'dev',
    assignee_id: null,
    labels: [],
    due_date: '2026-10-25',
    parent: null,
    rank: 'a1',
    children: { total: 0, done: 0 },
    blocked: false,
    updated_at: '2026-10-24T10:00:00Z',
    version: 1,
  },
];
