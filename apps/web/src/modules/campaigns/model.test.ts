import { describe, expect, it } from 'vitest';
import {
  ACTION_LABEL,
  BOARD_COLUMNS,
  boardColumnOf,
  budgetMeterClass,
  burnRatio,
  canEdit,
  dslValue,
  filtersToQuery,
  formatDay,
  formatDayYear,
  formatMoney,
  formatRange,
  guardMessage,
  isValidSlug,
  lifecycleActions,
  slugError,
  slugLocked,
  slugify,
  STATUS_LABEL,
  STOP_REASON_LABEL,
  toMinor,
  TYPE_COLOR,
  TYPE_LABEL,
  statusLabel,
  typeLabel,
  stopReasonLabel,
} from './model';
import {
  CAMPAIGN_STATUSES,
  CAMPAIGN_TYPES,
  GUARDS,
  LIFECYCLE_ACTIONS,
  STOP_REASONS,
  type Campaign,
} from './types';

const person = (id: string) => ({ id, name: `Person ${id}`, handle: `@${id}` });

describe('labels', () => {
  it('names every status, type and stop reason', () => {
    expect(CAMPAIGN_STATUSES.map(statusLabel)).toEqual([
      'Draft',
      'Planned',
      'Live',
      'Paused',
      'Stopped',
      'Completed',
      'Measuring',
      'Closed',
    ]);
    expect(CAMPAIGN_TYPES.map(typeLabel)).toEqual([
      'Thought leadership',
      'Paid ads',
      'Webinar',
      'Event',
      'Outreach',
      'Content',
      'Partnership',
      'PR',
      'Launch',
      'Referral',
      'Other',
    ]);
    expect(STOP_REASONS.map(stopReasonLabel)).toEqual([
      'Goal met early',
      'Not performing',
      'Budget',
      'Out of capacity',
      'Strategy change',
      'Other',
    ]);
    expect(Object.keys(STATUS_LABEL)).toHaveLength(CAMPAIGN_STATUSES.length);
    expect(Object.keys(TYPE_LABEL)).toHaveLength(CAMPAIGN_TYPES.length);
    expect(Object.keys(STOP_REASON_LABEL)).toHaveLength(STOP_REASONS.length);
  });

  it('gives every type a colour and labels every action', () => {
    for (const type of CAMPAIGN_TYPES) expect(TYPE_COLOR[type]).toMatch(/^(var\(|color-mix\()/);
    for (const action of LIFECYCLE_ACTIONS) expect(ACTION_LABEL[action]).not.toBe('');
  });
});

describe('board columns', () => {
  it('has the five columns of the plan in order', () => {
    expect(BOARD_COLUMNS.map((c) => c.label)).toEqual([
      'Draft and planned',
      'Live',
      'Paused',
      'Measuring',
      'Closed',
    ]);
  });

  it.each([
    ['draft', 'planning'],
    ['planned', 'planning'],
    ['live', 'live'],
    ['paused', 'paused'],
    ['stopped', 'measuring'],
    ['completed', 'measuring'],
    ['measuring', 'measuring'],
    ['closed', 'closed'],
  ] as const)('puts %s in the %s column', (status, column) => {
    expect(boardColumnOf(status)).toBe(column);
  });

  it('places each of the eight statuses in exactly one column', () => {
    for (const status of CAMPAIGN_STATUSES) {
      expect(BOARD_COLUMNS.filter((c) => c.statuses.includes(status))).toHaveLength(1);
    }
  });
});

describe('filtersToQuery', () => {
  it('is undefined without a filter', () => {
    expect(filtersToQuery({})).toBeUndefined();
    expect(filtersToQuery({ status: [], text: '  ', owner: '' })).toBeUndefined();
  });

  it('writes fields with comma for OR and a space for AND', () => {
    expect(
      filtersToQuery({
        status: ['live', 'paused'],
        type: ['paid_ads'],
        owner: 'u-1',
        channels: ['LinkedIn'],
      }),
    ).toBe('status:live,paused type:paid_ads owner:u-1 channels:LinkedIn');
  });

  it('quotes values and words that are not plain', () => {
    expect(filtersToQuery({ channels: ['Partner blogs'] })).toBe('channels:"Partner blogs"');
    expect(filtersToQuery({ text: 'pilot "ads' })).toBe('pilot "\\"ads"');
    expect(dslValue('a"b')).toBe('"a\\"b"');
  });

  it('appends the text words after the fields', () => {
    expect(filtersToQuery({ status: ['live'], text: 'MC-2 linkedin' })).toBe(
      'status:live MC-2 linkedin',
    );
  });
});

describe('guard messages', () => {
  it('has a sentence for every guard', () => {
    for (const guard of GUARDS) {
      expect(guardMessage(guard)).toMatch(/\.$/);
    }
    expect(guardMessage('goal')).toContain('goal');
    expect(guardMessage('tracking')).toContain('tracked link');
  });
});

describe('money and dates', () => {
  it('formats money, whole and with minor units', () => {
    expect(formatMoney({ amount_minor: 150000, currency: 'USD' })).toBe('$1,500');
    expect(formatMoney({ amount_minor: 150050, currency: 'USD' })).toBe('$1,500.50');
    expect(formatMoney({ amount_minor: 8000, currency: 'EUR' })).toBe('€80');
    expect(formatMoney({ amount_minor: 5000, currency: 'PLN' })).toBe('50 PLN');
  });

  it('converts typed major units to minor units', () => {
    expect(toMinor(12.5)).toBe(1250);
    expect(toMinor(0.1 + 0.2)).toBe(30);
  });

  it('computes the burn ratio in the budget currency only', () => {
    const planned = { amount_minor: 100000, currency: 'USD' };
    expect(burnRatio({ amount_minor: 25000, currency: 'USD' }, planned)).toBe(0.25);
    expect(burnRatio({ amount_minor: 25000, currency: 'EUR' }, planned)).toBeUndefined();
    expect(burnRatio(undefined, planned)).toBeUndefined();
    expect(burnRatio({ amount_minor: 1, currency: 'USD' }, null)).toBeUndefined();
  });

  it('formats days and ranges', () => {
    expect(formatDay('2026-10-06')).toBe('Oct 6');
    expect(formatDay('2026-11-20T10:00:00Z')).toBe('Nov 20');
    expect(formatDay('nonsense')).toBe('nonsense');
    expect(formatRange('2026-10-06', '2026-11-20')).toBe('Oct 6 – Nov 20');
    expect(formatRange('2026-10-06', null)).toBe('Oct 6 – open');
    const now = new Date('2026-11-01T00:00:00Z');
    expect(formatDayYear('2026-12-18', now)).toBe('Dec 18');
    expect(formatDayYear('2027-01-05', now)).toBe('Jan 5, 2027');
  });
});

describe('slug rules', () => {
  it('derives a slug of lower case letters, digits and single dashes', () => {
    expect(slugify('Thought leadership: dev-tool bloggers')).toBe(
      'thought-leadership-dev-tool-bloggers',
    );
    expect(slugify('  --Hello,   World!-- ')).toBe('hello-world');
    expect(slugify('')).toBe('');
  });

  it('cuts at 40 characters without leaving a trailing dash', () => {
    const slug = slugify('a'.repeat(39) + ' bcd');
    expect(slug).toHaveLength(39);
    expect(slug.endsWith('-')).toBe(false);
    expect(slugify('x'.repeat(60))).toHaveLength(40);
  });

  it('accepts 3 to 40 characters of [a-z0-9-]', () => {
    expect(isValidSlug('abc')).toBe(true);
    expect(isValidSlug('ab')).toBe(false);
    expect(isValidSlug('a'.repeat(40))).toBe(true);
    expect(isValidSlug('a'.repeat(41))).toBe(false);
    expect(isValidSlug('Has Caps')).toBe(false);
  });

  it('explains what is wrong with a typed slug', () => {
    expect(slugError('')).toBeUndefined();
    expect(slugError('abc-1')).toBeUndefined();
    expect(slugError('AB')).toMatch(/lower case/);
    expect(slugError('ab')).toMatch(/at least 3/);
    expect(slugError('a'.repeat(41))).toMatch(/at most 40/);
  });

  it('locks once a link exists or the campaign has left draft and planned', () => {
    expect(slugLocked({ status: 'draft' }, false)).toBe(false);
    expect(slugLocked({ status: 'planned' }, false)).toBe(false);
    expect(slugLocked({ status: 'planned' }, true)).toBe(true);
    expect(slugLocked({ status: 'live' }, false)).toBe(true);
  });
});

describe('action availability', () => {
  it('lists only this lane lifecycle actions, in display order', () => {
    expect(
      lifecycleActions({ allowed_actions: ['stop', 'close', 'pause', 'correct_verdict', 'plan'] }),
    ).toEqual(['plan', 'pause', 'stop']);
    expect(lifecycleActions({ allowed_actions: [] })).toEqual([]);
  });

  const campaign = (patch: Partial<Campaign> = {}) =>
    ({
      status: 'live',
      owner: person('owner'),
      team: [person('mate')],
      ...patch,
    }) as Pick<Campaign, 'status' | 'owner' | 'team'>;

  it('lets an admin, the owner and a team member edit, not others or guests', () => {
    expect(canEdit(campaign(), { id: 'x', role: 'admin' })).toBe(true);
    expect(canEdit(campaign(), { id: 'owner', role: 'member' })).toBe(true);
    expect(canEdit(campaign(), { id: 'mate', role: 'member' })).toBe(true);
    expect(canEdit(campaign(), { id: 'reader', role: 'member' })).toBe(false);
    expect(canEdit(campaign(), { id: 'owner', role: 'guest' })).toBe(false);
  });

  it('never lets anyone edit a closed campaign', () => {
    expect(canEdit(campaign({ status: 'closed' }), { id: 'x', role: 'admin' })).toBe(false);
    expect(canEdit(campaign({ status: 'closed' }), { id: 'owner', role: 'member' })).toBe(false);
  });
});

describe('budgetMeterClass', () => {
  it('follows the mockup thresholds: warn above 85 %, bad above 100 %', () => {
    expect(budgetMeterClass(undefined)).toBe('');
    expect(budgetMeterClass(0.7)).toBe('[&>i]:bg-s1');
    expect(budgetMeterClass(0.86)).toBe('[&>i]:bg-warn');
    expect(budgetMeterClass(1)).toBe('[&>i]:bg-warn');
    expect(budgetMeterClass(1.2)).toBe('[&>i]:bg-bad');
  });
});
