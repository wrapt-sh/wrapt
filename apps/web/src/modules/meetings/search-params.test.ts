import { describe, expect, it } from 'vitest';
import {
  actionsSearchSchema,
  activeFilterCount,
  effectiveTab,
  filtersOfSearch,
  meetingSearchSchema,
  callsSearchSchema,
} from './search-params';

describe('meetings search params (CC2b G8, D22)', () => {
  it('reads the tab, the moment and the capture', () => {
    expect(meetingSearchSchema.parse({ tab: 'transcript', t: '130', capture: 'c-1' })).toEqual({
      tab: 'transcript',
      t: 130,
      capture: 'c-1',
    });
    expect(meetingSearchSchema.parse({ tab: 'actions', t: 12 })).toEqual({ tab: 'actions', t: 12 });
  });

  it('falls back to Summary for an unknown tab and drops a bad moment', () => {
    expect(meetingSearchSchema.parse({ tab: 'chat' }).tab).toBeUndefined();
    expect(effectiveTab({ tab: undefined })).toBe('summary');
    expect(meetingSearchSchema.parse({ t: 'soon' }).t).toBeUndefined();
    expect(meetingSearchSchema.parse({ t: -4 }).t).toBeUndefined();
    expect(meetingSearchSchema.parse({ t: 1.5 }).t).toBeUndefined();
  });

  it('opens the Transcript at a moment when only ?t= is given (the shell adds it to M- refs)', () => {
    expect(effectiveTab({ t: 130 })).toBe('transcript');
    expect(effectiveTab({ tab: 'summary', t: 130 })).toBe('summary');
    expect(effectiveTab({ tab: 'actions' })).toBe('actions');
    // With a recording the moment opens the Recording tab (mockup `open-moment`); without one a
    // Recording tab is not offered.
    expect(effectiveTab({ t: 130 }, true)).toBe('recording');
    expect(effectiveTab({ tab: 'recording' }, true)).toBe('recording');
    expect(effectiveTab({ tab: 'recording' })).toBe('summary');
    expect(effectiveTab({ tab: 'transcript', t: 130 }, true)).toBe('transcript');
  });

  it('keeps the Calls filters and the query in the URL', () => {
    expect(callsSearchSchema.parse({ q: 'pricing', filter: 'zoom' })).toEqual({
      q: 'pricing',
      filter: 'zoom',
    });
    expect(callsSearchSchema.parse({ filter: 'weird' }).filter).toBeUndefined();
    expect(callsSearchSchema.parse({})).toEqual({});
  });

  it('keeps the list query and chip on the meeting page, so a row keeps the list as it was', () => {
    expect(meetingSearchSchema.parse({ q: 'pricing', filter: 'meet', tab: 'summary' })).toEqual({
      q: 'pricing',
      filter: 'meet',
      tab: 'summary',
    });
    expect(meetingSearchSchema.parse({ filter: 'weird' }).filter).toBeUndefined();
  });

  it('keeps the Action items filters', () => {
    expect(actionsSearchSchema.parse({ owner: 'all', state: 'suggested' })).toEqual({
      owner: 'all',
      state: 'suggested',
    });
    expect(actionsSearchSchema.parse({ owner: 'someone', state: 'x' })).toEqual({});
  });

  it('round-trips the list filters through the URL and into the list query', () => {
    const search = callsSearchSchema.parse({
      company: 'C-8',
      participant: 'me',
      topic: 'pricing',
      series: '0192f3a0-0000-7000-8000-000000000001',
      from: '2026-10-01',
      to: '2026-10-31',
      language: 'en',
      open: 'true',
      filter: 'customer',
    });
    expect(search).toEqual({
      company: 'C-8',
      participant: 'me',
      topic: 'pricing',
      series: '0192f3a0-0000-7000-8000-000000000001',
      from: '2026-10-01',
      to: '2026-10-31',
      language: 'en',
      open: true,
      filter: 'customer',
    });
    expect(filtersOfSearch(search)).toEqual({
      kind: 'external',
      company: 'C-8',
      participant: 'me',
      topic: 'pricing',
      series: '0192f3a0-0000-7000-8000-000000000001',
      from: '2026-10-01',
      to: '2026-10-31',
      language: 'en',
      has_open_action_items: true,
    });
    expect(activeFilterCount(search)).toBe(8);
  });

  it('drops a filter the API would refuse: a bad date or company key, an empty value', () => {
    const search = callsSearchSchema.parse({
      from: '27/10/2026',
      to: 'soon',
      company: 'Northwind',
      topic: '',
      open: 'maybe',
    });
    expect(search).toEqual({});
    expect(activeFilterCount(search)).toBe(0);
  });

  it('keeps the list filters on the meeting page too, so a row keeps the list as it was', () => {
    expect(meetingSearchSchema.parse({ series: 'abc', from: '2026-10-01', open: true })).toEqual({
      series: 'abc',
      from: '2026-10-01',
      open: true,
    });
  });
});
