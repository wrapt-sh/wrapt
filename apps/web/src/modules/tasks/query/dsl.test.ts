import { describe, expect, it } from 'vitest';
import { parse, print } from './dsl';
import type { Filter } from '../types';

describe('Rust DSL port (A5, D8)', () => {
  it.each([
    ['custom.expected_effect>=0.25', 'gte', 0.25],
    ['custom.expected_effect<1e-7', 'lt', 1e-7],
    ['custom.expected_effect>=-2.5E+2', 'gte', -250],
    ['custom.expected_effect:0', 'eq', 0],
    ['custom.expected_effect:-0', 'eq', -0],
    ['custom.expected_effect<=1.7976931348623157e308', 'lte', Number.MAX_VALUE],
    ['custom.expected_effect>5e-324', 'gt', Number.MIN_VALUE],
  ] as const)('parses and prints finite decimal %s (M1)', (source, op, value) => {
    const expression = { filter: { field: 'custom.expected_effect', op, value }, text: null };
    expect(parse(source)).toEqual(expression);
    const printed = print(expression);
    expect(printed).not.toBeNull();
    expect(parse(printed ?? '')).toEqual(expression);
  });
  it('round-trips decimal comma values as an OR of equalities (M1)', () => {
    const expression: { filter: Filter; text: null } = {
      filter: {
        or: [
          { field: 'custom.expected_effect', op: 'eq', value: 0.25 },
          { field: 'custom.expected_effect', op: 'eq', value: 1e-7 },
        ],
      },
      text: null,
    };
    const parsed = parse('custom.expected_effect:0.25,1e-7');
    expect(parsed).toEqual(expression);
    expect(print(expression)).toBe('custom.expected_effect:0.25,1e-7');
    expect(parse(print(expression) ?? '')).toEqual(expression);
  });
  it.each([
    '+1',
    '01',
    '.25',
    '1.',
    '1e',
    'NaN',
    'Infinity',
    '-Infinity',
    '0x10',
    '1e400',
    'today',
    '',
  ])('rejects invalid decimal %j with field and position (M1)', (value) => {
    const parsed = parse(`😀 custom.expected_effect:${value}`);
    if (!('error' in parsed)) throw new Error('Expected a decimal parse error');
    expect(parsed.error).toContain('custom.expected_effect');
    expect(parsed.position).toBe(value === '' ? 25 : 2);
    if (value !== '') expect(parsed.error).toContain('finite JSON number');
  });
  it('round-trips the generated contains_none operator as negative array terms (H1)', () => {
    const filter: Filter = {
      field: 'labels',
      op: 'contains_none',
      value: ['Product', 'Infrastructure'],
    };
    expect(parse('-labels:Product,Infrastructure')).toEqual({ filter, text: null });
    expect(print({ filter, text: null })).toBe('-labels:Product,Infrastructure');
  });
  it('parses the ADR examples, custom fields, booleans and relative comparisons', () => {
    expect(
      parse('type:ab status:todo,in_progress assignee:@me -type:mkt due<+7d "pricing page"'),
    ).toEqual({
      filter: {
        and: [
          { field: 'type', op: 'eq', value: 'ab' },
          { field: 'status', op: 'in', value: ['todo', 'in_progress'] },
          { field: 'assignee', op: 'eq', value: '@me' },
          { field: 'type', op: 'neq', value: 'mkt' },
          { field: 'due', op: 'lt', value: { relative: '+7d' } },
        ],
      },
      text: 'pricing page',
    });
    expect(parse('custom.kind:bug blocked:true -subscribed:false')).toEqual({
      filter: {
        and: [
          { field: 'custom.kind', op: 'eq', value: 'bug' },
          { field: 'blocked', op: 'eq', value: true },
          { field: 'subscribed', op: 'neq', value: false },
        ],
      },
      text: null,
    });
  });
  it('maps commas according to the field type, including text and number OR groups', () => {
    expect(parse('labels:pricing,urgent')).toMatchObject({
      filter: { field: 'labels', op: 'contains_any', value: ['pricing', 'urgent'] },
    });
    expect(parse('title:checkout,billing')).toMatchObject({
      filter: {
        or: [
          { field: 'title', op: 'contains', value: 'checkout' },
          { field: 'title', op: 'contains', value: 'billing' },
        ],
      },
    });
    expect(parse('priority_rank:1,3')).toMatchObject({
      filter: {
        or: [
          { field: 'priority_rank', op: 'eq', value: 1 },
          { field: 'priority_rank', op: 'eq', value: 3 },
        ],
      },
    });
    expect(parse('-parent:T-1,T-2')).toMatchObject({
      filter: { field: 'parent', op: 'not_in', value: ['T-1', 'T-2'] },
    });
  });
  it.each([
    ['status:', 7],
    ['status:todo,', 12],
    ['title:"unfinished', 6],
    ['title:"x"y', 9],
    ['title:"bad\\q"', 10],
    ['labels:x -title:y', 9],
    ['blocked:true,false', 0],
    ['blocked:yes', 0],
    ['blocked<true', 0],
    ['-due<today', 0],
    ['priority_rank:1.5', 0],
    ['due<today,tomorrow', 9],
    ['custom.bad:foo', 0],
    ['linked:M-1', 0],
    ['😀 bad:value', 2],
  ])('reports a character position for %s', (source, position) => {
    const parsed = parse(source);
    if (!('error' in parsed)) throw new Error('Expected a parse error');
    expect(typeof parsed.error).toBe('string');
    expect(parsed.position).toBe(position);
  });
  const corpus = [
    '',
    'plain words',
    '"status:todo"',
    'status:todo',
    '-status:done,canceled',
    'title:"two words" labels:"with,comma",urgent',
    'title:"quote\\" and \\\\ slash"',
    'priority_rank>=2 due<=today created_at>-2w updated_at<2026-10-24T00:00:00Z',
    'due:today,tomorrow',
    'title:one,two',
    'custom.kind:bug custom.repos:web,api blocked:false',
  ];
  it.each(corpus)('round-trips parse and print: %s', (source) => {
    const parsed = parse(source);
    if ('error' in parsed) throw new Error(parsed.error);
    const printed = print(parsed);
    expect(printed).not.toBeNull();
    expect(parse(printed ?? '')).toEqual(parsed);
  });
  it('refuses ASTs the DSL cannot express, including typed operators that would change meaning', () => {
    const filters: Filter[] = [
      { field: 'assignee', op: 'is_null' },
      {
        or: [
          { field: 'assignee', op: 'is_null' },
          { field: 'labels', op: 'contains_any', value: ['pricing'] },
        ],
      },
      { field: 'title', op: 'eq', value: 'exact' },
      { field: 'labels', op: 'contains_all', value: ['a', 'b'] },
      { field: 'linked', op: 'has', value: { kind: 'discussed_in', ref: 'M-1' } },
    ];
    for (const filter of filters) expect(print({ filter, text: null })).toBeNull();
    expect(print({ filter: null, text: 'status:todo "quoted"' })).toBe(
      '"status:todo \\"quoted\\""',
    );
  });
});

