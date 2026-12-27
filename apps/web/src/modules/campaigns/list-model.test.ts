import { describe, expect, it } from 'vitest';
import {
  columnRequest,
  columnStatuses,
  goalTarget,
  groupedBody,
  groupRows,
  listRequest,
  listSubline,
  sortKeys,
  statusVariant,
  totalSpend,
} from './list-model';
import { BOARD_COLUMNS } from './model';
import type { CampaignsSearch } from './search-params';
import type { Campaign } from './types';

const row = (over: Partial<Campaign>): Campaign =>
  ({ key: 'MC-1', status: 'live', type: 'paid_ads', spend_total: [], ...over }) as Campaign;
const search = (over: Partial<CampaignsSearch> = {}): CampaignsSearch => ({ ...over });
const column = (key: string) => {
  const found = BOARD_COLUMNS.find((c) => c.key === key);
  if (!found) throw new Error(key);
  return found;
};

describe('listRequest', () => {
  it('maps every control to the request', () => {
    expect(
      listRequest(
        search({
          status: 'live,paused',
          type: 'webinar',
          owner: 'u-1',
          channel: 'LinkedIn',
          q: 'pilot',
          sort: '-name',
          group: 'type',
        }),
        'me',
      ),
    ).toEqual({
      q: 'status:live,paused type:webinar owner:u-1 channels:LinkedIn pilot',
      sort: '-name',
      group: 'type',
      filters: {
        status: ['live', 'paused'],
        type: ['webinar'],
        owner: 'u-1',
        channels: ['LinkedIn'],
        text: 'pilot',
      },
    });
  });

  it('sends no q for no filter, and resolves @me to the viewer', () => {
    expect(listRequest(search(), 'me')).toMatchObject({
      q: undefined,
      sort: undefined,
      group: undefined,
    });
    expect(listRequest(search({ owner: '@me' }), 'u-7').q).toBe('owner:u-7');
  });
});

describe('grouped list body (POST /campaigns:query)', () => {
  it('carries the filters as a structured filter, the sort keys and the group', () => {
    const request = listRequest(
      search({
        status: 'live,paused',
        owner: 'u-1',
        channel: 'LinkedIn',
        q: 'pilot ads',
        sort: '-updated_at',
        group: 'status',
      }),
      'me',
    );
    expect(groupedBody(request, 'status')).toEqual({
      text: 'pilot ads',
      filter: {
        and: [
          { field: 'status', op: 'in', value: ['live', 'paused'] },
          { field: 'owner', op: 'eq', value: 'u-1' },
          { field: 'channels', op: 'contains_any', value: ['LinkedIn'] },
        ],
      },
      sort: [{ field: 'updated_at', dir: 'desc' }],
      group_by: { field: 'status', per_group_limit: 200 },
    });
  });

  it('sends no text, filter or sort for no filters', () => {
    expect(groupedBody(listRequest(search({ group: 'type' }), 'me'), 'type')).toEqual({
      sort: [],
      group_by: { field: 'type', per_group_limit: 200 },
    });
  });

  it('turns the URL sort into sort keys', () => {
    expect(sortKeys('name')).toEqual([{ field: 'name', dir: 'asc' }]);
    expect(sortKeys('-start')).toEqual([{ field: 'start', dir: 'desc' }]);
    expect(sortKeys(undefined)).toEqual([]);
  });
});

describe('board column requests', () => {
  it('filters each column by its own statuses', () => {
    expect(columnRequest(column('planning'), search(), 'me').q).toBe('status:draft,planned');
    expect(columnRequest(column('measuring'), search({ type: 'event' }), 'me').q).toBe(
      'status:stopped,completed,measuring type:event',
    );
  });

  it('narrows the column by a status filter, and a column left with none is empty', () => {
    expect(columnStatuses(column('planning'), ['planned', 'live'])).toEqual(['planned']);
    expect(columnStatuses(column('closed'), ['live'])).toEqual([]);
    expect(columnRequest(column('live'), search({ status: 'paused' }), 'me').statuses).toEqual([]);
  });
});

describe('groupRows', () => {
  const rows = [
    row({ key: 'MC-1', status: 'paused', type: 'event' }),
    row({ key: 'MC-2', status: 'live', type: 'event' }),
    row({ key: 'MC-3', status: 'live', type: 'webinar' }),
  ];

  it('is one headless group without a group field', () => {
    const groups = groupRows(rows, undefined);
    expect(groups).toHaveLength(1);
    expect(groups[0]?.items).toHaveLength(3);
  });

  it('groups by status in lifecycle order, with labels', () => {
    expect(groupRows(rows, 'status').map((g) => [g.label, g.items.length])).toEqual([
      ['Live', 2],
      ['Paused', 1],
    ]);
  });

  it('groups by type', () => {
    expect(groupRows(rows, 'type').map((g) => [g.label, g.items.length])).toEqual([
      ['Webinar', 1],
      ['Event', 2],
    ]);
  });
});

describe('sub line', () => {
  it('counts campaigns and claims nothing else while pages are missing', () => {
    expect(
      listSubline([row({ spend_total: [{ amount_minor: 100, currency: 'USD' }] })], 12, false),
    ).toBe('12 campaigns');
  });

  it('adds live count and spend once everything is loaded, never a zero spend', () => {
    const rows = [
      row({ spend_total: { amount_minor: 100000, currency: 'USD' } }),
      row({ status: 'draft', spend_total: [{ amount_minor: 50000, currency: 'USD' }] }),
    ];
    expect(listSubline(rows, 2, true)).toBe('2 campaigns · 1 live · $1,500 spent');
    expect(listSubline([row({ status: 'draft' })], undefined, true)).toBe('1 campaign');
  });

  it('adds the spend of the rows in the company currency, and shows none when currencies differ', () => {
    expect(
      totalSpend([
        row({ spend_total: { amount_minor: 100, currency: 'EUR' } }),
        row({ spend_total: [{ amount_minor: 50, currency: 'EUR' }] }),
        row({ spend_total: null }),
      ]),
    ).toEqual({ amount_minor: 150, currency: 'EUR' });
    expect(totalSpend([row({ spend_total: null }), row({ spend_total: [] })])).toBeUndefined();
    expect(
      totalSpend([
        row({ spend_total: { amount_minor: 100, currency: 'EUR' } }),
        row({ spend_total: { amount_minor: 50, currency: 'USD' } }),
      ]),
    ).toBeUndefined();
  });

  it('writes a non-USD company spend with its own currency', () => {
    expect(
      listSubline([row({ spend_total: { amount_minor: 100000, currency: 'EUR' } })], 1, true),
    ).toBe('1 campaign · 1 live · €1,000 spent');
  });
});

describe('cells', () => {
  it('maps status tones to pill variants', () => {
    expect(statusVariant('live')).toBe('run');
    expect(statusVariant('stopped')).toBe('neutral');
    expect(statusVariant('measuring')).toBe('accent');
  });

  it('writes the goal as metric name and target', () => {
    expect(goalTarget({ metric_name: 'Signups', target: 1200 })).toBe('Signups: 1,200');
  });
});
