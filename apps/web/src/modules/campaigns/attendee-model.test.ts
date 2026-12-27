import { describe, expect, it } from 'vitest';
import {
  csvFileProblem,
  importBody,
  invalidReasonText,
  labelProblem,
  MAX_CSV_BYTES,
  showsImport,
  summaryLines,
  urlProblem,
} from './attendee-model';
import type { AttendeeImport } from './types';

const file = (name: string, type: string, size: number) => ({ name, type, size });

describe('csvFileProblem', () => {
  it('accepts a .csv name or a text/csv type, and nothing else', () => {
    expect(csvFileProblem(file('guests.csv', '', 10))).toBeUndefined();
    expect(csvFileProblem(file('GUESTS.CSV', 'application/vnd.ms-excel', 10))).toBeUndefined();
    expect(csvFileProblem(file('export', 'text/csv', 10))).toBeUndefined();
    expect(csvFileProblem(file('guests.xlsx', 'application/zip', 10))).toBe(
      'Choose a CSV file (.csv).',
    );
  });

  it('refuses an empty file and one over 1 MiB, the limit itself is fine', () => {
    expect(csvFileProblem(file('a.csv', 'text/csv', 0))).toBe('The file is empty.');
    expect(csvFileProblem(file('a.csv', 'text/csv', MAX_CSV_BYTES))).toBeUndefined();
    expect(csvFileProblem(file('a.csv', 'text/csv', MAX_CSV_BYTES + 1))).toBe(
      'The file is larger than 1 MiB.',
    );
  });
});

describe('labelProblem and urlProblem', () => {
  it('needs a label of 1 to 200 characters after trimming', () => {
    expect(labelProblem('   ')).toBe('Say where the list comes from.');
    expect(labelProblem('x'.repeat(201))).toBe('Keep the source label to 200 characters.');
    expect(labelProblem('x'.repeat(200))).toBeUndefined();
    expect(labelProblem(' Webinar sign-ups ')).toBeUndefined();
  });

  it('lets the link stay empty and wants http(s) otherwise', () => {
    expect(urlProblem('')).toBeUndefined();
    expect(urlProblem('https://events.acme.example/list')).toBeUndefined();
    expect(urlProblem('ftp://x.example')).toBe('The link must start with http:// or https://.');
    expect(urlProblem('not a link')).toBe('The link must start with http:// or https://.');
  });
});

describe('importBody', () => {
  it('trims the label, sends null for an empty link and carries the dry-run flag', () => {
    expect(importBody({ csv: 'a', label: ' L ', url: ' ' }, true)).toEqual({
      csv: 'a',
      source_label: 'L',
      url: null,
      dry_run: true,
    });
    expect(importBody({ csv: 'a', label: 'L', url: ' https://x.example ' }, false)).toEqual({
      csv: 'a',
      source_label: 'L',
      url: 'https://x.example',
      dry_run: false,
    });
  });
});

describe('invalidReasonText', () => {
  it('says each reason in words', () => {
    expect(invalidReasonText('missing_email')).toBe('No email address');
    expect(invalidReasonText('bad_email')).toBe('Not an email address');
    expect(invalidReasonText('duplicate_in_file')).toBe(
      'The same email appears earlier in the file',
    );
  });
});

describe('showsImport', () => {
  it('is for webinar and event campaigns that are not closed', () => {
    expect(showsImport({ type: 'webinar', status: 'live' })).toBe(true);
    expect(showsImport({ type: 'event', status: 'completed' })).toBe(true);
    expect(showsImport({ type: 'event', status: 'closed' })).toBe(false);
    expect(showsImport({ type: 'paid_ads', status: 'live' })).toBe(false);
  });
});

describe('summaryLines', () => {
  const result: AttendeeImport = {
    dry_run: false,
    rows: 5,
    linked: [{ row: 1, person_key: 'P-1', name: 'Dana Whitfield' }],
    already_linked: [],
    suggested: [{ row: 2, email: 'n@attendees.example', name: null }],
    invalid: [{ row: 3, reason: 'bad_email' }],
    retracted: [],
    erased: 0,
  };

  it('counts the four groups and says suggested ones were not created', () => {
    expect(summaryLines(result)).toEqual([
      ['Linked', '1'],
      ['Already linked', '0'],
      ['Suggested', '1 (not created)'],
      ['Invalid', '1'],
    ]);
  });

  it('adds the erased count only when there is one', () => {
    expect(summaryLines({ ...result, erased: 2 }).at(-1)).toEqual(['Skipped, erased people', '2']);
  });
});
