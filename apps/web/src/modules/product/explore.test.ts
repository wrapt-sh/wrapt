import { describe, expect, it } from 'vitest';
import {
  breakdownQuery,
  csvName,
  decodeRow,
  decodeRows,
  encodeRow,
  exploreFromQuery,
  draftProblem,
  formulaProblem,
  metricDraft,
  newRow,
  slugOf,
  toCsv,
  trendQuery,
  type ExploreState,
  type SeriesRow,
} from './explore';

const A: SeriesRow = { id: 'A', event: 'repo_connected', measure: 'count', property: '' };
const B: SeriesRow = { id: 'B', event: 'account_created', measure: 'unique_account', property: '' };
const state = (over: Partial<ExploreState> = {}): ExploreState => ({
  rows: [A],
  formula: '',
  grain: 'week',
  weeks: 12,
  compare: false,
  namespace: 'acme',
  split: undefined,
  ...over,
});

describe('Explore query building (DT6b I5a, PA-FR-29)', () => {
  it('builds a trend over the ready series', () => {
    const query = trendQuery(
      state({
        rows: [A, B, { id: 'C', event: '', measure: 'count', property: '' }],
        formula: 'A / B',
        split: 'country',
        compare: true,
      }),
    );
    expect(query).toEqual({
      kind: 'trend',
      namespace: 'acme',
      range: { last: '12w' },
      grain: 'week',
      series: [
        { id: 'A', event: 'repo_connected', measure: { type: 'count' } },
        { id: 'B', event: 'account_created', measure: { type: 'unique', unit: 'account' } },
      ],
      formula: 'A / B',
      breakdown: ['country'],
      compare: 'previous_period',
    });
  });

  it('asks a sum for its property and leaves out the empty formula', () => {
    const sum: SeriesRow = { id: 'A', event: 'order_paid', measure: 'sum', property: ' amount ' };
    const query = trendQuery(state({ rows: [sum, { ...sum, id: 'B', property: '' }] }));
    expect(query.series).toEqual([
      { id: 'A', event: 'order_paid', measure: { type: 'sum', property: 'amount' } },
    ]);
    expect('formula' in query).toBe(false);
  });

  it('breaks the first series down by the split field, the event by default', () => {
    expect(breakdownQuery(state({ split: 'country' }))).toMatchObject({
      kind: 'breakdown',
      fields: ['country'],
      measure: { id: 'A', event: 'repo_connected', measure: { type: 'count' } },
    });
    expect(breakdownQuery(state())?.fields).toEqual(['event']);
    expect(breakdownQuery(state({ rows: [] }))).toBeUndefined();
  });

  it('hands out series ids A to F and stops at six', () => {
    let rows: SeriesRow[] = [];
    for (let i = 0; i < 6; i++) {
      const row = newRow(rows, 'x');
      expect(row?.id).toBe('ABCDEF'[i]);
      rows = [...rows, row as SeriesRow];
    }
    expect(newRow(rows, 'x')).toBeUndefined();
    expect(
      newRow(
        rows.filter((r) => r.id !== 'C'),
        'x',
      )?.id,
    ).toBe('C');
  });

  it.each([
    ['', undefined],
    ['A / B', undefined],
    ['(A + B) * 100 / B', undefined],
    ['A / C', 'There is no series C.'],
    ['A / ', 'The formula ends with an operator.'],
    ['A B', 'Put an operator between the values.'],
    ['(A + B', 'The parentheses do not match.'],
    ['A + B)', 'The parentheses do not match.'],
    ['* A', 'An operator needs a value before it.'],
    ['A % B', 'Use series letters, numbers, + - * / and parentheses.'],
  ])('checks the formula %j', (formula, problem) => {
    expect(formulaProblem(formula, ['A', 'B'])).toBe(problem);
  });

  it('makes a metric draft from one series or from A / B', () => {
    expect(metricDraft(state(), 'Repo connects', 'account')).toEqual({
      spec: {
        name: 'Repo connects',
        namespace: 'acme',
        slug: 'repo_connects',
        source: 'product',
        unit: 'account',
        grain: 'week',
        type: 'count',
        event: 'repo_connected',
      },
    });
    const ratio = metricDraft(
      state({ rows: [A, B], formula: 'A/B' }),
      'Repo per signup',
      'account',
    );
    expect(ratio?.spec).toMatchObject({
      type: 'ratio',
      numerator: { event: 'repo_connected', type: 'count' },
      denominator: { event: 'account_created', type: 'unique' },
    });
  });

  it('resolves the ratio operands by series id, not by position (review finding 6)', () => {
    // Removing A and adding it again leaves the rows as [B, A]; the chart still evaluates A / B.
    const ratio = metricDraft(
      state({ rows: [B, A], formula: 'A/B' }),
      'Repo per signup',
      'account',
    );
    expect(ratio?.spec).toMatchObject({
      numerator: { event: 'repo_connected' },
      denominator: { event: 'account_created' },
    });
    // A formula over series that are not both there is not a draft.
    const C: SeriesRow = { ...B, id: 'C' };
    expect(draftProblem(state({ rows: [A, C], formula: 'A/B' }))).toMatch(/formula A \/ B/);
    expect(metricDraft(state({ rows: [A, C], formula: 'A/B' }), 'x', 'user')).toBeUndefined();
  });

  it('refuses a draft the catalog has no type for', () => {
    expect(draftProblem(state({ rows: [A, B] }))).toMatch(/one series, or the formula A \/ B/);
    expect(draftProblem(state({ rows: [] }))).toBe('Add a series first.');
    expect(metricDraft(state({ rows: [A, B], formula: 'A + B' }), 'x', 'user')).toBeUndefined();
  });

  it('makes a slug of a name', () => {
    expect(slugOf('Weekly active workspaces!')).toBe('weekly_active_workspaces');
    expect(slugOf('2nd try')).toBe('m_2nd_try');
  });

  it('quotes CSV fields and names the file', () => {
    expect(
      toCsv(
        ['Date', 'A, count'],
        [
          ['2026-10-12', '3,390'],
          ['x"y', '1'],
        ],
      ),
    ).toBe('Date,"A, count"\r\n2026-10-12,"3,390"\r\n"x""y",1\r\n');
    expect(csvName(['explore', 'trend', 'acme app'])).toBe('explore-trend-acme-app.csv');
  });
});

