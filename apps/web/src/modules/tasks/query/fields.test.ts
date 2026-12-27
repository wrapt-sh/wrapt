import { describe, expect, it } from 'vitest';
import { FIELDS, field } from './fields';
describe('Tasks field catalogue (A5, WK1a D9)', () => {
  it('mirrors every supported name and omits deferred fields', () => {
    expect(FIELDS.map((f) => f.name)).toEqual([
      'title',
      'status',
      'status_category',
      'type',
      'priority',
      'priority_rank',
      'assignee',
      'creator',
      'labels',
      'due',
      'created_at',
      'updated_at',
      'completed_at',
      'canceled_at',
      'archived_at',
      'parent',
      'has_children',
      'blocked',
      'subscribed',
      'source_kind',
      'source_ref',
      'visibility',
      'custom.kind',
      'custom.surface',
      'custom.repos',
      'has_pr',
      'pr_state',
      'custom.expected_effect',
      'rank',
      'linked',
    ]);
    expect(field('has_pr')).toMatchObject({
      type: 'bool',
      operators: ['eq', 'neq'],
      sortable: false,
      groupable: false,
    });
    expect(field('pr_state')).toMatchObject({
      type: 'text_array',
      operators: ['contains_any', 'contains_all', 'contains_none', 'is_empty'],
      sortable: false,
      groupable: false,
      values: ['draft', 'open', 'merged', 'closed'],
    });
    expect(field('custom.expected_effect')).toMatchObject({
      label: 'Expected effect (%)',
      type: 'decimal',
      nullable: true,
      sortable: true,
      groupable: false,
      operators: ['eq', 'lt', 'lte', 'gt', 'gte', 'between', 'is_null'],
    });
  });
  it('has the server’s types, operators, ordering flags, nullability and enums', () => {
    expect(FIELDS.filter((f) => f.sortable).map((f) => f.name)).toEqual([
      'title',
      'priority_rank',
      'due',
      'created_at',
      'updated_at',
      'completed_at',
      'canceled_at',
      'archived_at',
      'custom.expected_effect',
      'rank',
    ]);
    expect(FIELDS.filter((f) => f.groupable).map((f) => f.name)).toEqual([
      'status',
      'status_category',
      'type',
      'priority',
      'assignee',
      'labels',
      'due',
      'parent',
      'source_kind',
      'custom.kind',
      'custom.surface',
    ]);
    expect(field('assignee')).toMatchObject({
      type: 'user',
      nullable: true,
      operators: ['eq', 'neq', 'in', 'not_in', 'is_null'],
    });
    expect(field('blocked')).toMatchObject({
      type: 'bool',
      operators: ['eq', 'neq'],
      sortable: false,
      groupable: false,
    });
    expect(field('custom.repos')?.operators).toEqual([
      'contains_any',
      'contains_all',
      'contains_none',
      'is_empty',
    ]);
    expect(field('custom.kind')?.values).toEqual(['feature', 'bug', 'chore', 'spike']);
    expect(field('custom.surface')?.values).toEqual(['web', 'app', 'email', 'api', 'other']);
    expect(field('priority')?.values).toEqual(['urgent', 'high', 'medium', 'low', 'none']);
    expect(field('parent')?.prefixes).toEqual(['T']);
  });
  it('no longer has the project field (PJ8d)', () => {
    expect(field('project')).toBeUndefined();
  });
});