describe('pull-request fields (WK3 D12)', () => {
  it.each([
    ['has_pr:true', { field: 'has_pr', op: 'eq', value: true }],
    ['has_pr:false', { field: 'has_pr', op: 'eq', value: false }],
    ['pr_state:open,draft', { field: 'pr_state', op: 'contains_any', value: ['open', 'draft'] }],
    ['-pr_state:open', { field: 'pr_state', op: 'contains_none', value: ['open'] }],
  ] as const)('parses and prints %s', (source, filter) => {
    const expression = { filter: filter as Filter, text: null };
    expect(parse(source)).toEqual(expression);
    expect(print(expression)).toBe(source);
  });
});

describe('the removed project field (PJ8d)', () => {
  const id = '0192f3a0-0000-7000-8000-00000000e101';
  it('is an unknown field in typed filters', () => {
    expect(parse(`project:${id}`)).toEqual({
      error: expect.stringContaining('unknown field project') as string,
      position: 0,
    });
    expect(parse(`status:todo -project:${id}`)).toMatchObject({
      error: expect.stringContaining('unknown field project') as string,
    });
  });
  it('prints no DSL for a project condition', () => {
    const filters: Filter[] = [
      { field: 'project', op: 'eq', value: id },
      { field: 'project', op: 'in', value: [id, '0192f3a0-0000-7000-8000-00000000e102'] },
      { field: 'project', op: 'is_null' },
      { field: 'project', op: 'neq', value: id },
      {
        and: [
          { field: 'status', op: 'eq', value: 'todo' },
          { field: 'project', op: 'eq', value: id },
        ],
      },
    ];
    for (const filter of filters) expect(print({ filter, text: null })).toBeNull();
  });
});
