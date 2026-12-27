import { describe, expect, it } from 'vitest';
import {
  CAMPAIGN_VIEWS,
  campaignSearchSchema,
  campaignsSearchSchema,
  filtersOf,
  groupOf,
  isImportView,
  isIsoDay,
  leadModelOf,
  rangeOf,
  sortOf,
  viewOf,
} from './search-params';

const parse = (input: Record<string, unknown>) => campaignsSearchSchema.parse(input);

describe('campaigns search params', () => {
  it('reads an absent or unknown view as the list (R3)', () => {
    expect(viewOf(parse({}))).toBe('list');
    expect(viewOf(parse({ view: 'kanban' }))).toBe('list');
    expect(viewOf(parse({ view: 'board' }))).toBe('board');
    expect(viewOf(parse({ view: 'portfolio' }))).toBe('portfolio');
  });

  it('reads view=import as the Ad import screen, which is not one of the list tabs (CM6d)', () => {
    expect(parse({ view: 'import' }).view).toBe('import');
    expect(isImportView(parse({ view: 'import' }))).toBe(true);
    expect(isImportView(parse({ view: 'list' }))).toBe(false);
    expect(isImportView(parse({}))).toBe(false);
    expect(isImportView(parse({ view: 'imports' }))).toBe(false);
    // The tabs never include it, and the tab reading falls back to the list.
    expect(CAMPAIGN_VIEWS).not.toContain('import');
    expect(viewOf(parse({ view: 'import' }))).toBe('list');
  });

  it('keeps known statuses and types once each and drops the rest', () => {
    const search = parse({ status: 'live,paused,live,bogus', type: 'nope' });
    expect(search.status).toBe('live,paused');
    expect(search.type).toBeUndefined();
  });

  it('maps the URL to filters', () => {
    const search = parse({
      status: 'live,paused',
      type: 'paid_ads',
      owner: '@me',
      channel: 'LinkedIn,Reddit',
      q: 'pilot',
    });
    expect(filtersOf(search)).toEqual({
      status: ['live', 'paused'],
      type: ['paid_ads'],
      owner: '@me',
      channels: ['LinkedIn', 'Reddit'],
      text: 'pilot',
    });
  });

  it('drops empty text and non-text values', () => {
    expect(parse({ q: '  ', owner: '' }).q).toBeUndefined();
    expect(parse({ owner: 7 }).owner).toBeUndefined();
  });

  it('reads the sort with its direction and rejects unknown fields', () => {
    expect(sortOf(parse({ sort: '-start' }))).toEqual({ field: 'start', desc: true });
    expect(sortOf(parse({ sort: 'name' }))).toEqual({ field: 'name', desc: false });
    expect(sortOf(parse({ sort: 'budget' }))).toBeUndefined();
    // Status and key are not sortable on the backend; the instant is `updated_at`.
    expect(sortOf(parse({ sort: 'status' }))).toBeUndefined();
    expect(sortOf(parse({ sort: '-key' }))).toBeUndefined();
    expect(sortOf(parse({ sort: 'updated' }))).toBeUndefined();
    expect(sortOf(parse({ sort: '-updated_at' }))).toEqual({ field: 'updated_at', desc: true });
    expect(sortOf(parse({}))).toBeUndefined();
  });

  it('reads the group as status or type only', () => {
    expect(groupOf(parse({ group: 'type' }))).toBe('type');
    expect(groupOf(parse({ group: 'owner' }))).toBeUndefined();
  });

  it('reads new=1 in its URL forms', () => {
    for (const value of [1, '1', true, 'true']) expect(parse({ new: value }).new).toBe(1);
    expect(parse({ new: '0' }).new).toBeUndefined();
  });

  it('reads the page tab and ignores an unknown one', () => {
    expect(campaignSearchSchema.parse({ tab: 'work' }).tab).toBe('work');
    expect(campaignSearchSchema.parse({ tab: 'nope' }).tab).toBeUndefined();
  });

  it('reads action=stop (the board opens the stop dialog on the page) and drops others', () => {
    expect(campaignSearchSchema.parse({ action: 'stop' }).action).toBe('stop');
    expect(campaignSearchSchema.parse({ action: 'delete' }).action).toBeUndefined();
    expect(campaignSearchSchema.parse({}).action).toBeUndefined();
  });

  it('reads the Leads model and falls back to sourced for an absent or unknown one', () => {
    expect(campaignSearchSchema.parse({ tab: 'leads', model: 'influenced' }).model).toBe(
      'influenced',
    );
    expect(campaignSearchSchema.parse({ model: 'last_non_direct' }).model).toBe('last_non_direct');
    expect(campaignSearchSchema.parse({ model: 'first' }).model).toBeUndefined();
    expect(leadModelOf(campaignSearchSchema.parse({}))).toBe('sourced');
    expect(leadModelOf(campaignSearchSchema.parse({ model: 'nope' }))).toBe('sourced');
    expect(leadModelOf(campaignSearchSchema.parse({ model: 'influenced' }))).toBe('influenced');
  });
});

describe('the portfolio date range', () => {
  it('reads from and to as real YYYY-MM-DD days', () => {
    const search = parse({ view: 'portfolio', from: '2026-10-01', to: '2026-12-31' });
    expect(search.from).toBe('2026-10-01');
    expect(search.to).toBe('2026-12-31');
    expect(rangeOf(search)).toEqual({ from: '2026-10-01', to: '2026-12-31' });
  });

  it('drops anything that is not a calendar day, never throwing', () => {
    expect(parse({ from: '2026-13-01' }).from).toBeUndefined();
    expect(parse({ from: '2026-02-30' }).from).toBeUndefined();
    expect(parse({ to: '10/01/2026' }).to).toBeUndefined();
    expect(parse({ to: '2026-1-1' }).to).toBeUndefined();
    expect(parse({ from: '' }).from).toBeUndefined();
    expect(parse({ from: 20261001 }).from).toBeUndefined();
    expect(parse({ from: '2026-10-01T00:00:00Z' }).from).toBeUndefined();
  });

  it('keeps one open end, and drops a range that ends before it starts', () => {
    expect(rangeOf(parse({ from: '2026-10-01' }))).toEqual({ from: '2026-10-01' });
    expect(rangeOf(parse({ to: '2026-12-31' }))).toEqual({ to: '2026-12-31' });
    expect(rangeOf(parse({}))).toEqual({});
    expect(rangeOf(parse({ from: '2026-12-31', to: '2026-10-01' }))).toEqual({});
  });

  it('accepts a leap day and only in a leap year', () => {
    expect(isIsoDay('2028-02-29')).toBe(true);
    expect(isIsoDay('2026-02-29')).toBe(false);
  });

  it('does not change the filters', () => {
    expect(filtersOf(parse({ from: '2026-10-01', status: 'live' }))).toEqual({
      status: ['live'],
      type: undefined,
      owner: undefined,
      channels: undefined,
      text: undefined,
    });
  });
});

describe('the partner of the campaign page', () => {
  it('keeps a partner id and drops an empty one', () => {
    expect(campaignSearchSchema.parse({ partner: 'p-2' }).partner).toBe('p-2');
    expect(campaignSearchSchema.parse({ partner: '  ' }).partner).toBeUndefined();
    expect(campaignSearchSchema.parse({}).partner).toBeUndefined();
  });
});
