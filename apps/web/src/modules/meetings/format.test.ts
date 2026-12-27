import { describe, expect, it } from 'vitest';
import {
  anchorSeconds,
  callsSubtitle,
  categoryLabel,
  fmtDay,
  fmtOffset,
  fmtWhen,
  formatDuration,
  groupMeetings,
  importNote,
  insightsNote,
  meetingTypeLabel,
  organisationOf,
  relationshipLabel,
  plainExcerpt,
  platformLabel,
  reasonLabel,
  recorderSubtitle,
  highlightParts,
  searchTerms,
  railDate,
  timeRange,
  taskStatusLabel,
  orgOf,
  demoteHeadings,
  dropTitleHeading,
  fmtDue,
  actionStateLabel,
  importDecision,
  providerLabel,
  providerPurpose,
  connectionStatusLabel,
} from './format';

const NOW = new Date('2026-10-27T12:00:00Z');
const opts = { now: NOW, timeZone: 'UTC' };

describe('meetings format (CC2b G8)', () => {
  it('shows the duration in whole minutes, as the mockup does', () => {
    expect(formatDuration(34 * 60)).toBe('34 min');
    expect(formatDuration(42 * 60 + 29)).toBe('42 min');
    expect(formatDuration(42 * 60 + 30)).toBe('43 min');
    expect(formatDuration(20)).toBe('1 min');
    expect(formatDuration(null)).toBeUndefined();
    expect(formatDuration(undefined)).toBeUndefined();
  });

  it('names the platforms and hides the unknown one', () => {
    expect(platformLabel('meet')).toBe('Google Meet');
    expect(platformLabel('zoom')).toBe('Zoom');
    expect(platformLabel('other')).toBe('Other');
    expect(platformLabel('unknown')).toBeUndefined();
  });

  it('names the categories and the call type', () => {
    expect(categoryLabel('one_on_one')).toBe('1:1');
    expect(categoryLabel('team')).toBe('Team meeting');
    expect(categoryLabel('company_wide')).toBe('Company-wide');
    expect(categoryLabel('candidate')).toBe('Candidate interview');
    expect(categoryLabel('unknown')).toBeUndefined();
    expect(meetingTypeLabel({ kind: 'external', category: 'unknown' })).toBe('Customer call');
    expect(meetingTypeLabel({ kind: 'internal', category: 'one_on_one' })).toBe('1:1');
    expect(meetingTypeLabel({ kind: 'internal', category: 'unknown' })).toBe('Internal');
  });

  it('gives a sentence for every reason a meeting was not imported or is private', () => {
    expect(reasonLabel('private_event')).toBe('Private calendar event');
    expect(reasonLabel('opt_out_marker')).toBe('Marked as not to be recorded');
    expect(reasonLabel('one_on_one')).toBe('One-on-one');
    expect(reasonLabel('manual_skip')).toBe('Skipped by a participant');
    expect(reasonLabel('declined')).toBe('The owner declined the invitation');
    expect(reasonLabel('objection')).toBe('A participant objected');
    expect(reasonLabel('hosted_by_others')).toBe('Hosted outside the company');
    expect(reasonLabel(null)).toBeUndefined();
  });

  it('describes the import decision for the pill', () => {
    expect(importNote({ decision: 'import', status: 'imported' })).toBeUndefined();
    expect(
      importNote({ decision: 'import_private', status: 'imported', reason: 'one_on_one' }),
    ).toEqual({
      pill: 'Private',
      reason: 'One-on-one',
    });
    expect(importNote({ decision: 'skip', status: 'imported', reason: 'manual_skip' })).toEqual({
      pill: 'Not imported',
      reason: 'Skipped by a participant',
    });
  });

  it('explains the insights state of a meeting that is not done', () => {
    expect(insightsNote('done')).toBeUndefined();
    expect(insightsNote('running')).toBe('Processing');
    expect(insightsNote('queued')).toBe('Processing');
    expect(insightsNote('failed')).toBe('Insights could not be generated');
    expect(insightsNote('waiting_eu_route')).toBe(
      'Insights are not generated for private meetings yet',
    );
  });

  it('writes dates in the mockup style', () => {
    expect(fmtDay('2026-10-27T08:00:00Z', opts)).toBe('Today');
    expect(fmtDay('2026-10-26T08:00:00Z', opts)).toBe('Yesterday');
    expect(fmtDay('2026-10-28T08:00:00Z', opts)).toBe('Tomorrow');
    expect(fmtDay('2026-10-23T08:00:00Z', opts)).toBe('Fri, Oct 23');
    expect(fmtDay('2026-10-20T08:00:00Z', opts)).toBe('Oct 20');
    expect(fmtWhen('2026-10-20T10:05:00Z', opts)).toBe('Oct 20 10:05');
  });

  it('writes transcript offsets and reads search anchors', () => {
    expect(fmtOffset(0)).toBe('00:00');
    expect(fmtOffset(100_000)).toBe('01:40');
    expect(fmtOffset(3_725_000)).toBe('1:02:05');
    expect(anchorSeconds('M-41@00:02:10')).toBe(130);
    expect(anchorSeconds('M-41@01:40')).toBe(100);
    expect(anchorSeconds('M-41')).toBeUndefined();
    expect(anchorSeconds(undefined)).toBeUndefined();
  });

  it('groups a list into Today, This week and Earlier, newest first, skipping empty groups', () => {
    const row = (key: string, started_at: string) => ({ key, started_at, scheduled_start: null });
    const groups = groupMeetings(
      [
        row('a', '2026-10-27T09:00:00Z'),
        row('b', '2026-10-24T09:00:00Z'),
        row('c', '2026-10-21T09:00:00Z'),
        row('d', '2026-10-20T09:00:00Z'),
        row('e', '2026-10-10T09:00:00Z'),
      ],
      opts,
    );
    expect(groups.map((g) => [g.label, g.items.map((i) => i.key)])).toEqual([
      ['Today', ['a']],
      ['This week', ['b', 'c']],
      ['Earlier', ['d', 'e']],
    ]);
    expect(groupMeetings([row('a', '2026-10-10T09:00:00Z')], opts).map((g) => g.label)).toEqual([
      'Earlier',
    ]);
  });

  it('cuts a plain excerpt out of Markdown', () => {
    expect(plainExcerpt('## Growth sync\n\n- The **test** runs on.', 80)).toBe(
      'Growth sync The test runs on.',
    );
    expect(plainExcerpt('one two three four five six', 14)).toBe('one two three…');
    expect(plainExcerpt(null)).toBe('');
  });

  it('writes the sub line of the Calls and Recorder tabs from the connections', () => {
    const both = [
      { provider: 'granola', status: 'connected' },
      { provider: 'google', status: 'connected' },
    ];
    expect(recorderSubtitle(both)).toBe('Granola and Google Calendar connected');
    expect(
      recorderSubtitle([
        { provider: 'granola', status: 'connected' },
        { provider: 'google', status: 'not_connected' },
      ]),
    ).toBe('Granola connected');
    expect(
      recorderSubtitle([
        { provider: 'granola', status: 'attention' },
        { provider: 'google', status: 'connected' },
      ]),
    ).toBe('Google Calendar connected · Granola needs attention');
    expect(recorderSubtitle([])).toBe('Nothing connected yet');
    expect(callsSubtitle(12, false, both)).toBe(
      '12 recorded · Granola and Google Calendar connected',
    );
    expect(callsSubtitle(50, true, both)).toBe(
      '50+ recorded · Granola and Google Calendar connected',
    );
    expect(callsSubtitle(3, false, undefined)).toBe('3 recorded');
    expect(recorderSubtitle(undefined)).toBe('');
  });
});