describe('Explore in the URL (DT6b I5b)', () => {
  it('round-trips a series row through its URL text', () => {
    const rows: SeriesRow[] = [
      A,
      { id: 'B', event: 'invoice_paid', measure: 'sum', property: 'amount' },
    ];
    expect(rows.map(encodeRow)).toEqual(['A|repo_connected|count|', 'B|invoice_paid|sum|amount']);
    expect(rows.map((r) => decodeRow(encodeRow(r)))).toEqual(rows);
  });

  it('drops text that is not a row, and ids twice', () => {
    expect(decodeRow('nonsense')).toBeUndefined();
    expect(decodeRow('G|a|count|')).toBeUndefined();
    expect(decodeRow('A|a|median|')).toBeUndefined();
    expect(decodeRows(['A|a|count|', 'A|b|count|', 'x'])).toEqual([
      { id: 'A', event: 'a', measure: 'count', property: '' },
    ]);
    expect(decodeRows([])).toBeUndefined();
  });

  it('reads a saved trend and a saved breakdown as an Explore state', () => {
    const trend = exploreFromQuery({
      kind: 'trend',
      range: { last: '26w' },
      grain: 'day',
      series: [
        { id: 'A', event: 'a', measure: { type: 'count' } },
        { id: 'B', event: 'b', measure: { type: 'unique', unit: 'account' } },
      ],
      formula: 'A / B',
      breakdown: ['country'],
    });
    expect(trend).toEqual({
      mode: 'trend',
      rows: [
        { id: 'A', event: 'a', measure: 'count', property: '' },
        { id: 'B', event: 'b', measure: 'unique_account', property: '' },
      ],
      formula: 'A / B',
      grain: 'day',
      weeks: 26,
      split: 'country',
    });
    const breakdown = exploreFromQuery({
      kind: 'breakdown',
      range: { last: '12w' },
      fields: ['version'],
      measure: { id: 'A', event: 'a', measure: { type: 'sum', property: 'amount' } },
    });
    expect(breakdown).toMatchObject({
      mode: 'breakdown',
      rows: [{ id: 'A', event: 'a', measure: 'sum', property: 'amount' }],
      split: 'version',
      weeks: 12,
    });
    expect(exploreFromQuery({ kind: 'funnel' })).toBeUndefined();
  });
});
