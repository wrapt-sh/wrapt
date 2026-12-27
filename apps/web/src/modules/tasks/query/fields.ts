import type { QueryOp } from '../types';
import { STATUSES } from '../model/status';
import { PRIORITIES } from '../model/priority';

export type FieldType =
  | 'text'
  | 'enum'
  | 'number'
  | 'decimal'
  | 'date'
  | 'instant'
  | 'user'
  | 'ref'
  | 'text_array'
  | 'bool'
  | 'links';
export interface QueryField {
  name: string;
  label?: string;
  type: FieldType;
  operators: readonly QueryOp[];
  nullable: boolean;
  sortable: boolean;
  groupable: boolean;
  values?: readonly string[];
  prefixes?: readonly string[];
}
const operators: Record<FieldType, readonly QueryOp[]> = {
  text: ['eq', 'neq', 'contains', 'starts_with'],
  enum: ['eq', 'neq', 'in', 'not_in'],
  number: ['eq', 'lt', 'lte', 'gt', 'gte', 'between'],
  decimal: ['eq', 'lt', 'lte', 'gt', 'gte', 'between'],
  date: ['eq', 'lt', 'lte', 'gt', 'gte', 'between'],
  instant: ['eq', 'lt', 'lte', 'gt', 'gte', 'between'],
  user: ['eq', 'neq', 'in', 'not_in'],
  ref: ['eq', 'neq', 'in', 'not_in'],
  text_array: ['contains_any', 'contains_all', 'contains_none', 'is_empty'],
  bool: ['eq', 'neq'],
  links: ['has'],
};
function define(
  name: string,
  type: FieldType,
  options: Partial<Omit<QueryField, 'name' | 'type' | 'operators'>> = {},
): QueryField {
  return {
    name,
    type,
    sortable: false,
    groupable: false,
    nullable: false,
    ...options,
    operators: options.nullable ? [...operators[type], 'is_null'] : operators[type],
  };
}

/** WK1a plan D9; source_kind's values remain server-defined until its registry ships. */
export const FIELDS: readonly QueryField[] = [
  define('title', 'text', { sortable: true }),
  define('status', 'enum', { groupable: true, values: STATUSES }),
  define('status_category', 'enum', {
    groupable: true,
    values: ['triage', 'backlog', 'unstarted', 'started', 'completed', 'canceled'],
  }),
  define('type', 'enum', {
    groupable: true,
    values: ['dev', 'ab', 'sales', 'mkt', 'infra', 'harness'],
  }),
  define('priority', 'enum', { groupable: true, values: PRIORITIES }),
  define('priority_rank', 'number', { sortable: true }),
  define('assignee', 'user', { nullable: true, groupable: true }),
  define('creator', 'user'),
  define('labels', 'text_array', { groupable: true }),
  define('due', 'date', { nullable: true, sortable: true, groupable: true }),
  define('created_at', 'instant', { sortable: true }),
  define('updated_at', 'instant', { sortable: true }),
  define('completed_at', 'instant', { nullable: true, sortable: true }),
  define('canceled_at', 'instant', { nullable: true, sortable: true }),
  define('archived_at', 'instant', { nullable: true, sortable: true }),
  define('parent', 'ref', { nullable: true, prefixes: ['T'], groupable: true }),
  define('has_children', 'bool'),
  define('blocked', 'bool'),
  define('subscribed', 'bool'),
  define('source_kind', 'enum', { groupable: true }),
  define('source_ref', 'text', { nullable: true }),
  define('visibility', 'enum', { values: ['org', 'restricted'] }),
  define('custom.kind', 'enum', {
    nullable: true,
    groupable: true,
    values: ['feature', 'bug', 'chore', 'spike'],
  }),
  define('custom.surface', 'enum', {
    nullable: true,
    groupable: true,
    values: ['web', 'app', 'email', 'api', 'other'],
  }),
  define('custom.repos', 'text_array'),
  define('has_pr', 'bool'),
  /** A set of the task's pull-request states (WK3 D12): array operators, no sort or group. */
  define('pr_state', 'text_array', { values: ['draft', 'open', 'merged', 'closed'] }),
  define('custom.expected_effect', 'decimal', {
    label: 'Expected effect (%)',
    nullable: true,
    sortable: true,
  }),
  define('rank', 'text', { sortable: true }),
  define('linked', 'links'),
];
export const field = (name: string): QueryField | undefined =>
  FIELDS.find((entry) => entry.name === name);