describe('meetings format for the Calls list and the rail (CC2b G9)', () => {
  it('splits a search into lower-case terms and marks them in a text, as the mockup hlText', () => {
    expect(searchTerms('  Pricing  TEST ')).toEqual(['pricing', 'test']);
    expect(searchTerms('')).toEqual([]);
    expect(highlightParts('The pricing test', ['pricing'])).toEqual([
      { text: 'The ', hit: false },
      { text: 'pricing', hit: true },
      { text: ' test', hit: false },
    ]);
    expect(highlightParts('A.B (a.b)', ['a.b'])).toEqual([
      { text: 'A.B', hit: true },
      { text: ' (', hit: false },
      { text: 'a.b', hit: true },
      { text: ')', hit: false },
    ]);
    expect(highlightParts('nothing', ['x'])).toEqual([{ text: 'nothing', hit: false }]);
    expect(highlightParts('a b', ['a'])).toEqual([{ text: 'a b', hit: false }]);
  });

  it('writes the rail date as the mockup: weekday, date, year and a quiet "today"', () => {
    expect(railDate('2026-10-20T10:00:00Z', opts)).toEqual({
      text: 'Tue, Oct 20, 2026',
      today: false,
    });
    expect(railDate('2026-10-27T08:30:00Z', opts)).toEqual({
      text: 'Tue, Oct 27, 2026',
      today: true,
    });
  });

  it('writes the time range from the start and the length', () => {
    expect(timeRange('2026-10-20T10:00:00Z', 42 * 60, opts)).toBe('10:00–10:42');
    expect(timeRange('2026-10-20T23:50:00Z', 20 * 60, opts)).toBe('23:50–00:10');
    expect(timeRange('2026-10-20T10:00:00Z', null, opts)).toBe('10:00');
  });

  it('names a task status as Tasks does, and passes an unknown one through', () => {
    expect(taskStatusLabel('in_progress')).toBe('In progress');
    expect(taskStatusLabel('done')).toBe('Done');
    expect(taskStatusLabel('mystery')).toBe('mystery');
  });

  it('shows the domain of an outside participant as the organisation', () => {
    expect(orgOf('hana@larkspur.example')).toBe('larkspur.example');
    expect(orgOf(null)).toBeUndefined();
    expect(orgOf('no-at-sign')).toBeUndefined();
  });
});

