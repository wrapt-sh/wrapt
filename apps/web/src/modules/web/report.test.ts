import { describe, expect, it } from 'vitest';
import {
  consentLine,
  csvName,
  filterWords,
  overviewQuery,
  reportState,
  searchOfLayout,
  signed,
  toCsv,
} from './report';

describe('report state', () => {
  it('defaults to 30 days and the previous period, and keeps a link short', () => {
    expect(reportState({})).toEqual({ range: 30, compare: 'previous', filters: [] });
    expect(overviewQuery(reportState({}))).toEqual({
      range: '30d',
      compare: undefined,
      filter: undefined,
    });
  });

  it('reads a custom range only with both days', () => {
    expect(reportState({ range: 'custom', from: '2026-10-01' }).range).toBe(30);
    const state = reportState({
      range: 'custom',
      from: '2026-10-01',
      to: '2026-10-07',
      filter: ['os:eq:Linux'],
    });
    expect(overviewQuery(state)).toEqual({
      from: '2026-10-01',
      to: '2026-10-07',
      compare: undefined,
      filter: ['os:eq:Linux'],
    });
  });

  it('restores a saved layout and ignores what it cannot read', () => {
    expect(
      searchOfLayout({ range: 7, compare: 'none', filter: ['browser:eq:Firefox', 4] }),
    ).toEqual({
      range: 7,
      from: undefined,
      to: undefined,
      compare: 'none',
      filter: ['browser:eq:Firefox'],
    });
    expect(
      searchOfLayout({ range: 'custom', from: 'soon', to: '2026-10-02' }).range,
    ).toBeUndefined();
  });
});

describe('words and files', () => {
  it('writes the mockup signed percentage with a minus sign', () => {
    expect(signed(0.25)).toBe('+25.0%');
    expect(signed(-0.2)).toBe('−20.0%');
  });

  it('puts filters in words', () => {
    expect(filterWords('country:eq:DE')).toBe('country is DE');
    expect(filterWords('utm_source:not_in:a,b')).toBe('utm_source is none of a,b');
  });

  it('leaves out an empty consent line', () => {
    expect(consentLine({ consent_mix: [], bot_share: null })).toBeUndefined();
    expect(consentLine({ consent_mix: [], bot_share: 0.05 })).toBe('Bots excluded: 5.0%');
  });

  it('quotes CSV fields and names the file after the filters', () => {
    expect(
      toCsv(
        ['Page', 'Views'],
        [
          ['/a,b', '1'],
          ['say "hi"', '2'],
        ],
        ['country:eq:DE'],
      ),
    ).toBe('# Filters: country:eq:DE\r\nPage,Views\r\n"/a,b",1\r\n"say ""hi""",2\r\n');
    expect(csvName('top-pages', 'acme-site', [])).toBe('top-pages-acme-site.csv');
    expect(csvName('top-pages', 'acme-site', ['country:eq:DE'])).toBe(
      'top-pages-acme-site-country-eq-DE.csv',
    );
  });
});
