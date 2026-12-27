import { parseRef } from '@wrapt/api-client/refs';
import { z } from 'zod';

export const GROUPS = [
  'status',
  'assignee',
  'priority',
  'type',
  'label',
  'parent',
  'due',
  'none',
] as const;
export const ORDERS = ['priority', 'manual', 'due', 'created_at', 'updated_at', 'title'] as const;
export const WINDOWS = ['1d', '7d', '14d', '30d', 'all'] as const;
export const PROPERTIES = ['priority', 'type', 'labels', 'due', 'assignee'] as const;
export const BUILTINS = [
  'all_open',
  'my_assigned',
  'my_created',
  'my_subscribed',
  'suggested',
  'overdue',
  'due_today',
  'due_this_week',
  'blocked',
  'recently_completed',
  'canceled',
  'archived',
] as const;
export const TASK_DEFAULTS = {
  view: 'board',
  q: '',
  group: 'status',
  order: 'priority',
  done: '14d',
  props: PROPERTIES.join(','),
} as const;
const flag = z
  .union([z.literal(1), z.literal('1')])
  .transform(() => 1 as const)
  .optional()
  .catch(undefined);
export const taskSearchSchema = z.object({
  view: z.enum(['board', 'list']).optional().catch(undefined),
  builtin: z.enum(BUILTINS).optional().catch(undefined),
  type: z
    .string()
    .regex(/^[a-z][a-z0-9_]*$/)
    .optional()
    .catch(undefined),
  // `me`, `none` or a person's user id (the Assignee select lists the directory).
  owner: z
    .union([z.enum(['me', 'none']), z.uuid()])
    .optional()
    .catch(undefined),
  q: z.union([z.string(), z.number(), z.boolean()]).transform(String).optional().catch(undefined),
  group: z.enum(GROUPS).optional().catch(undefined),
  // A named order or up to four `[-]field` keys; unknown fields fall back to the default order
  // when the request is built (the field catalogue stays out of the initial bundle).
  order: z
    .string()
    .regex(/^-?[a-z][a-z0-9_.]*(?:,-?[a-z][a-z0-9_.]*){0,3}$/)
    .optional()
    .catch(undefined),
  done: z.enum(WINDOWS).optional().catch(undefined),
  suggested: flag,
  // A link from before the Project property was removed may still list `project`: it is dropped.
  props: z
    .string()
    .transform((value) =>
      value
        .split(',')
        .filter((p) => p !== 'project')
        .join(','),
    )
    .refine(
      (value) =>
        value === '' || value.split(',').every((p) => PROPERTIES.some((known) => known === p)),
    )
    .optional()
    .catch(undefined),
  saved: z.string().min(1).max(200).optional().catch(undefined),
  new: flag,
  // From a note's "Turn into task" (UI5 D8) or an Inbox "Create task" item: prefill the New task
  // title and link the entity (any ADR-0008 key ref, with child and anchor).
  title: z.string().min(1).max(200).optional().catch(undefined),
  from: z
    .string()
    .refine((value) => {
      const parsed = parseRef(value);
      return parsed.ok && parsed.value.type === 'key';
    })
    .optional()
    .catch(undefined),
});
export type TaskSearch = z.infer<typeof taskSearchSchema>;
export type NewTaskPrefill = Partial<import('../types').CreateTask>;
export type ChangeTaskSearch = (patch: Partial<TaskSearch>) => void;