describe('demoteHeadings (CC2b G9.4)', () => {
  it('moves the headings of a summary below the meeting title (h2), so the page keeps one outline', () => {
    expect(demoteHeadings('## Growth sync\n\nText\n\n### Decisions\n- a')).toBe(
      '### Growth sync\n\nText\n\n#### Decisions\n- a',
    );
    expect(demoteHeadings('# Top\n## Next')).toBe('### Top\n#### Next');
  });

  it('leaves a text that is already deep enough, code blocks and non-headings alone', () => {
    expect(demoteHeadings('### A\n#### B')).toBe('### A\n#### B');
    expect(demoteHeadings('## A\n```\n## not a heading\n```\n#hashtag')).toBe(
      '### A\n```\n## not a heading\n```\n#hashtag',
    );
    expect(demoteHeadings('no headings')).toBe('no headings');
    expect(demoteHeadings('## A\n###### F')).toBe('### A\n###### F');
  });
});

describe('the action item words (CC2b G9.8)', () => {
  it('writes a due date as "Oct 23", and the phrase when there is no date', () => {
    expect(fmtDue('2026-10-23', 'by Friday')).toEqual({ text: 'Due Oct 23', title: 'by Friday' });
    expect(fmtDue('2026-01-05', null)).toEqual({ text: 'Due Jan 5' });
    expect(fmtDue(null, 'next week')).toEqual({ text: 'Due next week' });
    expect(fmtDue(null, null)).toBeUndefined();
    expect(fmtDue(undefined, '  ')).toBeUndefined();
    expect(fmtDue('not a date', null)).toBeUndefined();
  });

  it('names the states of an item in plain words', () => {
    expect(actionStateLabel('suggested')).toBe('Suggested');
    expect(actionStateLabel('accepted')).toBe('Accepted');
    expect(actionStateLabel('dismissed')).toBe('Dismissed');
    expect(actionStateLabel('external')).toBe('Outside the team');
    expect(actionStateLabel('superseded')).toBe('Replaced');
  });
});

describe('the Recorder words (CC2b G10.2)', () => {
  it('names the import decision of an upcoming meeting, with the reason when there is one', () => {
    expect(importDecision({ decision: 'import', status: 'scheduled', reason: null })).toEqual({
      label: 'Will import',
      reason: undefined,
    });
    expect(
      importDecision({ decision: 'import_private', status: 'scheduled', reason: 'one_on_one' }),
    ).toEqual({ label: 'Private', reason: 'One-on-one' });
    expect(
      importDecision({ decision: 'skip', status: 'scheduled', reason: 'manual_skip' }),
    ).toEqual({ label: 'Not imported', reason: 'Skipped by a participant' });
  });

  it('names the provider and where its state is, in words', () => {
    expect(providerLabel('granola')).toBe('Granola');
    expect(providerLabel('google')).toBe('Google Calendar');
    expect(providerLabel('other')).toBe('other');
    expect(providerPurpose('granola')).toMatch(/notes/i);
    expect(providerPurpose('google')).toMatch(/calendar/i);
    expect(connectionStatusLabel('connected')).toBe('Connected');
    expect(connectionStatusLabel('not_connected')).toBe('Not connected');
    expect(connectionStatusLabel('attention')).toBe('Needs attention');
  });
});

describe('dropTitleHeading (CC2b G10b.2)', () => {
  it('drops a leading heading that repeats the meeting title', () => {
    expect(dropTitleHeading('## Growth sync\n\nText\n\n### Next', 'Growth sync')).toBe(
      'Text\n\n### Next',
    );
    expect(dropTitleHeading('\n#  growth SYNC  ##\nText', 'Growth sync')).toBe('Text');
  });
  it('keeps any other heading and a title heading that is not first', () => {
    expect(dropTitleHeading('## Decisions\nText', 'Growth sync')).toBe('## Decisions\nText');
    expect(dropTitleHeading('Text\n## Growth sync', 'Growth sync')).toBe('Text\n## Growth sync');
  });
});

describe('CRM in the rail (CC3b S3)', () => {
  it('names an outside call from the CRM relationship', () => {
    expect(meetingTypeLabel({ kind: 'external', category: 'customer' })).toBe('Customer call');
    expect(meetingTypeLabel({ kind: 'external', category: 'prospect' })).toBe('Prospect call');
    expect(meetingTypeLabel({ kind: 'external', category: 'investor' })).toBe('Investor call');
  });

  it('finds the organisation of an outside person, else the domain', () => {
    const companies = [{ name: 'Northwind' }];
    expect(organisationOf('elena@northwind.example', companies)).toBe('Northwind');
    expect(organisationOf('hana@larkspur.example', companies)).toBe('larkspur.example');
    expect(organisationOf(null, companies)).toBeUndefined();
    expect(relationshipLabel('prospect')).toBe('Prospect');
    expect(relationshipLabel(null)).toBe('Company');
  });
});
